StoreHub LAN Thermal Printer Simulator (internal)
=================================================

A virtual ESC/POS thermal printer that runs on a Mac. Point your POS at it like
a real LAN printer — the receipt shows up on screen instead of paper. Universal
build: runs on both Apple Silicon and Intel Macs. No Rust, no install needed.

Requirement: the Mac and the POS must be on the same Wi-Fi / LAN.

FIRST-TIME OPEN (do this once)
------------------------------
macOS blocks apps downloaded from chat/web ("damaged / can't be opened") until
you clear the quarantine flag. This app isn't Apple-notarized, so do this once:

  1. Open Terminal  (press Cmd-Space, type "Terminal", press Enter).
  2. Type this, WITH a space at the end:   xattr -cr
  3. Drag the app "StoreHub LAN Thermal Printer Simulator.app" from Finder into
     the Terminal window — its path fills in automatically.
  4. Press Enter.
  5. Double-click the app — it opens normally now (and every time after).

USE IT
------
  - The window's title bar shows this Mac's address, e.g.
    "StoreHub LAN Thermal Printer Simulator - 192.168.0.104:9100".
  - On the POS, add it like a normal LAN printer using that IP and port 9100.
  - Print a receipt / kitchen docket -> it appears in the window instantly.

NOTES
-----
  - Drag the app into your Applications folder to keep it.
  - If nothing prints: check the Mac and POS are on the same Wi-Fi, and that the
    IP matches the title bar (it can change when the Mac reconnects to Wi-Fi).
  - Based on the open-source escpresso (MIT). github.com/jflaflamme/escpresso
