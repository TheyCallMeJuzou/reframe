//! A window of reframe: its tiles in the split layout, with separators to drag, group frames,
//! and the strip of collapsed tiles.
//!
//! Takes the place of the Electron version's `src/renderer/App.tsx` and its components
//! (`SplitView`, `Tile`, `GroupFrame`, `DockStrip`). The layout is placed by
//! `reframe_core::geometry` rather than by flex boxes, so the same rectangles serve drawing,
//! dragging and moving the focus.

mod projects;
mod sidebar;

use std::collections::HashMap;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::channel::oneshot;

use gpui_kit::component::input::{Input, InputEvent, InputState};
#[cfg(not(windows))]
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use reframe_core::actions::{LayoutAction, window_has_session, window_sessions};
use reframe_core::focus_nav::{TileBox, neighbor};
use reframe_core::geometry::{DEFAULT_WINDOW_SIZE, WindowFrame};
use reframe_core::geometry::{Metrics, Placement, Rect, drag_sizes, place, shares};
use reframe_core::groups::GROUP_COLORS;
use reframe_core::i18n::{Locale, t};
use reframe_core::layout::{DropTarget, find_node, group_of, groups, leaves, set_split_sizes, tile, tile_key};
use reframe_core::session_list::{ListItemRef, OpenMode};
use reframe_core::session_logic::{SessionError, SessionStatus, is_running};
use reframe_core::shortcuts::{Shortcut, TextSizeChange};
use reframe_core::snap::{GRID_STEPS, GridAxis, SplitAxis, snap_sizes};
use reframe_core::state::{CloseWindow, DockEntry, GroupNode, LayoutNode, Side, SplitDir, WindowState};

pub use projects::ProjectsView;

use crate::app::{AppEvent, Controller, SessionView};
use crate::dialogs;
use crate::find::Step;
use crate::icons::{Icon, icon};
use crate::keys;
use crate::platform;
use crate::terminal_view::TerminalView;
use crate::theme;

/// A separator being dragged.
struct SeparatorDrag {
    split_id: String,
    index: usize,
    dir: SplitDir,
    /// Where the pointer was along the split when the drag began.
    from: f64,
    /// The split's sizes before the drag, and as they are shown now.
    before: Vec<f64>,
    shown: Vec<f64>,
    /// The split's rectangle and the layout's, for the grid.
    split: Rect,
    area: Rect,
}

/// What a name is edited of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenameTarget {
    Session(String),
    Group(String),
    /// A session in the session list.
    ListSession(String),
    Workspace(String),
}

/// A tile or a group, as something to drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragKind {
    Tile,
    Group,
}

/// A tile or group that is being dragged by its bar.
struct NodeDrag {
    key: String,
    kind: DragKind,
    /// What follows the pointer: the session's or the group's name.
    label: String,
    /// Where the button went down, and where the pointer is now.
    from: Point<Pixels>,
    at: Point<Pixels>,
    /// How big it is where it comes from (a window it is torn out into is made to fit).
    size: (f64, f64),
    /// The pointer went far enough for this to be a drag and not a click.
    started: bool,
    /// The other window that shows where a drop would go.
    preview_in: Option<String>,
    /// Rows of the session list are dragged, not a tile or group of the layout.
    list: Option<Vec<ListItemRef>>,
}

/// What a menu entry does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuAction {
    RenameSession(String),
    NewGroup(String),
    AddToGroup {
        session: String,
        group: String,
    },
    RemoveFromGroup(String),
    RenameGroup(String),
    RecolorGroup {
        group: String,
        color: String,
    },
    DissolveGroup(String),
    EndGroup(String),
    /// Session list entries opened in this window.
    OpenList {
        refs: Vec<ListItemRef>,
        mode: OpenMode,
    },
    RenameListSession(String),
    SaveWorkspace,
    UpdateWorkspace,
    OpenWorkspace(String),
    RenameWorkspace(String),
    DeleteWorkspace(String),
}

/// A question to the user with one or two answers.
#[derive(Clone, Debug)]
pub struct Question {
    pub title: String,
    pub message: String,
    pub detail: Option<String>,
    pub confirm: String,
    /// Without one, there is only the one answer (something that did not work).
    pub cancel: Option<String>,
    /// What it confirms cannot be undone.
    pub danger: bool,
    /// It tells of something that did not work.
    pub error: bool,
}

/// A session found in a terminal window that was dropped onto reframe.
#[derive(Clone, Debug)]
pub struct TerminalCandidate {
    pub claude_session_id: String,
    /// Its folder as Windows reaches it.
    pub cwd: String,
    pub name: Option<String>,
    /// The one the terminal window shows right now (or the only one).
    pub preselected: bool,
}

/// Which of a dropped terminal window's sessions to take over, and where they go.
pub type TerminalAnswer = Option<(Vec<String>, Option<DropTarget>)>;

/// Asks in a window which sessions of a terminal window dropped at `at` (in the window, logical)
/// to take over. `None` when the window is gone or the user cancelled.
#[cfg(windows)]
pub fn ask_terminal(
    window_id: &str,
    candidates: Vec<TerminalCandidate>,
    at: Point<Pixels>,
    cx: &mut App,
) -> oneshot::Receiver<TerminalAnswer> {
    let (answer, receiver) = oneshot::channel();
    if let Some(shell) = shell(window_id, cx) {
        let handle = shell.read(cx).handle;
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.set_foreign_hover(None, cx);
                    let target = shell.drop_spot_at(at, "", DragKind::Tile, cx).0;
                    if let Some((.., previous)) = shell.terminal_question.take() {
                        let _ = previous.send(None);
                    }
                    shell.terminal_question = Some((candidates.clone(), target.clone(), answer));
                    dialogs::open_terminal_takeover(cx.weak_entity(), &shell.controller, candidates, window, cx);
                    cx.notify();
                });
            });
        });
    }
    receiver
}

/// The window of reframe at a point of the screen in pixels (as Windows tells the pointer), and
/// the point in it (logical, as GPUI places things); where windows overlap, the one that was
/// active last.
#[cfg(windows)]
pub fn window_at_physical(x: i32, y: i32, cx: &App) -> Option<(String, Point<Pixels>)> {
    shells(cx)
        .iter()
        .map(|shell| shell.read(cx))
        .filter(|shell| !shell.away)
        .filter_map(|shell| {
            let hwnd = shell.hwnd?;
            let (left, top, width, height) = platform::client_rect(hwnd)?;
            let inside = x >= left && y >= top && x < left + width && y < top + height;
            inside.then(|| {
                let local = point(px((x - left) as f32 / shell.scale), px((y - top) as f32 / shell.scale));
                (hwnd, shell.window_id.clone(), local)
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        // Where windows overlap, the one in front.
        .min_by_key(|(hwnd, ..)| platform::stacking_place(*hwnd))
        .map(|(_, id, local)| (id, local))
}

/// Asks the user in a window; the answer comes once it is given (no when the window is gone,
/// the dialog was closed, or another question took its place).
pub fn ask(window_id: &str, question: Question, cx: &mut App) -> oneshot::Receiver<bool> {
    let (answer, receiver) = oneshot::channel();
    if let Some(shell) = shell(window_id, cx) {
        let handle = shell.read(cx).handle;
        // Not inside another update of the window: the dialog opens right after.
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                shell.update(cx, |shell, cx| shell.ask(question, answer, window, cx));
            });
        });
    }
    receiver
}

/// An entry of a tile's or group's menu. The menus only describe the choices (as the Electron
/// version's `menus.ts` did for the system's menus); what they do is the window's.
#[derive(Clone, Debug)]
pub struct MenuEntry {
    pub label: String,
    pub enabled: bool,
    pub checked: bool,
    /// A dot in a group's colour before the label.
    pub swatch: Option<String>,
    /// A line above it.
    pub separator: bool,
    pub action: Option<MenuAction>,
    /// What a submenu holds.
    pub children: Vec<MenuEntry>,
}

impl MenuEntry {
    fn new(label: String, action: MenuAction) -> Self {
        Self {
            label,
            enabled: true,
            checked: false,
            swatch: None,
            separator: false,
            action: Some(action),
            children: Vec::new(),
        }
    }
}

/// The menu that is open in a window: Windows shows it; what its entries do is the window's.
struct OpenMenu {
    entries: Vec<MenuEntry>,
    /// What the entry numbered n + 1 does.
    #[cfg_attr(not(windows), allow(dead_code))]
    actions: Vec<MenuAction>,
    /// On Linux the window draws the menu itself (GPUI shows no system menus there): the menu,
    /// where it is, and what closes it. None under the test channel.
    #[cfg(not(windows))]
    drawn: Option<(Entity<PopupMenu>, Point<Pixels>, Subscription)>,
}

/// Fills the component library's menu from the entries (Linux).
#[cfg(not(windows))]
fn menu_items(
    mut menu: PopupMenu,
    entries: &[MenuEntry],
    shell: &WeakEntity<Shell>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    for entry in entries {
        if entry.separator {
            menu = menu.separator();
        }
        if !entry.children.is_empty() && entry.enabled {
            let (children, shell) = (entry.children.clone(), shell.clone());
            menu = menu.submenu(entry.label.clone(), window, cx, move |menu, window, cx| {
                menu_items(menu, &children, &shell, window, cx)
            });
            continue;
        }
        let item = match &entry.swatch {
            Some(color) => {
                let (label, color) = (entry.label.clone(), theme::parse_color(color));
                PopupMenuItem::element(move |_, _| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().size(px(10.0)).flex_none().rounded_full().bg(color))
                        .child(label.clone())
                })
            }
            None => PopupMenuItem::new(entry.label.clone()),
        };
        let mut item = item.checked(entry.checked).disabled(!entry.enabled);
        if let Some(action) = entry.action.clone() {
            let shell = shell.clone();
            item = item.on_click(move |_, window, cx| {
                // Once the menu is gone: what the entry does may want the keyboard (renaming).
                let (shell, action) = (shell.clone(), action.clone());
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.menu = None;
                        shell.run_menu_action(&action, window, cx);
                    });
                });
            });
        }
        menu = menu.item(item);
    }
    menu
}

/// The entries as Windows' menu takes them, numbered in order; their actions go to `actions`.
fn context_entries(entries: &[MenuEntry], actions: &mut Vec<MenuAction>) -> Vec<platform::ContextEntry> {
    entries
        .iter()
        .map(|entry| {
            let id = match &entry.action {
                Some(action) => {
                    actions.push(action.clone());
                    actions.len() as u32
                }
                None => 0,
            };
            let swatch = entry.swatch.as_deref().and_then(|color| {
                let hex = color.strip_prefix('#').filter(|hex| hex.len() == 6)?;
                let part = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
                Some((part(0)?, part(2)?, part(4)?))
            });
            platform::ContextEntry {
                label: entry.label.clone(),
                enabled: entry.enabled,
                checked: entry.checked,
                swatch,
                separator: entry.separator,
                id,
                children: context_entries(&entry.children, actions),
            }
        })
        .collect()
}

/// The field a name is edited in, in place: Enter or leaving the field keeps it, Escape drops
/// the change.
struct Renaming {
    target: RenameTarget,
    initial: String,
    input: Entity<InputState>,
    _events: Subscription,
}

/// The find bar of a tile.
struct FindBar {
    session_id: String,
    input: Entity<InputState>,
    _events: Subscription,
}

pub struct Shell {
    controller: Entity<Controller>,
    window_id: String,
    /// The window this is drawn in.
    handle: AnyWindowHandle,
    /// Has the keyboard while no tile does, so that the shortcuts still arrive.
    focus: FocusHandle,
    /// The view of each session's current start.
    views: HashMap<String, Entity<TerminalView>>,
    /// A session whose terminal gets the keyboard focus with the next frame.
    focus_next: Option<String>,
    /// The session whose terminal had the keyboard last; it gets it back when a dialog closes.
    last_active: Option<String>,
    /// The tile that fills the window for now.
    zoomed: Option<String>,
    drag: Option<SeparatorDrag>,
    renaming: Option<Renaming>,
    find: Option<FindBar>,
    menu: Option<OpenMenu>,
    node_drag: Option<NodeDrag>,
    /// Where a tile or group that is being dragged (in this or another window) would go.
    drop_preview: Option<Rect>,
    /// The running session that files are dragged over.
    files_over: Option<String>,
    /// The question whether to end the window's sessions is open.
    asking_to_close: bool,
    /// How many questions were asked: an answer counts only for the last one.
    asked: u64,
    /// A question that waits for its answer, and where the answer goes.
    question: Option<(Question, oneshot::Sender<bool>)>,
    /// Which sessions of a dropped terminal window to take over: the candidates, where they go,
    /// and where the answer goes.
    terminal_question: Option<(
        Vec<TerminalCandidate>,
        Option<DropTarget>,
        oneshot::Sender<TerminalAnswer>,
    )>,
    /// How many pixels a logical one is, as last drawn.
    scale: f32,
    /// Whether the window was full screen at the last render, and the hint shown for a moment
    /// each time it goes full screen.
    was_fullscreen: bool,
    fullscreen_hint: Option<Task<()>>,
    /// The session list.
    list: sidebar::ListView,
    /// The Projects view, while it is shown in place of the tiles.
    projects: Option<projects::ProjectsView>,
    /// Closed by the user and out of sight, its sessions running on.
    away: bool,
    /// The window is the one the user works in.
    active: bool,
    /// What Windows knows the window by.
    hwnd: Option<isize>,
    /// When the window was last the active one (a running count): of reframe's windows, the
    /// one that was active last is in front.
    focused_at: usize,
    /// Where the window's content is on the screen.
    screen: Bounds<Pixels>,
    /// How often the window was drawn (keys reach it from the first time on).
    drawn: usize,
    /// What the wheel turned with Ctrl held that did not make a whole step of text size yet.
    wheel: f32,
    /// Where things were placed in the last frame, and the area they were placed in.
    placement: Placement,
    area: Rect,
    _events: Subscription,
}

/// The open windows, by the id of the state's window they show.
#[derive(Default)]
struct Shells(HashMap<String, WeakEntity<Shell>>);

impl Global for Shells {}

/// Counts the times a window became the active one.
static FOCUS_COUNT: AtomicUsize = AtomicUsize::new(0);

/// The window showing one of the state's windows, if it is open.
pub fn shell(window_id: &str, cx: &App) -> Option<Entity<Shell>> {
    cx.try_global::<Shells>()?.0.get(window_id)?.upgrade()
}

/// A window's context menu was answered (`platform::show_context_menu`): its window does what was
/// picked.
#[cfg(windows)]
pub fn menu_answered(hwnd: isize, picked: Option<u32>, cx: &mut App) {
    let Some(shell) = shells(cx).into_iter().find(|shell| shell.read(cx).hwnd == Some(hwnd)) else {
        return;
    };
    let handle = shell.read(cx).handle;
    let _ = handle.update(cx, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.menu_answered(picked, window, cx));
    });
}

/// Every open window.
pub fn shells(cx: &App) -> Vec<Entity<Shell>> {
    cx.try_global::<Shells>()
        .map(|shells| shells.0.values().filter_map(WeakEntity::upgrade).collect())
        .unwrap_or_default()
}

/// The window of reframe at a point of the screen that is on screen (not put away), with the
/// point in that window; where windows overlap, the one that was active last. `except`: a window
/// that is not looked at (the one that asks, which cannot be read meanwhile).
pub fn window_at_screen(screen: Point<Pixels>, except: Option<EntityId>, cx: &App) -> Option<(String, Point<Pixels>)> {
    shells(cx)
        .iter()
        .filter(|shell| Some(shell.entity_id()) != except)
        .map(|shell| shell.read(cx))
        .filter(|shell| !shell.away && shell.screen.contains(&screen))
        .max_by_key(|shell| shell.focused_at)
        .map(|shell| (shell.window_id.clone(), screen - shell.screen.origin))
}

/// Opens a window for every one that is added to the state from now on.
pub fn init(controller: &Entity<Controller>, cx: &mut App) {
    cx.subscribe(controller, |controller, event, cx| match event {
        AppEvent::WindowOpened(id) => open(&controller, id, true, cx),
        // A window kept in the tray on Linux has no window of GPUI's: it opens again.
        #[cfg(target_os = "linux")]
        AppEvent::ShowWindow(id) if shell(id, cx).is_none() => {
            show_window(&controller, id, cx);
        }
        #[cfg(target_os = "linux")]
        AppEvent::FocusTile { window, session } if shell(window, cx).is_none() => {
            if let Some(shell) = show_window(&controller, window, cx) {
                shell.update(cx, |shell, cx| shell.focus_tile(session.clone(), cx));
            }
        }
        _ => {}
    })
    .detach();
}

/// Shows one of the state's windows: brings it back from the tray, or (on Linux, where a window
/// in the tray is closed) opens it again. The window, if there is one.
pub fn show_window(controller: &Entity<Controller>, window_id: &str, cx: &mut App) -> Option<Entity<Shell>> {
    if let Some(shell) = shell(window_id, cx) {
        shell.update(cx, |shell, cx| shell.show(true, cx));
        return Some(shell);
    }
    // On Windows and macOS every window of the state has its window, shown or not.
    if cfg!(not(target_os = "linux"))
        || !controller
            .read(cx)
            .state()
            .windows
            .iter()
            .any(|window| window.id == window_id)
    {
        return None;
    }
    controller.update(cx, |controller, cx| controller.set_window_hidden(window_id, false, cx));
    open(controller, window_id, true, cx);
    shell(window_id, cx)
}

fn to_rect(bounds: Bounds<Pixels>) -> Rect {
    Rect::new(
        f64::from(f32::from(bounds.origin.x)),
        f64::from(f32::from(bounds.origin.y)),
        f64::from(f32::from(bounds.size.width)),
        f64::from(f32::from(bounds.size.height)),
    )
}

/// Where a window's content is on the screens (macOS: GPUI tells of the whole window there, within
/// its screen).
pub fn client_area(window: &Window) -> Bounds<Pixels> {
    #[cfg(target_os = "macos")]
    if let Some(area) = platform::bounds_of(window, false) {
        return area;
    }
    window.bounds()
}

fn along(dir: SplitDir, position: Point<Pixels>) -> f64 {
    f64::from(f32::from(if dir == SplitDir::Row { position.x } else { position.y }))
}

impl Shell {
    fn new(
        controller: Entity<Controller>,
        window_id: String,
        shown: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let handle = window.window_handle();
        cx.observe_window_bounds(window, |this, window, cx| this.bounds_changed(window, cx))
            .detach();
        let events = cx.subscribe(&controller, |this, _, event, cx| match event {
            // A session of this window, or one that just left it.
            AppEvent::Session(id) => {
                let here = this.views.contains_key(id)
                    || this
                        .window_state(cx)
                        .is_some_and(|window| window_has_session(window, id));
                if here {
                    this.sync(cx);
                }
            }
            AppEvent::Window(id) if *id == this.window_id => {
                // A zoom is over as soon as the layout changes (a tile added, moved, brought back
                // or closed).
                this.zoomed = None;
                this.sync(cx);
            }
            AppEvent::Preferences | AppEvent::Workspaces => cx.notify(),
            AppEvent::SessionList => {
                this.first_page_changed(cx);
                this.reload_projects(cx);
            }
            AppEvent::Projects => this.reload_projects(cx),
            AppEvent::ShowWindow(id) if *id == this.window_id => this.show(true, cx),
            AppEvent::WindowClosed(id) if *id == this.window_id => this.close_for_good(cx),
            AppEvent::WindowPutAway(id) if *id == this.window_id => this.put_away(cx),
            AppEvent::FocusTile { window, session } if *window == this.window_id => {
                this.focus_tile(session.clone(), cx);
                this.show(true, cx);
            }
            _ => {}
        });
        cx.observe_window_activation(window, |this, window, cx| {
            this.active = window.is_window_active();
            if this.active {
                this.focused_at = FOCUS_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
                // Minimized instead of kept in a tray (Linux), the user brought it back.
                if this.away && cfg!(target_os = "linux") {
                    this.show(false, cx);
                }
                cx.notify();
            }
        })
        .detach();
        let list = sidebar::ListView::new(controller.read(cx).locale(), window, cx);
        let first_page = controller.read(cx).first_page();
        let mut shell = Self {
            list,
            projects: None,
            question: None,
            terminal_question: None,
            scale: window.scale_factor(),
            was_fullscreen: false,
            fullscreen_hint: None,
            controller,
            window_id,
            handle,
            focus: cx.focus_handle(),
            views: HashMap::new(),
            focus_next: None,
            last_active: None,
            zoomed: None,
            drag: None,
            renaming: None,
            find: None,
            menu: None,
            node_drag: None,
            drop_preview: None,
            files_over: None,
            asking_to_close: false,
            asked: 0,
            away: !shown,
            active: window.is_window_active(),
            hwnd: platform::hwnd_of(window),
            focused_at: FOCUS_COUNT.fetch_add(1, Ordering::Relaxed) + 1,
            screen: client_area(window),
            drawn: 0,
            wheel: 0.0,
            placement: Placement::default(),
            area: Rect::default(),
            _events: events,
        };
        shell.sync(cx);
        match first_page {
            Some(list) => shell.apply_list(list, cx),
            None => shell.reload_list(cx),
        }
        shell
    }

    fn window_state<'a>(&self, cx: &'a App) -> Option<&'a WindowState> {
        self.controller
            .read(cx)
            .state()
            .windows
            .iter()
            .find(|window| window.id == self.window_id)
    }

    fn locale(&self, cx: &App) -> Locale {
        self.controller.read(cx).locale()
    }

    fn text(&self, key: &str, cx: &App) -> String {
        t(self.locale(cx), key, &[]).unwrap_or_else(|| key.to_owned())
    }

    /// Brings the views in step with the sessions: a view per terminal, a new one when a session
    /// was started again.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let tiles = self
            .window_state(cx)
            .map(|window| leaves(window.layout.as_ref()))
            .unwrap_or_default();
        self.views.retain(|id, _| tiles.contains(id));
        // A find bar and a name being edited go with their tile.
        if self.find.as_ref().is_some_and(|find| !tiles.contains(&find.session_id)) {
            self.find = None;
        }
        let layout = self.window_state(cx).and_then(|window| window.layout.as_ref());
        let state = self.controller.read(cx).state();
        let gone = match self.renaming.as_ref().map(|renaming| &renaming.target) {
            Some(RenameTarget::Session(id)) => !tiles.contains(id),
            Some(RenameTarget::Group(id)) => find_node(layout, id).is_none(),
            Some(RenameTarget::ListSession(id)) => !state.sessions.contains_key(id),
            Some(RenameTarget::Workspace(id)) => !state.workspaces.iter().any(|workspace| workspace.id == *id),
            None => false,
        };
        if gone {
            self.renaming = None;
        }
        // Whatever was being dragged may be gone or somewhere else by now.
        if self
            .node_drag
            .as_ref()
            .is_some_and(|drag| drag.list.is_none() && find_node(layout, &drag.key).is_none())
        {
            self.cancel_node_drag(cx);
        }
        if self.zoomed.as_ref().is_some_and(|id| !tiles.contains(id)) {
            self.zoomed = None;
        }
        for id in tiles {
            let controller = self.controller.read(cx);
            let terminal = controller.sessions().read(cx).terminal(&id);
            let wsl = controller
                .state()
                .sessions
                .get(&id)
                .and_then(|record| controller.wsl_place(&record.cwd))
                .map(|place| crate::terminal_view::WslView {
                    mount_root: controller
                        .wsl()
                        .cached(&place.distro)
                        .map_or_else(|| "/mnt/".to_owned(), |info| info.mount_root),
                    share: controller.wsl().share.clone(),
                    distro: place.distro,
                });
            // An ended session keeps its last screen until it is started again.
            let Some(terminal) = terminal else { continue };
            if self
                .views
                .get(&id)
                .is_none_or(|view| view.read(cx).terminal != terminal)
            {
                let view = cx.new(|cx| TerminalView::new(terminal, wsl, cx));
                self.views.insert(id.clone(), view);
                self.focus_next = Some(id);
            }
        }
        cx.notify();
    }

    fn dispatch(&mut self, action: LayoutAction, cx: &mut Context<Self>) {
        let window_id = self.window_id.clone();
        self.controller
            .update(cx, |controller, cx| controller.dispatch(&window_id, &action, cx));
    }

    /// Where things were placed in the last frame.
    pub fn placement(&self) -> &Placement {
        &self.placement
    }

    /// The window itself or one of its tiles has the keyboard.
    pub fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.focus.is_focused(window) || self.active_tile(window, cx).is_some()
    }

    /// How often the window was drawn.
    pub fn drawn(&self) -> usize {
        self.drawn
    }

    pub fn handle(&self) -> AnyWindowHandle {
        self.handle
    }

    /// The state's window this shows.
    pub fn window_id(&self) -> &str {
        &self.window_id
    }

    pub fn area(&self) -> Rect {
        self.area
    }

    pub fn zoomed(&self) -> Option<&str> {
        self.zoomed.as_deref()
    }

    /// Drags a separator the way the pointer would: from its middle by `delta` pixels along its
    /// split, then lets go. For tests.
    pub fn drag_separator(
        &mut self,
        split_id: &str,
        index: usize,
        delta: f32,
        free: bool,
        area: Rect,
        cx: &mut Context<Self>,
    ) {
        let Some(separator) = self.placement.separator(split_id, index).cloned() else {
            return;
        };
        let middle = (
            separator.rect.x + separator.rect.width / 2.0,
            separator.rect.y + separator.rect.height / 2.0,
        );
        let from = point(px(middle.0 as f32), px(middle.1 as f32));
        let to = if separator.dir == SplitDir::Row {
            point(from.x + px(delta), from.y)
        } else {
            point(from.x, from.y + px(delta))
        };
        self.start_drag(split_id, index, from, area, cx);
        self.drag_to(to, free, cx);
        self.end_drag(cx);
    }

    pub fn toggle_zoom(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.zoomed = if self.zoomed.as_deref() == Some(session_id) {
            None
        } else {
            Some(session_id.to_owned())
        };
        self.focus_next = Some(session_id.to_owned());
        cx.notify();
    }

    /// The window was moved, resized, maximized or put on the whole screen: remembered for the
    /// next start.
    fn bounds_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (bounds, maximized, fullscreen) = match window.window_bounds() {
            WindowBounds::Windowed(bounds) => (bounds, false, false),
            WindowBounds::Maximized(bounds) => (bounds, true, false),
            // Full screen is no size of its own: the window keeps the bounds it returns to.
            WindowBounds::Fullscreen(bounds) => (
                bounds,
                self.window_state(cx).is_some_and(|window| window.maximized),
                true,
            ),
        };
        // The state keeps the whole window, as 0.x did; GPUI tells of its client area (on macOS of
        // the whole window, within its screen).
        #[cfg(target_os = "macos")]
        let bounds = if fullscreen {
            bounds
        } else {
            platform::bounds_of(window, true).unwrap_or(bounds)
        };
        let told = reframe_core::state::Bounds {
            x: f64::from(f32::from(bounds.origin.x)),
            y: f64::from(f32::from(bounds.origin.y)),
            width: f64::from(f32::from(bounds.size.width)),
            height: f64::from(f32::from(bounds.size.height)),
        };
        let outer = if cfg!(target_os = "macos") {
            told
        } else {
            WindowFrame {
                scale: f64::from(window.scale_factor()),
                ..platform::window_frame()
            }
            .outer_of(told)
        };
        let bounds = reframe_core::state::Bounds {
            x: outer.x.round(),
            y: outer.y.round(),
            width: outer.width.round(),
            height: outer.height.round(),
        };
        self.screen = client_area(window);
        let window_id = self.window_id.clone();
        self.controller.update(cx, |controller, cx| {
            controller.set_window_bounds(&window_id, bounds, maximized, fullscreen, cx);
        });
        cx.notify();
    }

    // ---------- windows ----------

    /// Whether the window was closed by the user and waits out of sight.
    pub fn is_away(&self) -> bool {
        self.away
    }

    /// A new, empty window next to this one.
    pub fn new_window(&mut self, cx: &mut Context<Self>) -> String {
        let near = self.window_state(cx).and_then(|window| window.bounds);
        self.controller
            .update(cx, |controller, cx| controller.new_window(near, cx))
    }

    /// The user closes the window (its X, Alt+F4). With sessions in it, reframe asks first,
    /// unless an answer was kept.
    pub fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.asking_to_close {
            return;
        }
        let choice = self.controller.read(cx).close_choice(&self.window_id);
        match choice {
            Some(choice) => {
                let window_id = self.window_id.clone();
                self.controller.update(cx, |controller, cx| {
                    controller.close_window(&window_id, choice, false, cx);
                });
            }
            None => {
                self.asking_to_close = true;
                cx.notify();
                // Tests answer through their channel, without the system's dialog.
                if self.controller.read(cx).config().e2e {
                    return;
                }
                let count = self.window_state(cx).map_or(0, |state| window_sessions(state).len());
                let remember = Arc::new(AtomicBool::new(false));
                let answer = dialogs::ask_to_close(&self.controller, count, remember.clone(), window, cx);
                cx.spawn_in(window, async move |this, cx| {
                    let choice = match answer.await {
                        Ok(0) => Some(CloseWindow::End),
                        Ok(1) => Some(CloseWindow::Keep),
                        _ => None,
                    };
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.answer_close(choice, remember.load(Ordering::Acquire), window, cx);
                    });
                })
                .detach();
            }
        }
    }

    /// The answer to "end the sessions in this window?": end them, keep them, or (`None`) leave
    /// the window open. `remember`: do not ask again.
    pub fn answer_close(
        &mut self,
        choice: Option<CloseWindow>,
        remember: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.asking_to_close {
            return;
        }
        self.asking_to_close = false;
        cx.notify();
        if let Some(choice) = choice {
            let window_id = self.window_id.clone();
            self.controller.update(cx, |controller, cx| {
                controller.close_window(&window_id, choice, remember, cx);
            });
        }
    }

    /// Whether the question about closing the window is open.
    pub fn asking_to_close(&self) -> bool {
        self.asking_to_close
    }

    /// The window goes out of sight, into the tray, and its sessions run on.
    pub fn put_away(&mut self, cx: &mut Context<Self>) {
        self.away = true;
        let window_id = self.window_id.clone();
        self.controller.update(cx, |controller, cx| {
            controller.set_window_hidden(&window_id, true, cx);
        });
        if let Some(hwnd) = self.hwnd {
            // Posted: Windows tells the window at once that it is hidden.
            cx.foreground_executor()
                .spawn(async move { platform::hide(hwnd) })
                .detach();
        }
        // GPUI hides no single window on Linux: with a tray to find it in again, the window
        // closes (its sessions run on in reframe) and opens again when it is shown; without one
        // it is minimized, so it stays in the dock (or taskbar).
        #[cfg(target_os = "linux")]
        if !self.controller.read(cx).config().e2e {
            let (handle, window_id) = (self.handle, self.window_id.clone());
            let in_tray = platform::has_tray();
            cx.defer(move |cx| {
                if in_tray {
                    cx.default_global::<Shells>().0.remove(&window_id);
                }
                let _ = handle.update(cx, |_, window, _| {
                    if in_tray {
                        window.remove_window();
                    } else {
                        window.minimize_window();
                    }
                });
            });
        }
        cx.notify();
    }

    /// The window is on screen again. `activate`: and in front, with the keyboard (not when a
    /// test drives the app: that would take the keyboard from whoever is working).
    pub fn show(&mut self, activate: bool, cx: &mut Context<Self>) {
        self.away = false;
        let window_id = self.window_id.clone();
        self.controller.update(cx, |controller, cx| {
            controller.set_window_hidden(&window_id, false, cx);
        });
        let activate = activate && !self.controller.read(cx).config().e2e;
        let (hwnd, handle) = (self.hwnd, self.handle);
        cx.spawn(async move |_, cx| {
            if let Some(hwnd) = hwnd {
                platform::show(hwnd, activate);
            }
            if activate {
                let _ = cx.update(|cx| handle.update(cx, |_, window, _| window.activate_window()));
            }
        })
        .detach();
        cx.notify();
    }

    /// Whether the user is looking at this window right now.
    pub fn is_attentive(&self) -> bool {
        !self.away && self.active
    }

    /// Whether the user is looking at this window's tiles right now, not at the Projects view.
    pub fn shows_tiles_to_user(&self) -> bool {
        self.is_attentive() && !self.projects_open()
    }

    /// What Windows knows the window by.
    pub fn hwnd(&self) -> Option<isize> {
        self.hwnd
    }

    /// Whether the system shows the window (minimized counts).
    pub fn is_on_screen(&self) -> bool {
        if cfg!(not(target_os = "linux")) {
            self.hwnd.is_some_and(platform::is_visible)
        } else {
            !self.away
        }
    }

    /// The window's taskbar button flashes until the window is looked at (on Linux the desktop
    /// is asked to draw attention to it, as it can; on macOS the Dock icon bounces).
    pub fn flash(&self, cx: &App) {
        if let Some(hwnd) = self.hwnd {
            cx.foreground_executor()
                .spawn(async move { platform::flash(hwnd) })
                .detach();
        }
        #[cfg(not(windows))]
        {
            let handle = self.handle;
            cx.spawn(async move |cx| {
                let _ = cx.update(|cx| handle.update(cx, |_, window, _| window.request_attention()));
            })
            .detach();
        }
    }

    /// The window is gone for good (it was a secondary one and nothing is left in it).
    fn close_for_good(&mut self, cx: &mut Context<Self>) {
        let (handle, window_id) = (self.handle, self.window_id.clone());
        cx.defer(move |cx| {
            cx.default_global::<Shells>().0.remove(&window_id);
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }

    // ---------- menus ----------

    fn entry(&self, key: &str, action: MenuAction, cx: &App) -> MenuEntry {
        MenuEntry::new(self.text(key, cx), action)
    }

    /// A tile's menu: rename it, and put it into a group or take it out.
    pub fn tile_menu(&self, session_id: &str, cx: &App) -> Vec<MenuEntry> {
        let layout = self.window_state(cx).and_then(|window| window.layout.as_ref());
        let group = group_of(layout, &tile_key(session_id)).map(|group| group.id.clone());
        let session = || session_id.to_owned();
        let others: Vec<MenuEntry> = groups(layout)
            .into_iter()
            .filter(|other| Some(&other.id) != group.as_ref())
            .map(|other| {
                let action = MenuAction::AddToGroup {
                    session: session(),
                    group: other.id.clone(),
                };
                MenuEntry {
                    swatch: Some(other.color.clone()),
                    ..MenuEntry::new(other.name.clone(), action)
                }
            })
            .collect();
        vec![
            self.entry("session.rename", MenuAction::RenameSession(session()), cx),
            MenuEntry {
                separator: true,
                enabled: group.is_none(),
                ..self.entry("menu.newGroup", MenuAction::NewGroup(session()), cx)
            },
            MenuEntry {
                label: self.text("menu.addToGroup", cx),
                enabled: !others.is_empty(),
                checked: false,
                swatch: None,
                separator: false,
                action: None,
                children: others,
            },
            MenuEntry {
                enabled: group.is_some(),
                ..self.entry("menu.removeFromGroup", MenuAction::RemoveFromGroup(session()), cx)
            },
        ]
    }

    /// A group's menu, or (`colors_only`) just the colours it can have.
    pub fn group_menu(&self, group_id: &str, colors_only: bool, cx: &App) -> Vec<MenuEntry> {
        let layout = self.window_state(cx).and_then(|window| window.layout.as_ref());
        let Some(LayoutNode::Group(group)) = find_node(layout, group_id) else {
            return Vec::new();
        };
        let id = || group_id.to_owned();
        let colors: Vec<MenuEntry> = GROUP_COLORS
            .iter()
            .map(|color| {
                let action = MenuAction::RecolorGroup {
                    group: id(),
                    color: color.hex.to_owned(),
                };
                MenuEntry {
                    checked: color.hex == group.color,
                    swatch: Some(color.hex.to_owned()),
                    ..self.entry(color.label, action, cx)
                }
            })
            .collect();
        if colors_only {
            return colors;
        }
        vec![
            self.entry("group.rename", MenuAction::RenameGroup(id()), cx),
            MenuEntry {
                label: self.text("group.color", cx),
                enabled: true,
                checked: false,
                swatch: None,
                separator: false,
                action: None,
                children: colors,
            },
            MenuEntry {
                separator: true,
                ..self.entry("group.dissolve", MenuAction::DissolveGroup(id()), cx)
            },
            self.entry("group.endAll", MenuAction::EndGroup(id()), cx),
        ]
    }

    /// Opens a menu at a place in the window: the system's, as 0.x's were. Under the test
    /// channel it is not shown (as 0.x's were not); tests pick its entries.
    pub fn show_menu(
        &mut self,
        entries: Vec<MenuEntry>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() {
            return;
        }
        let mut actions = Vec::new();
        let items = context_entries(&entries, &mut actions);
        let e2e = self.controller.read(cx).config().e2e;
        #[cfg(not(windows))]
        let drawn = (!e2e).then(|| {
            let shell = cx.weak_entity();
            let shown = entries.clone();
            let view = PopupMenu::build(window, cx, move |menu, window, cx| {
                menu_items(menu, &shown, &shell, window, cx)
            });
            let dismissed = cx.subscribe(&view, |this, _, _: &DismissEvent, cx| {
                this.menu = None;
                cx.notify();
            });
            (view, position, dismissed)
        });
        self.menu = Some(OpenMenu {
            entries,
            actions,
            #[cfg(not(windows))]
            drawn,
        });
        // The menu has the keyboard: the window's keys reach it (Escape closes it), whatever had
        // the keyboard before (a field that is gone by now). The system's menu takes it anyway;
        // one drawn in the window gets it.
        window.focus(&self.focus, cx);
        #[cfg(not(windows))]
        if let Some((view, ..)) = self.menu.as_ref().and_then(|menu| menu.drawn.as_ref()) {
            let focus = view.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        cx.notify();
        if e2e || cfg!(not(windows)) {
            let _ = items;
            return;
        }
        let Some(hwnd) = self.hwnd else { return };
        let Some((left, top, ..)) = platform::client_rect(hwnd) else {
            return;
        };
        let scale = window.scale_factor();
        let x = left + (f32::from(position.x) * scale).round() as i32;
        let y = top + (f32::from(position.y) * scale).round() as i32;
        platform::show_context_menu(hwnd, x, y, items);
    }

    /// The system's menu closed: with the entry numbered `picked`, or without one.
    #[cfg(windows)]
    pub fn menu_answered(&mut self, picked: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else { return };
        cx.notify();
        let action = picked.and_then(|id| menu.actions.get((id as usize).checked_sub(1)?).cloned());
        if let Some(action) = action {
            self.run_menu_action(&action, window, cx);
        }
    }

    /// The open menu's entries.
    pub fn menu(&self) -> Option<&[MenuEntry]> {
        self.menu.as_ref().map(|menu| menu.entries.as_slice())
    }

    /// Picks the entry with that label in the open menu, as a click would. For tests.
    pub fn click_menu_item(&mut self, label: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        fn find<'a>(entries: &'a [MenuEntry], label: &str) -> Option<&'a MenuEntry> {
            entries.iter().find_map(|entry| {
                if entry.label == label && entry.enabled && entry.action.is_some() {
                    Some(entry)
                } else if entry.enabled {
                    find(&entry.children, label)
                } else {
                    None
                }
            })
        }
        let Some(menu) = self.menu.take() else { return false };
        cx.notify();
        match find(&menu.entries, label).and_then(|entry| entry.action.clone()) {
            Some(action) => {
                self.run_menu_action(&action, window, cx);
                true
            }
            None => false,
        }
    }

    fn run_menu_action(&mut self, action: &MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        let controller = self.controller.clone();
        match action {
            MenuAction::RenameSession(session) => self.start_rename(session.clone(), window, cx),
            MenuAction::NewGroup(session) => {
                controller.update(cx, |controller, cx| controller.create_group(session, cx))
            }
            MenuAction::AddToGroup { session, group } => {
                controller.update(cx, |controller, cx| {
                    controller.add_session_to_group(session, group, cx);
                });
            }
            MenuAction::RemoveFromGroup(session) => {
                controller.update(cx, |controller, cx| {
                    controller.remove_session_from_group(session, cx);
                });
            }
            MenuAction::RenameGroup(group) => self.start_group_rename(group.clone(), window, cx),
            MenuAction::RecolorGroup { group, color } => {
                controller.update(cx, |controller, cx| controller.recolor_group(group, color, cx));
            }
            MenuAction::DissolveGroup(group) => {
                controller.update(cx, |controller, cx| controller.dissolve_group(group, cx));
            }
            MenuAction::EndGroup(group) => controller.update(cx, |controller, cx| controller.end_group(group, cx)),
            MenuAction::OpenList { refs, mode } => {
                let window_id = self.window_id.clone();
                match mode {
                    OpenMode::GroupInNewWindow => self.projects = None,
                    OpenMode::Open => self.close_projects_for(refs, cx),
                    OpenMode::Group => {}
                }
                controller.update(cx, |controller, cx| {
                    controller.open_sessions(&window_id, refs.clone(), *mode, None, cx);
                });
            }
            MenuAction::RenameListSession(session) => {
                let Some(view) = controller.read(cx).session_view(session, cx) else {
                    return;
                };
                let placeholder = self.text("session.automaticName", cx);
                let target = RenameTarget::ListSession(session.clone());
                self.begin_rename(target, view.label, placeholder, window, cx);
            }
            MenuAction::SaveWorkspace => dialogs::open_save_workspace(&controller, &self.window_id, window, cx),
            MenuAction::UpdateWorkspace => {
                let window_id = self.window_id.clone();
                controller.update(cx, |controller, cx| controller.update_workspace(&window_id, cx));
            }
            MenuAction::OpenWorkspace(workspace) => {
                controller.update(cx, |controller, cx| controller.open_workspace(workspace, cx));
            }
            MenuAction::RenameWorkspace(workspace) => {
                let name = controller
                    .read(cx)
                    .state()
                    .workspaces
                    .iter()
                    .find(|saved| saved.id == *workspace)
                    .map(|saved| saved.name.clone());
                if let Some(name) = name {
                    self.begin_rename(
                        RenameTarget::Workspace(workspace.clone()),
                        name,
                        String::new(),
                        window,
                        cx,
                    );
                }
            }
            MenuAction::DeleteWorkspace(workspace) => {
                let window_id = self.window_id.clone();
                controller.update(cx, |controller, cx| {
                    controller.delete_workspace(&window_id, workspace, cx)
                });
            }
        }
    }

    // ---------- dragging tiles and groups ----------

    /// The key of the tile or group that is being dragged.
    fn dragged(&self) -> Option<&str> {
        self.node_drag
            .as_ref()
            .filter(|drag| drag.started)
            .map(|drag| drag.key.as_str())
    }

    /// The button went down on a tile's or group's bar: a drag begins once the pointer moves.
    fn press_node(&mut self, key: String, kind: DragKind, position: Point<Pixels>, cx: &mut Context<Self>) {
        let renamed = match self.renaming.as_ref().map(|renaming| &renaming.target) {
            Some(RenameTarget::Session(id)) => tile_key(id) == key,
            Some(RenameTarget::Group(id)) => *id == key,
            _ => false,
        };
        if renamed {
            return;
        }
        let found = match kind {
            DragKind::Tile => self
                .placement
                .tiles
                .iter()
                .find(|tile| tile_key(&tile.session_id) == key)
                .and_then(|tile| {
                    let view = self.controller.read(cx).session_view(&tile.session_id, cx)?;
                    Some((tile.rect, view.label))
                }),
            DragKind::Group => self
                .placement
                .groups
                .iter()
                .find(|group| group.id == key)
                .and_then(|group| {
                    let layout = self.window_state(cx).and_then(|window| window.layout.as_ref());
                    match find_node(layout, &key) {
                        Some(LayoutNode::Group(node)) => Some((group.rect, node.name.clone())),
                        _ => None,
                    }
                }),
        };
        let Some((rect, label)) = found else { return };
        self.node_drag = Some(NodeDrag {
            key,
            kind,
            label,
            from: position,
            at: position,
            size: (rect.width, rect.height),
            started: false,
            preview_in: None,
            list: None,
        });
        cx.notify();
    }

    /// The window of reframe under a point of this window (which may lie outside it), in front
    /// of the others, with the point in that window.
    fn window_at(
        &self,
        position: Point<Pixels>,
        me: EntityId,
        window: &Window,
        cx: &App,
    ) -> Option<(String, Point<Pixels>)> {
        let size = window.viewport_size();
        if position.x >= px(0.0) && position.y >= px(0.0) && position.x < size.width && position.y < size.height {
            return Some((self.window_id.clone(), position));
        }
        let screen = client_area(window).origin + position;
        window_at_screen(screen, Some(me), cx)
    }

    /// Where a tile or group dropped at a point of this window would go, and the area to show
    /// for it. Without an area the point takes no drop.
    pub fn drop_spot_at(
        &self,
        position: Point<Pixels>,
        key: &str,
        kind: DragKind,
        cx: &App,
    ) -> (Option<DropTarget>, Option<Rect>) {
        let (x, y) = (f64::from(f32::from(position.x)), f64::from(f32::from(position.y)));
        if self.projects_open() {
            return (None, None);
        }
        let empty = self.window_state(cx).is_none_or(|window| window.layout.is_none());
        if empty {
            // An empty window takes it as a whole.
            return (None, self.area.contains(x, y).then_some(self.area));
        }
        let half = |rect: Rect, side: Side| match side {
            Side::Left => Rect::new(rect.x, rect.y, rect.width / 2.0, rect.height),
            Side::Right => Rect::new(rect.x + rect.width / 2.0, rect.y, rect.width / 2.0, rect.height),
            Side::Top => Rect::new(rect.x, rect.y, rect.width, rect.height / 2.0),
            Side::Bottom => Rect::new(rect.x, rect.y + rect.height / 2.0, rect.width, rect.height / 2.0),
        };
        // The edges of a group's frame take what goes next to the group.
        const BAND: f64 = 14.0;
        const OUTSIDE: f64 = 2.0;
        for group in self.placement.groups.iter().filter(|group| group.id != key) {
            let rect = group.rect;
            let (right, bottom) = (rect.x + rect.width, rect.y + rect.height);
            let across = y >= rect.y && y < bottom;
            let along = x >= rect.x && x < right;
            let side = if along && y >= bottom + OUTSIDE - BAND && y < bottom + OUTSIDE {
                Side::Bottom
            } else if along && y >= rect.y - OUTSIDE && y < rect.y - OUTSIDE + BAND {
                Side::Top
            } else if across && x >= right + OUTSIDE - BAND && x < right + OUTSIDE {
                Side::Right
            } else if across && x >= rect.x - OUTSIDE && x < rect.x - OUTSIDE + BAND {
                Side::Left
            } else {
                continue;
            };
            let target = DropTarget {
                key: group.id.clone(),
                side,
            };
            return (Some(target), Some(half(rect, side)));
        }
        for tile in &self.placement.tiles {
            if !tile.rect.contains(x, y) {
                continue;
            }
            let tile_key = tile_key(&tile.session_id);
            // Not onto itself, and a group never lands inside another group.
            let own = tile_key == key || tile.group.as_deref() == Some(key);
            if own || (kind == DragKind::Group && tile.group.is_some()) {
                return (None, None);
            }
            // The nearest edge of the tile's body says on which side.
            let body = tile.rect.inset(0.0, f64::from(theme::TILE_HEADER), 0.0, 0.0);
            let across = ((x - body.x) / body.width.max(1.0)).clamp(0.0, 1.0);
            let down = ((y - body.y) / body.height.max(1.0)).clamp(0.0, 1.0);
            let mut side = (Side::Left, across);
            for other in [
                (Side::Right, 1.0 - across),
                (Side::Top, down),
                (Side::Bottom, 1.0 - down),
            ] {
                if other.1 < side.1 {
                    side = other;
                }
            }
            let target = DropTarget {
                key: tile_key,
                side: side.0,
            };
            return (Some(target), Some(half(body, side.0)));
        }
        (None, None)
    }

    /// Shows where a drop from another window would go (or takes that away).
    pub fn set_drop_preview(&mut self, preview: Option<Rect>, cx: &mut Context<Self>) {
        if self.drop_preview != preview {
            self.drop_preview = preview;
            cx.notify();
        }
    }

    pub fn drop_preview(&self) -> Option<Rect> {
        self.drop_preview
    }

    /// The name that follows the pointer while a tile or group is dragged.
    pub fn dragging(&self) -> Option<&str> {
        self.node_drag
            .as_ref()
            .filter(|drag| drag.started)
            .map(|drag| drag.label.as_str())
    }

    /// The running session that files are dragged over.
    pub fn files_over(&self) -> Option<&str> {
        self.files_over.as_deref()
    }

    fn clear_previews(&mut self, foreign: Option<String>, cx: &mut Context<Self>) {
        self.set_drop_preview(None, cx);
        if let Some(other) = foreign.and_then(|id| shell(&id, cx)) {
            other.update(cx, |other, cx| other.set_drop_preview(None, cx));
        }
    }

    /// The pointer moved with the button held on a tile's or group's bar.
    fn move_node_drag(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.node_drag else { return };
        if !drag.started {
            let moved = position - drag.from;
            if moved.x.abs() < px(5.0) && moved.y.abs() < px(5.0) {
                return;
            }
            drag.started = true;
            // Rows of the session list are dragged into the layout: it has to be there.
            if drag.list.is_some() {
                self.close_projects(cx);
            }
        }
        let Some(drag) = &mut self.node_drag else { return };
        drag.at = position;
        let (key, kind, shown_in) = (drag.key.clone(), drag.kind, drag.preview_in.clone());
        let place = self.window_at(position, cx.entity_id(), window, cx);
        let (mut here, mut there) = (None, None);
        match place {
            Some((id, local)) if id == self.window_id => here = self.drop_spot_at(local, &key, kind, cx).1,
            Some((id, local)) => {
                if let Some(other) = shell(&id, cx) {
                    let preview = other.read(cx).drop_spot_at(local, &key, kind, cx).1;
                    other.update(cx, |other, cx| other.set_drop_preview(preview, cx));
                    there = Some(id);
                }
            }
            None => {}
        }
        if shown_in != there
            && let Some(other) = shown_in.and_then(|id| shell(&id, cx))
        {
            other.update(cx, |other, cx| other.set_drop_preview(None, cx));
        }
        if let Some(drag) = &mut self.node_drag {
            drag.preview_in = there;
        }
        self.drop_preview = here;
        cx.notify();
    }

    /// The button was let go: the tile or group goes where the pointer is.
    fn finish_node_drag(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.node_drag.take() else { return };
        self.clear_previews(drag.preview_in.clone(), cx);
        cx.notify();
        if !drag.started {
            return;
        }
        let place = self.window_at(position, cx.entity_id(), window, cx);
        if let Some(refs) = drag.list {
            self.drop_rows(refs, place, cx);
            return;
        }
        let screen = client_area(window).origin + position;
        self.drop_node(&drag.key, drag.kind, place, screen, Some(drag.size), cx);
    }

    /// A drag given up (Escape): nothing moves.
    fn cancel_node_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.node_drag.take() {
            self.clear_previews(drag.preview_in, cx);
            cx.notify();
        }
    }

    /// Lets a tile or group of this window go at a place: in this window it moves, in another
    /// one it goes over there, and outside of reframe's windows (`place` is `None`) it gets a
    /// window of its own at that point of the screen. Says what happened.
    pub fn drop_node(
        &mut self,
        key: &str,
        kind: DragKind,
        place: Option<(String, Point<Pixels>)>,
        screen: Point<Pixels>,
        size: Option<(f64, f64)>,
        cx: &mut Context<Self>,
    ) -> &'static str {
        let from = self.window_id.clone();
        match place {
            Some((id, local)) if id == from => {
                let (target, _) = self.drop_spot_at(local, key, kind, cx);
                let Some(target) = target.filter(|target| target.key != key) else {
                    return "nothing";
                };
                self.dispatch(
                    LayoutAction::NodeMove {
                        key: key.to_owned(),
                        target: Some(target),
                    },
                    cx,
                );
                "moved"
            }
            Some((id, local)) => {
                let spot = shell(&id, cx).map(|other| other.read(cx).drop_spot_at(local, key, kind, cx));
                // Only where the other window shows that it takes the drop.
                let Some((target, Some(_))) = spot else {
                    return "nothing";
                };
                let moved = self.controller.update(cx, |controller, cx| {
                    controller.transfer_node(&id, key, &from, target.as_ref(), cx)
                });
                if moved { "transferred" } else { "nothing" }
            }
            None => {
                let point = (f64::from(f32::from(screen.x)), f64::from(f32::from(screen.y)));
                let torn = self
                    .controller
                    .update(cx, |controller, cx| controller.tear_out(&from, key, point, size, cx));
                if torn.is_some() { "tornOut" } else { "nothing" }
            }
        }
    }

    // ---------- files dropped onto a tile ----------

    /// Files are dragged over the window: the running session under the pointer says that it
    /// takes them.
    fn files_hover(&mut self, session_id: &str, inside: bool, cx: &mut Context<Self>) {
        let over = self.files_over.as_deref() == Some(session_id);
        if inside && !over {
            self.files_over = Some(session_id.to_owned());
            cx.notify();
        } else if !inside && over {
            self.files_over = None;
            cx.notify();
        }
    }

    /// Files dropped onto a running session are typed in as their paths, like in a terminal.
    pub fn drop_files(&mut self, session_id: &str, paths: &[std::path::PathBuf], cx: &mut Context<Self>) {
        self.files_over = None;
        if let Some(view) = self.views.get(session_id) {
            view.update(cx, |view, cx| view.type_paths(paths, cx));
        }
        self.focus_tile(session_id.to_owned(), cx);
    }

    // ---------- keyboard ----------

    /// The session whose terminal has the keyboard.
    pub fn active_tile(&self, window: &Window, cx: &App) -> Option<String> {
        self.views
            .iter()
            .find(|(_, view)| view.read(cx).focus.contains_focused(window, cx))
            .map(|(id, _)| id.clone())
    }

    /// Gives a tile the keyboard (once it is there); the tiles come back if the Projects view was
    /// in their place.
    pub fn focus_tile(&mut self, session_id: String, cx: &mut Context<Self>) {
        self.projects = None;
        self.focus_next = Some(session_id);
        cx.notify();
    }

    /// reframe's shortcuts, caught before the terminal (or anything else) sees the key.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Dialogs keep their keys.
        if window.has_active_dialog(cx) {
            return;
        }
        // Escape gives up a drag.
        if self.dragged().is_some() && event.keystroke.key == "escape" {
            cx.stop_propagation();
            self.cancel_node_drag(cx);
            return;
        }
        // An open menu takes the keys; Escape closes it. (The system's menu has the keyboard
        // while it is open: this is the test channel's, which shows none.)
        if self.menu.is_some() {
            if event.keystroke.key == "escape" {
                self.menu = None;
                cx.notify();
            }
            return;
        }
        // In the Projects view Escape goes back step by step (a name edited in the session list
        // has it first).
        if self.projects_open()
            && self.renaming.is_none()
            && event.keystroke.key == "escape"
            && !event.keystroke.modifiers.modified()
        {
            cx.stop_propagation();
            self.escape_projects(window, cx);
            return;
        }
        let Some(shortcut) = keys::shortcut_of(&event.keystroke) else {
            return;
        };
        cx.stop_propagation();
        self.run_shortcut(shortcut, window, cx);
    }

    pub fn run_shortcut(&mut self, shortcut: Shortcut, window: &mut Window, cx: &mut Context<Self>) {
        let shown: Vec<String> = self
            .placement
            .tiles
            .iter()
            .map(|tile| tile.session_id.clone())
            .collect();
        let active = self.active_tile(window, cx);
        // What works on the tiles waits until they are back.
        if self.projects_open()
            && matches!(
                shortcut,
                Shortcut::FocusDirection { .. } | Shortcut::Zoom | Shortcut::ToggleCollapse | Shortcut::Find
            )
        {
            return;
        }
        match shortcut {
            Shortcut::FocusTile { index } => {
                if let Some(id) = shown.get(index) {
                    self.focus_tile(id.clone(), cx);
                }
            }
            Shortcut::FocusDirection { direction } => {
                let Some(from) = active else {
                    if let Some(first) = shown.first() {
                        self.focus_tile(first.clone(), cx);
                    }
                    return;
                };
                let boxes: Vec<TileBox> = self
                    .placement
                    .tiles
                    .iter()
                    .map(|tile| TileBox {
                        id: tile.session_id.clone(),
                        x: tile.rect.x,
                        y: tile.rect.y,
                        width: tile.rect.width,
                        height: tile.rect.height,
                    })
                    .collect();
                if let Some(next) = neighbor(&boxes, &from, direction) {
                    self.focus_tile(next, cx);
                }
            }
            Shortcut::NewSession => self.open_new_session(window, cx),
            Shortcut::OpenSettings => self.open_settings(window, cx),
            Shortcut::Zoom => {
                if let Some(id) = active {
                    self.toggle_zoom(&id, cx);
                }
            }
            Shortcut::ToggleFullscreen => window.toggle_fullscreen(),
            Shortcut::ToggleCollapse => {
                // In a tile: collapse it. Otherwise: bring back the one collapsed last.
                if let Some(session_id) = active {
                    self.dispatch(LayoutAction::TileCollapse { session_id }, cx);
                    return;
                }
                let last = self.window_state(cx).and_then(|window| window.dock.last().cloned());
                match last {
                    Some(DockEntry::Tile { session_id, .. }) => {
                        self.dispatch(
                            LayoutAction::TileExpand {
                                session_id: session_id.clone(),
                            },
                            cx,
                        );
                        self.focus_tile(session_id, cx);
                    }
                    Some(DockEntry::Group { node, .. }) => {
                        self.dispatch(LayoutAction::GroupExpand { group_id: node.id }, cx);
                    }
                    None => {}
                }
            }
            Shortcut::TextSize { change } => self.change_text_size(change, cx),
            Shortcut::Find => {
                // In the focused tile (pressed in the find bar too: the field is selected again).
                let bar = self.find.as_ref().map(|find| find.session_id.clone());
                if let Some(id) = active.or(bar).or_else(|| shown.first().cloned()) {
                    self.open_find(id, window, cx);
                }
            }
            Shortcut::NewWindow => {
                self.new_window(cx);
            }
            Shortcut::NextWaiting => {
                let window_id = self.window_id.clone();
                self.controller.update(cx, |controller, cx| {
                    controller.focus_next_waiting(&window_id, active.as_deref(), cx);
                });
            }
            // The session list follows with its milestone.
            Shortcut::ToggleSidebar => self.toggle_sidebar(window, cx),
            Shortcut::ToggleProjects => self.toggle_projects(window, cx),
        }
    }

    fn change_text_size(&mut self, change: TextSizeChange, cx: &mut Context<Self>) {
        self.controller
            .update(cx, |controller, cx| controller.change_text_size(change, cx));
    }

    /// The wheel over a tile with Ctrl held changes the text size instead of scrolling: a step
    /// per notch, or per that much of a touchpad's movement.
    fn on_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if !crate::keys::command(&event.modifiers) {
            return;
        }
        cx.stop_propagation();
        self.wheel += match event.delta {
            ScrollDelta::Lines(delta) => delta.y.signum() * 100.0,
            ScrollDelta::Pixels(delta) => f32::from(delta.y),
        };
        while self.wheel.abs() >= 100.0 {
            let up = self.wheel > 0.0;
            self.change_text_size(
                if up {
                    TextSizeChange::Bigger
                } else {
                    TextSizeChange::Smaller
                },
                cx,
            );
            self.wheel -= self.wheel.signum() * 100.0;
        }
    }

    // ---------- finding text ----------

    pub fn open_find(&mut self, session_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.as_ref().is_none_or(|find| find.session_id != session_id) {
            self.close_find(cx);
            let placeholder = self.text("find.placeholder", cx);
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            let events = cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => this.run_find(Step::Stay, cx),
                InputEvent::PressEnter { shift, .. } => {
                    this.run_find(if *shift { Step::Previous } else { Step::Next }, cx);
                }
                _ => {}
            });
            self.find = Some(FindBar {
                session_id,
                input,
                _events: events,
            });
        }
        self.focus_next = None;
        if let Some(find) = &self.find {
            find.input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        }
        cx.notify();
    }

    /// Finds what the bar says in its tile's terminal and goes to a match.
    pub fn run_find(&mut self, step: Step, cx: &mut Context<Self>) {
        let Some(find) = &self.find else { return };
        let text = find.input.read(cx).value();
        if let Some(view) = self.views.get(&find.session_id) {
            view.update(cx, |view, cx| view.find(&text, step, cx));
        }
        cx.notify();
    }

    /// Closes the find bar (and leaves no marks behind); its session is typed in again.
    pub fn close_find(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.take() else { return };
        if let Some(view) = self.views.get(&find.session_id) {
            view.update(cx, |view, cx| view.clear_find(cx));
        }
        self.focus_tile(find.session_id, cx);
    }

    /// What the find bar is at: its text and where the current match is among how many.
    pub fn find_state(&self, cx: &App) -> Option<(String, String, Option<crate::terminal_view::FindResult>)> {
        let find = self.find.as_ref()?;
        let result = self
            .views
            .get(&find.session_id)
            .and_then(|view| view.read(cx).find_result());
        Some((find.session_id.clone(), find.input.read(cx).value().to_string(), result))
    }

    fn find_bar(&self, find: &FindBar, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let locale = self.locale(cx);
        let result = self
            .views
            .get(&find.session_id)
            .and_then(|view| view.read(cx).find_result());
        let count = match result {
            None => String::new(),
            Some(result) if result.count == 0 => self.text("find.none", cx),
            Some(result) => {
                let total = result.count.to_string();
                match result.index {
                    Some(index) => t(
                        locale,
                        "find.count",
                        &[("n", &(index + 1).to_string()), ("total", &total)],
                    ),
                    None => t(locale, "find.found", &[("total", &total)]),
                }
                .unwrap_or_default()
            }
        };
        div()
            .absolute()
            .top(px(6.0))
            .right(px(18.0))
            .flex()
            .items_center()
            .gap(px(2.0))
            .py(px(3.0))
            .pl(px(6.0))
            .pr(px(4.0))
            .rounded(px(theme::RADIUS))
            .border_1()
            .border_color(rgb(theme::BORDER_STRONG))
            .bg(rgb(theme::SURFACE_2))
            .shadow_md()
            // Clicks here stay here (a click in the tile otherwise puts the focus in its terminal).
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close_find(cx);
                }
            }))
            .child(
                div().w(px(180.0)).child(
                    Input::new(&find.input)
                        .small()
                        .aria_label(self.text("find.placeholder", cx)),
                ),
            )
            .child(
                div()
                    .min_w(px(64.0))
                    .px(px(6.0))
                    .text_color(rgb(theme::MUTED))
                    .text_size(px(12.0))
                    .text_right()
                    .whitespace_nowrap()
                    .child(count),
            )
            .child(self.icon_button(
                "find-previous",
                Icon::ChevronUp,
                self.text("find.previous", cx),
                cx,
                |this, _, cx| {
                    this.run_find(Step::Previous, cx);
                },
            ))
            .child(self.icon_button(
                "find-next",
                Icon::ChevronDown,
                self.text("find.next", cx),
                cx,
                |this, _, cx| {
                    this.run_find(Step::Next, cx);
                },
            ))
            .child(self.icon_button(
                "find-close",
                Icon::Close,
                self.text("find.close", cx),
                cx,
                |this, _, cx| {
                    this.close_find(cx);
                },
            ))
    }

    // ---------- renaming ----------

    fn begin_rename(
        &mut self,
        target: RenameTarget,
        initial: String,
        placeholder: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The field takes the keyboard, also from a tile that was about to get it.
        self.focus_next = None;
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(initial.clone())
        });
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let events = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.finish_rename(true, cx);
            }
        });
        self.renaming = Some(Renaming {
            target,
            initial,
            input,
            _events: events,
        });
        cx.notify();
    }

    /// Puts a field in place of a session's name.
    pub fn start_rename(&mut self, session_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.controller.read(cx).session_view(&session_id, cx) else {
            return;
        };
        let placeholder = self.text("session.automaticName", cx);
        self.begin_rename(RenameTarget::Session(session_id), view.label, placeholder, window, cx);
    }

    /// Puts a field in place of a group's name.
    pub fn start_group_rename(&mut self, group_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let layout = self.window_state(cx).and_then(|window| window.layout.as_ref());
        let Some(LayoutNode::Group(group)) = find_node(layout, &group_id) else {
            return;
        };
        let name = group.name.clone();
        self.begin_rename(RenameTarget::Group(group_id), name, String::new(), window, cx);
    }

    /// Keeps the name (when it changed) or drops the change; the session is typed in again. Once
    /// kept or dropped, that is it: the field losing the focus afterwards does not keep it again.
    pub fn finish_rename(&mut self, keep: bool, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else { return };
        let name = renaming.input.read(cx).value().trim().to_owned();
        let changed = keep && name != renaming.initial;
        match renaming.target {
            RenameTarget::Session(session_id) => {
                if changed {
                    self.controller.update(cx, |controller, cx| {
                        controller.rename_session(&session_id, &name, cx);
                    });
                }
                self.focus_tile(session_id, cx);
            }
            RenameTarget::Group(group_id) => {
                // A group always has a name.
                if changed && !name.is_empty() {
                    self.dispatch(LayoutAction::GroupRename { group_id, name }, cx);
                }
                cx.notify();
            }
            RenameTarget::ListSession(session_id) => {
                if changed {
                    self.controller.update(cx, |controller, cx| {
                        controller.rename_session(&session_id, &name, cx);
                    });
                }
                cx.notify();
            }
            RenameTarget::Workspace(workspace_id) => {
                if changed && !name.is_empty() {
                    self.controller.update(cx, |controller, cx| {
                        controller.rename_workspace(&workspace_id, &name, cx);
                    });
                }
                cx.notify();
            }
        }
    }

    // ---------- questions ----------

    /// Asks with the system's message box; the answer goes to `answer`. One that was still
    /// open is answered with no (its box goes once answered, then this one shows).
    fn ask(&mut self, question: Question, answer: oneshot::Sender<bool>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, previous)) = self.question.take() {
            let _ = previous.send(false);
        }
        self.question = Some((question.clone(), answer));
        self.asked += 1;
        cx.notify();
        // Tests answer through their channel, without the system's dialog.
        if self.controller.read(cx).config().e2e {
            return;
        }
        let asked = self.asked;
        let answered = dialogs::ask(&question, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let yes = answered.await == Ok(0);
            let _ = this.update_in(cx, |this, window, cx| {
                if this.asked == asked {
                    this.answer_question(yes, window, cx);
                }
            });
        })
        .detach();
    }

    /// The user answered the open question.
    pub fn answer_question(&mut self, yes: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, answer)) = self.question.take() {
            let _ = answer.send(yes);
        }
        cx.notify();
    }

    /// The open question, for tests.
    pub fn question(&self) -> Option<&Question> {
        self.question.as_ref().map(|(question, _)| question)
    }

    /// The user picked which sessions of a dropped terminal window to take over (none: cancel).
    pub fn answer_terminal(&mut self, chosen: Option<Vec<String>>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, target, answer)) = self.terminal_question.take() {
            let _ = answer.send(
                chosen
                    .filter(|chosen| !chosen.is_empty())
                    .map(|chosen| (chosen, target)),
            );
            window.close_dialog(cx);
        }
        cx.notify();
    }

    /// The sessions of a dropped terminal window the open question offers, for tests.
    pub fn terminal_question(&self) -> Option<&[TerminalCandidate]> {
        self.terminal_question
            .as_ref()
            .map(|(candidates, ..)| candidates.as_slice())
    }

    /// A terminal window with claudes is dragged over this window (at `at`, logical): where it
    /// would go is shown; `None` when it left.
    #[cfg(windows)]
    pub fn set_foreign_hover(&mut self, at: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let preview = at.and_then(|at| self.drop_spot_at(at, "", DragKind::Tile, cx).1);
        self.set_drop_preview(preview, cx);
    }

    /// A point of this window (logical) on the screen, in pixels.
    #[cfg(windows)]
    pub fn to_physical(&self, at: Point<Pixels>) -> Option<(i32, i32)> {
        let (left, top, ..) = platform::client_rect(self.hwnd?)?;
        Some((
            left + (f32::from(at.x) * self.scale).round() as i32,
            top + (f32::from(at.y) * self.scale).round() as i32,
        ))
    }

    /// What is being renamed, for tests to type into.
    pub fn renaming(&self) -> Option<&RenameTarget> {
        self.renaming.as_ref().map(|renaming| &renaming.target)
    }

    // ---------- dialogs ----------

    /// The terminal of a session in this window, for tests.
    pub fn terminal_view(&self, session_id: &str) -> Option<Entity<TerminalView>> {
        self.views.get(session_id).cloned()
    }

    pub fn open_new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_session_in(None, window, cx);
    }

    /// The dialog for a new session, with this folder filled in.
    pub fn open_new_session_in(&mut self, folder: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        dialogs::open_new_session(&self.controller, &self.window_id, folder, window, cx);
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        dialogs::open_settings(&self.controller, window, cx);
    }

    pub fn open_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        dialogs::open_about(&self.controller, window, cx);
    }

    // ---------- separators ----------

    fn start_drag(
        &mut self,
        split_id: &str,
        index: usize,
        position: Point<Pixels>,
        area: Rect,
        cx: &mut Context<Self>,
    ) {
        let Some(separator) = self.placement.separator(split_id, index).cloned() else {
            return;
        };
        let layout = self.window_state(cx).and_then(|window| window.layout.as_ref());
        let Some(LayoutNode::Split(split)) = find_node(layout, split_id) else {
            return;
        };
        // As percentages, whatever they were saved as.
        let before: Vec<f64> = shares(split).iter().map(|share| share * 100.0).collect();
        self.drag = Some(SeparatorDrag {
            split_id: split_id.to_owned(),
            index,
            dir: separator.dir,
            from: along(separator.dir, position),
            shown: before.clone(),
            before,
            split: separator.split,
            area,
        });
        cx.notify();
    }

    /// The pointer moved while a separator is held. `free`: Alt is held, which drags without the
    /// grid.
    fn drag_to(&mut self, position: Point<Pixels>, free: bool, cx: &mut Context<Self>) {
        let snap = self.controller.read(cx).state().preferences.snap_to_grid && !free;
        let Some(drag) = &mut self.drag else { return };
        let metrics = Metrics::default();
        let row = drag.dir == SplitDir::Row;
        let (start, length) = if row {
            (drag.split.x, drag.split.width)
        } else {
            (drag.split.y, drag.split.height)
        };
        let available = length - (drag.before.len() - 1) as f64 * metrics.separator;
        let min = if row { metrics.min_width } else { metrics.min_height };
        let moved = drag_sizes(
            &drag.before,
            drag.index,
            along(drag.dir, position) - drag.from,
            available,
            min,
        );
        drag.shown = if snap {
            let (grid_start, grid_length) = if row {
                (drag.area.x, drag.area.width)
            } else {
                (drag.area.y, drag.area.height)
            };
            let on_grid = snap_sizes(
                &moved,
                &drag.before,
                SplitAxis {
                    start,
                    length,
                    separator: metrics.separator,
                },
                GridAxis {
                    start: grid_start,
                    length: grid_length,
                    steps: GRID_STEPS,
                },
            );
            // A grid line that would leave a panel too small is not taken.
            let fits = on_grid
                .iter()
                .all(|size| size / 100.0 * available >= min.min(available / 100.0) - 0.5);
            let neighbours_fit = [drag.index, drag.index + 1]
                .iter()
                .all(|at| on_grid[*at] / 100.0 * available >= min - 0.5);
            if fits && neighbours_fit { on_grid } else { moved }
        } else {
            moved
        };
        cx.notify();
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        if drag.shown != drag.before {
            self.dispatch(
                LayoutAction::SplitResize {
                    split_id: drag.split_id,
                    sizes: drag.shown,
                },
                cx,
            );
        }
        cx.notify();
    }

    // ---------- building what is drawn ----------

    /// The layout as it is shown now: the zoomed tile alone, or the saved one with the sizes of a
    /// separator that is being dragged.
    fn shown_layout(&self, cx: &App) -> Option<LayoutNode> {
        let layout = self.window_state(cx)?.layout.clone()?;
        if let Some(zoomed) = &self.zoomed {
            return Some(tile(zoomed.clone()));
        }
        match &self.drag {
            Some(drag) => set_split_sizes(Some(&layout), &drag.split_id, &drag.shown).or(Some(layout)),
            None => Some(layout),
        }
    }

    /// The elements of the layout in an area, each with where it goes.
    fn build_layout(&mut self, area: Rect, window: &mut Window, cx: &mut Context<Self>) -> Vec<(Rect, AnyElement)> {
        let layout = self.shown_layout(cx);
        let placement = place(layout.as_ref(), area, &Metrics::default());
        let mut elements = Vec::new();
        let state_layout = self.window_state(cx).and_then(|window| window.layout.clone());
        for group in &placement.groups {
            let Some(LayoutNode::Group(node)) = find_node(state_layout.as_ref(), &group.id) else {
                continue;
            };
            let node = node.clone();
            elements.push((group.rect, self.group_frame(&node, cx)));
        }
        for placed in &placement.tiles {
            let Some(view) = self.controller.read(cx).session_view(&placed.session_id, cx) else {
                continue;
            };
            elements.push((placed.rect, self.tile(&view, placed.group.as_deref(), window, cx)));
        }
        if self.zoomed.is_none() {
            for separator in &placement.separators {
                let (split_id, index) = (separator.split_id.clone(), separator.index);
                let dragged = self
                    .drag
                    .as_ref()
                    .is_some_and(|drag| drag.split_id == split_id && drag.index == index);
                let handle = div()
                    .id(SharedString::from(format!("separator-{split_id}-{index}")))
                    .size_full()
                    .rounded(px(2.0))
                    .hover(|style| style.bg(rgb(theme::BORDER_STRONG)))
                    .when(dragged, |handle| handle.bg(rgb(theme::BORDER_STRONG)))
                    .map(|handle| {
                        if separator.dir == SplitDir::Row {
                            handle.cursor_col_resize()
                        } else {
                            handle.cursor_row_resize()
                        }
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.start_drag(&split_id, index, event.position, area, cx);
                            cx.stop_propagation();
                        }),
                    );
                elements.push((separator.rect, handle.into_any_element()));
            }
        }
        self.placement = placement;
        self.area = area;
        elements
    }

    /// The field a name is edited in, in a tile's or a group's bar.
    fn name_field(&self, renaming: &Renaming, cx: &mut Context<Self>) -> AnyElement {
        div()
            .w(px(180.0))
            .flex_none()
            // Clicks and keys here belong to the field, not to what is around it.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.finish_rename(false, cx);
                }
            }))
            .child(
                Input::new(&renaming.input)
                    .small()
                    .aria_label(self.text("session.rename", cx)),
            )
            .into_any_element()
    }

    /// Six dots that say: this bar is what you drag by.
    fn grip(&self) -> Div {
        div()
            .flex_none()
            .flex()
            .opacity(0.6)
            .child(icon(Icon::Grip).text_color(rgb(theme::MUTED)))
    }

    /// A group's coloured frame with its bar: collapse, colour, name, how many tiles, options.
    fn group_frame(&self, node: &GroupNode, cx: &mut Context<Self>) -> AnyElement {
        let id = node.id.clone();
        let color = theme::parse_color(&node.color);
        let count = leaves(Some(&node.child)).len();
        let target = RenameTarget::Group(id.clone());
        let name = match self.renaming.as_ref().filter(|renaming| renaming.target == target) {
            Some(renaming) => self.name_field(renaming, cx),
            None => {
                let hint = self.text("group.renameHint", cx);
                let id = id.clone();
                div()
                    .id("name")
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_weight(FontWeight::SEMIBOLD)
                    .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            this.start_group_rename(id.clone(), window, cx);
                        }
                    }))
                    .child(node.name.clone())
                    .into_any_element()
            }
        };
        let color_hint = self.text("group.color", cx);
        let drag_hint = self.text("group.dragHint", cx);
        let header = div()
            .id("group-bar")
            .tooltip(move |window, cx| Tooltip::new(drag_hint.clone()).build(window, cx))
            .h(px(28.0))
            .px(px(4.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener({
                    let id = id.clone();
                    move |this, event: &MouseDownEvent, _, cx| {
                        this.press_node(id.clone(), DragKind::Group, event.position, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    let id = id.clone();
                    move |this, event: &MouseDownEvent, window, cx| {
                        let entries = this.group_menu(&id, false, cx);
                        this.show_menu(entries, event.position, window, cx);
                    }
                }),
            )
            .child(
                self.icon_button("collapse", Icon::Collapse, self.text("group.collapse", cx), cx, {
                    let id = id.clone();
                    move |this, _, cx| this.dispatch(LayoutAction::GroupCollapse { group_id: id.clone() }, cx)
                }),
            )
            .child(self.grip())
            .child(
                div()
                    .id("color")
                    .role(Role::Button)
                    .aria_label(color_hint.clone())
                    .size(px(12.0))
                    .flex_none()
                    .rounded_full()
                    .bg(color)
                    .cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(color_hint.clone()).build(window, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener({
                        let id = id.clone();
                        move |this, _, window, cx| {
                            let entries = this.group_menu(&id, true, cx);
                            this.show_menu(entries, window.mouse_position(), window, cx);
                        }
                    })),
            )
            .child(name)
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(theme::MUTED))
                    .text_size(px(12.0))
                    .child(count.to_string()),
            )
            .child(div().flex_1())
            .child(
                self.icon_button("options", Icon::More, self.text("group.options", cx), cx, {
                    let id = id.clone();
                    move |this, window, cx| {
                        let entries = this.group_menu(&id, false, cx);
                        this.show_menu(entries, window.mouse_position(), window, cx);
                    }
                }),
            );
        div()
            .id(SharedString::from(format!("group-{id}")))
            .role(Role::Group)
            .aria_label(node.name.clone())
            .size_full()
            .rounded(px(8.0))
            .border_2()
            .border_color(color)
            .bg(color.opacity(0.07))
            .when(self.dragged() == Some(id.as_str()), |frame| frame.opacity(0.5))
            .child(header)
            .into_any_element()
    }

    fn icon_button(
        &self,
        id: impl Into<ElementId>,
        glyph: Icon,
        hint: String,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        const BUTTON: &str = "icon-button";
        div()
            .id(id)
            .group(BUTTON)
            .role(Role::Button)
            .aria_label(hint.clone())
            .size(px(22.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::SURFACE_2)))
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            // The header's own mouse handling (focus, later dragging) is not for its buttons.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .child(
                icon(glyph)
                    .text_color(rgb(theme::MUTED))
                    .group_hover(BUTTON, |style| style.text_color(rgb(theme::TEXT))),
            )
    }

    /// A button of the toolbar: its icon and label; `active` (the list shown, a workspace's
    /// window) draws its frame in the accent colour.
    fn toolbar_button(
        &self,
        id: &'static str,
        glyph: Icon,
        label: String,
        active: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .flex()
            .items_center()
            .gap(px(6.0))
            .px(px(10.0))
            .py(px(3.0))
            .rounded(px(theme::RADIUS))
            .border_1()
            .bg(rgb(theme::SURFACE_2))
            .border_color(rgb(if active { theme::ACCENT } else { theme::BORDER_STRONG }))
            .hover(|style| style.border_color(rgb(theme::MUTED)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .child(icon(glyph).text_color(rgb(theme::TEXT)))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label),
            )
    }

    fn button(
        &self,
        id: impl Into<ElementId>,
        label: String,
        primary: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .px(px(12.0))
            .py(px(5.0))
            .rounded(px(theme::RADIUS))
            .border_1()
            .cursor_pointer()
            .map(|button| {
                if primary {
                    button
                        .bg(rgb(theme::ACCENT))
                        .border_color(rgb(theme::ACCENT))
                        .text_color(rgb(theme::ACCENT_TEXT))
                        .font_weight(FontWeight::SEMIBOLD)
                } else {
                    button
                        .bg(rgb(theme::SURFACE_2))
                        .border_color(rgb(theme::BORDER_STRONG))
                        .hover(|style| style.border_color(rgb(theme::MUTED)))
                }
            })
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .child(label)
    }

    fn status_dot(&self, status: SessionStatus, cx: &App) -> Stateful<Div> {
        let key = format!("status.{}", crate::sessions::status_name(status));
        let hint = self.text(&key, cx);
        let dot = div().id("status").size(px(8.0)).flex_none().rounded_full();
        let dot = if status == SessionStatus::Ended {
            dot.border_1().border_color(rgb(theme::MUTED))
        } else {
            dot.bg(rgb(theme::status_color(status)))
        };
        dot.tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
    }

    /// A session's tile: its header, its terminal and, without a process, the card saying why.
    fn tile(
        &mut self,
        view: &SessionView,
        group: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = view.id.clone();
        // Dragged itself, or with its group.
        let dragged = self
            .dragged()
            .is_some_and(|key| key == tile_key(&id) || Some(key) == group);
        let terminal = self.views.get(&id).cloned();
        let focused = terminal
            .as_ref()
            .is_some_and(|terminal| terminal.read(cx).focus.contains_focused(window, cx));
        let zoomed = self.zoomed.as_deref() == Some(id.as_str());
        let running = is_running(view.status);

        let drag_hint = self.text("tile.dragHint", cx);
        let header = div()
            .id("tile-bar")
            .tooltip(move |window, cx| Tooltip::new(drag_hint.clone()).build(window, cx))
            .h(px(theme::TILE_HEADER))
            .flex_none()
            .px(px(4.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .bg(rgb(if focused { theme::SURFACE_2 } else { theme::SURFACE }))
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            // The bar is what a tile is dragged by, and where its menu is.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener({
                    let id = id.clone();
                    move |this, event: &MouseDownEvent, _, cx| {
                        this.press_node(tile_key(&id), DragKind::Tile, event.position, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    let id = id.clone();
                    move |this, event: &MouseDownEvent, window, cx| {
                        let entries = this.tile_menu(&id, cx);
                        this.show_menu(entries, event.position, window, cx);
                    }
                }),
            )
            .child(
                self.icon_button("collapse", Icon::Collapse, self.text("tile.collapse", cx), cx, {
                    let id = id.clone();
                    move |this, _, cx| this.dispatch(LayoutAction::TileCollapse { session_id: id.clone() }, cx)
                }),
            )
            .child(self.grip())
            .child(self.status_dot(view.status, cx))
            .child(
                match self
                    .renaming
                    .as_ref()
                    .filter(|renaming| renaming.target == RenameTarget::Session(id.clone()))
                {
                    Some(renaming) => self.name_field(renaming, cx),
                    None => {
                        let hint = self.text("session.renameHint", cx);
                        let id = id.clone();
                        div()
                            .id("label")
                            .flex_shrink_0()
                            .max_w(relative(0.4))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_weight(FontWeight::SEMIBOLD)
                            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                if event.click_count() == 2 {
                                    this.start_rename(id.clone(), window, cx);
                                }
                            }))
                            .child(view.label.clone())
                            .into_any_element()
                    }
                },
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .text_color(rgb(theme::MUTED))
                    .text_size(px(12.0))
                    .child(view.cwd_label.clone()),
            )
            .child(self.icon_button(
                "zoom",
                if zoomed { Icon::Unzoom } else { Icon::Zoom },
                self.text(if zoomed { "tile.unzoom" } else { "tile.zoom" }, cx),
                cx,
                {
                    let id = id.clone();
                    move |this, _, cx| this.toggle_zoom(&id, cx)
                },
            ))
            .child(self.icon_button("end", Icon::Close, self.text("tile.end", cx), cx, {
                let id = id.clone();
                move |this, _, cx| {
                    this.controller
                        .update(cx, |controller, cx| controller.end_session(&id, cx))
                }
            }));

        let mut body = div().relative().flex_1().min_h_0();
        if let Some(terminal) = terminal {
            body = body.child(
                div()
                    .absolute()
                    .top(px(4.0))
                    .right(px(2.0))
                    .bottom(px(2.0))
                    .left(px(6.0))
                    .child(terminal),
            );
        }
        if !running {
            body = body.child(self.overlay(view, cx));
        }
        if let Some(find) = self.find.as_ref().filter(|find| find.session_id == id) {
            body = body.child(self.find_bar(find, cx));
        }
        // Files dropped onto a running session are typed in as their paths.
        if running {
            body = body
                .on_drag_move(cx.listener({
                    let id = id.clone();
                    move |this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                        this.files_hover(&id, event.bounds.contains(&event.event.position), cx);
                    }
                }))
                .on_drop(cx.listener({
                    let id = id.clone();
                    move |this, paths: &ExternalPaths, _, cx| this.drop_files(&id, paths.paths(), cx)
                }));
            if self.files_over.as_deref() == Some(id.as_str()) {
                body = body.child(
                    div()
                        .absolute()
                        .inset(px(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(theme::RADIUS))
                        .border_2()
                        .border_dashed()
                        .border_color(rgb(theme::ACCENT))
                        .bg(rgb(theme::TERMINAL).opacity(0.85))
                        .child(self.text("tile.dropFiles", cx)),
                );
            }
        }

        div()
            .id(SharedString::from(format!("tile-{id}")))
            .role(Role::Group)
            .aria_label(view.label.clone())
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(dragged, |tile| tile.opacity(0.5))
            .rounded(px(theme::RADIUS))
            .border_1()
            .border_color(rgb(if focused { theme::ACCENT } else { theme::BORDER }))
            .bg(rgb(theme::TERMINAL))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.focus_next = Some(id.clone());
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|this, event, _, cx| this.on_wheel(event, cx)))
            .child(header)
            .child(body)
            .into_any_element()
    }

    /// The card over a session without a process: why, and what can be done about it.
    fn overlay(&self, view: &SessionView, cx: &mut Context<Self>) -> Div {
        let message = match view.error {
            Some(error) => self.text(&format!("tile.error.{}", error.key()), cx),
            None => self.text("tile.ended", cx),
        };
        let mut buttons = div().flex().flex_wrap().justify_center().gap(px(8.0));
        let id = view.id.clone();
        if !matches!(
            view.error,
            Some(SessionError::TranscriptMissing | SessionError::FolderMissing)
        ) {
            let label = if view.error == Some(SessionError::RunningElsewhere) {
                "takeover.confirm"
            } else {
                "tile.resume"
            };
            buttons = buttons.child(self.button("resume", self.text(label, cx), true, cx, {
                let id = id.clone();
                move |this, _, cx| {
                    this.controller
                        .update(cx, |controller, cx| controller.restart_session(&id, false, cx))
                }
            }));
        }
        // A fresh start is for a session whose history is the trouble.
        let fresh = view.error.is_some_and(|error| {
            !matches!(
                error,
                SessionError::FolderMissing | SessionError::HostCrashed | SessionError::RunningElsewhere
            )
        });
        if fresh {
            buttons = buttons.child(self.button("fresh", self.text("tile.startFresh", cx), false, cx, {
                let id = id.clone();
                move |this, _, cx| {
                    this.controller
                        .update(cx, |controller, cx| controller.restart_session(&id, true, cx))
                }
            }));
        }
        buttons = buttons.child(self.button("close", self.text("tile.close", cx), false, cx, {
            move |this, _, cx| {
                this.controller
                    .update(cx, |controller, cx| controller.end_session(&id, cx))
            }
        }));
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.0))
            .bg(rgb(theme::TERMINAL).opacity(0.78))
            .child(
                div()
                    .max_w(px(420.0))
                    .px(px(20.0))
                    .py(px(16.0))
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .bg(rgb(theme::SURFACE))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .id("message")
                            .role(Role::Label)
                            .aria_value(message.clone())
                            .text_center()
                            .child(message),
                    )
                    .child(buttons),
            )
    }

    /// The bar at the top: the session list (which opens below it) and a new session at the left;
    /// settings and about at the right.
    fn toolbar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let locale = self.locale(cx);
        let new_session = self.text("toolbar.newSession", cx);
        let hint = format!("{new_session} ({})", keys::label(locale, "T", true));
        let new_window = self.text("toolbar.newWindow", cx);
        let window_hint = format!("{new_window} ({})", keys::label(locale, "N", true));
        let settings = format!(
            "{} ({})",
            self.text("settings.title", cx),
            keys::label(locale, ",", false)
        );
        div()
            .h(px(theme::TOOLBAR))
            .flex_none()
            .px(px(8.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .bg(rgb(theme::SURFACE))
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child({
                let open = self.sidebar_open(cx);
                let hint = format!(
                    "{} ({})",
                    self.text("toolbar.sessions", cx),
                    keys::label(locale, "L", true)
                );
                let dot = self.new_found(cx);
                let dot_hint = self.text("list.newFound", cx);
                self.toolbar_button(
                    "sessions",
                    Icon::List,
                    self.text("toolbar.sessions", cx),
                    open,
                    cx,
                    |this, window, cx| {
                        this.toggle_sidebar(window, cx);
                    },
                )
                .tooltip(move |window, cx| {
                    let text = if dot {
                        format!("{hint}\n{dot_hint}")
                    } else {
                        hint.clone()
                    };
                    Tooltip::new(text).build(window, cx)
                })
                // Something new turned up in the hidden list: a dot after the label, ringed in the
                // bar's colour.
                .when(dot, |button| {
                    button.child(
                        div()
                            .size(px(11.0))
                            .m(px(-2.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(rgb(theme::SURFACE))
                            .child(div().size(px(7.0)).rounded_full().bg(rgb(theme::ACCENT))),
                    )
                })
            })
            .child(
                self.toolbar_button("new-session", Icon::Plus, new_session, false, cx, |this, window, cx| {
                    this.open_new_session(window, cx);
                })
                .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx)),
            )
            .child(
                self.toolbar_button("new-window", Icon::Window, new_window, false, cx, |this, _, cx| {
                    this.new_window(cx);
                })
                .tooltip(move |window, cx| Tooltip::new(window_hint.clone()).build(window, cx)),
            )
            .child({
                let current = {
                    let controller = self.controller.read(cx);
                    self.window_state(cx)
                        .and_then(|window| controller.workspace_of(window))
                        .map(|workspace| workspace.name.clone())
                };
                let label = current.clone().unwrap_or_else(|| self.text("toolbar.workspaces", cx));
                let hint = match &current {
                    Some(name) => format!("{}: {name}", self.text("toolbar.workspaces", cx)),
                    None => self.text("toolbar.workspaces", cx),
                };
                // The menu opens below the button, where it was clicked.
                self.toolbar_button("workspaces", Icon::Layers, label, current.is_some(), cx, |_, _, _| {})
                    .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                        let entries = this.workspace_menu(cx);
                        let at = point(event.position().x, px(theme::TOOLBAR - 4.0));
                        this.show_menu(entries, at, window, cx);
                    }))
                    .max_w(px(220.0))
                    .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            })
            .child({
                let label = self.text("projects.label", cx);
                let hint = format!("{label} ({})", keys::label(locale, "P", true));
                let open = self.projects_open();
                self.toolbar_button("projects", Icon::Cards, label, open, cx, |this, window, cx| {
                    this.toggle_projects(window, cx);
                })
                .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            })
            .child(div().flex_1())
            .when(window.is_fullscreen(), |bar| {
                let hint = format!("{} (F11)", self.text("fullscreen.exit", cx));
                bar.child(
                    self.icon_button("exit-fullscreen", Icon::ExitFullscreen, hint, cx, |_, window, _| {
                        window.toggle_fullscreen()
                    }),
                )
            })
            .child(
                self.icon_button("settings", Icon::Gear, settings, cx, |this, window, cx| {
                    this.open_settings(window, cx);
                })
                .size(px(28.0)),
            )
            .child(
                self.icon_button(
                    "about",
                    Icon::Info,
                    self.text("about.title", cx),
                    cx,
                    |this, window, cx| this.open_about(window, cx),
                )
                .size(px(28.0)),
            )
    }

    /// The window's title (and so its taskbar button) says how many of its sessions need the
    /// user.
    pub fn title(&self, cx: &App) -> String {
        let controller = self.controller.read(cx);
        let sessions = controller.sessions().read(cx);
        let waiting = self.window_state(cx).map_or(0, |window| {
            let mut ids = leaves(window.layout.as_ref());
            for entry in &window.dock {
                match entry {
                    DockEntry::Tile { session_id, .. } => ids.push(session_id.clone()),
                    DockEntry::Group { node, .. } => ids.extend(leaves(Some(&node.child))),
                }
            }
            ids.iter()
                .filter(|id| sessions.status(id) == Some(SessionStatus::Waiting))
                .count()
        });
        let locale = controller.locale();
        match waiting {
            0 => "reframe".to_owned(),
            1 => t(locale, "title.waitingOne", &[]).unwrap_or_default(),
            n => t(locale, "title.waiting", &[("n", &n.to_string())]).unwrap_or_default(),
        }
    }

    /// Collapsed tiles and groups, upright at the left of the layout; a click puts them back
    /// where they were.
    fn dock(&self, entries: &[DockEntry], window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        // What a collapsed group shows: the status that most needs attention among its sessions.
        const URGENCY: [SessionStatus; 6] = [
            SessionStatus::Waiting,
            SessionStatus::Error,
            SessionStatus::Busy,
            SessionStatus::Starting,
            SessionStatus::Idle,
            SessionStatus::Ended,
        ];
        let locale = self.locale(cx);
        let mut strip = div()
            .id("dock")
            .role(Role::Navigation)
            .aria_label(self.text("dock.label", cx))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .w(px(34.0))
            .px(px(4.0))
            .py(px(6.0))
            .overflow_y_scroll()
            .border_r_1()
            .border_color(rgb(theme::BORDER))
            .bg(rgb(theme::SURFACE));
        let chip = |id: String| {
            div()
                .id(SharedString::from(format!("dock-{id}")))
                .flex_none()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0))
                .py(px(8.0))
                .rounded(px(theme::RADIUS))
                .border_1()
                .border_color(rgb(theme::BORDER))
                .bg(rgb(theme::SURFACE_2))
                .text_size(px(11.0))
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(theme::BORDER_STRONG)))
        };
        let mut label = |text: &str| vertical_label(text, rgb(theme::TEXT).into(), window);
        for entry in entries {
            match entry {
                DockEntry::Tile { session_id, .. } => {
                    let Some(view) = self.controller.read(cx).session_view(session_id, cx) else {
                        continue;
                    };
                    let hint = t(locale, "dock.expand", &[("label", &view.label)]).unwrap_or_default();
                    let id = session_id.clone();
                    strip = strip.child(
                        chip(tile_key(session_id))
                            .role(Role::Button)
                            .aria_label(hint.clone())
                            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dispatch(LayoutAction::TileExpand { session_id: id.clone() }, cx);
                            }))
                            .child(self.status_dot(view.status, cx))
                            .child(label(&view.label)),
                    );
                }
                DockEntry::Group { node, .. } => {
                    let statuses: Vec<SessionStatus> = leaves(Some(&node.child))
                        .iter()
                        .map(|id| {
                            self.controller
                                .read(cx)
                                .session_view(id, cx)
                                .map_or(SessionStatus::Ended, |view| view.status)
                        })
                        .collect();
                    let status = URGENCY
                        .into_iter()
                        .find(|status| statuses.contains(status))
                        .unwrap_or(SessionStatus::Ended);
                    let count = statuses.len().to_string();
                    let hint =
                        t(locale, "dock.expandGroup", &[("label", &node.name), ("count", &count)]).unwrap_or_default();
                    let id = node.id.clone();
                    strip = strip.child(
                        chip(node.id.clone())
                            .role(Role::Button)
                            .aria_label(hint.clone())
                            .border_color(theme::parse_color(&node.color))
                            .border_l_3()
                            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dispatch(LayoutAction::GroupExpand { group_id: id.clone() }, cx);
                            }))
                            .child(self.status_dot(status, cx))
                            .child(label(&node.name))
                            .child(div().text_color(rgb(theme::MUTED)).text_size(px(11.0)).child(count)),
                    );
                }
            }
        }
        strip
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Behind the Projects view no tile takes the keyboard: what is typed would go to a
        // terminal nobody sees.
        if !self.projects_open()
            && let Some(view) = self.focus_next.take().and_then(|id| self.views.get(&id))
        {
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
        }
        let (empty, dock) = match self.window_state(cx) {
            Some(state) => (state.layout.is_none(), state.dock.clone()),
            None => (true, Vec::new()),
        };
        window.set_window_title(&self.title(cx));
        self.scale = window.scale_factor();
        // "Press F11 to exit full screen", for a moment whenever the window goes full screen.
        let fullscreen = window.is_fullscreen();
        if fullscreen && !self.was_fullscreen {
            self.fullscreen_hint = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(FULLSCREEN_HINT).await;
                let _ = this.update(cx, |this, cx| {
                    this.fullscreen_hint = None;
                    cx.notify();
                });
            }));
        } else if !fullscreen {
            self.fullscreen_hint = None;
        }
        self.was_fullscreen = fullscreen;
        self.drawn += 1;
        if self.terminal_question.is_some()
            && !window.has_active_dialog(cx)
            && let Some((.., answer)) = self.terminal_question.take()
        {
            let _ = answer.send(None);
        }
        // Files that were dragged over a tile left the window again.
        if self.files_over.is_some() && !cx.has_active_drag() {
            self.files_over = None;
        }
        if let Some(id) = &self.focus_next {
            self.last_active = Some(id.clone());
        }
        if let Some(active) = self.active_tile(window, cx) {
            self.last_active = Some(active);
        } else if self.projects_open() {
            if !window.has_active_dialog(cx) && (window.focused(cx).is_none() || self.focus.is_focused(window)) {
                self.focus_projects(window, cx);
            }
        } else if !window.has_active_dialog(cx) && (window.focused(cx).is_none() || self.focus.is_focused(window)) {
            // Nothing has the keyboard (a dialog closed, a tile went): the tile that had it last
            // gets it, else the window itself, so that the shortcuts still arrive.
            match self.last_active.as_ref().and_then(|id| self.views.get(id)) {
                Some(view) if self.focus_next.is_none() => {
                    let focus = view.read(cx).focus.clone();
                    window.focus(&focus, cx);
                }
                // Only when it is not there already: taking the focus draws the window again.
                _ if !self.focus.is_focused(window) => window.focus(&self.focus, cx),
                _ => {}
            }
        }
        let root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::BG))
            .text_color(rgb(theme::TEXT))
            .font_family(theme::ui_font())
            .text_size(px(13.0))
            .line_height(relative(theme::LINE_HEIGHT))
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::on_key))
            .child(self.toolbar(window, cx));
        if self.projects_open() {
            let sidebar = if self.sidebar_open(cx) { sidebar::WIDTH } else { 0.0 };
            let width = f32::from(window.viewport_size().width) - sidebar;
            let view = self.projects_area(width, window, cx);
            let body = div()
                .flex_1()
                .min_h_0()
                .flex()
                .when(sidebar > 0.0, |body| body.child(self.sidebar(window, cx)))
                .child(view);
            // Rows of the session list can be dragged from here too: that brings the layout back.
            let shell = cx.entity();
            let follow = gpui_kit::canvas(
                |_, _, _| (),
                move |_, (), window, cx| follow_node_drag(&shell, window, cx),
            )
            .absolute()
            .size_0();
            return self.overlays(root.child(body).child(follow), window, cx);
        }
        // The layout element is there without tiles too: it says where the area is, which takes
        // a tile dropped into an empty window.
        let mut area = div()
            .relative()
            .flex_1()
            .min_h_0()
            .h_full()
            .p(px(theme::LAYOUT_PADDING))
            .child(LayoutElement { shell: cx.entity() });
        if empty {
            area = area.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .child(div().text_size(px(18.0)).child(self.text("empty.title", cx)))
                    .child(div().text_color(rgb(theme::MUTED)).child(self.text("empty.hint", cx)))
                    .child(div().mt(px(10.0)).child(self.button(
                        "empty-new-session",
                        self.text("toolbar.newSession", cx),
                        true,
                        cx,
                        |this, window, cx| this.open_new_session(window, cx),
                    ))),
            );
        }
        let mut body = div().flex_1().min_h_0().flex();
        if self.sidebar_open(cx) {
            body = body.child(self.sidebar(window, cx));
        }
        if !dock.is_empty() {
            body = body.child(self.dock(&dock, window, cx));
        }
        self.overlays(root.child(body.child(area.min_w_0())), window, cx)
    }
}

impl Shell {
    /// Over the window's content: the full screen hint, where a drop would go, what is being
    /// dragged, and an open menu.
    fn overlays(&mut self, mut root: Div, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        #[cfg(not(target_os = "linux"))]
        let _ = window;
        if self.fullscreen_hint.is_some() {
            let message = self.text("fullscreen.hint", cx);
            let hint = div()
                .id("fullscreen-hint")
                .role(Role::Label)
                .aria_value(message.clone())
                .px(px(16.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(rgb(theme::BORDER_STRONG))
                .bg(rgb(theme::SURFACE_2))
                .shadow_lg()
                .child(message)
                .with_animation("fullscreen-hint", Animation::new(FULLSCREEN_HINT), |hint, delta| {
                    // In over the first tenth, out over the last fifth.
                    let shown = if delta < 0.1 {
                        delta / 0.1
                    } else if delta > 0.8 {
                        (1.0 - delta) / 0.2
                    } else {
                        1.0
                    };
                    hint.opacity(shown).mt(px(-8.0 * (1.0 - shown)))
                });
            root = root.child(
                div()
                    .absolute()
                    .top(px(14.0))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(hint),
            );
        }
        // Over everything: where a drop would go, what is being dragged, and an open menu.
        if let Some(rect) = self.drop_preview {
            root = root.child(
                div()
                    .absolute()
                    .left(px(rect.x as f32))
                    .top(px(rect.y as f32))
                    .w(px(rect.width as f32))
                    .h(px(rect.height as f32))
                    .rounded(px(theme::RADIUS))
                    .border_2()
                    .border_color(rgb(theme::ACCENT))
                    .bg(rgb(theme::ACCENT).opacity(0.22)),
            );
        }
        if let Some(drag) = self.node_drag.as_ref().filter(|drag| drag.started) {
            root = root.child(
                div()
                    .absolute()
                    .left(drag.at.x + px(14.0))
                    .top(drag.at.y + px(16.0))
                    .max_w(px(240.0))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(rgb(theme::ACCENT))
                    .bg(rgb(theme::SURFACE_2))
                    .shadow_md()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(drag.label.clone()),
            );
        }
        // A menu drawn in the window (Linux) closes itself when the pointer goes down elsewhere.
        #[cfg(not(windows))]
        let drawn = self.menu.as_ref().and_then(|menu| menu.drawn.as_ref());
        #[cfg(windows)]
        let drawn: Option<()> = None;
        #[cfg(not(windows))]
        if let Some((view, position, _)) = drawn {
            root = root.child(
                deferred(
                    anchored()
                        .position(*position)
                        .snap_to_window_with_margin(px(8.0))
                        .child(view.clone()),
                )
                .with_priority(1),
            );
        }
        if self.menu.is_some() && drawn.is_none() {
            root = root.capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                this.menu = None;
                cx.notify();
            }));
        }
        #[cfg(target_os = "linux")]
        let root = client_frame(root.into_any_element(), self.title(cx), cx.weak_entity(), window);
        root.into_any_element()
    }
}

/// The frame a Linux desktop leaves to the app (GNOME, WSLg: client-side decorations): a title
/// bar with the window's title and its buttons, and edges to resize it by. Where the desktop
/// draws the frame itself, only the content.
#[cfg(target_os = "linux")]
fn client_frame(content: AnyElement, title: String, shell: WeakEntity<Shell>, window: &Window) -> AnyElement {
    use gpui_kit::component::{TitleBar, window_border};
    let drawn_here = matches!(window.window_decorations(), Decorations::Client { .. });
    let title_bar = TitleBar::new()
        .bg(rgb(theme::SURFACE))
        .border_color(rgb(theme::BORDER))
        // Closing asks reframe first, as the system's close button does.
        .on_close_window(move |_, window, cx| {
            let _ = shell.update(cx, |shell, cx| shell.request_close(window, cx));
        })
        .child(
            div()
                .text_size(px(13.0))
                .text_color(rgb(theme::TEXT))
                .font_family(theme::ui_font())
                .child(title),
        );
    window_border()
        .child(
            div()
                .size_full()
                .flex()
                .flex_col()
                .bg(rgb(theme::BG))
                .when(drawn_here, |frame| frame.child(title_bar))
                .child(div().flex_1().min_h_0().child(content)),
        )
        .into_any_element()
}

/// How long the full screen hint is shown.
const FULLSCREEN_HINT: std::time::Duration = std::time::Duration::from_millis(3500);

/// A label turned to read from the bottom up, as the Electron version's collapsed tiles had it
/// (`writing-mode: vertical-rl`, turned around), at most 160 pixels long with an ellipsis. GPUI
/// turns no text, but it paints SVGs turned and draws the text in them: the label is an SVG
/// painted as a mask in `color`.
fn vertical_label(text: &str, color: Hsla, window: &mut Window) -> impl IntoElement + use<> {
    const SIZE: f32 = 12.0;
    const MAX: f32 = 160.0;
    const BREADTH: f32 = 16.0;
    // Where the line's baseline is across the label: ascenders go left of it, descenders right.
    const BASELINE: f32 = 12.0;
    // What draws the SVG looks fonts up by the names in their files, which has none for macOS's
    // system font under the name AppKit gives it.
    let family = if cfg!(target_os = "macos") {
        "Helvetica Neue"
    } else {
        theme::ui_font()
    };
    let measure = |text: &str, window: &mut Window| {
        let run = TextRun {
            len: text.len(),
            font: font(family),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        f32::from(
            window
                .text_system()
                .shape_line(SharedString::from(text.to_owned()), px(SIZE), &[run], None)
                .width,
        )
    };
    let mut shown = text.to_owned();
    let mut length = measure(&shown, window);
    if length > MAX {
        let chars: Vec<char> = text.chars().collect();
        let (mut fits, mut too_long) = (0, chars.len());
        while too_long - fits > 1 {
            let middle = (fits + too_long) / 2;
            let candidate: String = chars[..middle].iter().collect::<String>() + "…";
            if measure(&candidate, window) <= MAX {
                fits = middle;
            } else {
                too_long = middle;
            }
        }
        shown = chars[..fits].iter().collect::<String>() + "…";
        length = measure(&shown, window);
    }
    let length = length.ceil() + 1.0;
    let escaped = shown
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{BREADTH}" height="{length}" viewBox="0 0 {BREADTH} {length}"><text transform="translate({BASELINE} {length}) rotate(-90)" font-family="{}" font-size="{SIZE}" fill="white">{escaped}</text></svg>"#,
        family
    );
    // The atlas keeps the drawn label under this key.
    let key = SharedString::from(format!("reframe/vertical-label/{svg}"));
    let data: std::sync::Arc<[u8]> = svg.into_bytes().into();
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            let _ = window.paint_svg(bounds, key, Some(&data), TransformationMatrix::unit(), color, cx);
        },
    )
    .flex_none()
    .w(px(BREADTH))
    .h(px(length))
}

/// Draws the layout: asks the shell for the tiles, frames and separators and puts each where
/// the geometry says.
struct LayoutElement {
    shell: Entity<Shell>,
}

impl IntoElement for LayoutElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for LayoutElement {
    type RequestLayoutState = ();
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let area = to_rect(bounds);
        let built = self.shell.update(cx, |shell, cx| shell.build_layout(area, window, cx));
        let mut elements = Vec::with_capacity(built.len());
        for (rect, mut element) in built {
            let origin = point(px(rect.x as f32), px(rect.y as f32));
            let space = size(
                AvailableSpace::Definite(px(rect.width as f32)),
                AvailableSpace::Definite(px(rect.height as f32)),
            );
            element.prepaint_as_root(origin, space, window, cx);
            elements.push(element);
        }
        elements
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        elements: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for element in elements {
            element.paint(window, cx);
        }
        follow_node_drag(&self.shell, window, cx);
        // While a separator is held, the pointer is followed wherever it goes in the window.
        if self.shell.read(cx).drag.is_some() {
            let shell = self.shell.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    shell.update(cx, |shell, cx| {
                        if event.pressed_button == Some(MouseButton::Left) {
                            shell.drag_to(event.position, event.modifiers.alt, cx);
                        } else {
                            // Released outside the window.
                            shell.end_drag(cx);
                        }
                    });
                    cx.stop_propagation();
                }
            });
            let shell = self.shell.clone();
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    shell.update(cx, |shell, cx| shell.end_drag(cx));
                    cx.stop_propagation();
                }
            });
        }
    }
}

/// While a tile's or group's bar, or a row of the session list, is held, the pointer is followed
/// wherever it goes, also out of the window. A press that never moves stays a click for whatever
/// is under it. Called while painting, by what is shown: the layout or the Projects view.
fn follow_node_drag(shell: &Entity<Shell>, window: &mut Window, cx: &mut App) {
    if shell.read(cx).node_drag.is_some() {
        let held = shell.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                let started = held.update(cx, |shell, cx| {
                    if event.pressed_button == Some(MouseButton::Left) {
                        shell.move_node_drag(event.position, window, cx);
                    } else {
                        // Released where the window did not hear of it.
                        shell.finish_node_drag(event.position, window, cx);
                    }
                    shell.dragged().is_some()
                });
                if started {
                    cx.stop_propagation();
                }
            }
        });
        let shell = shell.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                let started = shell.update(cx, |shell, cx| {
                    let started = shell.dragged().is_some();
                    shell.finish_node_drag(event.position, window, cx);
                    started
                });
                if started {
                    cx.stop_propagation();
                }
            }
        });
    }
}

/// Opens the window for one of the state's windows. `shown`: on screen, not kept in the tray.
pub fn open(controller: &Entity<Controller>, window_id: &str, shown: bool, cx: &mut App) {
    // On Linux a window in the tray has no window of GPUI's (see `Shell::put_away`): it opens
    // when it is shown. Without a tray it waits minimized. (Tests keep every window.)
    #[cfg(target_os = "linux")]
    let minimized = if !shown && !controller.read(cx).config().e2e {
        if platform::has_tray() {
            return;
        }
        true
    } else {
        false
    };
    // Where it was, if its top edge is still on a connected display; else only as big as it was.
    let saved = controller
        .read(cx)
        .state()
        .windows
        .iter()
        .find(|window| window.id == window_id)
        .and_then(|window| Some((window.bounds?, window.maximized, window.fullscreen == Some(true))));
    // The state keeps whole windows, frame and all, as 0.x did; GPUI places client areas.
    let frame = platform::window_frame();
    let size_of = |bounds: reframe_core::state::Bounds| size(px(bounds.width as f32), px(bounds.height as f32));
    #[cfg(target_os = "macos")]
    let mut display_id = None;
    let window_bounds = match saved {
        Some((saved, maximized, fullscreen)) => {
            let client = frame.client_of(saved);
            let title_bar = Bounds::new(
                point(px(saved.x as f32 + 40.0), px(saved.y as f32)),
                gpui_kit::size(px((saved.width as f32 - 80.0).max(1.0)), px(30.0)),
            );
            // GPUI places a window within a screen there, by its upper left corner and the size of
            // its content.
            #[cfg(target_os = "macos")]
            let (on_screen, client) = match platform::screen_at(title_bar) {
                Some((id, screen)) => {
                    display_id = Some(id);
                    let within = reframe_core::state::Bounds {
                        x: saved.x - f64::from(f32::from(screen.origin.x)),
                        y: saved.y - f64::from(f32::from(screen.origin.y)),
                        ..client
                    };
                    (true, within)
                }
                None => (false, client),
            };
            #[cfg(not(target_os = "macos"))]
            let on_screen = cx
                .displays()
                .iter()
                .any(|display| display.bounds().intersects(&title_bar));
            let bounds = if on_screen {
                Bounds::new(point(px(client.x as f32), px(client.y as f32)), size_of(client))
            } else {
                Bounds::centered(None, size_of(client), cx)
            };
            if fullscreen {
                WindowBounds::Fullscreen(bounds)
            } else if maximized {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            }
        }
        // 0.x's size for a window nothing is kept of, in the middle of the screen (no larger).
        None => {
            let (width, height) = DEFAULT_WINDOW_SIZE;
            let client = frame.client_of(reframe_core::state::Bounds {
                x: 0.0,
                y: 0.0,
                width,
                height,
            });
            let mut size = size_of(client);
            if let Some(display) = cx.primary_display() {
                size = size.min(&display.bounds().size);
            }
            WindowBounds::Windowed(Bounds::centered(None, size, cx))
        }
    };
    let options = WindowOptions {
        window_bounds: Some(window_bounds),
        #[cfg(target_os = "macos")]
        display_id,
        show: shown,
        // Driven by a test, a window does not take the keyboard from whoever is working.
        focus: shown && !controller.read(cx).config().e2e,
        // On Linux the desktop finds reframe's entry (its icon, its name) by this: 0.x's
        // `reframe.desktop` (`StartupWMClass=reframe`).
        app_id: cfg!(not(windows)).then(|| "reframe".to_owned()),
        ..WindowOptions::default()
    };
    let (controller, window_id) = (controller.clone(), window_id.to_owned());
    let opened = gpui_kit::open_window(options, cx, |window, cx| {
        window.set_window_title("reframe");
        let shell = cx.new(|cx| Shell::new(controller, window_id.clone(), shown, window, cx));
        // Closing asks reframe, which ends the sessions or puts the window away.
        window.on_window_should_close(cx, {
            let shell = shell.downgrade();
            move |window, cx| shell.update(cx, |shell, cx| shell.request_close(window, cx)).is_err()
        });
        cx.default_global::<Shells>().0.insert(window_id, shell.downgrade());
        #[cfg(target_os = "linux")]
        if minimized {
            window.minimize_window();
        }
        shell
    });
    if let Err(error) = opened {
        eprintln!("could not open a window: {error}");
    }
}
