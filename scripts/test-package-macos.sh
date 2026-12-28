#!/usr/bin/env bash
# Tries out the disk image scripts/package-macos.sh made, without touching an installed reframe: its app is copied out
# of it, has to be signed, starts with a throwaway profile, takes a second start, and quits when it is asked to.
# Usage: scripts/test-package-macos.sh
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -1)"
work="$(mktemp -d)"
pid=
cleanup() {
  if [ -n "$pid" ]; then kill -9 "$pid" 2> /dev/null || true; fi
  hdiutil detach -quiet "$work/volume" 2> /dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

hdiutil attach -quiet -nobrowse -readonly -mountpoint "$work/volume" "$root/dist/reframe-$version-arm64.dmg"
test "$(readlink "$work/volume/Applications")" = /Applications
cp -R "$work/volume/reframe.app" "$work/reframe.app"
codesign --verify --strict "$work/reframe.app"
test "$(plutil -extract CFBundleShortVersionString raw "$work/reframe.app/Contents/Info.plist")" = "$version"

export REFRAME_USER_DATA="$work/profile" REFRAME_CLAUDE_HOME="$work/claude" XDG_RUNTIME_DIR="$work"
export REFRAME_DISABLE_NOTIFICATIONS=1
reframe="$work/reframe.app/Contents/MacOS/reframe"
log="$work/profile/logs/main.log"
# $1: seconds to wait for what follows.
within() {
  local left=$(($1 * 5)); shift
  until "$@"; do
    left=$((left - 1))
    if [ $left -le 0 ]; then echo "FAILED: $*"; cat "$log" || true; exit 1; fi
    sleep 0.2
  done
}
gone() { ! kill -0 "$pid" 2> /dev/null; }
# Looked for anew each time: the socket's name is known only once it is there.
listening() { test -S "$(echo "$work"/reframe-*.sock)"; }

# None runs yet: nothing to quit.
if "$reframe" --quit; then echo "FAILED: a reframe ran"; exit 1; fi
"$reframe" &
pid=$!
within 20 grep -qs "reframe starting" "$log"
within 20 listening
"$reframe"
within 10 grep -qs "reframe was started again" "$log"
"$reframe" --quit
within 20 gone
wait "$pid"
pid=
grep -q "reframe stopped" "$log"
echo "the disk image's app starts, is found by a second start, and quits"
