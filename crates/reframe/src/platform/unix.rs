//! What Linux and macOS have in common of `platform`.
//!
//! One reframe per profile: a lock file in the user's runtime folder, held as long as the
//! process lives, and a socket next to it that a second start talks to (Electron's
//! `requestSingleInstanceLock` did the same with its own files).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use futures::channel::mpsc::UnboundedSender;

use super::TrayEvent;

#[cfg(target_os = "linux")]
fn default_runtime_dir() -> PathBuf {
    std::env::temp_dir()
}

/// macOS clears files that were not used for three days out of the temporary folder, also a lock
/// that is held: the caches folder keeps them.
#[cfg(target_os = "macos")]
fn default_runtime_dir() -> PathBuf {
    let dir = home().join("Library").join("Caches").join(crate::app::APP_ID);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The user's runtime folder (`XDG_RUNTIME_DIR`), else the system's place for such files.
fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(default_runtime_dir, PathBuf::from)
}

fn socket_path(key: &str) -> PathBuf {
    runtime_dir().join(format!("{key}.sock"))
}

/// Whether this is the only reframe for the profile. The claim lasts as long as the process.
pub fn claim_profile(key: &str) -> bool {
    use std::os::fd::IntoRawFd;
    let path = runtime_dir().join(format!("{key}.lock"));
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
    else {
        // Without a lock file there is no telling; one reframe more is better than none.
        return true;
    };
    // The descriptor stays open (and locked) until the process ends, on purpose.
    let fd = file.into_raw_fd();
    // SAFETY: a lock on a descriptor this process owns.
    unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// Sends one line to the reframe that runs for the profile. False when none answers.
fn tell_running(key: &str, line: &str) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket_path(key)) else {
        return false;
    };
    stream.write_all(format!("{line}\n").as_bytes()).is_ok()
}

/// Tells the reframe that runs for the profile to show its windows. `build`: which build this
/// one is (see [`TrayEvent::Reveal`]). False when it does not answer (it is still starting, or
/// on its way out).
pub fn reveal_running(key: &str, build: usize) -> bool {
    tell_running(key, &format!("reveal {build}"))
}

/// Asks the reframe that runs for the profile to quit as the user would. False when none runs.
pub fn ask_running_to_quit(key: &str) -> bool {
    tell_running(key, "quit")
}

/// What a line from a second start asks for.
fn request_of(line: &str) -> Option<TrayEvent> {
    let mut words = line.split_whitespace();
    match words.next()? {
        "reveal" => Some(TrayEvent::Reveal {
            build: words.next().and_then(|build| build.parse().ok()).unwrap_or(2),
        }),
        "quit" => Some(TrayEvent::Quit),
        _ => None,
    }
}

/// Listens for a second start (and an updater's request to quit) on the profile's socket; what
/// they ask for arrives at `sender`. Call once the profile is claimed.
pub(super) fn listen(key: &str, sender: UnboundedSender<TrayEvent>) -> bool {
    let path = socket_path(key);
    // One left by a reframe that did not end properly: the lock says this one is the only one.
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = UnixListener::bind(&path) else {
        return false;
    };
    std::thread::Builder::new()
        .name("reframe-second-start".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                if BufReader::new(stream).read_line(&mut line).is_ok()
                    && let Some(event) = request_of(&line)
                    && sender.unbounded_send(event).is_err()
                {
                    break;
                }
            }
        })
        .is_ok()
}

/// reframe quits as the user would on SIGTERM (a logout ends it so) and SIGINT.
pub(super) fn quit_on_signals(quit: UnboundedSender<TrayEvent>) {
    let _ = std::thread::Builder::new()
        .name("reframe-signals".into())
        .spawn(move || {
            let Ok(mut signals) =
                signal_hook::iterator::Signals::new([signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT])
            else {
                return;
            };
            if signals.forever().next().is_some() {
                let _ = quit.unbounded_send(TrayEvent::Quit);
            }
        });
}

pub(super) fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_start_asks_to_reveal_or_to_quit() {
        assert_eq!(request_of("reveal 1\n"), Some(TrayEvent::Reveal { build: 1 }));
        assert_eq!(request_of("reveal"), Some(TrayEvent::Reveal { build: 2 }));
        assert_eq!(request_of("quit\n"), Some(TrayEvent::Quit));
        assert_eq!(request_of("anything else"), None);
        assert_eq!(request_of(""), None);
    }
}
