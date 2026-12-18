# Security: Device Lock, Stealth Mode and Web KVM

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Security: Device Lock, Stealth Mode and Web KVM

This page has two parts:

- [Stealth Mode and Web KVM](#stealth-mode-and-web-kvm): what other people on the network can reach, and how the Web KVM PIN protects the Web KVM.
- [Lock the Device](#lock-the-device): what a person who holds the device can do, the status of the login password, `sudo`, SSH, Web KVM, and USB, and how to change the login password, `sudo`, and the SSH login. **`Harden`** makes all these changes in one step.

## Stealth Mode and Web KVM

Because a cyberdeck is often plugged into unknown or hostile Wi-Fi and Ethernet networks, you can lock down incoming access in seconds:

- **Turn on Stealth Mode**:
  - **On the screen**: open `Menu -> Network -> Stealth mode` (or `Settings -> Security -> Network & USB -> Stealth mode`) and switch it to **`ON`**. The home screen will show **`[STEALTH]`** at the top.
  - **In a terminal**: run `sudo cz-stealth on` (use `sudo cz-stealth off` to turn it off, or `cz-stealth status` to check).
- **What Stealth Mode does**:
  - **Blocks incoming connections on Wi-Fi, Ethernet, and modem links** (`wlan*`, `lan0`, USB adapters, `ppp*`, and `wwan*`): other people on the network cannot scan your open ports, connect to SSH, or ping your device.
  - **Keeps your own tools working**: all outgoing scans, web requests, and recon tools still work normally, and your USB-C cable (`10.55.0.1`) stays open so you never lock yourself out.
  - **Keeps sharing working**: while [Net Sharing](sharing.md) is on, the shared port still gives its devices addresses (DHCP), names (DNS), and ping. All other incoming connections on that port stay blocked, with or without Stealth Mode.
  - **Hides your identity**: uses a new random MAC address each time you join a Wi-Fi or Ethernet network, randomizes Wi-Fi scan probes, and never sends the `kali-cardputerzero` device name to DHCP routers.
  - **Turns off LAN Web KVM**: if Web KVM was set to `LAN`, Stealth Mode shuts it off automatically until Stealth Mode is turned back off (`USB` Web KVM over the cable still works).
- **Using Web KVM (`:8899`) safely**:
  - Web KVM is **off by default** so nothing listens on port `8899` until you ask for it.
  - Open **Web KVM** from **Network** (or **Settings → Security → Network & USB**). On **Mode**, press Left/Right to pick **`USB`** (reachable only over `10.55.0.1` USB-C and `127.0.0.1`) or **`LAN`** (reachable on Wi-Fi/Ethernet when Stealth Mode is off).
  - Enter the **PIN** shown below **Mode** in [Web KVM](web-kvm.md). Plain HTTP leaves the PIN and session unencrypted. Use [HTTPS](web-kvm.md#https-and-sudo) on shared networks and for remote sudo prompts.
  - Set **Mode** to **OFF** when you are done, and port `8899` closes right away. `Log out` in the top bar ends the login in one browser only.
- **Choosing the PIN** in **Web KVM**:
  - **`PIN`** shows the current PIN. Press **OK**, enter 6 to 12 digits, then press **Enter** to save. This sets **New PIN** to **Never**.
  - **`New PIN`**: **`Each time on`** (the default) makes a new 6-digit PIN each time you turn the Web KVM on from `OFF`. A PIN that somebody saw earlier then stops working. **`Never`** keeps the same PIN.
  - **`Regenerate PIN`** immediately replaces the current PIN with a random 6-digit PIN.
  - When the PIN changes, every browser must log in again.
- **Wrong PINs**:
  - The Web KVM answers a wrong PIN after 1 second, and all other logins wait during that second. Guesses sent at the same time thus do not go faster.
  - After 10 wrong PINs in a row, the Web KVM refuses all logins for 5 minutes, also with the right PIN. The login page shows how long to wait.
- **The `Desktop` page**: the Web KVM opens the Kali desktop over its own PIN-protected connection. For this, the desktop VNC server (`wayvnc`) listens only on `127.0.0.1`, so no new port opens on the network. Your `Remote VNC (:5900)` setting does not change, and the desktop stops 30 seconds after the last `Desktop` tab closes.

## Lock the Device

Open `Settings -> Security`. Four submenus show the state of the device and open its controls:

- **`Device Lock`**: sets how the lock unlocks, when it locks by itself, and whether it locks at boot.
- **`Login & Access`**: shows and changes **`Login Password`**, **`sudo`**, and **`SSH`**. It also generates a password and replaces the SSH host keys.
- **`Network & USB`**: toggles **`Stealth mode`**, opens **`Web KVM`**, and cycles **`USB Gadget`**.
- **`Hardening`**: opens **`Harden`** (all drop-box changes in one step) and **`Undo Harden`** (the image defaults).

<table>
  <tr>
    <td width="50%" align="center">
      <img src="media/screen-security.png" width="380" alt="Security menu showing Device Lock, Login and Access, Network and USB, and Hardening" /><br />
      <sub><b><code>Settings -&gt; Security</code></b>: status of the lock, account access, network and USB ports, and hardening</sub>
    </td>
    <td width="50%" align="center">
      <img src="media/screen-device-unlock.png" width="380" alt="Device locked login password prompt" /><br />
      <sub><b><code>Device locked</code></b>: login password prompt with <code>Alt</code> to peek and wait times after wrong guesses</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="media/screen-login-access.png" width="380" alt="Login and Access menu showing Login Password, Generate Password, sudo, SSH, and Regenerate SSH Host Keys" /><br />
      <sub><b><code>Login &amp; Access</code></b>: the login password, <code>sudo</code>, SSH, and the SSH host keys</sub>
    </td>
    <td width="50%" align="center">
      <img src="media/screen-generated-password.png" width="380" alt="Generated sample password with its QR code and the Cancel, Hide QR, and Apply keys" /><br />
      <sub><b><code>Generate Password</code></b>: save the new password with your phone, then press <code>Apply</code> (sample password)</sub>
    </td>
  </tr>
</table>

- **To lock the device**: hold **`Tab`** for `1.2s` from any screen. The lock screen shows `Device Locked`, `Press TAB or ENTER`, `to unlock`. Then the panel goes dark.
- **`Device Lock -> Unlock With`**: press **OK** to open the list. Select an option, then press **OK** again.
  - **`TAB or ENTER`** (the default): **`Tab`**, **`Enter`**, or the **`Unlock`** soft key unlocks the device. This option stops key presses by accident, for example in a bag. It does not stop a person.
  - **`Password`**: the same keys open a field for your login password. Before the option changes, the device asks for the password one time. The option changes only after the correct password.
- **When the device is locked with `Password`**:
  - Any key on the device shows the lock screen for 4 seconds. The lock screen hides the status bar, the menus, and the apps behind it.
  - **`Tab`** or **`Enter`** opens the password field. **`Esc`** erases the text and goes back to the lock screen. After 30 seconds with no key, the panel goes dark again.
  - After a wrong password, the text stays in the field. You can correct one wrong character and press **`Enter`** again. While the device examines the password, `Enter` does not work.
  - After 5 wrong passwords in a row, the next password must wait 30 seconds. Each wrong password after that doubles the wait, to a maximum of 30 minutes. The field shows the time that is left. A reboot does not reset the count.
  - Apps that take the panel or the keyboard for themselves do not start until you unlock. These include `Terminal (Zsh)`, `M5 Launcher`, and `Input (Kbd + Mouse)` in `Kali Desktop`.
  - The [Web KVM](web-kvm.md) continues to work, because it has its own PIN. It shows the shell, not the lock screen. While the lock screen or the password field is on the panel, the Web KVM waits. If you do not want Web KVM access, set its **Mode** to **`OFF`** before you lock.
- **`Device Lock -> Auto-Lock`**: press Left/Right to select **`OFF`**, **`1m`**, **`5m`**, **`15m`**, or **`30m`**. If no key on the device is pressed for this time, the device locks.
- **`Device Lock -> Lock at Boot`**: if this is **`ON`**, the device is locked each time the shell starts. It uses the **`Unlock With`** option.
- **`Login & Access`** shows the account and remote login state:
  - **`Login Password`**: **`Default`** while the password is still `kali`, and **`Changed`** after you change it. Press **OK** to [change the password](#change-the-login-password).
  - **`Generate Password`** makes a random 12-character login password. Type the current password first. Then save the new password from the screen, or press **`Show QR`** (`6`) and scan it with your phone. To change to the new password, press **`Apply`** (`8`). To keep the current password, press **`Cancel`** (`4`) or `Esc`. If you press no key for 30 seconds, the password also does not change.
  - **`Regenerate SSH Host Keys`** replaces the keys that identify the device to SSH clients. See [Replace the SSH host keys](#replace-the-ssh-host-keys).
  - **`sudo`**: **`No password`** or **`Asks password`**. Press **OK** to open the list. See [Make sudo ask for the password](#make-sudo-ask-for-the-password).
  - **`SSH`**: **`OFF`**, **`Password login`**, or **`Keys only`**. Press **OK** to open the list. Select an option, then press **OK** again. **`OFF`** stops SSH, also after a reboot. For **`Keys only`**, see [Let only your keys log in over SSH](#let-only-your-keys-log-in-over-ssh).
- **`Network & USB`** shows and controls external ports:
  - **`Stealth mode`**: **`ON`** or **`OFF`**. Press **OK** or Left/Right to switch incoming network filtering on or off.
  - **`Web KVM`**: **`OFF`**, or the mode and the protocol with **`+ PIN`**, for example `USB / HTTPS + PIN`. Press **OK** to open the Web KVM menu.
  - **`USB Gadget`**: **`OFF`**, or the active USB mode (`NET`, `HID`, `COMBO`, `MTP`). Press Left/Right or **OK** to cycle it.

> [!CAUTION]
> If **`Login Password`** shows **`Default`**, change the password before you use **`Password`**. All people can find the default password `kali`.

### Change the Login Password

The lock screen, `sudo`, SSH, and the desktop use the same login password.

1. Open `Settings -> Security -> Login & Access`, select **`Login Password`**, and press **OK**.
2. Type the current password, and press **`Enter`**. Wrong passwords count the same as on the lock screen.
3. Type the new password, and press **`Enter`**. It must have 6 or more characters.
4. Type the new password again, and press **`Enter`**. If the two do not match, start again from step 3.

The device shows `Password changed.` for 2 seconds. Press **`Esc`** at any step to stop. Then the password does not change.

If you forget the password, open `Terminal (Zsh)` and run `sudo passwd kali`. This works only while the **`sudo`** row shows **`No password`**. If `sudo` asks for the password, see [If you forget the password](#if-you-forget-the-password).

### Let Only Your Keys Log In over SSH

With **`Keys only`**, SSH does not accept passwords. Only a computer that has a private key can log in. The private key stays on that computer. The device keeps only the public key, in `~/.ssh/authorized_keys`.

1. On your computer, make a key if you do not have one: `ssh-keygen -t ed25519`.
2. While SSH accepts passwords, copy the public key to the device: `ssh-copy-id kali@<device address>`.
3. Make sure that `ssh kali@<device address>` logs in without the password.
4. On the device, open `Settings -> Security -> Login & Access -> SSH`, and select **`Keys only`**. The device shows the number of keys that can log in, and the name of the first key. Make sure that these are your keys, then select **`Apply`**.

The device does not change the setting if it has no key, or if other users can write to the key file or its folders. SSH ignores the keys in these conditions. The device tells you the cause.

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

By default, `sudo` runs all commands as `root` without a password. Then a person who can use your login, or your keyboard, has full control of the device. With **`Asks password`**, `sudo` asks for the login password.

1. If **`Login Password`** shows **`Default`**, [change the password](#change-the-login-password) first. The device does not let `sudo` ask for `kali`, because all people know it.
2. Open `Settings -> Security -> Login & Access`, select **`sudo`**, and press **OK**.
3. Select **`Asks password`**, and press **OK**. Then select **`Apply`**.
4. Type the login password, and press **`Enter`**.

When `sudo` asks for the password:

- **In a terminal and over SSH**, `sudo` asks for the password as on other Linux computers.
- **In the menus**, the settings that need `root` ask for the password on the screen of the device. Over [HTTPS](web-kvm.md#https-and-sudo), you can also type the password in the Web KVM. Over HTTP, the Web KVM shows `Enter your password on the device.`
- **Apps that borrow hardware**, for example `BT/USB HID Pad`, ask for the password on the screen, over the app. Then the app continues.
- **Some actions do not ask**: the shell uses a fixed list of `root` commands for its own functions, for example `iw dev wlan0 scan`. The list is in `/etc/sudoers.d/czctl-helpers`. `Packet Lens` captures without `root`, through the `wireshark` group.

To go back, select **`No password`** in the **`sudo`** row. The device asks for the password one time.

The device does not change the setting if you cannot use `sudo` with the password after the change, for example if you are not in the `sudo` group. It also does not change it if another rule gives `sudo` without a password. The device tells you the cause.

> [!NOTE]
> The setting is in `/etc/sudoers.d/kali-nopasswd`. With **`Asks password`**, the line `kali ALL=(ALL) NOPASSWD:ALL` starts with `#`. In a terminal, use `sudo cz-harden sudo ask` or `sudo cz-harden sudo open`. To update a device with `scripts/deploy-live.sh`, type the password when the script asks for it.

### Harden the Device

**`Harden`** makes the changes that a device left in an unknown place needs. Open `Settings -> Security -> Hardening`, select **`Harden`**, and press **OK**. The device shows the changes that it will make:

- **A new login password**, if the password is `kali`. Then the button is **`Next`**, and you type the current password and the new one two times, as in [Change the login password](#change-the-login-password).
- **The lock asks for the password**, also at boot (**`Unlock With`** is **`Password`**, and **`Lock at Boot`** is **`ON`**).
- **The device locks after 5 minutes** without a key, if **`Auto-Lock`** is **`OFF`**. Another time that you set stays.
- **`sudo` asks for the password.**
- **SSH takes keys only**, if the device has an SSH key. The device shows the name of the key. If the device has no key, SSH does not change. If SSH is **`OFF`**, it stays off.

Select **`Apply`**, then type the login password. The device shows `Device hardened.` If nothing is left to change, the device shows `Nothing left to harden.`

If a step fails, the device shows `Hardening stopped.` and the cause. The steps before it stay done. `Harden` does not change the Web KVM, the USB gadget, or Stealth Mode. Set these for the place where you leave the device.

### Undo Harden

**`Undo Harden`** puts back the settings that the image has after installation. Use it, for example, after a test. Open `Settings -> Security -> Hardening`, select **`Undo Harden`**, and press **OK**. The device shows the settings that it will change:

- **The login password** changes back to `kali`.
- **The lock and `sudo` stop asking for the password**: **`Unlock With`** is **`TAB or ENTER`**, **`Lock at Boot`** is **`OFF`**, **`Auto-Lock`** is **`OFF`**, and `sudo` needs no password.
- **SSH is on, with password login.**

Select **`Apply`**, then type the login password. The device shows `Settings back to default.` If all settings are already the defaults, the device shows `All settings are the defaults.` In a terminal, use `sudo cz-harden undo`. It does not change the lock settings.

> [!CAUTION]
> After **`Undo Harden`**, all people can log in with `kali` and get full control of the device. Do not leave the device in an unknown place in this condition.

### If You Forget the Password

While `sudo` asks for the password and the lock uses **`Password`**, the device cannot help you without the password. Use the SD card:

1. Shut down the device, and put the SD card into a Linux computer.
2. On the root partition, open `/etc/sudoers.d/kali-nopasswd` as `root`. Remove the `#` from the start of the line `#kali ALL=(ALL) NOPASSWD:ALL`.
3. Write `keys` into `/home/kali/.config/czctl/lock_unlock`. Then **`Tab`** or **`Enter`** unlocks the device.
4. Put the SD card back into the device, and start it.
5. Open `Terminal (Zsh)`, and run `sudo passwd kali`.

> [!CAUTION]
> A person who has your SD card can do the same steps. The lock and the password do not protect the files on the SD card.
