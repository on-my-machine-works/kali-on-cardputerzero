# Security: Device Lock, Stealth and Web KVM

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Security: Device Lock, Stealth and Web KVM

This page has two parts:

- [Stealth, Passive and Web KVM](#stealth-passive-and-web-kvm): what other people on the network can reach, and how the PIN protects the Web KVM.
- [Lock the Device](#lock-the-device): what a person who holds the device can do. It covers the lock, the login and [VNC passwords](#vnc-password), SSH, `sudo`, the **`Harden`** preset, and [encrypted storage](#encrypted-storage-cz-vault) for `~/captures`.

## Stealth, Passive and Web KVM

On an unknown or hostile network, you can close incoming access in seconds:

- **Choose a mode**:

  | Mode | What it does |
  | :--- | :--- |
  | **`OFF`** | Normal operation |
  | **`Stealth`** | Hides your identity and blocks incoming connections. It locks no tool |
  | **`Passive`** | Does all that `Stealth` does, and also locks the functions that transmit |

  - **On the screen**: open `Menu -> Network -> Stealth mode` (or `Settings -> Security -> Network & USB -> Stealth mode`). Press **OK** to open the list, select a mode, then press **OK** again. `Esc` or `4` closes the list and changes nothing. The top of the home screen shows **`[STEALTH]`** or **`[PASSIVE]`**.
  - **In a terminal**: run `sudo cz-stealth stealth`, `sudo cz-stealth passive`, or `sudo cz-stealth off`. `cz-stealth status` shows the mode. `cz-stealth on` is the same as `stealth`.
- **What `Stealth` and `Passive` do**:
  - **Block incoming connections** on Wi-Fi, Ethernet, USB network adapters, and modem links. Other people on the network cannot scan your open ports, connect to SSH, or ping your device. In `Stealth` (not `Passive`), TCP port `1234` stays reachable while a [`Radio SDR` `IQ Server`](radio.md#stream-to-a-computer) listens on a LAN address.
  - **Keep your connections working**: web requests and the tools that you run in a terminal work as usual. The USB-C gadget link (`usb0`, `10.55.0.1`) stays open and answers a ping, so you cannot lock yourself out.
  - **Keep sharing working**: [Net Sharing](sharing.md) still gives its devices addresses (DHCP), names (DNS), and ping.
  - **Hide your identity**: each time you join a network, the device uses a new random MAC address. NetworkManager randomizes Wi-Fi scan probes. By default, NetworkManager and the Jack Profiler lease test omit the DHCP hostname. Saved network settings can override the NetworkManager default. If you choose a [`MAC Address`](usb-and-wireless.md#wireless-monitor-mode--kali-toolsets) for a network, Stealth mode does not change it. With `Per Network`, `Per Port`, or `Custom`, that network can recognize your device.
  - **Turn off LAN Web KVM** until you select `OFF`. Web KVM in `USB` mode still works, over USB-C and over a tunnel.
  - **Start no scan on their own**: the `Wi-Fi` list shows the networks that the device already knows about, and `Wardrive` only listens.
- **What only `Passive` does**: it [locks the functions that transmit](#what-passive-locks) in the menus and apps, and pauses internet time. In `Stealth`, these functions work when you start them. For example, press `6` in the `Wi-Fi` list to scan.
- **M5 AppStore install reports are off**, in all modes. Newer versions of the M5 AppStore can tell M5Stack which apps you install, with a hash of the device serial number. Kali Cyberdeck sets `M5APPSTORE_INSTALL_REPORT_URL=off` to prevent this.
- **Using Web KVM (`:8899`) safely**:
  - Web KVM is **off by default**, so nothing listens on port `8899`.
  - Open **Web KVM** from **Network**, and set **Mode** to **`USB`** (loopback, USB-C, and [active tunnels](web-kvm.md#use-the-web-kvm-through-a-tunnel)) or **`LAN`** (Wi-Fi and Ethernet, in the `OFF` mode).
  - Enter the **PIN** shown below **Mode** in your browser. Over HTTP, the PIN and the session are not encrypted. On shared networks, use [HTTPS](web-kvm.md#https-and-sudo).
  - When you are done, set **Mode** to **OFF**. Port `8899` closes immediately. `Log out` in the top bar ends the login in one browser only.
- **Choosing the PIN** in **Web KVM**:
  - **`PIN`** shows the current PIN. Press **OK**, enter 6 to 12 digits, then press **Enter** to save. This sets **New PIN** to **Never**.
  - **`New PIN`**: **`Each time on`** (the default) makes a new 6-digit PIN each time you turn the Web KVM on. **`Never`** keeps the same PIN.
  - **`Regenerate PIN`** immediately replaces the current PIN with a random 6-digit PIN.
  - When the PIN changes, every browser must log in again.
- **Wrong PINs**:
  - The Web KVM answers a wrong PIN after 1 second, and all other logins wait during that second.
  - After 10 wrong PINs in a row, it refuses all logins for 5 minutes, also with the right PIN.
- **The `Desktop` page** opens the Kali desktop over the same PIN-protected connection. It opens no new port on the network, and does not change your `Remote VNC (:5900)` setting.

### What Passive Locks

In the apps, a locked button shows `[LOCKED]`. The tools that you run in a terminal are not locked. `Stealth` locks nothing in this table.

| Where | Locked | Still works |
| :--- | :--- | :--- |
| `Date & Time` | `Automatic Time`. It asks internet servers for the time on its own, and their names show that the device runs a Debian system. It continues when you leave `Passive` | The hardware clock, `Set Date & Time`, and `Sync` in `GNSS & Time` |
| `Wi-Fi` | New scans. The list shows only the networks that the device already knows about | Joining and using a network |
| `Net Sharing` | Starting the hotspot. A hotspot that is already on stays on | Sharing over Ethernet |
| `Bluetooth & BLE` | Turning on Bluetooth, scanning, pairing, and connecting | Turning Bluetooth off |
| `BT/USB HID Pad` | Bluetooth | USB-C |
| `IR Arsenal` | `Send` | `Learn` |
| `NFC` | Reading and emulating tags, and the [`libnfc` bridge](radio.md#libnfc-tools), also from a terminal. A running action stops | Saved tags |
| `Sub-GHz Scout`, `LoRa Inspector` | Transmitting. A running replay stops | Receiving |
| `Mesh` | The Meshtastic service, `Setup`, and a change of the region. `Passive` stops the service, and you start it again yourself later | Reading saved messages, and seeing the region |
| `Wardrive` | Active scans, the Bluetooth scan, and the handshake capture | The Wi-Fi scan, which then only listens |
| `Radio SDR` | The `IQ Server` on Wi-Fi and Ethernet | Receiving |
| `Net Map`, `Looking Glass` | Scans and queries | The list of known neighbors, and older results |
| `Jack Profiler` | `Lease` and `Clone` | Listening |
| `Probe Bench` | The I2C scan | `UART RX` and `Rails` |

## Lock the Device

Open `Settings -> Security` to review or change these settings.

- **`Device Lock`** lets you choose how to unlock the device, how long it waits before locking automatically, and whether it locks at boot.
- **`Login & Access`**: manages the login and VNC passwords, **`sudo`**, **`SSH`**, and the SSH host keys.
- **`Network & USB`**: sets **`Stealth mode`**, opens **`Web KVM`**, and cycles **`USB Gadget`**.
- **`Encrypted Storage`**: keeps `~/captures` in an [encrypted vault](#encrypted-storage-cz-vault).
- **`Hardening`**: opens **`Harden`** (all drop-box changes in one step) and **`Undo Harden`** (the image defaults).

<table>
  <tr>
    <td width="50%" align="center">
      <img src="media/screen-security.png" width="380" alt="Security menu showing Device Lock, Login and Access, Network and USB, Encrypted Storage, and Hardening" /><br />
      <sub><b><code>Settings -&gt; Security</code></b>: status of the lock, account access, network and USB ports, encrypted storage, and hardening</sub>
    </td>
    <td width="50%" align="center">
      <img src="media/screen-device-unlock.png" width="380" alt="Device locked login password prompt" /><br />
      <sub><b><code>Device locked</code></b>: login password prompt with <code>Alt</code> to peek and wait times after wrong guesses</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="media/screen-login-access.png" width="380" alt="Login and Access menu showing Login Password, Generate Password, sudo, SSH, Regenerate SSH Host Keys, and VNC Password" /><br />
      <sub><b><code>Login &amp; Access</code></b>: the login and VNC passwords, <code>sudo</code>, SSH, and the SSH host keys</sub>
    </td>
    <td width="50%" align="center">
      <img src="media/screen-generated-password.png" width="380" alt="Generated sample password with its QR code and the Cancel, Hide QR, and Apply keys" /><br />
      <sub><b><code>Generate Password</code></b>: save the new password with your phone, then press <code>Apply</code> (sample password)</sub>
    </td>
  </tr>
</table>

- **To lock the device**: hold **`Tab`** for `1.2s` from any screen. The lock screen shows `Device Locked`, `Press TAB or ENTER`, `to unlock`. Then the panel goes dark.
- **`Device Lock -> Unlock With`**: press **OK** to open the list. Select an option, then press **OK** again.
  - **`TAB or ENTER`** (the default): **`Tab`**, **`Enter`**, or the **`Unlock`** soft key unlocks the device. This prevents accidental key presses in a bag. Anyone holding the device can unlock it.
  - **`Password`**: the same keys open a field for your login password. Enter your login password once to enable this option.
- **When the device is locked with `Password`**:
  - Any key shows the lock screen for 4 seconds. It hides the status bar, the menus, and the apps behind it.
  - **`Tab`** or **`Enter`** opens the password field. **`Esc`** erases the text and goes back to the lock screen. After 30 seconds with no key, the panel goes dark again.
  - After a wrong password, the text stays in the field, so you can correct it and press **`Enter`** again.
  - After 5 wrong passwords in a row, you must wait 30 seconds. Each wrong password after that doubles the wait, to a maximum of 30 minutes. A reboot does not reset the count.
  - [MTP](usb-and-wireless.md#share-files-over-mtp) pauses while locked. Unlock to start or resume sharing `~/Public`. USB Ethernet stays up.
  - Unlock the device before starting apps that take control of the screen or keyboard, such as `Terminal` and `M5 Launcher`.
  - The [Web KVM](web-kvm.md) still works, because it has its own PIN. It shows the shell, not the lock screen, and waits while the lock screen is on the panel. To stop this access, set its **Mode** to **`OFF`** before you lock.
- **`Device Lock -> Auto-Lock`**: press Left/Right to select **`OFF`**, **`1m`**, **`5m`**, **`15m`**, or **`30m`**. If no key on the device is pressed for this time, the device locks.
- **`Device Lock -> Lock at Boot`**: if this is **`ON`**, the device is locked each time the shell starts.
- **`Login & Access`** shows the account and remote login state:
  - **`Login Password`**: **`Default`** while the password is still `kali`, then **`Changed`**. Press **OK** to [change the password](#change-the-login-password).
  - **`Generate Password`** makes a random 12-character login password:
    1. Type the current password.
    2. Save the new password from the screen, or press **`Show QR`** (`6`) and scan it with your phone.
    3. Press **`Apply`** (`8`) to use it. If you press **`Cancel`** (`4`), or no key for 30 seconds, the password does not change.
  - **[`VNC Password`](#vnc-password)** shows **`Default`** for `kali` and **`Changed`** for a generated or manually chosen password. Press **OK** to show, change, or generate the password.
  - **`Regenerate SSH Host Keys`** replaces the keys that identify the device to SSH clients. See [Replace the SSH host keys](#replace-the-ssh-host-keys).
  - **`sudo`**: **`No password`** or **`Asks password`**. Press **OK** to open the list. See [Make sudo ask for the password](#make-sudo-ask-for-the-password).
  - **`SSH`**: **`OFF`** (also after a reboot), **`Password login`**, or **`Keys only`** (see [Let only your keys log in over SSH](#let-only-your-keys-log-in-over-ssh)). Press **OK** to open the list.
- **`Network & USB`** shows and controls external ports:
  - **`Stealth mode`**: **`OFF`**, **`Stealth`**, or **`Passive`**. Press **OK** to open the list. See [Stealth, Passive and Web KVM](#stealth-passive-and-web-kvm).
  - **`Web KVM`**: **`OFF`**, or the mode and the protocol with **`+ PIN`**, for example `USB / HTTPS + PIN`. Press **OK** to open the Web KVM menu.
  - **`USB Gadget`**: **`OFF`**, or the active USB mode (`NET`, `HID`, `COMBO`, `MTP`). Press Left/Right or **OK** to cycle it.

> [!CAUTION]
> The default password `kali` is publicly known. If **`Login Password`** shows **`Default`**, [change the login password](#change-the-login-password) before enabling password unlock.

### Change the Login Password

The lock screen, `sudo`, and SSH use your login password. Changing it leaves the separate [VNC password](#vnc-password) unchanged.

1. Open `Settings -> Security -> Login & Access`, select **`Login Password`**, and press **OK**.
2. Type the current password, and press **`Enter`**. Wrong passwords count the same as on the lock screen.
3. Type the new password, and press **`Enter`**. It must have 6 or more characters.
4. Type the new password again, and press **`Enter`**. If the two do not match, start again from step 3.

The device shows `Password changed.` for 2 seconds. Press **`Esc`** at any step to stop. Then the password does not change.

If you forget the password, open `Terminal` and run `sudo passwd kali`. This works only while the **`sudo`** row shows **`No password`**. If `sudo` asks for the password, see [If you forget the password](#if-you-forget-the-password).

### VNC Password

VNC viewers log in with the username `kali` and the password `kali`, until you change the password. Open `Kali Desktop -> VNC Password` or `Settings -> Security -> Login & Access -> VNC Password`. For the first three rows, confirm your **device login password** on the handheld.

- **Show Password** displays the current password on the handheld for up to 30 seconds without a key press. Press **Show QR** (`6`) to scan it or **Back** (`4`) to close.
- **Change Password** asks you to enter the new password twice. Use 12 to 32 printable ASCII characters without spaces. Choose a password different from your login password.
- **Generate Password** creates a random 12-character password. Save it or scan its QR code, then press **Apply** (`8`). **Cancel** (`4`), **Esc**, or 30 seconds of inactivity leaves the old password in place.
- **Encryption** lets you choose between two settings.
  - **Default** allows older viewers to connect without encryption. The viewer chooses the connection method. Many older viewers check only the first 8 characters of the password.
  - **Required** only accepts encrypted connections. If an older viewer stops connecting after you run **Harden**, use a viewer that supports encryption, such as TigerVNC.

If the **Encryption** row shows **Custom**, the saved WayVNC settings match neither option. Leave the row unchanged to keep them, or choose **Default** or **Required** to replace them.

Changing the password or encryption disconnects [USB and LAN viewers](desktop.md). Reconnect with the new settings.

WayVNC stores the password in plain text in `~/.config/czctl/wayvnc/config`. Anyone with a shell as `kali` or root can read it, so [change the default login password](#change-the-login-password) too. The Web KVM Desktop page uses its own PIN-protected connection. Changing the VNC password leaves those browser sessions open.

If you configured WayVNC to use PAM, the row shows **PAM**, and this menu cannot show or change the password. **Undo Harden** then stops at the VNC step. If the row shows **Unknown**, the device could not read the WayVNC settings.

### Let Only Your Keys Log In over SSH

With **`Keys only`**, SSH does not accept passwords. Only a computer that has a private key can log in. The private key stays on that computer. The device keeps only the public key, in `~/.ssh/authorized_keys`.

1. On your computer, make a key if you do not have one: `ssh-keygen -t ed25519`.
2. While SSH accepts passwords, copy the public key to the device: `ssh-copy-id kali@<device address>`.
3. Make sure that `ssh kali@<device address>` logs in without the password.
4. On the device, open `Settings -> Security -> Login & Access -> SSH`, and select **`Keys only`**. The device shows how many keys can log in, and the name of the first key.
5. Make sure that these are your keys, then select **`Apply`**.

If the device has no key, or if other users can write to the key file or its folders, the setting does not change. The device tells you the cause.

You can also put the public key on the SD card before the first boot: `sudo DEPLOY_SSH_DEV=/dev/sdX ./build.sh deploy-ssh`.

If you lose your key, use the keyboard of the device or the [Web KVM](web-kvm.md): select **`Password login`** in the **`SSH`** row. You can also use `sudo cz-harden ssh password` in a terminal.

> [!NOTE]
> The SSH settings are in `/etc/ssh/sshd_config.d/10-cz-harden.conf`. The device tests each change with `sshd -t` before SSH uses it. A connection that is open stays open.

- **Headless setups and lockout recovery (`cz-ui-ensure`)**: if you disable `czctl.service` while `ssh.service` (or `APPLaunch` / a display manager) is enabled or active, `cz-ui-ensure` keeps `czctl.service` off. To opt out unconditionally, set `UI_MODE=headless` in `/etc/default/cz-ui-mode` and run `sudo systemctl disable --now czctl.service`. (`systemctl mask` does not work for this unit, because its file is in `/etc/systemd/system`.) If `czctl.service`, SSH, and all alternate UIs are disabled at once, `cz-ui-ensure` logs a warning and re-enables `czctl.service` at boot so the pocket unit is never left without local or remote access.

### Replace the SSH Host Keys

SSH clients use the host keys to identify the device. Each new image makes its own host keys at the first boot.

1. If your SSH client shares one connection (`ControlMaster`), close that connection: `ssh -O exit kali@<device address>`. If it stays open, the client does not see the new key.
2. On the device, open `Settings -> Security -> Login & Access`, select **`Regenerate SSH Host Keys`**, and press **OK**.
3. Select **`Replace`**, and type the login password. After a maximum of 10 seconds, the device shows the fingerprint of the new ED25519 key.
4. Connect with SSH again. If your client knows the old key, it shows a warning.
5. Compare the fingerprint that the client shows with the fingerprint on the device.
6. If they are the same, remove the old key from your computer: `ssh-keygen -R <device address>`. Then connect again.

To see the fingerprint again, run `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` on the device.

### Make sudo Ask for the Password

By default, `sudo` runs all commands as `root` without a password. A person who can use your login or your keyboard then has full control of the device. With **`Asks password`**, `sudo` asks for the login password.

1. If **`Login Password`** shows **`Default`**, [change the password](#change-the-login-password) first. The device requires a non-default login password before you can enable password prompts for `sudo`.
2. Open `Settings -> Security -> Login & Access`, select **`sudo`**, and press **OK**.
3. Select **`Asks password`**, and press **OK**. Then select **`Apply`**.
4. Type the login password, and press **`Enter`**.

When `sudo` asks for the password:

- **In a terminal and over SSH**, `sudo` asks for the password as on other Linux computers.
- **In the menus**, the settings that need `root` ask for the password on the screen of the device. Over [HTTPS](web-kvm.md#https-and-sudo), you can also type the password in the Web KVM. Over HTTP, the Web KVM shows `Enter your password on the device.`
- **Apps that borrow hardware**, for example `BT/USB HID Pad`, ask for the password on the screen, over the app. Then the app continues.
- **Some actions do not ask**: the shell uses a fixed list of `root` commands for its own functions. The list is in `/etc/sudoers.d/czctl-helpers`. `Packet Lens` captures without `root`, through the `wireshark` group.

To restore passwordless access, select **`No password`** in the **`sudo`** row and enter your password once.

The device rejects changes that would lock you out of `sudo` or leave another rule granting passwordless access. If it rejects a change, it explains why and keeps the previous setting.

> [!NOTE]
> In a terminal, use `sudo cz-harden sudo ask` or `sudo cz-harden sudo open`. The setting is in `/etc/sudoers.d/kali-nopasswd`: with **`Asks password`**, the line `kali ALL=(ALL) NOPASSWD:ALL` starts with `#`.

### Harden the Device

Before leaving the device unattended, open `Settings -> Security -> Hardening`, select **`Harden`**, and press **OK**. Review the proposed changes before applying them.

- **A new login password**, if the password is still `kali`.
- **Remote VNC turns off**, and its [encryption](#vnc-password) is **`Required`**. Harden replaces the default VNC password (`kali`) with a random password. It keeps any password you already set or generated. You can see the current password under `Kali Desktop -> VNC Password -> Show Password`.
- **The lock asks for the password**, also at boot (**`Unlock With`** is **`Password`**, and **`Lock at Boot`** is **`ON`**).
- **Auto-Lock** changes from **`OFF`** to **`5m`**. If you already chose a timeout, Harden keeps it.
- **`sudo` asks for the password.**
- **SSH switches to keys only** if you have an authorized key. The device shows the key name. If SSH is **`OFF`**, it stays off.

Then press the button on the right:

- **`Next`** shows if the password is still `kali`. Type the current password, then the new password two times.
- **`Apply`** shows if you already changed the password. Type the login password.

The device shows `Device hardened.` If nothing is left to change, the device shows `Nothing left to harden.`

If a step fails, the device shows `Hardening stopped.` and the cause. Earlier changes stay in place. If **Harden** or **Undo Harden** cannot turn off [Remote VNC](desktop.md), it stops before changing the VNC password or encryption. Resolve the VNC error, then run the preset again.

Both presets leave Web KVM, the USB gadget, and Stealth mode unchanged. Turn off Web KVM separately to close browser sessions.

In a terminal, `sudo cz-harden harden` applies the VNC, SSH, and `sudo` changes. Change the login password first with `passwd`. Use the menu to apply the lock settings too.

### Undo Harden

**`Undo Harden`** restores the default credentials and access settings for testing. Open `Settings -> Security -> Hardening`, select **`Undo Harden`**, and press **OK**. The device shows the settings that it will change:

- **The login password** changes back to `kali`.
- **Remote VNC turns off**. The VNC username and password change back to `kali`, and the encryption to **`Default`**.
- **The lock and `sudo` stop asking for the password**: **`Unlock With`** is **`TAB or ENTER`**, **`Lock at Boot`** is **`OFF`**, **`Auto-Lock`** is **`OFF`**, and `sudo` needs no password.
- **SSH is on, with password login.**

Select **`Apply`**, then type the login password. The device shows `Settings back to default.` Running `sudo cz-harden undo` in a terminal restores the same settings, including the lock. If the device is locked, it unlocks at once, and a wait after wrong passwords ends. The next time you lock the device, use **Tab** or **Enter** to unlock it.

> [!CAUTION]
> After **`Undo Harden`**, anyone who can reach SSH can log in with the public password `kali`. Change both passwords before you use an untrusted network or turn Remote VNC back on.

### If You Forget the Password

While `sudo` asks for the password and the lock uses **`Password`**, the device cannot help you without the password. Use the SD card:

1. Shut down the device, and put the SD card into a Linux computer.
2. On the root partition, open `/etc/sudoers.d/kali-nopasswd` as `root`. Remove the `#` from the start of the line `#kali ALL=(ALL) NOPASSWD:ALL`.
3. Write `keys` into `/home/kali/.config/czctl/lock_unlock`. Then **`Tab`** or **`Enter`** unlocks the device.
4. Put the SD card back into the device, and start it.
5. Open `Terminal` and run `sudo passwd kali`.

> [!CAUTION]
> A person who has your SD card can do the same steps. The lock and the password do not protect the files on the SD card. To protect `~/captures`, use [encrypted storage](#encrypted-storage-cz-vault).

## Encrypted Storage (`cz-vault`)

The storage vault encrypts everything in `~/captures`, such as packet captures, scan history, terminal notes, and Field Camera photos. It is off by default. To set it up, open `Settings -> Security -> Encrypted Storage`.

[Encrypted Storage](vault.md) explains how to create, lock, and remove the vault. It also tells how to keep it on a USB drive, and how to set an [emergency wipe PIN](vault.md#emergency-wipe-pin).
