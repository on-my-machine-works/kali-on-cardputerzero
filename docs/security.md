# Stealth Mode and Web KVM Security

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Stealth Mode and Web KVM Security

Because a cyberdeck is often plugged into unknown or hostile Wi-Fi and Ethernet networks, you can lock down incoming access in seconds:

- **Turn on Stealth Mode**:
  - **On the screen**: open `Menu -> Network -> Stealth mode` (or `Settings -> Stealth mode`) and switch it to **`ON`**. The home screen will show **`[STEALTH]`** at the top.
  - **In a terminal**: run `sudo cz-stealth on` (use `sudo cz-stealth off` to turn it off, or `cz-stealth status` to check).
- **What Stealth Mode does**:
  - **Blocks incoming connections on Wi-Fi, Ethernet, and modem links** (`wlan*`, `lan0`, USB adapters, `ppp*`, and `wwan*`): other people on the network cannot scan your open ports, connect to SSH, or ping your device.
  - **Keeps your own tools working**: all outgoing scans, web requests, and recon tools still work normally, and your USB-C cable (`10.55.0.1`) stays open so you never lock yourself out.
  - **Keeps sharing working**: while [Net Sharing](sharing.md) is on, the shared port still gives its devices addresses (DHCP), names (DNS), and ping. All other incoming connections on that port stay blocked, with or without Stealth Mode.
  - **Hides your identity**: uses a new random MAC address each time you join a Wi-Fi or Ethernet network, randomizes Wi-Fi scan probes, and never sends the `kali-cardputerzero` device name to DHCP routers.
  - **Turns off LAN Web KVM**: if Web KVM was set to `LAN`, Stealth Mode shuts it off automatically until Stealth Mode is turned back off (`USB` Web KVM over the cable still works).
- **Using Web KVM (`:8899`) safely**:
  - Web KVM is **off by default** so nothing listens on port `8899` until you ask for it.
  - Open `Menu -> Network -> Web KVM (:8899)` and press Left/Right to pick **`USB`** (reachable only over `10.55.0.1` USB-C and `127.0.0.1`) or **`LAN`** (reachable on Wi-Fi/Ethernet when Stealth Mode is off).
  - Read the **PIN** shown right on that menu line (for example, `USB: 482910`), open `http://10.55.0.1:8899/` in your browser, and enter the PIN to unlock. [Web KVM in a Browser](web-kvm.md) explains the pages.
  - Switch it back to **`Off`** when you are done, and port `8899` closes right away. `Log out` in the top bar ends the login in one browser only.
- **Choosing the PIN** (`Menu -> Network -> Web KVM PIN`):
  - **`PIN`** shows the PIN. Press `OK` to type your own PIN of 6 to 12 digits. Your own PIN sets `New PIN` to `Never`, so that it stays.
  - **`New PIN`**: **`Each time on`** (the default) makes a new 6-digit PIN each time you turn the Web KVM on from `Off`. A PIN that somebody saw earlier then stops working. **`Never`** keeps the same PIN.
  - **`Make a new PIN`** changes the PIN now.
  - When the PIN changes, every browser must log in again.
- **Wrong PINs**:
  - The Web KVM answers a wrong PIN after 1 second, and all other logins wait during that second. Guesses sent at the same time thus do not go faster.
  - After 10 wrong PINs in a row, the Web KVM refuses all logins for 5 minutes, also with the right PIN. The login page shows how long to wait.
- **The `Desktop` page**: the Web KVM opens the Kali desktop over its own PIN-protected connection. For this, the desktop VNC server (`wayvnc`) listens only on `127.0.0.1`, so no new port opens on the network. Your `Remote VNC (:5900)` setting does not change, and the desktop stops 30 seconds after the last `Desktop` tab closes.
