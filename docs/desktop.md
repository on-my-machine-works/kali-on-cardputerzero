# Kali Desktop over HDMI or VNC

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Kali Desktop over HDMI or VNC

No desktop runs in handheld mode, which saves battery and RAM for pocket tools. When you connect an HDMI monitor, the Kali tiling desktop starts automatically. When you unplug the monitor, the desktop stops. You can also run the desktop without a monitor over VNC, or in a browser tab:

<table>
  <tr>
    <td colspan="2" align="center">
      <img src="media/desktop-sway-tiling.png" width="100%" alt="Kali Sway Tiling Desktop with foot terminal and Interactive Tiling Guide" /><br />
      <sub><b>Sway Tiling Desktop + Tiling Guide</b>: <code>foot</code> terminal, live status bar, and interactive tutorial (~120-150 MiB RAM)</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2" align="center">
      <img src="media/desktop-app-launcher.png" width="100%" alt="Kali Cyberdeck Wallpaper and fuzzel App Launcher" /><br />
      <sub><b><code>fuzzel</code> App Launcher (<code>Opt + Space</code>)</b>: searchable Kali app menu and desktop shortcut reference</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="media/screen-kali-desktop.png" width="380" alt="1.9-inch Kali Desktop Control Menu" /><br />
      <sub><b><code>Kali Desktop</code> Menu</b>: control HDMI/VNC modes, workspaces, layouts, and audio from the 1.9" screen</sub>
    </td>
    <td width="50%" align="center">
      <img src="media/screen-desktop-input.png" width="380" alt="1.9-inch Input Keyboard and Mouse Live HUD" /><br />
      <sub><b><code>Input (Kbd + Mouse)</code> HUD</b>: drive the desktop from the built-in keyboard with live telemetry and shortcuts</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2" align="center">
      <img src="media/screen-idle-hdmi.png" width="380" alt="Idle screen with a monitor connected: display type, workspace, CPU, RAM, and ZRAM use above the network addresses" /><br />
      <sub><b>HDMI companion</b>: the idle screen while the desktop is on a monitor</sub>
    </td>
  </tr>
</table>

- **Use CardputerZero as Keyboard & Mouse**: open **`Menu -> Kali Desktop -> Input (Kbd + Mouse)`** to drive the desktop from the built-in keyboard while seeing workspace, window, CPU/RAM, and shortcut hints on the 1.9" screen. Press **`Ctrl + Opt`** anytime to toggle **Mouse** mode (**`F / Z / X / C`** or Arrows move the cursor, **`Enter` / `Backspace`** click, **`Tab`** locks drag, **`W / S`** scroll), and **hold `Esc`** to return to the 1.9" menu.
- **HDMI companion**: When the desktop is on a monitor, the idle screen of the device shows a second row of values in place of the hostname. The row has the display type (**`HDMI`**, or **`HDMI+VNC`** when VNC is on), the active workspace, and the CPU, RAM, and ZRAM use. The network addresses stay below it, and a line at the bottom shows the path to the **`Input`** screen. The keys of the device work as usual. When you unplug the monitor, the home screen comes back, also during a VNC session.
- **Connect over VNC (`:5900`)**:
  - **Over USB cable (`USB`)**: flip the **left-side USB switch** up to **`SLAVE`**, plug a USB data cable into **`USB-C2` on the right side**, set **`Menu -> Kali Desktop -> Remote VNC (:5900)`** to **`< USB >`** (confirm turning on USB Gadget if prompted), and connect your VNC viewer to **`10.55.0.1:5900`** (`kali` / `kali`).
  - **Over Wi-Fi / Ethernet (`LAN`)**: set **`Remote VNC (:5900)`** to **`< LAN >`** and connect to **`<device-ip>:5900`** (`kali` / `kali`).
- **Open the desktop in a browser**: turn on the [Web KVM](web-kvm.md) and open its **`Desktop`** page. The page starts the desktop and logs in for you, with no VNC viewer to install. It works also when `Remote VNC (:5900)` is `Off`. On a phone, the device asks to be the keyboard and mouse. [Web KVM in a Browser](web-kvm.md#desktop) tells more.
- **Built-in Tiling Guide**: press **`Fn + H`** (`[HELP]`) or click **`[? Guide]`** in the top bar anytime for a quick interactive guide and shortcut cheat-sheet.
