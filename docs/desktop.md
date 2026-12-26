# Kali Desktop over HDMI or VNC

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Kali Desktop over HDMI or VNC

By default, the Kali tiling desktop (Sway) starts when you connect an HDMI monitor, enable Remote VNC, or open the [Web KVM Desktop page](web-kvm.md#desktop). All three share the same desktop.

Unplugging HDMI leaves Sway running if Remote VNC is enabled or a Web KVM Desktop tab is open. Closing a VNC viewer leaves Remote VNC enabled. To free the memory Sway uses, unplug HDMI, set **`Remote VNC (:5900)`** to **`Off`**, and close all Web KVM Desktop tabs. The Web KVM waits about 30 seconds after the last tab closes before releasing the desktop.

<table>
  <tr>
    <td colspan="2" align="center">
      <img src="media/desktop-sway-tiling.png" width="100%" alt="Kali Sway Tiling Desktop with foot terminal and Interactive Tiling Guide" /><br />
      <sub><b>Sway Tiling Desktop + Tiling Guide</b>: <code>foot</code> terminal, live status bar, and interactive tutorial (~180 MiB of RAM used in total)</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2" align="center">
      <img src="media/desktop-app-launcher.png" width="100%" alt="Kali Cyberdeck Wallpaper and fuzzel App Launcher" /><br />
      <sub><b><code>fuzzel</code> App Launcher (<code>Alt + Space</code>)</b>: searchable Kali app menu and desktop shortcut reference</sub>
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

- **Use CardputerZero as Keyboard & Mouse**: open **`Menu -> Kali Desktop -> Input (Kbd + Mouse)`**. The 1.9" screen shows the workspace, the window, the CPU and RAM use, and shortcut hints.
  - Press **`Ctrl + Alt`** to switch between the keyboard and the mouse.
  - In **Mouse** mode, **`F / Z / X / C`** or the arrows move the cursor, **`Enter`** and **`Backspace`** click, **`Tab`** locks drag, and **`W / S`** scroll.
  - Hold **`Esc`** to go back to the menu.
- **HDMI companion**: while the desktop is on a monitor, the idle screen of the device shows the display type (**`HDMI`** or **`HDMI+VNC`**), the active workspace, and the CPU, RAM, and ZRAM use. The keys of the device work as usual. When you unplug the monitor, the home screen comes back.
- **`Display Mode`** sets the resolution of the monitor and of the VNC desktop: `Auto`, `1080p`, or `720p`. With `Auto`, the monitor uses its preferred resolution, and a VNC desktop with no monitor uses 1024x600. The device keeps your choice for the next start.
- **Connect over VNC (`:5900`)**. The default VNC username and password are both `kali`. On a network that you do not trust, first [change the VNC password and require encryption](security.md#vnc-password).
  - **Over USB cable (`USB`)**: [connect the USB-C cable](usb-and-wireless.md#usb-c-otg-gadget--badusb-cz-usb-gadget--cz-badusb), and set **`Menu -> Kali Desktop -> Remote VNC (:5900)`** to **`< USB >`**. If the device asks to turn on USB Gadget, accept. Then connect your VNC viewer to **`10.55.0.1:5900`**.
  - **Over Wi-Fi / Ethernet (`LAN`)**: set **`Remote VNC (:5900)`** to **`< LAN >`** and connect to **`<device-ip>:5900`**. If the VNC password is still `kali`, the device warns you first.
  - If you see **`Could not save VNC mode`**, the previous setting stays in effect. If you were using **`LAN`**, the desktop may still be reachable over the network. Check that the SD card has free space and is writable, then try again.
  - If the menu shows **`Reboot needed`** or `cz-desktop-ctl vnc status` reports `stuck`, the new setting was saved but VNC failed to stop. Reboot the device to apply the saved setting.
- **Open the desktop in a browser**: turn on the [Web KVM](web-kvm.md) and open its [**`Desktop`**](web-kvm.md#desktop) page. It uses your Web KVM PIN and works even when `Remote VNC (:5900)` is `Off`.
- **Built-in Tiling Guide**: press **`Fn + H`** (`[HELP]`), or click **`[? Guide]`** in the top bar, for an interactive guide and a shortcut list.
- **Customize Sway, `foot`, and `fuzzel`**: the shipped Kali Dark base files live in `/usr/share/czctl/desktop/{sway-config,foot.ini,fuzzel.ini}`. Your files in `~/.config/sway/config`, `~/.config/foot/foot.ini`, and `~/.config/fuzzel/fuzzel.ini` start with an `include` line for those defaults:
  - Add Sway bindings or startup rules in `~/.config/sway/config` or `~/.config/sway/config.d/*.conf`. Use `bar bar-0 { ... }` to adjust the top bar without starting a second bar.
  - Add font, padding, or color overrides below `include=` in `~/.config/foot/foot.ini` and `~/.config/fuzzel/fuzzel.ini`. System updates refresh `/usr/share/czctl/desktop/` and leave `~/.config/` untouched.
  - You can also write a Sway config with no `include` line. The panel, VNC, and Web KVM still work with it.
