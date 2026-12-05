#!/usr/bin/env bash
# `make run`: build the debug app and run it from a dev .app bundle.
#
# Why a bundle at all: macOS only gives UNUserNotificationCenter to a process
# that is a registered app bundle. A bare `cargo run` binary falls back to
# `osascript` notifications, which belong to Script Editor — clicking one opens
# Script Editor and cannot navigate anywhere, so a dev build could never test
# (or use) the "click the alert → jump to that worktree's agent" flow.
#
# The bundle is cheap to rebuild every run: the executable is a *hard link* to
# cargo's output (no 400 MB copy), and only the plist, icon and sounds are
# written. A separate bundle id keeps the dev app's notification permission and
# state apart from an installed openOrchestra.app.
#
# Extra args are passed through to the app. Logs go to this terminal, as with
# `cargo run`.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CRATE="$ROOT/crates/harness-app"
APP="$CRATE/target/debug/openOrchestra Dev.app"
EXE_NAME="openOrchestra-dev"

(cd "$CRATE" && cargo build)

mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# Re-link every run: cargo writes a new inode on each build, so a link made
# last time points at the previous binary.
ln -f "$CRATE/target/debug/harness-app" "$APP/Contents/MacOS/$EXE_NAME"
# `oo`, the command task agents use to work together, sits beside the app:
# the app puts its own folder on each task agent's PATH.
ln -f "$CRATE/target/debug/oo" "$APP/Contents/MacOS/oo"
codesign --force --sign - "$APP/Contents/MacOS/oo" >/dev/null 2>&1 || true
cp "$ROOT/assets/openOrchestra.icns" "$APP/Contents/Resources/openOrchestra.icns"
cp "$CRATE"/sounds/*.wav "$APP/Contents/Resources/"
VOICE_HELPER="$APP/Contents/Helpers/oo-voice"
bash "$ROOT/script/build-voice-helper.sh" "$VOICE_HELPER"
if [ -f "$VOICE_HELPER" ]; then
  codesign --force --sign - "$VOICE_HELPER"
fi
DEVICE_INPUT_HELPER="$APP/Contents/Helpers/oo-device-input"
bash "$ROOT/script/build-device-input-helper.sh" "$DEVICE_INPUT_HELPER"
if [ -f "$DEVICE_INPUT_HELPER" ]; then
  codesign --force --sign - "$DEVICE_INPUT_HELPER"
fi

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>               <string>openOrchestra Dev</string>
  <key>CFBundleDisplayName</key>        <string>openOrchestra Dev</string>
  <key>CFBundleIdentifier</key>         <string>ai.openorchestra.dev</string>
  <key>CFBundleVersion</key>            <string>1</string>
  <key>CFBundleShortVersionString</key> <string>0.0.0-dev</string>
  <key>CFBundlePackageType</key>        <string>APPL</string>
  <key>CFBundleExecutable</key>         <string>${EXE_NAME}</string>
  <key>CFBundleIconFile</key>           <string>openOrchestra</string>
  <key>LSMinimumSystemVersion</key>     <string>12.0</string>
  <key>NSHighResolutionCapable</key>    <true/>
</dict>
</plist>
PLIST

# Sign the bundle. Unsigned, macOS refuses to even ask for notification
# permission (UNErrorDomain error 1, "notifications not allowed"). Signing
# rewrites the linked binary in place, which is harmless: cargo relinks on the
# next change regardless.
#
# With a real identity, not ad hoc: the Keychain trusts an app by its signature,
# and an ad-hoc one changes with every build, so the Linear sign-in asked for
# the login password on each launch and "Always Allow" could never stick.
# Signed by a certificate, the app stays the same app across rebuilds. Uses
# OO_SIGN_IDENTITY when set (a name or SHA-1, as script/notarize-mac.sh takes
# it), else the one valid Developer ID Application identity of OO_TEAM_ID;
# with none, or more than one, it falls back to ad hoc.
OO_TEAM_ID="${OO_TEAM_ID:-HLWNR3FFHW}"
dev_identity() {
  if [ -n "${OO_SIGN_IDENTITY:-}" ]; then
    printf '%s' "$OO_SIGN_IDENTITY"
    return
  fi
  local hashes
  hashes="$(security find-identity -v -p codesigning 2>/dev/null \
            | grep "Developer ID Application: .*($OO_TEAM_ID)\"" \
            | sed -E 's/^[[:space:]]*[0-9]+\)[[:space:]]*([0-9A-F]{40}).*/\1/' || true)"
  [ "$(printf '%s' "$hashes" | grep -c .)" = 1 ] && printf '%s' "$hashes"
}
IDENTITY="$(dev_identity || true)"
if [ -n "$IDENTITY" ] && codesign --force --sign "$IDENTITY" "$APP" >/dev/null 2>&1; then
  echo "(signed with ${IDENTITY:0:8}…)"
else
  [ -n "$IDENTITY" ] && echo "(signing with ${IDENTITY:0:8}… failed; signing ad hoc: the Keychain will ask on every rebuild)"
  codesign --force --sign - "$APP" >/dev/null 2>&1 || echo "(codesign failed; notifications may fall back)"
fi

# Launch through LaunchServices (`open`), not exec: run as a child of the
# terminal, the terminal is the "responsible process" and notification
# permission is judged against it rather than this bundle. `open` detaches
# stdout, so the app logs to a file this script follows — `make run` still
# shows the logs, and Ctrl-C stops the app.
LOG="$CRATE/target/debug/openOrchestra-dev.log"
: > "$LOG"
ENV_ARGS=()
[ -n "${RUST_LOG:-}" ] && ENV_ARGS+=(--env "RUST_LOG=$RUST_LOG")
tail -n +1 -F "$LOG" &
TAIL=$!
trap 'kill $TAIL 2>/dev/null; pkill -f "$APP/Contents/MacOS/$EXE_NAME" 2>/dev/null || true' EXIT INT TERM
open -W -n ${ENV_ARGS[@]+"${ENV_ARGS[@]}"} --stdout "$LOG" --stderr "$LOG" "$APP" --args "$@"
