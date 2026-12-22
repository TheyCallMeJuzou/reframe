//! The Projects view: the session list's entries grouped by the project they belong to. A project
//! is a git repository, with its subfolders and its worktrees (also those Claude Code makes); a
//! folder outside any repository is one of its own.
//!
//! Finding a folder's repository reads files (`.git`), never runs git, and blocks: the app does it
//! off the UI thread, and not at all in a WSL distribution that does not run (it would start).

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use crate::last_used::SessionStatus;
use crate::session_list::{ListItemRef, SessionList, folder_name, matches};
use crate::session_logic::is_running;
use crate::wsl::parse_wsl_path;

/// Where in its project a session's folder is, if it is not the project's folder itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inside {
    /// A worktree of the repository, by its folder's name.
    Worktree(String),
    /// A folder in it, from the project's folder on.
    Folder(String),
}

/// The project a folder belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The project's folder.
    pub folder: String,
    pub inside: Option<Inside>,
    /// The project's folder does not exist any more.
    pub gone: bool,
}

/// What two spellings of one folder have in common: on Windows letter case and the kind of slash
/// make no difference (in a WSL distribution case does).
pub fn folder_key(folder: &str) -> String {
    if !cfg!(windows) {
        return folder.trim_end_matches('/').to_owned();
    }
    match parse_wsl_path(folder, None) {
        Some(place) => format!("wsl:{}:{}", place.distro.to_lowercase(), place.path),
        None => folder.replace('/', "\\").trim_end_matches('\\').to_lowercase(),
    }
}

/// The path without `.`, `..` and a separator at its end.
fn tidy(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

fn text(path: &Path) -> String {
    tidy(path).to_string_lossy().into_owned()
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The repository a worktree of Claude Code's own (`<repository>/.claude/worktrees/<name>`) or a
/// folder in one belongs to, and the worktree's name. Told by the path alone, so it also works
/// for one that is gone. Of worktrees within worktrees the outermost counts.
fn claude_worktree(folder: &Path) -> Option<(&Path, String)> {
    let is = |path: &Path, name: &str| path.file_name().is_some_and(|last| last == name);
    folder
        .ancestors()
        .filter_map(|tree| {
            let worktrees = tree.parent().filter(|parent| is(parent, "worktrees"))?;
            let claude = worktrees.parent().filter(|parent| is(parent, ".claude"))?;
            Some((claude.parent()?, name_of(tree)))
        })
        .last()
}

/// The project's folder if `dir` is the top of a repository or of a worktree; with whether it is
/// a worktree. `reach` turns an absolute path git wrote into one that can be opened here.
fn repository_at(dir: &Path, reach: &dyn Fn(&str) -> String) -> Option<(PathBuf, bool)> {
    let git = dir.join(".git");
    let kind = std::fs::metadata(&git).ok()?;
    if kind.is_dir() {
        return Some((dir.to_owned(), false));
    }
    // A worktree or a submodule has a file there that says where its part of the repository is.
    let own = Some((dir.to_owned(), false));
    let Ok(pointer) = std::fs::read_to_string(&git) else {
        return own;
    };
    let Some(target) = pointer.lines().find_map(|line| line.strip_prefix("gitdir:")) else {
        return own;
    };
    let git_dir = tidy(&dir.join(reach(target.trim())));
    let common = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(common) => tidy(&git_dir.join(reach(common.trim()))),
        // Pruned, or the repository is gone: git keeps a worktree's part in `worktrees/<name>`.
        Err(_) => match git_dir.parent() {
            Some(worktrees) if name_of(worktrees) == "worktrees" => {
                worktrees.parent().map(Path::to_owned).unwrap_or_default()
            }
            // A submodule is a project of its own.
            _ => return own,
        },
    };
    let inner = common.parent().is_some_and(|parent| {
        parent
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
    });
    if common.as_os_str().is_empty() || inner {
        // A worktree of a submodule: there is no better folder than its own.
        return own;
    }
    // `.git` (or `.bare`, as some name a bare one next to its worktrees) is in the project's
    // folder; a bare repository with a name of its own is the project.
    match common.parent() {
        Some(parent) if name_of(&common).starts_with('.') => Some((parent.to_owned(), true)),
        _ => Some((common, true)),
    }
}

/// The project of a folder as far as its path tells, without looking (a WSL distribution that
/// does not run).
pub fn place_by_name(folder: &str) -> Place {
    let path = Path::new(folder);
    match claude_worktree(path) {
        Some((repository, name)) => Place {
            folder: text(repository),
            inside: Some(Inside::Worktree(name)),
            gone: false,
        },
        None => Place {
            folder: text(path),
            inside: None,
            gone: false,
        },
    }
}

/// The project of a folder. `homes`: home folders; one that is a repository (some keep their
/// settings in one) is not the project of everything under it.
pub fn find_place(folder: &str, homes: &[String], reach: &dyn Fn(&str) -> String) -> Place {
    let path = Path::new(folder);
    let (start, made) = match claude_worktree(path) {
        Some((repository, name)) => (repository, Some(name)),
        None => (path, None),
    };
    let homes: HashSet<String> = homes.iter().map(|home| folder_key(home)).collect();
    let found = start
        .ancestors()
        .take_while(|dir| *dir == start || !homes.contains(&folder_key(&dir.to_string_lossy())))
        .find_map(|dir| Some((dir, repository_at(dir, reach)?)));
    let (project, inside) = match found {
        Some((top, (project, true))) => (project, Some(Inside::Worktree(name_of(top)))),
        Some((top, (project, false))) => {
            let rest = start.strip_prefix(top).map(text).unwrap_or_default();
            (project, (!rest.is_empty()).then_some(Inside::Folder(rest)))
        }
        None => (start.to_owned(), None),
    };
    Place {
        folder: text(&project),
        inside: made.map(Inside::Worktree).or(inside),
        gone: !project.is_dir(),
    }
}

/// What a session is doing, as its row marks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// One of reframe's that runs, or could not be started.
    Session(SessionStatus),
    /// Runs in another terminal.
    Elsewhere,
    /// Does not run.
    Past,
}

impl Mark {
    pub fn is_live(self) -> bool {
        match self {
            Self::Session(status) => is_running(status),
            Self::Elsewhere => true,
            Self::Past => false,
        }
    }
}

/// A session on its project's card.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectItem {
    pub row: ListItemRef,
    pub title: String,
    pub mark: Mark,
    pub cwd: String,
    /// When it was last used.
    pub used: Option<f64>,
    /// The number of the window that shows it.
    pub window_number: Option<usize>,
    pub inside: Option<Inside>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// `folder_key` of its folder.
    pub key: String,
    pub folder: String,
    pub name: String,
    pub gone: bool,
    pub pinned: bool,
    pub hidden: bool,
    /// Those that run first.
    pub items: Vec<ProjectItem>,
}

impl Project {
    fn used(&self) -> f64 {
        self.items.iter().filter_map(|item| item.used).fold(0.0, f64::max)
    }

    pub fn live(&self) -> usize {
        self.items.iter().filter(|item| item.mark.is_live()).count()
    }

    /// One of its sessions needs the user.
    pub fn waits(&self) -> bool {
        self.items
            .iter()
            .any(|item| item.mark == Mark::Session(SessionStatus::Waiting))
    }
}

fn items_of(list: &SessionList) -> Vec<ProjectItem> {
    let app = list.app.iter().map(|item| ProjectItem {
        row: ListItemRef::App {
            session_id: item.id.clone(),
        },
        title: item.label.clone(),
        mark: match item.status {
            _ if item.elsewhere => Mark::Elsewhere,
            SessionStatus::Ended => Mark::Past,
            status => Mark::Session(status),
        },
        cwd: item.cwd.clone(),
        used: Some(item.last_active_at),
        window_number: item.window_number,
        inside: None,
    });
    let running = list.running.iter().map(|item| ProjectItem {
        row: ListItemRef::Running {
            pid: item.pid,
            claude_session_id: item.claude_session_id.clone(),
            distro: item.distro.clone(),
        },
        title: item.name.clone().unwrap_or_else(|| folder_name(&item.cwd).to_owned()),
        mark: Mark::Elsewhere,
        cwd: item.cwd.clone(),
        used: item.last_active_at,
        window_number: None,
        inside: None,
    });
    let found = list.found.iter().map(|item| ProjectItem {
        row: ListItemRef::Found {
            claude_session_id: item.claude_session_id.clone(),
            distro: item.distro.clone(),
        },
        title: item.title.clone().unwrap_or_else(|| folder_name(&item.cwd).to_owned()),
        mark: Mark::Past,
        cwd: item.cwd.clone(),
        used: Some(item.modified_at),
        window_number: None,
        inside: None,
    });
    app.chain(running).chain(found).collect()
}

/// The list's sessions by project, in no order yet (see [`Order`]). `places`: the project of each
/// session's folder; one that is missing there is taken by its path.
pub fn group(
    list: &SessionList,
    places: &HashMap<String, Place>,
    pinned: &[String],
    hidden: &[String],
) -> Vec<Project> {
    let keys = |folders: &[String]| -> HashSet<String> { folders.iter().map(|folder| folder_key(folder)).collect() };
    let (pinned, hidden) = (keys(pinned), keys(hidden));
    let mut projects: indexmap::IndexMap<String, Project> = indexmap::IndexMap::new();
    for mut item in items_of(list) {
        let place = places
            .get(&item.cwd)
            .cloned()
            .unwrap_or_else(|| place_by_name(&item.cwd));
        item.inside = place.inside;
        let key = folder_key(&place.folder);
        let project = projects.entry(key.clone()).or_insert_with(|| Project {
            name: folder_name(&place.folder).to_owned(),
            folder: place.folder,
            gone: place.gone,
            pinned: pinned.contains(&key),
            hidden: hidden.contains(&key),
            items: Vec::new(),
            key,
        });
        project.items.push(item);
    }
    projects.into_values().collect()
}

/// Keeps projects and sessions where they are while the user looks at them: what Claude works on
/// changes all the time, and cards that jump about cannot be clicked. What turns up later comes
/// first.
#[derive(Debug, Default)]
pub struct Order {
    projects: HashMap<String, usize>,
    rows: HashMap<String, usize>,
    fixed: bool,
}

impl Order {
    /// Sorts by last use (pinned projects first, and in each one the sessions that run), except
    /// what was there before once the order is `fixed`.
    pub fn arrange(&mut self, projects: &mut [Project]) {
        // New ones have no place yet: before all others.
        let place = |known: &HashMap<String, usize>, key: &str| known.get(key).map_or(0, |at| at + 1);
        for project in projects.iter_mut() {
            project.items.sort_by(|a, b| {
                let live = b.mark.is_live().cmp(&a.mark.is_live());
                live.then_with(|| place(&self.rows, &a.row.key()).cmp(&place(&self.rows, &b.row.key())))
                    .then_with(|| b.used.unwrap_or(0.0).total_cmp(&a.used.unwrap_or(0.0)))
            });
        }
        projects.sort_by(|a, b| {
            (b.pinned.cmp(&a.pinned))
                .then_with(|| place(&self.projects, &a.key).cmp(&place(&self.projects, &b.key)))
                .then_with(|| b.used().total_cmp(&a.used()))
        });
        if self.fixed {
            self.remember(projects);
        }
    }

    /// From now on everything stays where it is (once the whole history is read).
    pub fn fix(&mut self, projects: &[Project]) {
        if !self.fixed {
            self.fixed = true;
            self.remember(projects);
        }
    }

    fn remember(&mut self, projects: &[Project]) {
        // A pin moves a card, but its place among the others is kept for when it is unpinned.
        let mut order: Vec<&Project> = projects.iter().collect();
        order.sort_by_key(|project| self.projects.get(&project.key).map_or(0, |at| at + 1));
        self.projects = order
            .iter()
            .enumerate()
            .map(|(at, project)| (project.key.clone(), at))
            .collect();
        self.rows = projects
            .iter()
            .flat_map(|project| &project.items)
            .enumerate()
            .map(|(at, item)| (item.row.key(), at))
            .collect();
    }
}

/// A project as the view shows it, with those of its sessions that are asked for.
#[derive(Clone, Debug)]
pub struct Shown<'a> {
    pub project: &'a Project,
    pub items: Vec<&'a ProjectItem>,
}

/// What the view shows: projects whose name or folder holds the search with all their sessions,
/// others with the sessions whose title or place does; only those that run, if asked for; and
/// hidden projects only if asked for.
pub fn filter<'a>(projects: &'a [Project], query: &str, live_only: bool, with_hidden: bool) -> Vec<Shown<'a>> {
    projects
        .iter()
        .filter(|project| with_hidden || !project.hidden)
        .filter_map(|project| {
            let all = matches(query, &[Some(&project.name), Some(&project.folder)]);
            let items: Vec<&ProjectItem> = project
                .items
                .iter()
                .filter(|item| !live_only || item.mark.is_live())
                .filter(|item| all || matches(query, &[Some(&item.title), Some(&item.cwd)]))
                .collect();
            (!items.is_empty()).then_some(Shown { project, items })
        })
        .collect()
}

#[cfg(test)]
#[path = "projects_tests.rs"]
mod tests;
