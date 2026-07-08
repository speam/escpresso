StoreHub LAN Thermal Printer Simulator (internal)
=================================================

A virtual ESC/POS thermal printer for Mac. Point your POS at it like a real LAN
printer — receipts show on screen instead of paper. Runs on Intel and Apple
Silicon; no install needed. The Mac and the POS must be on the same Wi-Fi / LAN.

INSTALL
-------
  Open the .dmg, drag the app onto Applications, then eject the .dmg.

  First open only: if macOS says the app is "damaged" (it's just unsigned),
  clear it once — open Terminal, type "xattr -cr " (note the trailing space),
  drag the app from Applications into the Terminal window, press Enter. Then
  double-click the app as usual.

USE ONE PRINTER
---------------
  The title bar shows the app version and this Mac's address, e.g.
  "... v0.1.4 — 192.168.0.104:9100". The toolbar status line shows the same
  version and address. On the POS, add a LAN printer with that IP and port 9100.
  Print a receipt / kitchen docket -> it appears in the window instantly.

USE MULTIPLE PRINTERS
---------------------
  To emulate several printers at once (all on port 9100):
    1. Click "+ New printer" in the toolbar.
    2. It auto-picks a free IP, asks for your Mac password once (to add that
       address), and opens another printer window — its title bar shows the
       new IP:9100.
    3. Point each POS printer at the IP shown in its window, port 9100.
  Repeat for more. Closing a printer window removes its IP again (you may be
  asked for your password) so jobs never go to a closed printer; any leftover
  IPs also clear when the Mac restarts.

SAVE A RECEIPT AS PNG
---------------------
  Click "Save PNG" in the toolbar, or press Cmd+S. The whole receipt is saved,
  however long it is — not just the part you can see.

  While it saves, the button turns into a progress bar and the window stays
  usable. You cannot start a second save until the first finishes, so repeated
  clicking never produces a pile of duplicate files. When it is done the file
  name appears next to the button, in green; if something went wrong, a red
  message says what.

  The gear button opens the settings: which folder to save to, how to name the
  files, image scale (1x-4x), and whether to save the whole receipt or only the
  visible part. Very long receipts may be saved at a smaller scale than asked
  for, to keep the image a sane size.

IF NOTHING PRINTS
-----------------
  Check the Mac and the POS are on the same Wi-Fi, and that the IP matches the
  title bar (it can change when the Mac reconnects to Wi-Fi).
