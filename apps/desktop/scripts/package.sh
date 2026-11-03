#!/usr/bin/env bash
#
# Assemble and code-sign the Slint app into dist/DbClient.app.
#
# Does NOT build. The Makefile owns that: run `make desktop-package`, which runs
# `cargo build --release -p dbclient-desktop` first.
#
# The bundle id (com.ricky.dbclient) is the one the SwiftUI app uses, so Keychain
# items and macOS permission grants carry over.
#
# Signing identity (env CODESIGN_IDENTITY):
#   unset / "-"  -> ad-hoc signature: runs on THIS machine, no Apple account needed.
#   "Developer ID Application: Name (TEAMID)" -> distributable; enables the
#                 hardened runtime, which notarization requires.
set -euo pipefail

APP_NAME="DbClient"
BIN_NAME="dbclient"
APP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"   # apps/desktop
ROOT_DIR="$(cd "$APP_DIR/../.." && pwd)"
DIST="$ROOT_DIR/dist"
BUNDLE="$DIST/$APP_NAME.app"
IDENTITY="${CODESIGN_IDENTITY:--}"
ASSETS="$APP_DIR/assets"
ENTITLEMENTS="$ASSETS/$APP_NAME.entitlements"

BINARY="${DBCLIENT_BINARY:-$ROOT_DIR/target/release/$BIN_NAME}"
if [ ! -x "$BINARY" ]; then
    echo "no release binary at $BINARY — run 'make desktop-package'" >&2
    exit 1
fi

echo "==> Assembling $BUNDLE"
rm -rf "$BUNDLE"
mkdir -p "$BUNDLE/Contents/MacOS" "$BUNDLE/Contents/Resources"
cp "$BINARY" "$BUNDLE/Contents/MacOS/$BIN_NAME"

# Stripped on the bundle's copy so target/release/dbclient stays symbolised, and
# before codesign, because stripping a signed binary invalidates the signature.
# strip preserves LC_UUID, so crash reports still symbolicate against the original.
strip "$BUNDLE/Contents/MacOS/$BIN_NAME"

cp "$ASSETS/Info.plist" "$BUNDLE/Contents/Info.plist"
cp "$ASSETS/AppIcon.icns" "$BUNDLE/Contents/Resources/AppIcon.icns"

# CFBundleVersion carries the commit, so the About panel identifies the exact tree.
BUILD="$(cd "$ROOT_DIR" && git rev-parse --short HEAD 2>/dev/null || echo unknown)"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $BUILD" "$BUNDLE/Contents/Info.plist"

echo "==> Signing (identity: $IDENTITY)"
SIGN_ARGS=(--force --sign "$IDENTITY")
if [ "$IDENTITY" != "-" ]; then
    SIGN_ARGS+=(--options runtime --timestamp)
fi
if [ -f "$ENTITLEMENTS" ]; then
    SIGN_ARGS+=(--entitlements "$ENTITLEMENTS")
fi
codesign "${SIGN_ARGS[@]}" "$BUNDLE"

echo "==> Verifying signature"
codesign --verify --strict --verbose=2 "$BUNDLE"
codesign --display --verbose=2 "$BUNDLE" 2>&1 | sed 's/^/    /'

echo "==> Done: $BUNDLE"
if [ "$IDENTITY" = "-" ]; then
    echo "    Ad-hoc signed. First launch: right-click -> Open (Gatekeeper) or"
    echo "    sign with a Developer ID + notarize for distribution."
fi
echo "    open \"$BUNDLE\""
