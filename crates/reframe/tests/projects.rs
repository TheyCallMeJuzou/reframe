//! The Projects view: every session by project, in place of the tiles. Needs `node` on the PATH.

mod common;

use std::path::Path;
use std::time::{Duration, SystemTime};

use common::{App, Setup, args, wait_for};
use serde_json::{Value, json};

/// A past session as Claude Code leaves it (see `list.rs`), in this folder.
fn past(setup: &Setup, cwd: &str, title: &str, minutes_ago: u64) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    let folder = setup.path("claude-home").join("projects").join("fake-project");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join(format!("{id}.jsonl"));
    let lines = [
        json!({ "type": "user", "cwd": cwd, "message": { "content": "some work" } }),
        json!({ "type": "ai-title", "aiTitle": title }),
    ];
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(&file, text).unwrap();
    let when = SystemTime::now() - Duration::from_secs(minutes_ago * 60);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(when)
        .unwrap();
    id
}

/// A folder in the test's own, made; as text.
fn folder(setup: &Setup, name: &str) -> String {
    let path = setup.path(name);
    std::fs::create_dir_all(&path).unwrap();
    path.to_string_lossy().into_owned()
}

fn key(app: &mut App, keys: &str) {
    app.cmd(json!({ "cmd": "key", "keys": keys }));
}

fn window(app: &mut App) -> Value {
    app.cmd(json!({ "cmd": "window" }))
}

/// What the view shows, once the whole history is read and it holds what `ready` looks for.
fn view_with(app: &mut App, what: &str, ready: impl Fn(&Value) -> bool) -> Value {
    wait_for(what, || {
        let view = app.cmd(json!({ "cmd": "projects" }));
        (view["complete"] == true && ready(&view)).then_some(view)
    })
}

fn open_view(app: &mut App) -> Value {
    wait_for("the window to be drawn", || {
        (window(app)["drawn"] == true).then_some(())
    });
    key(app, "ctrl-shift-p");
    view_with(app, "the projects", |_| true)
}

fn wait_closed(app: &mut App) {
    wait_for("the tiles to be back", || {
        app.cmd(json!({ "cmd": "projects" })).is_null().then_some(())
    });
}

fn names(view: &Value) -> Vec<&str> {
    let cards = view["cards"].as_array().unwrap();
    cards.iter().map(|card| card["name"].as_str().unwrap()).collect()
}

fn titles(card: &Value) -> Vec<&str> {
    let sessions = card["sessions"].as_array().unwrap();
    sessions.iter().map(|item| item["title"].as_str().unwrap()).collect()
}

fn click(app: &mut App, claude_id: &str, how: &str) -> Value {
    let row = format!("claude:{claude_id}");
    app.cmd(json!({
        "cmd": "project_click", "row": row,
        "ctrl": how == "ctrl", "shift": how == "shift", "right": how == "right",
    }))
}

fn started(setup: &Setup, claude_id: &str) -> bool {
    let log = setup.fake_log();
    log.iter()
        .any(|entry| entry["event"] == "start" && args(entry).contains(&claude_id))
}

#[test]
fn sessions_are_grouped_by_repository_and_a_click_opens_one() {
    let setup = Setup::new();
    let shop = folder(&setup, "shop");
    folder(&setup, "shop/.git/worktrees/search");
    let tree = folder(&setup, "shop-search");
    let part = Path::new(&shop).join(".git").join("worktrees").join("search");
    std::fs::write(part.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        Path::new(&tree).join(".git"),
        format!("gitdir: {}\n", part.to_string_lossy().replace('\\', "/")),
    )
    .unwrap();
    let notes = folder(&setup, "notes");
    let newest = past(&setup, &shop, "Fix the checkout", 5);
    past(&setup, &tree, "Faster search", 30);
    past(&setup, &notes, "Tidy up", 10);
    past(&setup, &setup.path("gone").to_string_lossy(), "Old idea", 60);

    let mut app = setup.launch();
    // A tile that had the keyboard before.
    let tile = app.cmd(json!({ "cmd": "new", "cwd": setup.project(), "name": "tile" }))["session"]
        .as_str()
        .unwrap()
        .to_owned();
    app.wait_status(&tile, "idle");
    wait_for("the tile to have the keyboard", || {
        (window(&mut app)["focused"] == tile.as_str()).then_some(())
    });

    let view = open_view(&mut app);
    assert_eq!(names(&view), ["project", "shop", "notes", "gone"], "{view}");
    assert_eq!(view["cards"][0]["sessions"][0]["mark"], "idle");
    assert_eq!(view["cards"][0]["live"], 1);
    assert_eq!(titles(&view["cards"][1]), ["Fix the checkout", "Faster search"]);
    assert_eq!(view["cards"][1]["sessions"][1]["worktree"], "shop-search");
    assert_eq!(view["cards"][3]["gone"], true);

    // The keyboard is in the search box, not in a terminal that is out of sight.
    app.cmd(json!({ "cmd": "type", "text": "tidy" }));
    let view = view_with(&mut app, "the search", |view| view["query"] == "tidy");
    assert_eq!(names(&view), ["notes"]);
    assert!(!app.screen(&tile).contains("tidy"));
    // Escape clears the search, then goes back to the tile that had the keyboard.
    key(&mut app, "escape");
    view_with(&mut app, "all again", |view| {
        view["cards"].as_array().unwrap().len() == 4
    });
    key(&mut app, "escape");
    wait_closed(&mut app);
    wait_for("the tile to have the keyboard again", || {
        (window(&mut app)["focused"] == tile.as_str()).then_some(())
    });

    // A past one resumes in a tile of its own, and the tiles are back.
    open_view(&mut app);
    assert_eq!(click(&mut app, &newest, "")["ok"], true);
    wait_closed(&mut app);
    wait_for("it to resume", || started(&setup, &newest).then_some(()));
    let layout = app.state()["windows"][0]["layout"].to_string();
    assert!(layout.contains(&tile), "{layout}");
    app.quit();
}

#[test]
fn several_are_selected_and_open_as_a_group() {
    let setup = Setup::new();
    let shop = folder(&setup, "shop");
    let ids: Vec<String> = (1..=7)
        .map(|n| past(&setup, &shop, &format!("Task {n}"), n * 10))
        .collect();
    let mut app = setup.launch();
    // Five at first; the others are not there to be clicked.
    let view = open_view(&mut app);
    assert_eq!(titles(&view["cards"][0]).len(), 5);
    assert_eq!(click(&mut app, &ids[6], "ctrl")["ok"], false);

    click(&mut app, &ids[0], "ctrl");
    click(&mut app, &ids[2], "shift");
    let view = app.cmd(json!({ "cmd": "projects" }));
    assert_eq!(view["selected"].as_array().unwrap().len(), 3, "{view}");
    click(&mut app, &ids[1], "ctrl");
    // What a search leaves out is not opened along with the rest...
    app.cmd(json!({ "cmd": "projects_search", "text": "Task 1" }));
    let menu = click(&mut app, &ids[0], "right");
    assert_eq!(menu["menu"][0]["label"], "Open", "{menu}");
    key(&mut app, "escape");
    app.cmd(json!({ "cmd": "projects_search", "text": "" }));
    // ... but is still selected once it shows again.
    let menu = click(&mut app, &ids[0], "right");
    assert_eq!(menu["menu"][0]["label"], "Open 2 sessions", "{menu}");
    assert_eq!(
        app.cmd(json!({ "cmd": "menu_click", "label": "Open in a new group" }))["ok"],
        true
    );
    wait_closed(&mut app);
    wait_for("both to start", || {
        (started(&setup, &ids[0]) && started(&setup, &ids[2])).then_some(())
    });
    assert!(!started(&setup, &ids[1]));
    assert_eq!(app.state()["windows"][0]["layout"]["kind"], "group");
    app.quit();
}

/// Escape clears a selection only if there is one to be seen.
#[test]
fn escape_goes_back_when_nothing_seen_is_selected() {
    let setup = Setup::new();
    let id = past(&setup, &folder(&setup, "shop"), "Fix the checkout", 5);
    let mut app = setup.launch();
    open_view(&mut app);
    click(&mut app, &id, "ctrl");
    key(&mut app, "escape");
    let view = app.cmd(json!({ "cmd": "projects" }));
    assert_eq!(view["selected"], json!([]), "{view}");
    click(&mut app, &id, "ctrl");
    // Hidden, it takes its selected session along.
    app.cmd(json!({ "cmd": "project_hide", "name": "shop", "on": true }));
    view_with(&mut app, "the card to go", |view| names(view).is_empty());
    key(&mut app, "escape");
    wait_closed(&mut app);
    app.quit();
}

/// Opened from its menu, a session of another window comes up there, and this one goes back to
/// its tiles, as after a click.
#[test]
fn a_session_of_another_window_is_brought_up_there() {
    let setup = Setup::new();
    let mut app = setup.launch();
    let tile = app.cmd(json!({ "cmd": "new", "cwd": setup.project(), "name": "tile" }))["session"]
        .as_str()
        .unwrap()
        .to_owned();
    app.wait_status(&tile, "idle");
    // One that stays: a window its last tile leaves closes.
    let stays = app.cmd(json!({ "cmd": "new", "cwd": setup.project(), "name": "stays" }))["session"].clone();
    app.wait_status(stays.as_str().unwrap(), "idle");
    let main = app.state()["windows"][0]["id"].clone();
    let second = app.cmd(json!({ "cmd": "new_window" }))["window"].clone();
    app.cmd(json!({ "cmd": "transfer", "session": tile, "from": main, "to": second }));
    let row = format!("app:{tile}");
    for right in [false, true] {
        app.cmd(json!({ "cmd": "key", "window": main, "keys": "ctrl-shift-p" }));
        wait_for("the session's card", || {
            let view = app.cmd(json!({ "cmd": "projects", "window": main }));
            let sessions = view["cards"][0]["sessions"].as_array()?;
            sessions.iter().any(|item| item["row"] == row.as_str()).then_some(())
        });
        let done = app.cmd(json!({ "cmd": "project_click", "window": main, "row": row, "right": right }));
        assert_eq!(done["ok"], true, "{done}");
        if right {
            app.cmd(json!({ "cmd": "menu_click", "window": main, "label": "Open" }));
        }
        wait_for("the tiles to be back", || {
            app.cmd(json!({ "cmd": "projects", "window": main }))
                .is_null()
                .then_some(())
        });
    }
    let windows = app.state()["windows"].clone();
    assert!(windows[1]["layout"].to_string().contains(&tile), "{windows}");
    app.quit();
}

/// A session dragged out of the session list needs the layout to land in.
#[test]
fn dragging_a_row_of_the_session_list_brings_the_tiles_back() {
    let setup = Setup::new();
    let claude_id = past(&setup, &setup.project(), "Tidy up", 5);
    let mut app = setup.launch();
    open_view(&mut app);
    app.cmd(json!({ "cmd": "sidebar" }));
    wait_for("the list to have the session", || {
        let list = app.cmd(json!({ "cmd": "list" }));
        (list["found"].as_array().is_some_and(|found| found.len() == 1)).then_some(())
    });
    common::next_frame(&mut app);
    let mouse = |app: &mut App, kind: &str, x: i32, y: i32| {
        app.cmd(json!({ "cmd": "mouse", "type": kind, "x": x, "y": y, "held": true }));
        common::next_frame(app);
    };
    // Somewhere below the search box is its row. Pressed and moved it is dragged, not clicked:
    // the tiles are back before anything was opened.
    let taken = (140..260).step_by(20).any(|y| {
        mouse(&mut app, "down", 100, y);
        mouse(&mut app, "move", 130, y);
        if window(&mut app)["dragging"].is_string() {
            return true;
        }
        mouse(&mut app, "up", 130, y);
        assert_eq!(app.state()["sessions"], json!({}), "a click at {y} instead of a drag");
        false
    });
    assert!(taken, "no row was found to drag");
    wait_closed(&mut app);
    assert_eq!(app.state()["sessions"], json!({}));
    // Let go over the empty layout, it opens there.
    mouse(&mut app, "move", 600, 400);
    mouse(&mut app, "up", 600, 400);
    wait_for("it to resume", || started(&setup, &claude_id).then_some(()));
    assert_eq!(app.state()["windows"][0]["layout"]["kind"], "tile");
    app.quit();
}

/// The buttons, as a user presses them.
#[cfg(windows)]
#[test]
fn projects_are_pinned_hidden_and_started_in_from_their_cards() {
    let setup = Setup::new();
    let (shop, notes) = (folder(&setup, "shop"), folder(&setup, "notes"));
    for n in 1..=7 {
        past(&setup, &shop, &format!("Task {n}"), n);
    }
    past(&setup, &notes, "Tidy up", 50);
    let mut app = setup.launch();
    let ui = app.ui();
    wait_for("the window to be drawn", || {
        (window(&mut app)["drawn"] == true).then_some(())
    });
    ui.click("button", "Projects");
    let view = view_with(&mut app, "the projects", |_| true);
    assert_eq!(names(&view), ["shop", "notes"]);

    ui.click("button", "Show all 7");
    view_with(&mut app, "all of them", |view| titles(&view["cards"][0]).len() == 7);
    ui.click("button", "Show fewer");
    view_with(&mut app, "the first ones", |view| titles(&view["cards"][0]).len() == 5);

    ui.click("button", "Pin notes to the top");
    view_with(&mut app, "notes at the top", |view| names(view) == ["notes", "shop"]);
    ui.click("button", "Hide shop");
    view_with(&mut app, "shop to go", |view| names(view) == ["notes"]);
    ui.click("button", "Hidden (1)");
    view_with(&mut app, "shop, marked", |view| {
        names(view) == ["notes", "shop"] && view["cards"][1]["hidden"] == true
    });
    // Shown again, it was the last hidden one; hidden once more, it goes again.
    ui.click("button", "Show shop again");
    view_with(&mut app, "shop, not marked", |view| view["cards"][1]["hidden"] == false);
    ui.click("button", "Hide shop");
    view_with(&mut app, "shop to go again", |view| names(view) == ["notes"]);
    ui.click("button", "Live only");
    view_with(&mut app, "none that run", |view| names(view).is_empty());
    ui.click("button", "Live only");

    // A new session in the project: the dialog has its folder.
    ui.click("button", "New session in notes");
    ui.wait_value("edit", "Folder", &notes);
    ui.click("button", "Start");
    wait_closed(&mut app);
    let state = app.state();
    let session = state["sessions"].as_object().unwrap().values().next().unwrap().clone();
    assert_eq!(session["cwd"], notes.as_str());
    app.wait_status(session["id"].as_str().unwrap(), "idle");
    app.quit();

    // Both are remembered.
    let state = setup.saved_state();
    assert_eq!(state["pinnedProjects"], json!([notes]));
    assert_eq!(state["hiddenProjects"], json!([shop]));
    let mut app = setup.launch();
    let view = open_view(&mut app);
    assert_eq!(names(&view), ["notes"]);
    assert_eq!(view["cards"][0]["pinned"], true);
    app.quit();
}

/// A long history comes in parts (of 250), all of it in the end. No longer than it takes for that:
/// CI draws without a graphics card.
#[test]
fn a_long_history_is_read_to_its_end() {
    let setup = Setup::new();
    let folders: Vec<String> = (0..20).map(|n| folder(&setup, &format!("project-{n}"))).collect();
    for n in 0..600_u64 {
        past(&setup, &folders[(n % 20) as usize], &format!("Task {n}"), n + 1);
    }
    let mut app = setup.launch();
    let began = std::time::Instant::now();
    let view = open_view(&mut app);
    println!("600 sessions read in {:?}", began.elapsed());
    assert_eq!(view["cards"].as_array().unwrap().len(), 20);
    assert_eq!(names(&view)[0], "project-0");
    // The oldest one is found too.
    app.cmd(json!({ "cmd": "projects_search", "text": "Task 599" }));
    let view = view_with(&mut app, "the oldest", |view| {
        view["cards"].as_array().unwrap().len() == 1
    });
    assert_eq!(titles(&view["cards"][0]), ["Task 599"]);
    app.quit();
}
