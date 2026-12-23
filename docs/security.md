# Security: Device Lock, Stealth Mode and Web KVM

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Security: Device Lock, Stealth Mode and Web KVM

This page has two parts:

- [Stealth Mode and Web KVM](#stealth-mode-and-web-kvm): what other people on the network can reach, and how the PIN protects the Web KVM.
- [Lock the Device](#lock-the-device): what a person who holds the device can do. It covers the lock, the login and [VNC passwords](#vnc-password), SSH, `sudo`, the **`Harden`** preset, and [encrypted storage](#encrypted-storage-cz-vault) for `~/captures`.

## Stealth Mode and Web KVM

On an unknown or hostile network, you can close incoming access in seconds:

- **Turn on Stealth Mode**:
  - **On the screen**: open `Menu -> Network -> Stealth mode` (or `Settings -> Security -> Network & USB -> Stealth mode`) and switch it to **`ON`**. The home screen will show **`[STEALTH]`** at the top.
  - **In a terminal**: run `sudo cz-stealth on` (use `sudo cz-stealth off` to turn it off, or `cz-stealth status` to check).
- **What Stealth Mode does**:
  - **Blocks incoming connections** on Wi-Fi, Ethernet, and modem links. Other people on the network cannot scan your open ports, connect to SSH, or ping your device.
  - **Keeps your own tools working**: outgoing scans and web requests work as usual. The USB-C link (`10.55.0.1`) stays open, so you cannot lock yourself out.
  - **Keeps sharing working**: [Net Sharing](sharing.md) still gives its devices addresses (DHCP), names (DNS), and ping.
  - **Hides your identity**: each time you join a network, the device uses a new random MAC address. NetworkManager randomizes Wi-Fi scan probes. By default, NetworkManager and the Jack Profiler lease test omit the DHCP hostname. Saved network settings can override the NetworkManager default.
  - **Turns off LAN Web KVM** until you turn Stealth Mode off. Web KVM over `USB` still works.
- **M5 AppStore install reports are off**, with or without Stealth Mode. Newer versions of the M5 AppStore can tell M5Stack which apps you install, with a hash of the device serial number. Kali Cyberdeck sets `M5APPSTORE_INSTALL_REPORT_URL=off` to prevent this.
- **Using Web KVM (`:8899`) safely**:
  - Web KVM is **off by default**, so nothing listens on port `8899`.
  - Open **Web KVM** from **Network**, and set **Mode** to **`USB`** (loopback and USB-C only, including while a tunnel is active) or **`LAN`** (Wi-Fi and Ethernet, when Stealth Mode is off).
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

## Lock the Device

Open `Settings -> Security` to review or change these settings.

- **`Device Lock`** lets you choose how to unlock the device, how long it waits before locking automatically, and whether it locks at boot.
- **`Login & Access`**: manages the login and VNC passwords, **`sudo`**, **`SSH`**, and the SSH host keys.
- **`Network & USB`**: toggles **`Stealth mode`**, opens **`Web KVM`**, and cycles **`USB Gadget`**.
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
  - **`Stealth mode`**: **`ON`** or **`OFF`**. Press **OK** or Left/Right to switch incoming network filtering on or off.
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

Both presets leave Web KVM, the USB gadget, and Stealth Mode unchanged. Turn off Web KVM separately to close browser sessions.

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

The vault encrypts everything in `~/captures`: packet captures, scan history, reports, firmware dumps, saved terminal notes, and the photos and voice memos of [`Field Camera`](controls.md#field-camera) (`~/captures/photos`). It is off by default. Once you set it up, you need the passphrase to read those files after a restart.

The vault does not protect files in other places:

- Photos, videos, and recordings from other apps, such as the M5 `Camera`, and screenshots (`~/Pictures`, `~/Videos`, `~/Recordings`)
- Learned IR signals (`~/ir`), USB images (`~/isos`), and `~/Public`
- Flipper Zero Unleashed data (`~/.local/share/cz-unleashed`)
- `~/.ssh`, terminal history, browser data, saved Wi-Fi passwords, Bluetooth pairings, the hotspot password, and tunnel profiles saved to disk

Command-line tools save where you run them. To protect their output, run them in `~/captures`.

### Create the Vault

1. Open `Settings -> Security -> Encrypted Storage`.
2. In **`Vault Size`**, select `256 MiB`, `512 MiB`, `1 GiB`, or `2 GiB`. The list shows only the sizes that leave 512 MiB free. You cannot change the size later.
3. Choose **`Login password`** or **`Separate`** under **`Passphrase`**. Both require at least 8 characters. The default login password `kali` will not work.
4. Select **`Create Vault`**, then **`Next`**, and type the password or passphrase.

Close programs that use `~/captures` before you start. The device copies your files into the vault and verifies the copies before it deletes the originals. If setup stops, check `cz-vault status`. Open an existing vault to finish the move. If there is no vault, run setup again.

> [!CAUTION]
> If you forget the passphrase, nobody can recover the files. Copy important files to another computer.

> [!NOTE]
> An SD card can keep old copies of data that was overwritten. To be sure, create the vault before you save private files.

### Lock and Unlock the Vault

- **`Unlock Vault`** asks for the passphrase. Then the apps can use `~/captures` as before. After a reboot, the vault is locked.
- **`Lock Vault Now`** locks the vault. It first closes the programs that use files or folders in `~/captures`, such as a running capture or a shell in that folder. If an app is saving a file at that moment, it closes too, and the file can be incomplete.
- **`Lock with Screen`** is **`ON`** by default. When the device locks (hold **`Tab`**, or **`Auto-Lock`**), the vault locks too, in the same way. Select **`OFF`** to continue a long capture while the screen is locked.
- **`Unlock with Screen`** is **`OFF`** by default, and shows only for a vault that opens with the login password. If it is **`ON`** and [**`Unlock With`**](#lock-the-device) is **`Password`**, the password that unlocks the device also unlocks the vault.

Field Camera shows `Local` for unencrypted storage and `Vault` for the open vault. Photos, JSON notes and Opus memos stay together in `~/captures/photos` (directory mode `0700`, files `0600`). The camera writes temporary files in that directory and syncs them before renaming. Unsaved audio stays in memory. Although JPEGs omit EXIF, filenames can reveal the capture time and tag. Sending a barcode with `→Tgt` also puts its text in the shared recent values for the login session.

While the vault is locked, no program can write to `~/captures`. `Terminal`, `Packet Lens` (including `Raw` packet recording), `Field Camera`, and the other apps show `Unlock Storage Vault first`. They do not save the file in another place. `Net Map` (including `Quick` scan) can scan, but it does not save the scan or show older ones.

Shut down from the menu to give the vault time to close. The power switch leaves about eight seconds before power runs out. The device allows up to four seconds to close the vault before it flushes the SD card. You can lose recent writes if the card is slow or a program has unsaved changes.

[MTP](usb-and-wireless.md#share-files-over-mtp) does not show the vault. To share a file, copy it to `~/Public`. That copy is not encrypted.

### Change or Remove the Vault

- **`Change Passphrase`** asks for the current passphrase, then the new one two times. The files stay in the vault.
- If you change the login password in the menu, a vault that opens with it changes too. The new password must have 8 or more characters. With a shorter one, the vault continues to open with the old password. If you change it with `passwd`, or use **`Undo Harden`**, the vault continues to open with the old password.
- **`Use Login Password`** shows for a vault with a separate passphrase. It asks for the login password, then the vault passphrase. After that, the vault opens with the login password, and **`Unlock with Screen`** is available again.
- **`Remove Vault`** closes the vault and deletes all its files, even if you forgot the passphrase. Copy anything you want to keep first. The terminal command is `sudo cz-vault reset --delete-data`. Type `DELETE` to confirm. After reset, `~/captures` is writable and unencrypted.

In a terminal, use `cz-vault status`, `sudo cz-vault open` (or `sudo cz-vault unlock`), `sudo cz-vault lock`, and `sudo cz-vault --help` for the other commands. `cz-vault` reads the passphrase from the keyboard or from standard input, never from the command line.

> [!NOTE]
> The default vault is a LUKS2 file at `/var/lib/cz-vault/vault.img` (`xchacha20,aes-adiantum-plain64`, 32 MiB Argon2id KDF, 0 MiB background RAM while locked). On a Linux computer with Adiantum support, run `sudo cryptsetup open vault.img captures`, then mount `/dev/mapper/captures`.

### Use an External USB Container

You can keep the encrypted LUKS2 container file on a mounted USB drive while still mounting the unlocked filesystem at `~/captures`:

- **Create a vault on USB**: run `sudo cz-vault init --size-mb 1024 --container /media/kali/USB/vault.img`. This creates the container on the USB mount and saves that path as the active container override.
- **Switch to an existing USB vault**: run `sudo cz-vault set-container /media/kali/USB/vault.img`. To switch back to `/var/lib/cz-vault/vault.img`, run `sudo cz-vault clear-container`.
- **One-off container path**: add `--container <path>` to `status`, `open`, `unlock`, `lock`, `passwd`, `set-wipe-pin`, `clear-wipe-pin`, or `reset --delete-data`.
- **Path validation**: the container path must be an absolute regular-file path without `.` or `..` traversal segments or symlinks, and cannot point inside `/var/tmp`, `/proc`, `/sys`, `/dev`, `~/captures`, or directly inside `/tmp` or `/dev/shm`.
- **Unplugged USB drives**: if the USB drive is unplugged while locked, `cz-vault status` reports `missing`, and `open` or `unlock` refuses cleanly. If the USB drive is unplugged while open, `sudo cz-vault lock --force` detaches the stale mount and closes the mapping while keeping `~/captures` immutable (`FS_IMMUTABLE_FL`).

### Emergency Wipe PIN

You can set an optional emergency wipe PIN that permanently revokes every LUKS2 keyslot if the device is lost or seized. It is disabled by default.

On the device:

1. Unlock the vault.
2. Open `Menu -> Settings -> Security -> Encrypted Storage -> Wipe PIN`.
3. Enter your current vault passphrase, then enter the wipe PIN two times.
4. To turn the wipe PIN off later, select `Wipe PIN` again.

The menu shows this row only while the vault is unlocked. Thus, a person who takes the locked device does not see that a wipe PIN is set.

In a terminal:

1. Run `sudo cz-vault set-wipe-pin` (add `--container <path>` for a non-default container).
2. Enter your current vault passphrase, then enter the emergency wipe PIN.
3. To turn the wipe PIN off later, run `sudo cz-vault clear-wipe-pin`.

During `set-wipe-pin`, `cz-vault` checks your normal passphrase against the LUKS2 header (`cryptsetup luksOpen --test-passphrase`). To prevent accidental triggers from a mistyped passphrase, `cz-vault` rejects any wipe PIN that:

- Has fewer than 4 characters
- Matches the normal vault passphrase
- Has a Levenshtein edit distance of 2 or less (or Hamming distance of 2 or less for equal lengths) from the normal passphrase

`cz-vault` stores only a salted `scrypt` verifier hash with `0600` permissions. It never stores the plaintext PIN or writes the wipe verifier into the LUKS2 header.

When `Unlock Vault` (`sudo cz-vault open` or `sudo cz-vault unlock`) receives the wipe PIN:

1. `cz-vault` closes active writers and unmounts `~/captures`, keeping `FS_IMMUTABLE_FL` on the underlying mountpoint so subsequent writes cannot leak plaintext.
2. It runs `cryptsetup erase --batch-mode` on the LUKS2 container header to destroy all keyslots. If that fails, it overwrites the 16 MiB header. Then it removes the wipe-PIN verifier file.
3. It clears user files in `/tmp`, `/run/user/1000/cz-targets.json`, and `~/.bash_history`, `~/.zsh_history`, and `~/.lesshst`.
4. It enables Stealth Mode (`cz-stealth on`) and runs `cz-boot-stock` to reboot into Stock M5 OS.

> [!CAUTION]
> Entering the emergency wipe PIN permanently erases all LUKS2 keyslots in the vault header. Even with your normal passphrase, nobody can recover the files in the container unless you kept a backup on another computer.
