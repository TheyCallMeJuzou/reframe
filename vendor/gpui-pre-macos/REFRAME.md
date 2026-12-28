# gpui-pre-macos, with reframe's changes

GPUI's macOS backend (`gpui-pre-macos` 0.3.12 from crates.io, Apache-2.0, a snapshot of Zed's
`gpui_macos`), used instead of the published crate through `[patch.crates-io]` in the workspace's
`Cargo.toml`. The first commit that added it here has it unchanged; `git log` on this folder shows
every change since. Each change is marked with a comment that starts with "reframe".

What is changed:

- **Windows are paced by the `CVDisplayLink`** (`window.rs`), which upstream uses before macOS 14
  only. From 14 on it uses a `CAMetalDisplayLink` per window, thrown away and made anew each time the
  window is shown, covered or activated. QuartzCore goes through all links when something about a
  display changes and crashed on a dead one (`+[CADisplayLink(CADisplayLinkInternal)
  notifyDisplayChange:]`, SIGSEGV at 0x20): about one start in a hundred on GitHub's macOS 15
  machines. The `CVDisplayLink`s are made once per display and never go.
- **Only windows that want frames are woken** (`display_link.rs`: `FrameDemand`). Upstream's
  `CVDisplayLink` wakes every window on each refresh, about 1 % of a core for an idle reframe; now
  GPUI asks through `frame_waker`/`schedule_frame`, as it does for the Metal link, and a window that
  neither drew nor was asked for again for three refreshes is left alone.

When GPUI is upgraded: from 0.3.16 at the latest upstream has one `CADisplayLink` per window that it
pauses instead of replacing. If reframe's start no longer crashes with it (run the `sessions` tests
over and over on a GitHub Mac), this folder can go.
