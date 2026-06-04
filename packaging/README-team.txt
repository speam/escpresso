StoreHub LAN Thermal Printer Simulator (internal)
=====================================

A virtual ESC/POS thermal-receipt printer for testing POS / Kiosk printing
without real hardware. It opens a preview window and listens on TCP port 9100;
any print job sent to <this-machine-ip>:9100 renders live in the window.

The window title and the top bar show the exact IP a POS on the same network
will discover, e.g. "StoreHub LAN Thermal Printer Simulator — 192.168.1.23:9100".

No installation, no Rust, no dependencies required to run. For Apple Silicon
Macs (M1/M2/M3/...). Includes the local raster-strip-tearing fix.

HOW TO RUN
----------
1. Double-click "First-Run.command".
   It clears the macOS download-quarantine flag and launches the app.
   - If macOS says "cannot verify the developer", right-click the file ->
     Open -> Open. You only need to do this once.
2. A preview window opens; read the IP:port from its title bar and point your
   POS / Kiosk printer setting at that address.
3. (Optional) Drag "StoreHub LAN Thermal Printer Simulator.app" into your Applications folder.

After the first run you can just double-click the app directly.

NOTES
-----
- Listens on 0.0.0.0:9100, i.e. reachable from your LAN, so a device on the
  same Wi-Fi can print to it.
- Based on the open-source escpresso (MIT). github.com/jflaflamme/escpresso
