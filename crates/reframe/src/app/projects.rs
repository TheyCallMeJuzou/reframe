//! The Projects view's data: every session of the session list, by project. A window that shows
//! the view asks for it, a part of the history at a time (see `window/projects.rs`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::*;
use reframe_core::projects::{Place, Project, find_place, folder_key, group, place_by_name};
use reframe_core::session_list::SessionList;
use reframe_core::wsl::{WslPath, parse_wsl_path, wsl_windows_path};
use serde_json::json;

use super::{AppEvent, Controller};
use crate::wsl::WslDistros;

/// How old the answer may be which distributions run.
const WSL_RUNNING: Duration = Duration::from_millis(20_000);

/// The projects of folders that were looked up already. The view keeps them while it is open.
pub type Places = Arc<Mutex<HashMap<String, Place>>>;

#[derive(Clone, Debug, Default)]
pub struct ProjectsPage {
    /// In no order (see `reframe_core::projects::Order`).
    pub projects: Vec<Project>,
    /// There is more history than was asked for.
    pub has_more: bool,
    /// WSL distributions with Claude Code that are not running, so their sessions are missing.
    pub wsl_stopped: Vec<String>,
}

/// An absolute path as git wrote it into a worktree, as it can be opened here: git in a WSL
/// distribution writes Linux paths, also into folders on Windows' drives.
fn reach(path: &str, distro: Option<&str>, share: &str) -> String {
    if !cfg!(windows) || !path.starts_with('/') {
        return path.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/mnt/")
        && let Some(letter) = rest.chars().next().filter(char::is_ascii_alphabetic)
        && (rest.len() == 1 || rest[1..].starts_with('/'))
    {
        return format!("{}:{}", letter.to_ascii_uppercase(), rest[1..].replace('/', "\\"));
    }
    match distro {
        Some(distro) => wsl_windows_path(distro, path, share),
        None => path.to_owned(),
    }
}

/// The drives and network shares folders are on, and whether they can be reached. Each is asked
/// once: one that is switched off takes many seconds to say so, for every file looked for on it.
#[derive(Default)]
struct Roots(HashMap<PathBuf, bool>);

impl Roots {
    fn reached(&mut self, folder: &str, exists: impl FnOnce(&Path) -> bool) -> bool {
        match Path::new(folder).ancestors().last() {
            Some(root) if root.has_root() => match self.0.get(root) {
                Some(reached) => *reached,
                None => {
                    let reached = exists(root);
                    self.0.insert(root.to_owned(), reached);
                    reached
                }
            },
            _ => true,
        }
    }
}

/// Looks up the projects of the list's folders that are not known yet. Blocks.
fn look_up(list: &SessionList, known: &Places, home: &str, wsl: &WslDistros) -> HashMap<String, Place> {
    let mut places = known.lock().map(|known| known.clone()).unwrap_or_default();
    let folders: HashSet<&str> = (list.app.iter().map(|item| item.cwd.as_str()))
        .chain(list.running.iter().map(|item| item.cwd.as_str()))
        .chain(list.found.iter().map(|item| item.cwd.as_str()))
        .filter(|folder| !places.contains_key(*folder))
        .collect();
    let mut roots = Roots::default();
    let mut running: Option<Vec<String>> = None;
    let mut found = HashMap::new();
    for folder in folders {
        let place = match parse_wsl_path(folder, Some(&wsl.share)).filter(|_| cfg!(windows)) {
            None if !roots.reached(folder, Path::is_dir) => Place {
                gone: true,
                ..place_by_name(folder)
            },
            None => find_place(folder, &[home.to_owned()], &|path| reach(path, None, &wsl.share)),
            Some(WslPath { distro, .. }) => {
                // Looking into a distribution that does not run would start it.
                let runs = running
                    .get_or_insert_with(|| wsl.running(Some(WSL_RUNNING)))
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&distro));
                if !runs {
                    places.insert(folder.to_owned(), place_by_name(folder));
                    continue;
                }
                let homes: Vec<String> = wsl
                    .cached(&distro)
                    .map(|info| wsl_windows_path(&distro, &info.home, &wsl.share))
                    .into_iter()
                    .collect();
                find_place(folder, &homes, &|path| reach(path, Some(&distro), &wsl.share))
            }
        };
        found.insert(folder.to_owned(), place);
    }
    if let Ok(mut known) = known.lock() {
        known.extend(found.clone());
    }
    places.extend(found);
    places
}

impl Controller {
    /// Reframe's sessions, those running outside it and the newest `limit` past ones, by project.
    pub fn projects(&mut self, limit: usize, places: Places, cx: &mut Context<Self>) -> Task<ProjectsPage> {
        let list = self.session_list(String::new(), limit, cx);
        cx.spawn(async move |this, cx| {
            let list = list.await;
            let Ok((home, wsl, pinned, hidden)) = this.update(cx, |this, _| {
                (
                    this.config.home.to_string_lossy().into_owned(),
                    this.wsl.clone(),
                    this.state.pinned_projects.clone(),
                    this.state.hidden_projects.clone(),
                )
            }) else {
                return ProjectsPage::default();
            };
            cx.background_executor()
                .spawn(async move {
                    let places = look_up(&list, &places, &home, &wsl);
                    ProjectsPage {
                        projects: group(&list, &places, &pinned, &hidden),
                        has_more: list.has_more,
                        wsl_stopped: list.wsl_stopped,
                    }
                })
                .await
        })
    }

    /// Keeps a project at the top of the Projects view, or no longer.
    pub fn pin_project(&mut self, folder: &str, pinned: bool, cx: &mut Context<Self>) {
        mark(&mut self.state.pinned_projects, folder, pinned);
        self.log
            .info("project pinned", Some(json!({ "folder": folder, "pinned": pinned })));
        self.save(cx);
        cx.emit(AppEvent::Projects);
    }

    /// Leaves a project out of the Projects view, or shows it again.
    pub fn hide_project(&mut self, folder: &str, hidden: bool, cx: &mut Context<Self>) {
        mark(&mut self.state.hidden_projects, folder, hidden);
        self.log
            .info("project hidden", Some(json!({ "folder": folder, "hidden": hidden })));
        self.save(cx);
        cx.emit(AppEvent::Projects);
    }
}

fn mark(folders: &mut Vec<String>, folder: &str, on: bool) {
    let key = folder_key(folder);
    folders.retain(|known| folder_key(known) != key);
    if on {
        folders.push(folder.to_owned());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{Roots, reach};

    #[test]
    fn a_drive_or_share_is_asked_once_whether_it_is_there() {
        let mut roots = Roots::default();
        let mut asked = Vec::new();
        let folders = [
            (r"\\nas\work\shop", false),
            (r"\\nas\work\notes\old", false),
            (r"C:\dev\shop", true),
            (r"C:\dev\notes", true),
        ];
        for (folder, there) in folders {
            let reached = roots.reached(folder, |root| {
                asked.push(root.to_string_lossy().into_owned());
                there
            });
            assert_eq!(reached, there, "{folder}");
        }
        assert_eq!(asked, [r"\\nas\work\", r"C:\"]);
    }

    #[test]
    fn paths_of_git_in_wsl_are_reached_from_windows() {
        let share = r"\\wsl.localhost";
        let ubuntu = Some("Ubuntu");
        assert_eq!(reach("C:/dev/shop/.git", None, share), "C:/dev/shop/.git");
        assert_eq!(reach("../..", ubuntu, share), "../..");
        assert_eq!(reach("/mnt/c/dev/shop", None, share), r"C:\dev\shop");
        assert_eq!(
            reach("/home/ann/shop", ubuntu, share),
            r"\\wsl.localhost\Ubuntu\home\ann\shop"
        );
        assert_eq!(
            reach("/mnt/data/shop", ubuntu, share),
            r"\\wsl.localhost\Ubuntu\mnt\data\shop"
        );
    }
}
