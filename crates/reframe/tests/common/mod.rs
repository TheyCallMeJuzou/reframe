//! The app with the fake claude in a throwaway profile, driven over its test channel. Needs
//! `node` on the PATH (the fake claude is a script).
#![allow(dead_code)] // each test file uses its share

pub mod feed;
#[cfg(windows)]
pub mod ui;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const WAIT: Duration = Duration::from_secs(20);

pub fn node() -> String {
    let finder = if cfg!(windows) { "where" } else { "which" };
    let found = Command::new(finder).arg("node").output().expect("where node");
    let text = String::from_utf8_lossy(&found.stdout);
    text.lines().next().expect("node is not on the PATH").trim().to_owned()
}

/// How long [`next_frame`] waits for a window to stop drawing.
const REST: Duration = Duration::from_secs(1);

/// Waits until the first window has drawn what the last event changed (and so listens to the
/// next one, as a user who sees it would): a frame it is asked for, and then, when that frame
/// set off more, until it stops drawing. A window with a blinking cursor never stops, and on a
/// busy machine no look may fall between two of its frames: after [`REST`] it is taken as it is.
pub fn next_frame(app: &mut App) {
    let frames = |app: &mut App| app.cmd(json!({ "cmd": "window" }))["frames"].as_u64().unwrap();
    let asked = app.cmd(json!({ "cmd": "frame" }))["frames"].as_u64().unwrap();
    wait_for("the window to draw", || (frames(app) > asked).then_some(()));
    let patience = Instant::now() + REST;
    while Instant::now() < patience {
        let before = frames(app);
        std::thread::sleep(Duration::from_millis(120));
        if frames(app) == before {
            break;
        }
    }
}

pub fn wait_for<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A profile, a project folder and a Claude Code folder of their own.
pub struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    pub fn new() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("project")).unwrap();
        // A WSL of its own (the stand-in, with no distributions until a test makes folders for
        // them), not the real one.
        std::fs::create_dir(dir.path().join("wsl")).unwrap();
        Setup { dir }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        // macOS's temporary folder is behind a link, and claude tells folders without links.
        if cfg!(target_os = "macos") {
            return self.dir.path().canonicalize().unwrap().join(name);
        }
        self.dir.path().join(name)
    }

    pub fn project(&self) -> String {
        self.path("project").to_string_lossy().into_owned()
    }

    pub fn command(&self) -> Command {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let fake = root.join("test").join("fake-claude").join("fake-claude.mjs");
        let runtime = match std::env::var_os("XDG_RUNTIME_DIR") {
            Some(dir) if cfg!(not(target_os = "macos")) => PathBuf::from(dir),
            _ => self.dir.path().to_owned(),
        };
        let mut command = Command::new(env!("CARGO_BIN_EXE_reframe"));
        command
            .env("REFRAME_E2E", "1")
            .env("REFRAME_USER_DATA", self.path("user-data"))
            .env("REFRAME_CLAUDE_HOME", self.path("claude-home"))
            .env(
                "REFRAME_CLAUDE_BIN",
                fake.canonicalize()
                    .unwrap()
                    .to_string_lossy()
                    .trim_start_matches(r"\\?\"),
            )
            .env("REFRAME_NODE", node())
            .env(
                "REFRAME_WSL_EXE",
                root.join("test")
                    .join("fake-wsl")
                    .join("fake-wsl.mjs")
                    .canonicalize()
                    .unwrap()
                    .to_string_lossy()
                    .trim_start_matches(r"\\?\"),
            )
            .env("REFRAME_WSL_SHARE", self.path("wsl"))
            .env("REFRAME_FAKE_LOG", self.path("fake.log"))
            .env("REFRAME_LOCALE", "en")
            .env("REFRAME_DISABLE_NOTIFICATIONS", "1")
            // macOS has none, and what a test leaves there is not to stay in the user's folders.
            .env("XDG_RUNTIME_DIR", runtime)
            .stdin(Stdio::null());
        command
    }

    pub fn launch(&self) -> App {
        self.launch_with(&[])
    }

    /// Starts the app with arguments (`--autostart`).
    pub fn launch_with(&self, args: &[&str]) -> App {
        self.launch_command(self.command(), args)
    }

    /// Starts the app as `command` says (from [`Setup::command`], with more set).
    pub fn launch_command(&self, mut command: Command, args: &[&str]) -> App {
        let port_file = self.path("user-data").join("e2e-port");
        let _ = std::fs::remove_file(&port_file);
        let mut child = command.args(args).spawn().expect("the app did not start");
        let port: u16 = wait_for("the app to be ready", || {
            std::fs::read_to_string(&port_file).ok()?.parse().ok()
        });
        // Whether the app went or only its socket did is what a failure here has to tell.
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap_or_else(|error| {
            std::thread::sleep(Duration::from_millis(300));
            let app = child.try_wait();
            let again = TcpStream::connect(("127.0.0.1", port)).map(|_| "connected");
            let _ = child.kill();
            panic!("no connection to port {port}: {error}; the app's exit: {app:?}; a second try: {again:?}")
        });
        stream.set_read_timeout(Some(WAIT)).unwrap();
        // Commands are short and their answers awaited: sent at once.
        stream.set_nodelay(true).unwrap();
        App {
            child,
            reader: BufReader::new(stream.try_clone().unwrap()),
            stream,
        }
    }

    /// What the fake claudes logged: one entry per start and exit.
    pub fn fake_log(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.path("fake.log")).unwrap_or_default();
        text.lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    /// What reframe wrote to its log.
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.path("user-data").join("logs").join("main.log")).unwrap_or_default()
    }

    pub fn saved_state(&self) -> Value {
        let text = std::fs::read_to_string(self.path("user-data").join("state.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }
}

/// A test that fails says what the app and the fake claudes logged: on CI nothing else is left of it.
impl Drop for Setup {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let fake = std::fs::read_to_string(self.path("fake.log")).unwrap_or_default();
            eprintln!("--- reframe's log\n{}--- the fake claudes' log\n{fake}---", self.log());
        }
    }
}

pub struct App {
    pub child: Child,
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

impl App {
    pub fn cmd(&mut self, mut command: Value) -> Value {
        // Shortcuts are written with Ctrl in the tests; on macOS they have Command.
        if cfg!(target_os = "macos")
            && command["cmd"] == "key"
            && let Some(rest) = command["keys"].as_str().and_then(|keys| keys.strip_prefix("ctrl-"))
        {
            command["keys"] = json!(format!("cmd-{rest}"));
        }
        // In one piece (see the app's side).
        self.stream.write_all(format!("{command}\n").as_bytes()).unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("no answer to {command}: {line:?}"))
    }

    /// The app as UI Automation (a screen reader) sees it.
    #[cfg(windows)]
    pub fn ui(&self) -> ui::Ui {
        ui::Ui::new(self.child.id())
    }

    pub fn state(&mut self) -> Value {
        self.cmd(json!({ "cmd": "state" }))
    }

    pub fn record(&mut self, session: &str) -> Value {
        self.state()["sessions"][session].clone()
    }

    pub fn status(&mut self, session: &str) -> Value {
        self.cmd(json!({ "cmd": "sessions" }))[session]["status"].clone()
    }

    pub fn wait_status(&mut self, session: &str, status: &str) {
        wait_for(&format!("status {status}"), || {
            (self.status(session) == status).then_some(())
        });
    }

    pub fn write(&mut self, session: &str, text: &str) {
        assert_eq!(
            self.cmd(json!({ "cmd": "write", "session": session, "text": text }))["ok"],
            true
        );
    }

    pub fn screen(&mut self, session: &str) -> String {
        let answer = self.cmd(json!({ "cmd": "screen", "session": session }));
        answer["text"].as_str().unwrap_or_default().to_owned()
    }

    pub fn wait_screen(&mut self, session: &str, text: &str) {
        wait_for(&format!("{text:?} on screen"), || {
            self.screen(session).contains(text).then_some(())
        });
    }

    /// Quits the way the user would and waits for the process to be gone.
    pub fn quit(mut self) {
        self.cmd(json!({ "cmd": "quit" }));
        let child = &mut self.child;
        let status = wait_for("the app to quit", || child.try_wait().unwrap());
        assert!(status.success(), "quit with {status}");
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

pub fn args(entry: &Value) -> Vec<&str> {
    entry["args"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect()
}
