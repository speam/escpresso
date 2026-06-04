#!/usr/bin/env bash
#
# Build a self-contained, double-click-to-run macOS .app for the
# StoreHub LAN Thermal Printer Simulator (the virtual ESC/POS printer).
#
# Target: Apple Silicon (arm64). The RESULT needs no Rust and no dependencies
# to run — only this build step needs the Rust toolchain.
#
# The build includes whatever is checked out in the working tree (currently the
# local "raster-strip-tearing" fix).
#
# Want Intel support too? Run once: rustup target add x86_64-apple-darwin
# then build both targets and merge the two binaries with `lipo`.
#
# Usage:  bash packaging/build-app.sh
#
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$(pwd)"
APPNAME="StoreHub LAN Thermal Printer Simulator"
APP="$ROOT/dist/$APPNAME.app"
ARM="$ROOT/target/aarch64-apple-darwin/release/escpresso"

echo "==> Compiling release binary (arm64)"
cargo build --release --target aarch64-apple-darwin

echo "==> Ensuring app icon exists"
if [ ! -f "$ROOT/packaging/AppIcon.icns" ] || \
   [ "$ROOT/packaging/icon.svg" -nt "$ROOT/packaging/AppIcon.icns" ]; then
  bash "$ROOT/packaging/make-icon.sh"
fi

echo "==> Assembling $APPNAME.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$ARM" "$APP/Contents/MacOS/escpresso"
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
cp "$ROOT/packaging/First-Run.command" "$STAGE/"
chmod +x "$STAGE/First-Run.command"
cp "$ROOT/packaging/README-team.txt" "$STAGE/README.txt"
( cd "$ROOT/dist" && ditto -c -k --sequesterRsrc --keepParent "$APPNAME" "StoreHub-LAN-Thermal-Printer-Simulator.zip" )

echo
echo "Done."
echo "  App: $APP"
echo "  Zip: $ZIP   <-- share this with the team"
