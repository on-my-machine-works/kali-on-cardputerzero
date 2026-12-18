# Web KVM in a Browser

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Web KVM in a Browser

The Web KVM shows the CardputerZero in a browser on a computer or a phone. It has three pages:

- **Screen**: the live screen in a picture of the device. You can type on it with your own keyboard, or tap its keys.
- **Desktop**: the Kali desktop in the browser tab, with no VNC viewer to install.
- **App Deck**: the apps on the device, and the Flipper One apps that you can install.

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

The Web KVM is off by default. A PIN protects it. [Stealth Mode and Web KVM](security.md#stealth-mode-and-web-kvm) explains how the PIN works.

## Turn On the Web KVM

1. Open **Web KVM** from **Network** (or **Settings → Security → Network & USB**). Both open the same menu.
2. On **Mode**, press Left or Right to choose `USB` or `LAN`.
   - `USB` is open only over the USB-C cable. [USB-C OTG Gadget](usb-and-wireless.md) tells how to connect the cable.
   - `LAN` is open on Wi-Fi and Ethernet. Stealth Mode turns it off.
3. Read the **PIN** just below **Mode**.
4. For [HTTPS](#https-and-sudo), open `https://10.55.0.1:8899/` over USB or `https://<device-ip>:8899/` over LAN. With HTTPS off, use `http://` on a trusted connection.
5. Enter the PIN.

<p align="center">
  <img src="media/screen-web-kvm-menu.png" width="380" alt="Web KVM menu on the 1.9-inch screen showing Mode, PIN, New PIN, Regenerate PIN, and HTTPS" /><br />
  <sub><b><code>Network -&gt; Web KVM (:8899)</code></b>: select <code>USB</code> or <code>LAN</code>, read or rotate the PIN, and turn on <code>HTTPS</code></sub>
</p>

The top bar has the three pages, a `Full screen` button, and `Log out`. `Log out` ends the login in this browser only. On a phone, the labels change to icons, so that each button stays large enough to tap.

## HTTPS and sudo

1. Connect the CZ to the network you plan to use. In **Web KVM**, select **HTTPS** and confirm **Enable**. The first time, the CZ creates a self-signed certificate and shows its SHA-256 fingerprint.
2. Set **Mode** to **USB** or **LAN**. Reconnect any open tabs using `https://`.
3. A browser warning is expected. Compare the certificate's SHA-256 fingerprint with **Web KVM → View fingerprint** on the CZ. Only continue if the entire fingerprint matches.

To turn HTTPS off, select **HTTPS** and confirm **Disable**. The CZ keeps your certificate and connection mode. Reconnect using `http://` only on a trusted network. The PIN and screen are unencrypted over HTTP. Re-enabling HTTPS restores the same fingerprint.

The certificate lasts one year. Choose **Regenerate certificate** if it expires or you need a new IP address covered. This replaces the private key and certificate. Verify the new fingerprint before signing in again.

On **Screen** and **App Deck**, HTTPS lets you answer a sudo prompt with your device login password. Only approve actions you requested. All signed-in viewers can see and answer the request. The password stays off the shared screen and keyboard. Over HTTP, answer on the device.

**Managed certificates.** If your browser requires a trusted certificate, install `fullchain.pem` and `privkey.pem` in `/etc/czctl/web-kvm/`. Make the key readable by the shell (`root:kali`, mode `0640`) and run `sudo systemctl restart czctl`. This directory takes priority and requires HTTPS. You can view its fingerprint, but only the administrator can replace it or disable HTTPS. If the files cannot be loaded, Web KVM stays off.

## Screen

**Type on your own keyboard.** Capitals and symbols type as your keyboard shows them, with any keyboard layout. The device gets each character as the US key that types it. A character with no US key, such as `é`, goes only into text fields.

- **Shortcuts**: `Ctrl + C` and other shortcuts work as on the device. `Opt + Tab` (`Alt + Tab`) opens the app switcher.
- **Paste**: paste text into the page. The page types it key by key, and a line break presses `Enter`.
- **The picture**: while you type, the keys of the picture light up. They show how you type the same thing on the device, for example `sym + q` for `~`.

**Click or tap the keys.** You can use a mouse or a touch screen with no keyboard. A modifier (`shift`, `sym`, `fn`, `ctrl`, or `alt`) stays lit for the next key. Click a lit modifier again to release it.

**Use the buttons beside the screen.** The left side has the arrows and `OK`. The right side has `Apps` (the app switcher), `Enter`, and `Esc`.

**Full screen.** The `Full screen` button shows only the device, as large as possible:

- In Chrome and Edge, the page gets all keys, also `Esc`. Hold `Esc` to leave full screen.
- In other desktop browsers, the page fills the window. `Esc` still goes to the device.
- On a phone, full screen turns the device sideways. If the phone cannot turn the page, the device turns in the picture.

On an Android phone, a key gives a short vibration when you press it. After a long press, it vibrates again when you release it.

## Desktop

The `Desktop` page opens the [Kali desktop](desktop.md) in the browser tab with [noVNC](https://novnc.com/). The page logs in to the desktop for you.

<p align="center">
  <img src="media/web-kvm-desktop.png" width="100%" alt="Web KVM Desktop page: the Kali Sway desktop with a terminal and the Tiling Guide" /><br />
  <sub><b>Desktop</b>: the Kali desktop in a browser tab, with no VNC viewer to install</sub>
</p>

- **Start and stop**: if the desktop is not on, the page starts it. The first start takes approximately 6 seconds. When the last `Desktop` tab closes, the desktop stops after 30 seconds, unless HDMI or Remote VNC uses it.
- **Remote VNC**: the page works also when `Remote VNC (:5900)` is `Off`. For the page, the desktop accepts connections only from the device itself (`127.0.0.1`). Thus no new port opens on the network.
- **Size**: the desktop keeps the size from `Menu -> Kali Desktop -> Display Mode`. `Auto` is `1280x720`. The page scales the desktop to fit the window.
- **`Fit window`**: when this button is on, the desktop changes its size to match the window. A large desktop uses more RAM. When you turn the button off, the desktop goes back to its usual size. Each browser keeps its own choice.
- **Full screen**: the same as on the `Screen` page.

On a phone or a tablet, a bar under the desktop gives the keys that a phone keyboard does not have: `Esc`, `Tab`, `Ctrl`, `Alt`, `Super`, and the arrows. `Ctrl`, `Alt`, and `Super` stay lit for the next key. `Type` opens the phone keyboard. A tap on the desktop is a mouse click.

When a phone or a tablet opens the `Desktop` page, the device asks `Use Cardputer as keyboard & mouse?`. Select `Use Input` to type on the CardputerZero keyboard and see the desktop on the phone. A computer has its own keyboard, so the device does not ask.

While the desktop runs, it uses approximately 80 MB more RAM.

## App Deck

The `App Deck` page has two lists:

<p align="center">
  <img src="media/web-kvm-app-deck.png" width="100%" alt="Web KVM App Deck: installed apps on the left, Flipper One apps on the right" /><br />
  <sub><b>App Deck</b>: run the installed apps, or install Flipper One apps from the Flipper App Store</sub>
</p>

- **Installed**: the apps on the device. You can run or remove them.
- **Flipper One Apps**: apps from the [Flipper App Store](https://github.com/flipperdevices/flipctl-apps). They are made for Flipper One, and they also run on the CardputerZero. You can install them.

[Controls, Menus and App Stores](controls.md) tells how to manage apps on the device.

### Capture Traffic with Wireshark

Wireshark on your computer can show the live traffic of the device. The **Live host Wireshark** card shows only when you open the Web KVM over USB, at `10.55.0.1`.

1. Open the card on the `App Deck` page.
2. In **Interface**, select the USB network or the local services (`lo`).
3. Copy the command, and run it in a terminal on your computer.

As an alternative, set **Format** to **Wireshark sshdump settings**. Then type these settings in the **SSH remote capture** dialog of Wireshark. In both cases, your computer logs in over SSH. The capture does not include SSH or Web KVM traffic.

## Tunnel Profile Import

On the `Screen` page, the top bar has a `Tunnel` button. Click `Tunnel` to see the active `cz-tunnel` badge and import a VPN or proxy profile from your browser. You do not need to type keys on the handheld keyboard or hold a phone screen to the rear camera.

The import works only over [HTTPS](#https-and-sudo).

Paste a WireGuard `.conf` block or a proxy URI (`socks5://`, `http://`, `https://`, `ss://`, `vless://`, `trojan://`, or `hy2://`). You can also drop a `.conf` or `.json` file into the drawer. Choose `RAM-Only (ephemeral)` to keep the profile in `/run/cz-tunnel/` until power-off, or choose `Persistent` to save it in `/etc/cz-tunnel/profiles/`. [Proxy, Tunnel and VPN](tunnel.md) explains how to start each scene after you import a profile.
