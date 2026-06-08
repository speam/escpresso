#!/usr/bin/env bash
#
# Build a self-contained, double-click-to-run macOS .app for the
# StoreHub LAN Thermal Printer Simulator (the virtual ESC/POS printer).
#
# Target: universal (Apple Silicon arm64 + Intel x86_64). The RESULT needs no
# Rust and no dependencies to run — only this build step needs the Rust
# toolchain, with both targets installed:
#     rustup target add x86_64-apple-darwin
#
# The build includes whatever is checked out in the working tree (currently the
# local "raster-strip-tearing" fix).
#
# Usage:  bash packaging/build-app.sh
#
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$(pwd)"
APPNAME="StoreHub LAN Thermal Printer Simulator"
APP="$ROOT/dist/$APPNAME.app"
ARM="$ROOT/target/aarch64-apple-darwin/release/escpresso"
X86="$ROOT/target/x86_64-apple-darwin/release/escpresso"

echo "==> Compiling release binaries (arm64 + x86_64)"
cargo build --release --target aarch64-apple-darwin
cargo build --release --target x86_64-apple-darwin

echo "==> Ensuring app icon exists"
if [ ! -f "$ROOT/packaging/AppIcon.icns" ] || \
   [ "$ROOT/packaging/icon.svg" -nt "$ROOT/packaging/AppIcon.icns" ]; then
  bash "$ROOT/packaging/make-icon.sh"
fi

echo "==> Assembling $APPNAME.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create -output "$APP/Contents/MacOS/escpresso" "$ARM" "$X86"
chmod +x "$APP/Contents/MacOS/escpresso"
cp "$ROOT/packaging/Info.plist" "$APP/Contents/Info.plist"
cp "$ROOT/packaging/AppIcon.icns" "$APP/Contents/Resources/AppIcon.icns"
printf 'APPL????' > "$APP/Contents/PkgInfo"

echo "==> Ad-hoc code-signing (no Apple Developer certificate required)"
codesign --force --deep --sign - "$APP"
codesign --verify --deep --strict "$APP" && echo "    signature OK"
echo "    archs: $(lipo -archs "$APP/Contents/MacOS/escpresso")"

echo "==> Packaging zip for sharing"
STAGE="$ROOT/dist/$APPNAME"
ZIP="$ROOT/dist/StoreHub-LAN-Thermal-Printer-Simulator.zip"
rm -rf "$STAGE" "$ZIP"
mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
cp "$ROOT/packaging/README-team.txt" "$STAGE/README.txt"
( cd "$ROOT/dist" && ditto -c -k --sequesterRsrc --keepParent "$APPNAME" "StoreHub-LAN-Thermal-Printer-Simulator.zip" )

echo "==> Building DMG (drag-to-Applications; preserves +x bit, unlike zip)"
# A DMG is the more robust hand-off: it keeps the executable permission bit and
# bundle integrity that chat/email transfers strip from a plain zip, and gives
# users the familiar drag-into-Applications install. It does NOT remove the
# Gatekeeper first-open step — the app is only ad-hoc signed, not notarized — so
# README-team.txt still documents the one-time `xattr -cr` unquarantine.
DMG="$ROOT/dist/StoreHub-LAN-Thermal-Printer-Simulator.dmg"
DMGSTAGE="$ROOT/dist/dmg-stage"
rm -rf "$DMGSTAGE" "$DMG"
mkdir -p "$DMGSTAGE"
cp -R "$APP" "$DMGSTAGE/"
cp "$ROOT/packaging/README-team.txt" "$DMGSTAGE/README.txt"
ln -s /Applications "$DMGSTAGE/Applications"   # drag target inside the DMG window
hdiutil create \
  -volname "$APPNAME" \
  -srcfolder "$DMGSTAGE" \
  -fs HFS+ \
  -format UDZO \
  -ov \
  "$DMG" >/dev/null
rm -rf "$DMGSTAGE"

echo
echo "Done."
echo "  App: $APP"
echo "  DMG: $DMG   <-- share this with the team (recommended)"
echo "  Zip: $ZIP"
