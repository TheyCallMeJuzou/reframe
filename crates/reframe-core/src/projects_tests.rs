use std::fs;

use tempfile::TempDir;

use super::*;
use crate::session_list::{AppListItem, FoundListItem, RunningListItem};
use crate::state::Lifecycle;

fn as_is(path: &str) -> String {
    path.to_owned()
}

/// A folder under `root`, made with everything above it; as text.
fn folder(root: &TempDir, name: &str) -> String {
    let path = name
        .split('/')
        .fold(root.path().to_owned(), |path, part| path.join(part));
    fs::create_dir_all(&path).unwrap();
    path.to_string_lossy().into_owned()
}

fn write(folder: &str, name: &str, text: &str) {
    fs::write(Path::new(folder).join(name), text).unwrap();
}

/// A worktree at `tree` of the repository whose git folder is `git`, as `git worktree add` leaves it.
fn worktree(root: &TempDir, git: &str, tree: &str) -> String {
    let name = tree.rsplit('/').next().unwrap();
    let part = folder(root, &format!("{git}/worktrees/{name}"));
    write(&part, "commondir", "../..\n");
    let tree = folder(root, tree);
    // Git writes its paths with slashes, on Windows too.
    write(&tree, ".git", &format!("gitdir: {}\n", part.replace('\\', "/")));
    tree
}

fn place(folder: &str) -> Place {
    find_place(folder, &[], &as_is)
}

fn worktree_of(project: &str, name: &str) -> Place {
    Place {
        folder: project.to_owned(),
        inside: Some(Inside::Worktree(name.to_owned())),
        gone: false,
    }
}

#[test]
fn a_repository_is_a_project_with_its_subfolders() {
    let root = TempDir::new().unwrap();
    folder(&root, "shop/.git");
    let (shop, api) = (folder(&root, "shop"), folder(&root, "shop/src/api"));
    let itself = Place {
        folder: shop.clone(),
        inside: None,
        gone: false,
    };
    assert_eq!(place(&shop), itself);
    assert_eq!(place(&format!("{shop}/")), itself);
    let inside = Path::new("src").join("api").to_string_lossy().into_owned();
    assert_eq!(
        place(&api),
        Place {
            inside: Some(Inside::Folder(inside)),
            ..itself
        }
    );
}

#[test]
fn a_worktree_belongs_to_its_repository() {
    let root = TempDir::new().unwrap();
    folder(&root, "shop/.git");
    let shop = folder(&root, "shop");
    let tree = worktree(&root, "shop/.git", "shop-search");
    assert_eq!(place(&tree), worktree_of(&shop, "shop-search"));
    // Also from a folder in it.
    let deep = folder(&root, "shop-search/src");
    assert_eq!(place(&deep), worktree_of(&shop, "shop-search"));
    // Pruned: the repository no longer knows it, but the worktree still says where it was.
    fs::remove_dir_all(Path::new(&shop).join(".git").join("worktrees")).unwrap();
    assert_eq!(place(&tree), worktree_of(&shop, "shop-search"));
}

#[test]
fn a_bare_repository_next_to_its_worktrees() {
    let root = TempDir::new().unwrap();
    let hidden = worktree(&root, "shop/.bare", "shop/main");
    assert_eq!(place(&hidden), worktree_of(&folder(&root, "shop"), "main"));
    let named = worktree(&root, "api.git", "api-main");
    assert_eq!(place(&named), worktree_of(&folder(&root, "api.git"), "api-main"));
}

#[test]
fn claude_codes_worktrees_belong_to_their_repository_also_when_they_are_gone() {
    let root = TempDir::new().unwrap();
    folder(&root, "shop/.git");
    let shop = folder(&root, "shop");
    let tree = worktree(&root, "shop/.git", "shop/.claude/worktrees/dark-mode");
    assert_eq!(place(&tree), worktree_of(&shop, "dark-mode"));
    fs::remove_dir_all(&tree).unwrap();
    assert_eq!(place(&tree), worktree_of(&shop, "dark-mode"));
    // Without looking, the path alone says the same.
    assert_eq!(place_by_name(&tree), worktree_of(&shop, "dark-mode"));
    // Made from within one of git's worktrees, it is still the repository's.
    let outer = worktree(&root, "shop/.git", "shop-search");
    let nested = format!("{outer}/.claude/worktrees/inner");
    assert_eq!(place(&nested), worktree_of(&shop, "inner"));
}

#[test]
fn a_submodule_is_a_project_of_its_own() {
    let root = TempDir::new().unwrap();
    folder(&root, "shop/.git/modules/lib");
    let lib = folder(&root, "shop/lib");
    write(&lib, ".git", "gitdir: ../.git/modules/lib\n");
    assert_eq!(place(&lib).folder, lib);
    assert_eq!(place(&lib).inside, None);
}

#[test]
fn without_a_repository_the_folder_is_the_project_also_when_it_is_gone() {
    let root = TempDir::new().unwrap();
    let notes = folder(&root, "notes");
    let there = Place {
        folder: notes.clone(),
        inside: None,
        gone: false,
    };
    assert_eq!(place(&notes), there);
    fs::remove_dir(&notes).unwrap();
    assert_eq!(place(&notes), Place { gone: true, ..there });
}

#[test]
fn a_home_folder_that_is_a_repository_does_not_swallow_everything_in_it() {
    let root = TempDir::new().unwrap();
    folder(&root, "home/.git");
    let (home, notes) = (folder(&root, "home"), folder(&root, "home/notes"));
    let homes = [home.clone()];
    assert_eq!(find_place(&notes, &homes, &as_is).folder, notes);
    // Started in the home folder itself, it is the project.
    assert_eq!(find_place(&home, &homes, &as_is).folder, home);
    assert_eq!(find_place(&notes, &[], &as_is).folder, home);
}

#[test]
fn paths_git_wrote_elsewhere_are_reached_through_the_app() {
    let root = TempDir::new().unwrap();
    folder(&root, "shop/.git");
    let shop = folder(&root, "shop");
    let tree = worktree(&root, "shop/.git", "tree");
    // As git in a WSL distribution writes it.
    write(&tree, ".git", "gitdir: /home/ann/shop/.git/worktrees/tree\n");
    let base = root.path().to_string_lossy().into_owned();
    let reach = |path: &str| path.replace("/home/ann", &base);
    assert_eq!(find_place(&tree, &[], &reach), worktree_of(&shop, "tree"));
}

#[cfg(windows)]
#[test]
fn spellings_of_one_folder_have_one_key() {
    assert_eq!(folder_key(r"C:\Dev\Shop\"), folder_key("c:/dev/shop"));
    // Linux tells letter cases apart.
    let wsl = |path: &str| folder_key(&format!(r"\\wsl.localhost\Ubuntu\home\{path}"));
    assert_ne!(wsl("Shop"), wsl("shop"));
    assert_eq!(wsl("shop"), folder_key(r"\\WSL$\ubuntu\home\shop\"));
}

// ---------- grouping ----------

fn app(id: &str, cwd: &str, status: SessionStatus, used: f64) -> AppListItem {
    AppListItem {
        id: id.to_owned(),
        label: id.to_owned(),
        cwd: cwd.to_owned(),
        status,
        lifecycle: Lifecycle::Open,
        window_id: Some("w".to_owned()),
        window_number: Some(1),
        last_active_at: used,
        elsewhere: false,
    }
}

fn found(id: &str, cwd: &str, used: f64) -> FoundListItem {
    FoundListItem {
        claude_session_id: id.to_owned(),
        cwd: cwd.to_owned(),
        title: Some(format!("About {id}")),
        modified_at: used,
        distro: None,
    }
}

fn running(id: &str, cwd: &str, used: f64) -> RunningListItem {
    RunningListItem {
        pid: 7,
        claude_session_id: id.to_owned(),
        cwd: cwd.to_owned(),
        name: None,
        last_active_at: Some(used),
        distro: None,
    }
}

fn list() -> SessionList {
    SessionList {
        app: vec![
            app("busy", "/dev/shop", SessionStatus::Busy, 50.0),
            app("ended", "/dev/shop", SessionStatus::Ended, 90.0),
            app("waits", "/dev/api", SessionStatus::Waiting, 40.0),
        ],
        running: vec![running("outside", "/dev/shop/.claude/worktrees/x", 60.0)],
        found: vec![found("old", "/dev/shop", 10.0), found("note", "/dev/notes", 70.0)],
        ..SessionList::default()
    }
}

fn arranged(list: &SessionList, pinned: &[&str], hidden: &[&str], order: &mut Order) -> Vec<Project> {
    let own = |folders: &[&str]| -> Vec<String> { folders.iter().map(|folder| (*folder).to_owned()).collect() };
    let mut projects = group(list, &HashMap::new(), &own(pinned), &own(hidden));
    order.arrange(&mut projects);
    projects
}

fn names(projects: &[Project]) -> Vec<&str> {
    projects.iter().map(|project| project.name.as_str()).collect()
}

fn titles(project: &Project) -> Vec<&str> {
    project.items.iter().map(|item| item.title.as_str()).collect()
}

#[test]
fn groups_by_project_running_ones_first_then_by_last_use() {
    let projects = arranged(&list(), &[], &[], &mut Order::default());
    assert_eq!(names(&projects), ["shop", "notes", "api"]);
    // The one in a worktree has no name of its own: its folder's.
    assert_eq!(titles(&projects[0]), ["x", "busy", "ended", "About old"]);
    assert_eq!(projects[0].items[0].inside, Some(Inside::Worktree("x".to_owned())));
    assert_eq!(projects[0].live(), 2);
    assert!(!projects[0].waits());
    assert!(projects[2].waits());
}

#[test]
fn a_session_that_failed_is_marked_but_not_live() {
    let mut list = SessionList::default();
    list.app.push(app("a", "/dev/a", SessionStatus::Error, 1.0));
    list.app.push(AppListItem {
        elsewhere: true,
        ..app("b", "/dev/a", SessionStatus::Ended, 2.0)
    });
    let projects = arranged(&list, &[], &[], &mut Order::default());
    assert_eq!(projects[0].items[0].mark, Mark::Elsewhere);
    assert_eq!(projects[0].items[1].mark, Mark::Session(SessionStatus::Error));
    assert_eq!(projects[0].live(), 1);
}

#[test]
fn pinned_projects_come_first() {
    let projects = arranged(&list(), &["/dev/api"], &[], &mut Order::default());
    assert_eq!(names(&projects), ["api", "shop", "notes"]);
}

#[test]
fn once_fixed_nothing_moves_but_new_ones_come_first() {
    let mut order = Order::default();
    let mut list = list();
    let projects = arranged(&list, &[], &[], &mut order);
    order.fix(&projects);
    // Used again: the card and the session stay where they are.
    list.app[2].last_active_at = 500.0;
    list.app[0].last_active_at = 600.0;
    let projects = arranged(&list, &[], &[], &mut order);
    assert_eq!(names(&projects), ["shop", "notes", "api"]);
    assert_eq!(titles(&projects[0])[..2], ["x", "busy"]);
    // One that ends goes to those that do not run.
    list.app[0].status = SessionStatus::Ended;
    list.found.push(found("fresh", "/dev/new", 700.0));
    let projects = arranged(&list, &[], &[], &mut order);
    assert_eq!(names(&projects), ["new", "shop", "notes", "api"]);
    assert_eq!(titles(&projects[1]), ["x", "busy", "ended", "About old"]);
    // A pin moves a card up, and without it the card goes back.
    let projects = arranged(&list, &["/dev/api"], &[], &mut order);
    assert_eq!(names(&projects), ["api", "new", "shop", "notes"]);
    let projects = arranged(&list, &[], &[], &mut order);
    assert_eq!(names(&projects), ["new", "shop", "notes", "api"]);
}

#[test]
fn filters_by_search_running_and_hidden() {
    let projects = arranged(&list(), &[], &["/dev/notes"], &mut Order::default());
    let shown = |query: &str, live: bool, hidden: bool| -> Vec<(String, usize)> {
        filter(&projects, query, live, hidden)
            .iter()
            .map(|shown| (shown.project.name.clone(), shown.items.len()))
            .collect()
    };
    let is = |names: &[(&str, usize)]| -> Vec<(String, usize)> {
        names.iter().map(|(name, count)| ((*name).to_owned(), *count)).collect()
    };
    assert_eq!(shown("", false, false), is(&[("shop", 4), ("api", 1)]));
    assert_eq!(shown("", false, true), is(&[("shop", 4), ("notes", 1), ("api", 1)]));
    assert_eq!(shown("", true, false), is(&[("shop", 2), ("api", 1)]));
    // A project's name brings all its sessions, a title only those that hold it.
    assert_eq!(shown("SHOP", false, false), is(&[("shop", 4)]));
    assert_eq!(shown("about", false, false), is(&[("shop", 1)]));
    assert_eq!(shown("about", true, true), is(&[]));
}
