//! Updates on macOS: a release feed served by the test stands in for GitHub (`latest-mac.yml`). The
//! app is not signed, so it only tells about a newer version, and downloads nothing.
#![cfg(target_os = "macos")]

mod common;

use common::feed::{Feed, sha512_of};
use common::{App, Setup, wait_for};
use serde_json::{Value, json};

const DISK_IMAGE: &[u8] = b"not really a disk image";

fn launch(setup: &Setup, version: &str) -> (App, Feed) {
    let feed = Feed::start(
        version,
        "latest-mac.yml",
        &format!("reframe-{version}-arm64.dmg"),
        DISK_IMAGE,
        &sha512_of(DISK_IMAGE),
    );
    let mut command = setup.command();
    command.env("REFRAME_UPDATE_FEED", &feed.url);
    (setup.launch_command(command, &[]), feed)
}

#[test]
fn a_newer_version_is_told_about_and_not_downloaded() {
    let setup = Setup::new();
    let (mut app, feed) = launch(&setup, "9.0.0");
    app.cmd(json!({ "cmd": "updates", "mode": "notify", "check": true }));
    wait_for("the newer version", || {
        (app.cmd(json!({ "cmd": "updates" }))["available"] == "9.0.0").then_some(())
    });
    let menu = app.cmd(json!({ "cmd": "tray" }))["menu"].clone();
    assert!(
        menu.as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["label"] == "Download reframe 9.0.0"),
        "{menu}"
    );
    assert!(
        !feed.asked().iter().any(|path| path.ends_with(".dmg")),
        "{:?}",
        feed.asked()
    );
    app.quit();
}

#[test]
fn an_older_release_is_no_update() {
    let setup = Setup::new();
    let (mut app, _feed) = launch(&setup, "0.0.1");
    app.cmd(json!({ "cmd": "updates", "mode": "notify", "check": true }));
    wait_for("the check", || {
        setup.log().contains("update check: no newer version").then_some(())
    });
    assert_eq!(app.cmd(json!({ "cmd": "updates" }))["available"], Value::Null);
    app.quit();
}
