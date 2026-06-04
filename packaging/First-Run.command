#!/usr/bin/env bash
#
# Double-click me the FIRST time you run the StoreHub Printer Simulator.
#
# macOS quarantines anything downloaded from Slack / a drive / the web. This
# removes that quarantine flag from the app (so Gatekeeper stops blocking it)
# and then launches it. After this you can open the app normally or drag it
# into your Applications folder.
#
cd "$(dirname "$0")"
APP="StoreHub LAN Thermal Printer Simulator.app"
xattr -dr com.apple.quarantine "./$APP" 2>/dev/null || true
open "./$APP"
