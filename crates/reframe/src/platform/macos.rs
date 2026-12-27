//! What reframe asks of macOS itself, beyond what GPUI offers (see `platform`).
//!
//! One reframe per profile: see `unix.rs`. Starting with the system: a launch agent. The tray icon
//! is an item in the menu bar. A window's handle is the address of its `NSWindow`, only ever looked
//! up among the app's windows, so one that is gone meanwhile is not touched.
//!
//! Everything here runs on the main thread. Calls that make AppKit tell reframe's windows something
//! at once (showing, hiding) must not be made from inside a GPUI update: the callers post them.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedSender;
use gpui_kit::{Bounds, DisplayId, Pixels, Window, point, px, size};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBitmapImageRep, NSControlStateValueOff, NSControlStateValueOn, NSImage, NSMenu, NSMenuItem,
    NSScreen, NSStatusBar, NSStatusItem, NSVariableStatusItemLength, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    NSActivityOptions, NSData, NSLocale, NSNumber, NSObject, NSPoint, NSProcessInfo, NSRect, NSSize, NSString,
    ns_string,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::{ContextEntry, TrayEntry, TrayEvent, home, listen, quit_on_signals};

fn main_thread() -> MainThreadMarker {
    MainThreadMarker::new().expect("the main thread")
}

// ---------- windows ----------

fn ns_window(window: &Window) -> Option<Retained<NSWindow>> {
    let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw() else {
        return None;
    };
    // SAFETY: the view of a window that is open (GPUI just gave it), on the main thread.
    unsafe { handle.ns_view.cast::<NSView>().as_ref() }.window()
}

/// The system's handle of a GPUI window: its `NSWindow`'s address.
pub fn hwnd_of(window: &Window) -> Option<isize> {
    ns_window(window).map(|window| Retained::as_ptr(&window) as isize)
}

/// The app's window with that handle, if it is still there.
fn find(handle: isize) -> Option<Retained<NSWindow>> {
    NSApplication::sharedApplication(main_thread())
        .windows()
        .iter()
        .find(|window| Retained::as_ptr(window) as isize == handle)
}

/// How long leaving full screen takes, at most.
const LEAVE_FULL_SCREEN: f64 = 1.0;

/// Takes a window off the screen. One in full screen leaves that first (its space would stay,
/// empty).
pub fn hide(window: isize) {
    let Some(window) = find(window) else { return };
    if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
        window.toggleFullScreen(None);
        // SAFETY: `orderOut:` takes any object or none.
        unsafe {
            let _: () = msg_send![&*window, performSelector: sel!(orderOut:), withObject: None::<&AnyObject>, afterDelay: LEAVE_FULL_SCREEN];
        }
    } else {
        window.orderOut(None);
    }
}

/// Puts a window on the screen; `activate`: in front, with the keyboard.
pub fn show(window: isize, activate: bool) {
    let Some(window) = find(window) else { return };
    // Not hidden after all (see `hide`).
    // SAFETY: a plain request about an object that is there.
    unsafe {
        let _: () = msg_send![objc2::class!(NSObject), cancelPreviousPerformRequestsWithTarget: &*window];
    }
    if window.isMiniaturized() {
        window.deminiaturize(None);
    }
    if activate {
        #[allow(deprecated)] // Its successor leaves another app in front when a menu bar item asked.
        NSApplication::sharedApplication(main_thread()).activateIgnoringOtherApps(true);
        window.makeKeyAndOrderFront(None);
    } else {
        window.orderFrontRegardless();
    }
}

/// Whether a window is on the screen (minimized counts).
pub fn is_visible(window: isize) -> bool {
    find(window).is_some_and(|window| window.isVisible() || window.isMiniaturized())
}

/// The Dock icon bounces instead (GPUI's `request_attention`).
pub fn flash(_window: isize) {}

/// Only for the system's own context menus, which reframe draws itself here.
pub fn client_rect(_window: isize) -> Option<(i32, i32, i32, i32)> {
    None
}

/// The title bar, by which a whole window is higher than its content.
pub fn window_frame() -> reframe_core::geometry::WindowFrame {
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Resizable
        | NSWindowStyleMask::Miniaturizable;
    let content = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 400.0));
    let whole = NSWindow::frameRectForContentRect_styleMask(content, style, main_thread());
    reframe_core::geometry::WindowFrame {
        width: 0,
        height: (whole.size.height - content.size.height).round() as i32,
        scale: 1.0,
    }
}

/// From AppKit's coordinates (from the primary screen's lower left corner) to those with the
/// origin in its upper left corner, which the state has (as Electron did).
fn from_top(rect: NSRect) -> Bounds<Pixels> {
    let height = NSScreen::screens(main_thread())
        .firstObject()
        .map_or(0.0, |screen| screen.frame().size.height);
    Bounds::new(
        point(
            px(rect.origin.x as f32),
            px((height - rect.origin.y - rect.size.height) as f32),
        ),
        size(px(rect.size.width as f32), px(rect.size.height as f32)),
    )
}

/// Where a window is on the screens, whole (`outer`) or only its content. (GPUI tells it within
/// the window's own screen.)
pub fn bounds_of(window: &Window, outer: bool) -> Option<Bounds<Pixels>> {
    let window = ns_window(window)?;
    let frame = window.frame();
    Some(from_top(if outer {
        frame
    } else {
        window.contentRectForFrameRect(frame)
    }))
}

/// The screen that shows (most of) an area, as GPUI knows it, and where it is.
pub fn screen_at(area: Bounds<Pixels>) -> Option<(DisplayId, Bounds<Pixels>)> {
    let covered = |screen: &Bounds<Pixels>| {
        let shared = screen.intersect(&area);
        f32::from(shared.size.width).max(0.0) * f32::from(shared.size.height).max(0.0)
    };
    NSScreen::screens(main_thread())
        .iter()
        .filter_map(|screen| {
            let number = screen
                .deviceDescription()
                .objectForKey(ns_string!("NSScreenNumber"))?
                .downcast::<NSNumber>()
                .ok()?;
            Some((
                DisplayId::new(u64::from(number.unsignedIntValue())),
                from_top(screen.frame()),
            ))
        })
        .filter(|(_, bounds)| covered(bounds) > 0.0)
        .max_by(|(_, a), (_, b)| covered(a).total_cmp(&covered(b)))
}

/// The windows draw their menus themselves (see `window::Shell::show_menu`).
pub fn show_context_menu(_window: isize, _x: i32, _y: i32, _entries: Vec<ContextEntry>) {}

/// A window has no button of its own to put a badge on: the Dock icon has one for all of them
/// (see [`set_dock_badge`]).
pub fn set_badge(_window: isize, _description: Option<&str>) {}

/// How many sessions need the user, on the Dock icon.
pub fn set_dock_badge(count: usize) {
    let label = (count > 0).then(|| NSString::from_str(&count.to_string()));
    NSApplication::sharedApplication(main_thread())
        .dockTile()
        .setBadgeLabel(label.as_deref());
}

// ---------- one reframe per profile ----------

/// A reframe 0.x (Electron) that runs on this profile, by its process id: Electron's lock is a
/// link `SingletonLock` to "<host>-<pid>" in the profile. Both would manage the same state file.
pub fn older_reframe_running(user_data: &Path) -> Option<u32> {
    let target = std::fs::read_link(user_data.join("SingletonLock")).ok()?;
    let (_, pid) = target.to_str()?.rsplit_once('-')?;
    let pid: u32 = pid.parse().ok()?;
    let mut name = [0u8; 256];
    // SAFETY: a buffer of the size it says.
    let length = unsafe {
        libc::proc_name(
            libc::c_int::try_from(pid).ok()?,
            name.as_mut_ptr().cast(),
            name.len() as u32,
        )
    };
    let name = &name[..usize::try_from(length).ok()?.min(name.len())];
    (pid != std::process::id() && crate::process::is_alive(pid) && name == b"reframe").then_some(pid)
}

/// A message box with an error, for when reframe cannot start (there is no window yet).
pub fn error_box(title: &str, message: &str) {
    let _ = std::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "activate",
            "-e",
            "display alert (item 1 of argv) message (item 2 of argv) as critical",
            "-e",
            "end run",
            title,
            message,
        ])
        .stdout(std::process::Stdio::null())
        .status();
}

// ---------- the menu bar item ----------

struct MenuTargetState {
    sender: UnboundedSender<TrayEvent>,
}

define_class!(
    // SAFETY: NSObject has no rules for its subclasses, and this one has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ReframeMenuTarget"]
    #[ivars = MenuTargetState]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(picked:))]
        fn picked(&self, item: &NSMenuItem) {
            if let Ok(id) = u32::try_from(item.tag()) {
                let _ = self.ivars().sender.unbounded_send(TrayEvent::Command(id));
            }
        }
    }
);

impl MenuTarget {
    fn new(sender: UnboundedSender<TrayEvent>) -> Retained<MenuTarget> {
        let this = MenuTarget::alloc(main_thread()).set_ivars(MenuTargetState { sender });
        // SAFETY: NSObject's plain initializer.
        unsafe { msg_send![super(this), init] }
    }
}

struct Control {
    tooltip: String,
    menu: Vec<TrayEntry>,
    sender: UnboundedSender<TrayEvent>,
    target: Retained<MenuTarget>,
    item: Option<Retained<NSStatusItem>>,
    /// Sessions work on while no window is seen: without this macOS slows reframe down then
    /// (App Nap), and notifications come late. The Mac may still go to sleep.
    _awake: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

thread_local! {
    static CONTROL: RefCell<Option<Control>> = const { RefCell::new(None) };
}

/// Starts listening for a second start. Its events, and those of the menu bar item, arrive at
/// `sender`. Returns no handle (there is no window behind it here).
pub fn create_control(key: &str, sender: UnboundedSender<TrayEvent>) -> Option<isize> {
    listen(key, sender.clone());
    let awake = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
        NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
        ns_string!("Claude Code sessions are running"),
    );
    CONTROL.with_borrow_mut(|control| {
        *control = Some(Control {
            tooltip: String::new(),
            menu: Vec::new(),
            target: MenuTarget::new(sender.clone()),
            sender,
            item: None,
            _awake: awake,
        });
    });
    None
}

fn menu_of(entries: &[TrayEntry], target: &MenuTarget) -> Retained<NSMenu> {
    let menu = NSMenu::new(main_thread());
    // Which entries can be picked is said here, not worked out by AppKit.
    menu.setAutoenablesItems(false);
    for entry in entries {
        let item = match entry {
            TrayEntry::Separator => NSMenuItem::separatorItem(main_thread()),
            TrayEntry::Item {
                id,
                label,
                checked,
                enabled,
            } => {
                let item = NSMenuItem::new(main_thread());
                item.setTitle(&NSString::from_str(label));
                item.setTag(*id as isize);
                item.setEnabled(*enabled);
                item.setState(if *checked == Some(true) {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                // SAFETY: the target has that method, and lives as long as the control.
                unsafe {
                    item.setTarget(Some(target));
                    item.setAction(Some(sel!(picked:)));
                }
                item
            }
            TrayEntry::Submenu { label, children } => {
                let item = NSMenuItem::new(main_thread());
                item.setTitle(&NSString::from_str(label));
                item.setSubmenu(Some(&menu_of(children, target)));
                item
            }
        };
        menu.addItem(&item);
    }
    menu
}

/// The mark in the menu bar, 16 points big, in the menu bar's own colour (a template: light on a
/// dark one). `small` and `large` are PNG files of 16 and 32 pixels.
fn status_image(small: &[u8], large: &[u8]) -> Retained<NSImage> {
    let points = NSSize::new(16.0, 16.0);
    let image = NSImage::initWithSize(NSImage::alloc(), points);
    for png in [small, large] {
        if let Some(rep) = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(png)) {
            rep.setSize(points);
            image.addRepresentation(&rep);
        }
    }
    image.setTemplate(true);
    image
}

/// Puts the item into the menu bar.
pub fn add_tray_icon(small: &[u8], large: &[u8]) -> bool {
    CONTROL.with_borrow_mut(|control| {
        let Some(control) = control else { return false };
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(main_thread()) {
            button.setImage(Some(&status_image(small, large)));
            button.setToolTip(Some(&NSString::from_str(&control.tooltip)));
        }
        item.setMenu(Some(&menu_of(&control.menu, &control.target)));
        control.item = Some(item);
        true
    })
}

/// A window that is closed but kept can always be found again: in the menu bar, and by a click on
/// the Dock icon.
pub fn has_tray() -> bool {
    true
}

/// The menu bar item's tooltip and menu, as they are from now on.
pub fn set_tray(tooltip: &str, menu: Vec<TrayEntry>) {
    CONTROL.with_borrow_mut(|control| {
        let Some(control) = control else { return };
        if control.tooltip == tooltip && control.menu == menu {
            return;
        }
        control.tooltip = tooltip.to_owned();
        control.menu = menu;
        if let Some(item) = &control.item {
            if let Some(button) = item.button(main_thread()) {
                button.setToolTip(Some(&NSString::from_str(&control.tooltip)));
            }
            item.setMenu(Some(&menu_of(&control.menu, &control.target)));
        }
    });
}

/// The menu and tooltip as they are now (for tests, which cannot open the menu).
pub fn tray() -> (String, Vec<TrayEntry>) {
    CONTROL.with_borrow(|control| {
        control
            .as_ref()
            .map(|control| (control.tooltip.clone(), control.menu.clone()))
            .unwrap_or_default()
    })
}

/// Takes the item out of the menu bar when reframe quits.
pub fn remove_tray_icon() {
    CONTROL.with_borrow_mut(|control| {
        if let Some(item) = control.as_mut().and_then(|control| control.item.take()) {
            NSStatusBar::systemStatusBar().removeStatusItem(&item);
        }
    });
}

// ---------- quitting ----------

/// The system waits for reframe's word that it may end.
static ASKED_TO_END: AtomicBool = AtomicBool::new(false);
/// reframe ended its sessions and may go.
static MAY_END: AtomicBool = AtomicBool::new(false);

/// `NSApplicationTerminateReply`.
const TERMINATE_NOW: usize = 1;
const TERMINATE_LATER: usize = 2;

/// "Quit" in the Dock, a logout, a restart: the system asks the app to end. reframe quits as from
/// its own menu (sessions end cleanly and resume on the next start), and the system waits.
extern "C-unwind" fn should_terminate(_this: &AnyObject, _: Sel, _sender: *mut AnyObject) -> usize {
    if MAY_END.load(Ordering::Acquire) {
        return TERMINATE_NOW;
    }
    let told = CONTROL.with_borrow(|control| {
        control
            .as_ref()
            .is_some_and(|control| control.sender.unbounded_send(TrayEvent::Quit).is_ok())
    });
    if !told {
        return TERMINATE_NOW;
    }
    ASKED_TO_END.store(true, Ordering::Release);
    TERMINATE_LATER
}

/// Has the app ask reframe before it ends (GPUI's delegate does not). Call before the app runs:
/// AppKit looks at what its delegate answers when it gets it.
pub fn ask_before_ending() {
    let Some(delegate) = AnyClass::get(c"GPUIApplicationDelegate") else {
        return;
    };
    type ShouldTerminate = extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize;
    // SAFETY: the function has the signature of `applicationShouldTerminate:` that is given with it.
    unsafe {
        let function = std::mem::transmute::<ShouldTerminate, objc2::runtime::Imp>(should_terminate);
        objc2::ffi::class_addMethod(
            std::ptr::from_ref(delegate).cast_mut(),
            sel!(applicationShouldTerminate:),
            function,
            c"Q@:@".as_ptr(),
        );
    }
}

/// Test hook: GPUI draws a window also while others cover it. macOS calls such a window not visible,
/// and GPUI then stops drawing it, so tests that wait for a frame failed as soon as something was in
/// front of theirs. Call before a window opens.
pub fn draw_covered_windows() {
    extern "C-unwind" fn visible(_: &AnyObject, _: Sel) -> usize {
        // NSWindowOcclusionStateVisible
        1 << 1
    }
    let Some(window) = AnyClass::get(c"GPUIWindow") else {
        return;
    };
    // SAFETY: the function has the signature of `occlusionState` that is given with it.
    unsafe {
        let function =
            std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel) -> usize, objc2::runtime::Imp>(visible);
        objc2::ffi::class_addMethod(
            std::ptr::from_ref(window).cast_mut(),
            sel!(occlusionState),
            function,
            c"Q@:".as_ptr(),
        );
    }
}

/// reframe is done quitting. True: the system had asked for it and ends it now; else it is to be
/// ended. Not from inside a GPUI update.
pub fn finish_ending() -> bool {
    MAY_END.store(true, Ordering::Release);
    let asked = ASKED_TO_END.load(Ordering::Acquire);
    if asked {
        NSApplication::sharedApplication(main_thread()).replyToApplicationShouldTerminate(true);
    }
    asked
}

/// reframe quits as the user would on SIGTERM and SIGINT (for a logout see [`ask_before_ending`]).
pub fn shut_down_first() {
    let sender = CONTROL.with_borrow(|control| control.as_ref().map(|control| control.sender.clone()));
    if let Some(sender) = sender {
        quit_on_signals(sender);
    }
}

// ---------- the clipboard ----------

/// GPUI reads copied files itself here (see `terminal_view`).
pub fn clipboard_files() -> Vec<PathBuf> {
    Vec::new()
}

// ---------- starting with the system ----------

fn launch_agent(app_id: &str) -> PathBuf {
    home()
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{app_id}.plist"))
}

/// Whether macOS starts reframe when the user logs in.
pub fn starts_with_system(app_id: &str) -> bool {
    launch_agent(app_id).is_file()
}

/// Has macOS start this copy of reframe when the user logs in (its windows hidden), or no longer.
/// It counts from the next login on.
pub fn set_start_with_system(app_id: &str, enabled: bool) -> Result<(), String> {
    let agent = launch_agent(app_id);
    if !enabled {
        return match std::fs::remove_file(&agent) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
            _ => Ok(()),
        };
    }
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    // macOS runs a downloaded app that was not moved yet from a place that is gone after it ends.
    if exe.components().any(|part| part.as_os_str() == "AppTranslocation") {
        return Err("reframe has to be moved into Applications first".into());
    }
    if let Some(folder) = agent.parent() {
        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    }
    std::fs::write(&agent, agent_text(app_id, &exe.to_string_lossy())).map_err(|error| error.to_string())
}

fn agent_text(app_id: &str, exe: &str) -> String {
    let escape = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let (app_id, exe) = (escape(app_id), escape(exe));
    let autostart = crate::app::AUTOSTART_ARG;
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{app_id}</string>
	<key>AssociatedBundleIdentifiers</key>
	<string>{app_id}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{exe}</string>
		<string>{autostart}</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>LimitLoadToSessionType</key>
	<string>Aqua</string>
</dict>
</plist>
"#
    )
}

/// The user's language, as "de-AT".
pub fn system_locale() -> String {
    NSLocale::preferredLanguages()
        .firstObject()
        .map_or_else(|| "en-US".to_owned(), |language| language.to_string())
}

// ---------- the environment ----------

/// How long the user's shell may take to tell its environment.
const SHELL_ANSWERS: Duration = Duration::from_secs(5);

/// Variables of the shell's own, not the user's.
const SHELLS_OWN: [&str; 6] = ["PWD", "OLDPWD", "SHLVL", "_", "TERM", "COLORTERM"];

/// Started from the Finder, the Dock or at login, an app gets none of what the user's shell sets
/// up: claude would not find `git` or `node` from Homebrew, nor see `CLAUDE_CONFIG_DIR`. Then what a
/// terminal's shell has is taken over. Call once, before any thread is started.
pub fn take_over_shell_environment() {
    // A terminal says what it is; what the system starts has no such variable.
    if std::env::var_os("TERM").is_none() && std::env::var_os("REFRAME_E2E").is_none() {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|shell| !shell.is_empty())
            .unwrap_or_else(|| "/bin/zsh".into());
        match shell_environment(&shell, SHELL_ANSWERS) {
            Some(variables) => {
                for (name, value) in variables {
                    // SAFETY: no other thread runs yet.
                    unsafe { std::env::set_var(name, value) };
                }
            }
            None => eprintln!("{shell} did not tell its environment"),
        }
    }
    // Terminals set this; without it programs take the text for plain ASCII.
    if ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .all(|name| std::env::var_os(name).is_none_or(|value| value.is_empty()))
    {
        // SAFETY: as above.
        unsafe { std::env::set_var("LANG", "en_US.UTF-8") };
    }
}

/// The environment of `shell` as a terminal starts it (a login shell that reads the user's files).
fn shell_environment(shell: &str, patience: Duration) -> Option<Vec<(String, String)>> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    const MARK: &str = "--reframe-environment--";
    // What the user's files print is told apart by the marks.
    let script = format!("printf '%s' {MARK}; /usr/bin/env -0; printf '%s' {MARK}");
    let mut child = Command::new(shell)
        .args(["-l", "-i", "-c", &script])
        .current_dir(home())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (sender, receiver) = std::sync::mpsc::channel();
    // Something the user's files start may keep the output open: read until the second mark.
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while let Ok(read @ 1..) = stdout.read(&mut buffer) {
            if sender.send(buffer[..read].to_vec()).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + patience;
    let mut output = Vec::new();
    let answer = loop {
        let Ok(more) = receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
            break None;
        };
        output.extend(more);
        let text = String::from_utf8_lossy(&output);
        let mut parts = text.split(MARK);
        if let (_, Some(variables), Some(_)) = (parts.next(), parts.next(), parts.next()) {
            break Some(variables_in(variables));
        }
    };
    if answer.is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
    answer
}

/// The variables `env -0` told.
fn variables_in(text: &str) -> Vec<(String, String)> {
    text.split('\0')
        .filter_map(|line| line.split_once('='))
        .filter(|(name, _)| !name.is_empty() && !SHELLS_OWN.contains(name))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launch_agent_starts_this_copy_and_is_a_property_list() {
        let text = agent_text(
            "dev.reframe.app",
            "/Applications/R & D/reframe.app/Contents/MacOS/reframe",
        );
        assert!(text.contains("<string>/Applications/R &amp; D/reframe.app/Contents/MacOS/reframe</string>"));
        assert!(text.contains("<string>--autostart</string>"));
        let file = std::env::temp_dir().join(format!("reframe-agent-{}.plist", std::process::id()));
        std::fs::write(&file, text).unwrap();
        let lint = std::process::Command::new("plutil")
            .arg("-lint")
            .arg(&file)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&file);
        assert!(lint.status.success(), "{}", String::from_utf8_lossy(&lint.stdout));
    }

    #[test]
    fn a_shell_tells_its_environment_whatever_its_files_print() {
        let variables = shell_environment("/bin/sh", Duration::from_secs(10)).expect("an answer");
        assert!(
            variables
                .iter()
                .any(|(name, value)| name == "PATH" && !value.is_empty())
        );
        assert!(!variables.iter().any(|(name, _)| name == "PWD"));
        assert_eq!(
            variables_in("A=1\0TWO=a=b\nc\0PWD=/x\0nothing\0"),
            [("A".into(), "1".into()), ("TWO".into(), "a=b\nc".into())]
        );
    }

    #[test]
    fn a_shell_that_does_not_answer_is_not_waited_for() {
        let started = Instant::now();
        assert!(shell_environment("/usr/bin/true", Duration::from_secs(5)).is_none());
        assert!(shell_environment("/no/such/shell", Duration::from_secs(5)).is_none());
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}
