# Web KVM in a Browser

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Web KVM in a Browser

The Web KVM shows the CardputerZero in a browser on a computer or a phone. It has four pages.

- **Screen**: the live screen in a picture of the device. You can type on it with your own keyboard, or tap its keys.
- **Terminal** opens a full-size shell over USB-C.
- **Desktop**: the Kali desktop in the browser tab, with no VNC viewer to install.
- **App Deck**: the apps on the device, and the apps that you can install: Flipper One apps, and the apps in the official CardputerZero AppStore.

<table>
  <tr>
    <td align="center">
      <img src="media/web-kvm-screen.png" width="100%" alt="Web KVM Screen page: the live CardputerZero screen in a picture of the device, with the sym and Q keys lit" /><br />
      <sub><b>Screen</b>: the live screen in a picture of the device. Typing <code>~</code> lights <code>sym</code> and <code>Q</code>, as on the device</sub>
    </td>
  </tr>
  <tr>
    <td align="center">
      <img src="media/web-kvm-phone.png" width="100%" alt="Web KVM Screen page in full screen on a phone held sideways" /><br />
      <sub><b>Full screen on a phone</b>: tap the keys, the arrows, <code>OK</code>, <code>Enter</code>, and <code>Esc</code></sub>
    </td>
  </tr>
</table>

The Web KVM is off by default. A PIN protects it. [Stealth, Passive and Web KVM](security.md#stealth-passive-and-web-kvm) explains how the PIN works.

## Turn On the Web KVM

1. Open **Web KVM** from **Network** (or **Settings → Security → Network & USB**). Both open the same menu.
2. On **Mode**, press Left or Right to choose `USB` or `LAN`.
   - `USB` is open over the USB-C cable and over an active [tunnel](tunnel.md), and closed on Wi-Fi, Ethernet, and modems. [USB-C OTG Gadget](usb-and-wireless.md) tells how to connect the cable.
   - `LAN` is open on Wi-Fi and Ethernet. `Stealth` and `Passive` turn it off.
3. Read the **PIN** just below **Mode**.
4. For [HTTPS](#https-and-sudo), open `https://10.55.0.1:8899/` over USB or `https://<device-ip>:8899/` over LAN. With HTTPS off, use `http://` on a trusted connection.
5. Enter the PIN.

### Use the Web KVM Through a Tunnel

In `USB` mode, the Web KVM also answers at the IPv4 address of the device in a tunnel: on the interfaces `wg*`, `tun*`, `tailscale*`, and `ligolo*`. You can start the tunnel before or after the Web KVM. The address opens in about 5 seconds, and closes when the tunnel stops. The other browsers stay logged in.

Open `http://<tunnel-address>:8899/`, and log in with the PIN. Everybody who can reach the device through the tunnel gets the login page. After the login, all pages work, also **Terminal** and the **Tunnel** button. So use this only with a tunnel that you trust, or set **Mode** to `OFF`. `Stealth` and `Passive` do not change it.

<p align="center">
  <img src="media/screen-web-kvm-menu.png" width="380" alt="Web KVM menu on the 1.9-inch screen showing Mode, PIN, New PIN, Regenerate PIN, and HTTPS" /><br />
  <sub><b><code>Network -&gt; Web KVM (:8899)</code></b>: select <code>USB</code> or <code>LAN</code>, read or rotate the PIN, and turn on <code>HTTPS</code></sub>
</p>

The top bar has the four pages, a `Full screen` button, and `Log out`. `Log out` ends the login in this browser only. On a phone, the labels change to icons, so that each button stays large enough to tap.

## HTTPS and sudo

1. Connect the CZ to the network you plan to use. In **Web KVM**, select **HTTPS** and confirm **Enable**. The first time, the CZ creates a self-signed certificate and shows its SHA-256 fingerprint.
2. Set **Mode** to **USB** or **LAN**. Reconnect any open tabs using `https://`.
3. Your browser shows a warning. Compare the SHA-256 fingerprint of the certificate with **Web KVM → View fingerprint** on the CZ. Continue only if the entire fingerprint matches.

To turn HTTPS off, select **HTTPS** and confirm **Disable**. Over HTTP, the PIN and the screen are not encrypted, so use it only on a trusted network. The CZ keeps your certificate. If you turn HTTPS on again, the fingerprint is the same.

The certificate lasts one year. If it expires, or the CZ has a new IP address, choose **Regenerate certificate**. This replaces the private key and the certificate, so compare the new fingerprint before you log in again.

On **Screen** and **App Deck**, HTTPS lets you answer a sudo prompt with your device login password. Only approve actions that you requested, because all logged-in viewers can see and answer the request. Over HTTP, answer on the device.

**Managed certificates.** If your browser requires a trusted certificate:

1. Install `fullchain.pem` and `privkey.pem` in `/etc/czctl/web-kvm/`.
2. Make the key readable by the shell (`root:kali`, mode `0640`).
3. Run `sudo systemctl restart czctl`.

These files take priority and require HTTPS. Only the administrator can replace them or turn HTTPS off. If the CZ cannot load them, the Web KVM stays off.

## Screen

**Type on your own keyboard.** Capitals and symbols type as your keyboard shows them, with any keyboard layout. The device gets each character as the US key that types it. A character with no US key, such as `é`, goes only into text fields.

- **Shortcuts**: `Ctrl + C` and other shortcuts work as on the device. `Alt + Tab` opens the app switcher.
- **Paste**: paste text into the page. The page types it key by key, and a line break presses `Enter`.
- **The picture**: while you type, the keys of the picture light up. They show how you type the same thing on the device, for example `sym + q` for `~`.

**Click or tap the keys.** You can use a mouse or a touch screen with no keyboard. A modifier (`shift`, `sym`, `fn`, `ctrl`, or `alt`) stays lit for the next key. Tap it again to release it. You can combine modifiers. For example, tap `fn`, `ctrl`, then `8` to send `Ctrl + F8`.

In [Terminal](terminal.md#keyboard-shortcuts), tap `fn` followed by `T` to start a session, `G` to switch sessions, `V` to open recent values, or `H` for help. Use `Fn + Q`, `Fn + W`, and `Fn + E` to review output. On your computer keyboard, `Ctrl + V` pastes from the computer and `Ctrl + Shift + V` opens recent values on the device.

If a held key stops repeating after 10 seconds, release it and press it again. The [repeat limit](controls.md#physical-keymap--gestures) prevents a lost key release from typing indefinitely.

**When the device screen is off**, the page shows `SCREEN OFF` over the picture. The first key only turns the screen on. Then the keys work as usual. While the device is [locked with a password](security.md#lock-the-device), its screen stays dark, but the page and its keys continue to work.

**Use the buttons beside the screen.** The left side has the arrows and `OK`. The right side has `Apps` (the app switcher), `Enter`, and `Esc`.

**Full screen.** The `Full screen` button shows only the device, as large as possible:

- In Chrome and Edge, the page gets all keys, also `Esc`. Hold `Esc` to leave full screen.
- In other desktop browsers, the page fills the window. `Esc` still goes to the device.
- On a phone, full screen turns the device sideways. If the phone cannot turn the page, the device turns in the picture.

On an Android phone, a key gives a short vibration when you press it. After a long press, it vibrates again when you release it.

## Terminal

Set Web KVM to **USB**. On the computer connected by USB-C, log in at `10.55.0.1:8899` and select **Terminal**. The browser opens `term1` and fits the text to your window. This page accepts a shell connection only in USB mode: from USB-C, from loopback, or [through a tunnel](#use-the-web-kvm-through-a-tunnel). In LAN mode, it shows how to connect.

- Select `term1` through `term6` to open or rejoin that [handheld session](terminal.md). **New** starts the first unused session.
- Only one browser terminal can be attached at a time. The handheld and browser share input and output when attached to the same session.
- **Detach**, switching pages or closing the tab leaves the shell running. **Attach** returns to it. Use `exit` to end the shell.

## Desktop

The `Desktop` page opens the [Kali desktop](desktop.md) in the browser tab with [noVNC](https://novnc.com/). The page uses your Web KVM session. It never requests the [VNC password](security.md#vnc-password).

<p align="center">
  <img src="media/web-kvm-desktop.png" width="100%" alt="Web KVM Desktop page: the Kali Sway desktop with a terminal and the Tiling Guide" /><br />
  <sub><b>Desktop</b>: the Kali desktop in a browser tab, with no VNC viewer to install</sub>
</p>

- **Start and stop.** The page starts the desktop if needed. The first start takes about 6 seconds. By default, the desktop stops about 30 seconds after you close the last `Desktop` tab unless an HDMI monitor is connected or Remote VNC is enabled.
- **Remote VNC.** The page also works when `Remote VNC (:5900)` is `Off`. It opens no additional network port. Changing the VNC password leaves this page connected.
- **Size**: the desktop keeps the size from `Menu -> Kali Desktop -> Display Mode`. `Auto` is `1024x600`, which uses less memory and CPU than `1280x720`. The page scales the desktop to fit the window.
- **`Fit window`**: when this button is on, the desktop changes its size to match the window. A large desktop uses more RAM. Each browser keeps its own choice.
- **Frame rate**: the desktop updates up to 15 times each second, here and in a VNC viewer, to save CPU.
- **Full screen**: the same as on the `Screen` page.

On a phone or a tablet, a bar under the desktop gives the keys that a phone keyboard does not have, such as `Esc`, `Tab`, `Ctrl`, `Alt`, `Super`, and the arrows. `Type` opens the phone keyboard. A tap on the desktop is a mouse click.

When a phone or a tablet opens the page, the device asks `Use Cardputer as keyboard & mouse?`. Select `Use Input` to type on the CardputerZero keyboard and see the desktop on the phone.

While the desktop runs, the device uses about 180 MiB of RAM in total, with the tutorial open. This is about 60 MiB more than when it is idle.

## App Deck

The `App Deck` page has three lists. **Installed** loads when you open the page. The other two come from the Internet, so they load only when you select **Load**:

<p align="center">
  <img src="media/web-kvm-app-deck.png" width="100%" alt="Web KVM App Deck: installed apps on the left, the M5 Store on the right" /><br />
  <sub><b>App Deck</b>: run the installed apps, or install apps from the M5 Store and the Flipper App Store</sub>
</p>

- **Installed**: the apps on the device. You can run or remove them.
- **M5 Store**: the apps in the official [CardputerZero AppStore](https://cardputer.cc/). You can install and update them. Each app shows its author, its version, its share code, and what it uses (for example, the network or the camera). Open a category, or type in the filter to find an app.
- **Flipper One Apps**: apps from the [Flipper App Store](https://github.com/flipperdevices/flipctl-apps). They are made for Flipper One, and they also run on the CardputerZero. You can install them.

About the **M5 Store** list:

- The AppStore has two servers with the same apps: a global server, and a mirror in China. The device uses the server that you selected in the settings of the AppStore. If you did not select one, the time zone decides. If the server does not answer, the device uses the other server.
- The device downloads the list and the packages over HTTPS. It compares each package with the SHA-256 checksum in the list, and then installs it with `apt`.
- The apps come from their authors, and installation scripts run as root. Install only the apps that you trust.
- Your browser gets the app icons directly from the AppStore server. Without Internet access on the computer, the list works, but it has no icons.
- An installation that you start here sends no install report to M5Stack.

[Controls, Menus and App Stores](controls.md) tells how to manage apps on the device.

### Capture Traffic with Wireshark

Wireshark on your computer can show the live traffic of the device. The **Live host Wireshark** card works over USB (`10.55.0.1`) and over LAN. The command uses the address that is open in your browser.

1. Open the card on the `App Deck` page.
2. In **Interface**, select one of the interfaces that the device has now, such as `wlan0`, `lan0`, `usb0`, or a tunnel. If you connect an adapter later, select **Refresh**.
3. Copy the command, and run it in a terminal on your computer.

As an alternative, set **Format** to **Wireshark sshdump settings**. Then type these settings in the **SSH remote capture** dialog of Wireshark. In both cases, your computer logs in over SSH. The capture does not include SSH or Web KVM traffic. On an adapter in monitor mode, it includes everything.

### Use the Network of the Device from Your Computer

**Proxy Pivot** gives your computer access to the networks of the CardputerZero over the USB-C cable. For example, you can open a page on the Wi-Fi network that the device uses, while your computer stays on its own network.

1. [Connect the USB-C cable](usb-and-wireless.md#usb-c-otg-gadget--badusb-cz-usb-gadget--cz-badusb), and open the Web KVM at `10.55.0.1`.
2. On the `App Deck` page, under **Proxy Pivot**, select **Start**.
3. In the browser or the program on your computer, set the SOCKS5 proxy to `10.55.0.1`, port `1080`. As an alternative, set the automatic proxy address to `http://10.55.0.1:8899/proxy.pac`.
4. When you are done, select **Stop**.

For one command, use for example `curl --socks5-hostname 10.55.0.1:1080 http://192.168.1.1/`.

- The proxy listens on the USB-C address only. It has no password, so every program and user on the connected computer can use it.
- It stops within a second when you set the USB switch to `HOST`, disconnect the cable, or stop the USB-C network. Then select **Start** again after you connect the cable. It is also off after a restart.
- With `proxy.pac`, your computer connects directly again when the proxy is off.

This is the opposite of [`sidekick`](tunnel.md#scene-1-sidekick-borrow-a-host-proxy-over-usb-c), where the device uses a proxy on your computer.

## Tunnel Profile Import

On **Screen**, open **Tunnel** over HTTPS or in USB mode. The badge shows the live scene and profile. Select one of the six [scenes](tunnel.md) and a profile, then select **Start**. Only **Sidekick** also works without a profile: with **Auto**, it uses the proxy of the computer on USB-C. Changing routes can disconnect the browser. **Verify** checks the exit IP and DNS. **OFF** stops the tunnel and releases its kill-switch.

To add a profile, use [HTTPS](#https-and-sudo). In **Storage**, choose **RAM** to keep it until shutdown or **Disk** to save it on the microSD card. To keep a profile that is in RAM, select it, then select **Save to disk**. Open **Import a profile**, paste a [supported profile](tunnel.md#import-profiles-from-qr-uris-or-files) or drop a file, then select **Import Profile**.
