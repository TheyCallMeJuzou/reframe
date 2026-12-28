#!/usr/bin/env bash
# Builds reframe for macOS (Apple silicon): dist/reframe-<version>-arm64.dmg (named as 0.x's) with reframe.app to
# drag into Applications, and dist/latest-mac.yml, by which installed copies learn of a new version.
# Needs: cargo and Apple's Command Line Tools (no Xcode).
# Signing: without CODESIGN_IDENTITY the app gets an ad-hoc signature (Apple silicon starts nothing without one), and
# macOS asks users to allow it. With a "Developer ID Application: …" identity it is signed for distribution, and with
# NOTARY_PROFILE (made by `xcrun notarytool store-credentials`) also notarized.
# Usage: scripts/package-macos.sh
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
triple=aarch64-apple-darwin
target="${CARGO_TARGET_DIR:-$root/target}"
dist="$root/dist"
identity="${CODESIGN_IDENTITY:--}"
# The oldest macOS Claude Code runs on.
export MACOSX_DEPLOYMENT_TARGET=13.0
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$dist"

# The builder's folders, and with them the user's name, stay out of the app (panics name source files).
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/home --remap-path-prefix=$cargo_home=/cargo --remap-path-prefix=$root=/reframe"
export CFLAGS="${CFLAGS:-} -ffile-prefix-map=$HOME=/home"
cargo build --release -p reframe --target "$triple"
if [ "$(strings -a "$target/$triple/release/reframe" | grep -cF "$HOME/")" != 0 ]; then
  echo "the app names files in $HOME" >&2
  exit 1
fi

# ---------- reframe.app ----------
image="$work/image"
app="$image/reframe.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target/$triple/release/reframe" "$app/Contents/MacOS/reframe"
strip -x "$app/Contents/MacOS/reframe"
cp LICENSE "$app/Contents/Resources/LICENSE"

# The logo, a little smaller: macOS's icons keep a wider margin (824 of 1024 pixels are the icon).
iconset="$work/reframe.iconset"
mkdir -p "$iconset"
sips -z 936 936 docs/logo/reframe-icon-1024.png --out "$work/small.png" > /dev/null
sips -p 1024 1024 "$work/small.png" --out "$work/icon.png" > /dev/null
for size in 16 32 128 256 512; do
  sips -z $size $size "$work/icon.png" --out "$iconset/icon_${size}x${size}.png" > /dev/null
  sips -z $((size * 2)) $((size * 2)) "$work/icon.png" --out "$iconset/icon_${size}x${size}@2x.png" > /dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/reframe.icns"

# What sessions' programs ask macOS for is asked in reframe's name, so it has to say why.
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleLocalizations</key><array><string>en</string><string>de</string></array>
  <key>CFBundleExecutable</key><string>reframe</string>
  <key>CFBundleIconFile</key><string>reframe</string>
  <key>CFBundleIdentifier</key><string>dev.reframe.app</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>reframe</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>Copyright (c) 2026 reframe Team</string>
  <key>NSAppleEventsUsageDescription</key><string>A program running in a reframe session wants to control another app.</string>
  <key>NSMicrophoneUsageDescription</key><string>A program running in a reframe session wants to use the microphone.</string>
  <key>NSCameraUsageDescription</key><string>A program running in a reframe session wants to use the camera.</string>
</dict>
</plist>
PLIST
plutil -lint -s "$app/Contents/Info.plist"

if [ "$identity" = - ]; then
  codesign --force --sign - "$app"
else
  # The hardened runtime (which notarization asks for) blocks what is not named here.
  cat > "$work/entitlements.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>com.apple.security.automation.apple-events</key><true/>
  <key>com.apple.security.device.audio-input</key><true/>
  <key>com.apple.security.device.camera</key><true/>
</dict>
</plist>
PLIST
  codesign --force --options runtime --timestamp --entitlements "$work/entitlements.plist" --sign "$identity" "$app"
fi
codesign --verify --strict "$app"

# ---------- the disk image ----------
dmg="$dist/reframe-$version-arm64.dmg"
ln -s /Applications "$image/Applications"
rm -f "$dmg"
hdiutil create -quiet -volname reframe -srcfolder "$image" -fs HFS+ -format UDZO "$dmg"
if [ "$identity" != - ]; then
  codesign --force --timestamp --sign "$identity" "$dmg"
  if [ -n "${NOTARY_PROFILE:-}" ]; then
    xcrun notarytool submit "$dmg" --keychain-profile "$NOTARY_PROFILE" --wait
    xcrun stapler staple "$dmg"
  fi
fi

# ---------- latest-mac.yml ----------
name="$(basename "$dmg")"
sha512="$(openssl dgst -sha512 -binary "$dmg" | base64 | tr -d '\n')"
bytes="$(stat -f %z "$dmg")"
date="$(date -u +%Y-%m-%dT%H:%M:%S.000Z)"
printf "version: %s\nfiles:\n  - url: %s\n    sha512: %s\n    size: %s\npath: %s\nsha512: %s\nreleaseDate: '%s'\n" \
  "$version" "$name" "$sha512" "$bytes" "$name" "$sha512" "$date" > "$dist/latest-mac.yml"

ls -l "$dist"
