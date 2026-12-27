//! The menu bar's menus on macOS (reframe's shortcuts are not theirs: see `keys`), and a click on
//! the Dock icon.

use gpui_kit::*;
use reframe_core::i18n::t;

use crate::app::{AppEvent, Controller};
use crate::platform::TrayEvent;
use crate::{tray, window};

actions!(
    reframe,
    [
        About,
        OpenSettings,
        Hide,
        HideOthers,
        ShowAll,
        Quit,
        NewSession,
        NewWindow,
        Minimize,
        CloseWindow
    ]
);

struct Reframe(Entity<Controller>);

impl Global for Reframe {}

/// Sets the menus up. Call once the windows are open.
pub fn start(controller: &Entity<Controller>, cx: &mut App) {
    cx.set_global(Reframe(controller.clone()));
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
    ]);
    // What the menu bar item has too does the same from here.
    fn like_tray(cx: &mut App, event: TrayEvent) {
        let controller = cx.global::<Reframe>().0.clone();
        tray::handle(&controller, event, cx);
    }
    cx.on_action(|_: &About, cx| like_tray(cx, TrayEvent::Command(tray::ABOUT)));
    cx.on_action(|_: &NewSession, cx| like_tray(cx, TrayEvent::Command(tray::NEW_SESSION)));
    cx.on_action(|_: &NewWindow, cx| like_tray(cx, TrayEvent::Command(tray::NEW_WINDOW)));
    cx.on_action(|_: &Quit, cx| like_tray(cx, TrayEvent::Command(tray::QUIT)));
    cx.on_action(|_: &OpenSettings, cx| {
        let controller = cx.global::<Reframe>().0.clone();
        tray::in_first_window(&controller, cx, |shell, window, cx| shell.open_settings(window, cx));
    });
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Minimize, cx| in_active_window(cx, |_, window, _| window.minimize_window()));
    cx.on_action(|_: &CloseWindow, cx| {
        in_active_window(cx, |shell, window, cx| {
            shell.request_close(window, cx);
        });
    });
    set_menus(controller, cx);
    // The language can change.
    cx.subscribe(controller, |controller, event, cx| {
        if matches!(event, AppEvent::Preferences) {
            set_menus(&controller, cx);
        }
    })
    .detach();
}

/// Does something in the window that has the keyboard. After the key press or menu that asks for
/// it: until then the window is in use.
fn in_active_window(
    cx: &mut App,
    run: impl FnOnce(&mut window::Shell, &mut Window, &mut Context<window::Shell>) + 'static,
) {
    cx.defer(move |cx| {
        let Some(active) = cx.active_window() else { return };
        let shell = window::shells(cx)
            .into_iter()
            .find(|shell| shell.read(cx).handle().window_id() == active.window_id());
        if let Some(shell) = shell {
            let _ = active.update(cx, |_, window, cx| shell.update(cx, |shell, cx| run(shell, window, cx)));
        }
    });
}

fn set_menus(controller: &Entity<Controller>, cx: &mut App) {
    let locale = controller.read(cx).locale();
    let text = |key: &str| t(locale, key, &[]).unwrap_or_default();
    let menu = |name: String, items: Vec<MenuItem>| Menu {
        name: name.into(),
        items,
        disabled: false,
    };
    cx.set_menus(vec![
        menu(
            "reframe".into(),
            vec![
                MenuItem::action(text("tray.about"), About),
                MenuItem::separator(),
                MenuItem::action(text("macos.settings"), OpenSettings),
                MenuItem::separator(),
                MenuItem::action(text("macos.hide"), Hide),
                MenuItem::action(text("macos.hideOthers"), HideOthers),
                MenuItem::action(text("macos.showAll"), ShowAll),
                MenuItem::separator(),
                MenuItem::action(text("tray.quit"), Quit),
            ],
        ),
        menu(
            text("macos.window"),
            vec![
                MenuItem::action(text("tray.newSession"), NewSession),
                MenuItem::action(text("tray.newWindow"), NewWindow),
                MenuItem::separator(),
                MenuItem::action(text("macos.minimize"), Minimize),
                MenuItem::action(text("macos.closeWindow"), CloseWindow),
            ],
        ),
    ]);
}

/// A click on the Dock icon while no window is seen: the windows come back, as on a second start.
pub fn reopen(cx: &mut App) {
    if let Some(controller) = cx.try_global::<Reframe>().map(|reframe| reframe.0.clone()) {
        tray::reveal_windows(&controller, cx);
    }
}
