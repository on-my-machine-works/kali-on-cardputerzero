# Encrypted Storage (`cz-vault`)

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Encrypted Storage (`cz-vault`)

The vault encrypts everything in `~/captures`: packet captures, scan history, [session](field-tools.md#engagement-sessions) folders, firmware dumps, saved terminal notes, and the photos and voice memos of [`Field Camera`](camera.md#field-camera) (`~/captures/photos`). It is off by default. Once you set it up, you need the passphrase to read those files after a restart.

The vault does not protect files in other places:

- Photos, videos, and recordings from other apps, such as the M5 `Camera`, and screenshots (`~/Pictures`, `~/Videos`, `~/Recordings`)
- Learned IR signals (`~/ir`), USB images (`~/isos`), and `~/Public`
- Flipper Zero Unleashed data (`~/.local/share/cz-unleashed`)
- `~/.ssh`, terminal history, browser data, saved Wi-Fi passwords, Bluetooth pairings, the hotspot password, and tunnel profiles saved to disk

Command-line tools save where you run them. To protect their output, run them in `~/captures`.

## Create the Vault

1. Open `Settings -> Security -> Encrypted Storage`.
2. In **`Vault Size`**, select `256 MiB`, `512 MiB`, `1 GiB`, or `2 GiB`. The list shows only the sizes that leave 512 MiB free. You cannot change the size later.
3. Choose **`Login password`** or **`Separate`** under **`Passphrase`**. Both require at least 8 characters. The default login password `kali` will not work.
4. Select **`Create Vault`**, then **`Next`**, and type the password or passphrase.

Close programs that use `~/captures` before you start. The device copies your files into the vault and verifies the copies before it deletes the originals. If setup stops, check `cz-vault status`. Open an existing vault to finish the move. If there is no vault, run setup again.

> [!CAUTION]
> If you forget the passphrase, nobody can recover the files. Copy important files to another computer.

> [!NOTE]
> An SD card can keep old copies of data that was overwritten. To be sure, create the vault before you save private files.

## Lock and Unlock the Vault

- **`Unlock Vault`** asks for the passphrase. Then the apps can use `~/captures` as before. After a reboot, the vault is locked.
- **`Lock Vault Now`** locks the vault. It first closes the programs that use files or folders in `~/captures`, such as a running capture or a shell in that folder. If an app is saving a file at that moment, it closes too, and the file can be incomplete.
- **`Lock with Screen`** is **`ON`** by default. When the device locks (hold **`Tab`**, or **`Auto-Lock`**), the vault locks too, in the same way. Select **`OFF`** to continue a long capture while the screen is locked.
- **`Unlock with Screen`** is **`OFF`** by default, and shows only for a vault that opens with the login password. If it is **`ON`** and [**`Unlock With`**](security.md#lock-the-device) is **`Password`**, the password that unlocks the device also unlocks the vault.

Field Camera shows `Local` for unencrypted storage and `Vault` for the open vault. Photos, JSON notes and Opus memos stay together in `~/captures/photos` (directory mode `0700`, files `0600`). The camera writes temporary files in that directory and syncs them before renaming. Unsaved audio stays in memory. Although JPEGs omit EXIF, filenames can reveal the capture time and tag. Sending a barcode with `→Tgt` also puts its text in the shared recent values for the login session.

While the vault is locked, no program can write to `~/captures`. Most apps, such as `Terminal`, `Packet Lens`, and `Field Camera`, show `Unlock Storage Vault first` and do not save the file.

Nine apps save to RAM instead: `NFC`, `Sub-GHz Scout`, `LoRa Inspector`, `Mesh`, `Wardrive`, `Radio SDR`, `Bluetooth & BLE`, `IR Arsenal`, and `Net Map`. Their files go to `/run/user/1000/cz-loot` with `0700` folder and `0600` file permissions. They are not encrypted, and are gone after a restart. While locked, [`QR Ferry`](camera.md#qr-ferry) can still browse and export small staged files from `/run/user/1000/cz-loot` (marked `[TMP]`).

When you unlock the vault, the device moves these files into persistent storage:

- Each capture app keeps its app folder. For example, `cz-loot/cz-nfc` goes to `~/captures/cz-nfc`, and `cz-loot/cz-radio` goes to `~/captures/cz-radio`.
- `Net Map` keeps its new scans in `cz-loot/netmap/pending.json`, and shows only those while the vault is locked. After the unlock, it adds them to `~/captures/netmap/netmap.json` when you scan or open the history.
- Learned infrared files in `cz-loot/ir` move into `~/ir` using collision-safe names so an existing `~/ir/learned.ir` is never overwritten.
- A file never replaces a file in the vault. If the name is in use, the new file gets a suffix.
- A file that a program still writes stays in RAM. To move it later, stop the program, and run `sudo cz-vault adopt-loot`.
- Links and other special files stay in RAM. So do files that do not fit in the vault, or that take longer than four seconds in total.

The screen shows how many files moved and how many stayed. `cz-vault status` shows how many are still in RAM.

To unlock the vault and leave the files in RAM, run `sudo cz-vault open --no-adopt-loot`.

Shut down from the menu to give the vault time to close. The power switch leaves up to eight seconds before power runs out. The device allows up to four seconds to close the vault before it flushes the SD card. It allows less if you flipped the switch shortly before, because then less time is left. You can lose recent writes if the card is slow or a program has unsaved changes.

[MTP](usb-and-wireless.md#share-files-over-mtp) does not show the vault. To share a file, copy it to `~/Public`. That copy is not encrypted.

## Change or Remove the Vault

- **`Change Passphrase`** asks for the current passphrase, then the new one two times. The files stay in the vault.
- If you change the login password in the menu, a vault that opens with it changes too. The new password must have 8 or more characters. With a shorter one, the vault continues to open with the old password. If you change it with `passwd`, or use **`Undo Harden`**, the vault continues to open with the old password.
- **`Use Login Password`** shows for a vault with a separate passphrase. It asks for the login password, then the vault passphrase. After that, the vault opens with the login password, and **`Unlock with Screen`** is available again.
- **`Remove Vault`** closes the vault and deletes all its files, even if you forgot the passphrase. Copy anything you want to keep first. The terminal command is `sudo cz-vault reset --delete-data`. Type `DELETE` to confirm. After reset, `~/captures` is writable and unencrypted.

In a terminal, use `cz-vault status`, `sudo cz-vault open` (or `sudo cz-vault unlock`), `sudo cz-vault lock`, `sudo cz-vault adopt-loot`, and `sudo cz-vault --help` for the other commands. `cz-vault` reads the passphrase from the keyboard or from standard input, never from the command line.

> [!NOTE]
> The default vault is a LUKS2 file at `/var/lib/cz-vault/vault.img` (`xchacha20,aes-adiantum-plain64`, 32 MiB Argon2id KDF, 0 MiB background RAM while locked). On a Linux computer with Adiantum support, run `sudo cryptsetup open vault.img captures`, then mount `/dev/mapper/captures`.

## Use an External USB Container

You can keep the encrypted LUKS2 container file on a mounted USB drive while still mounting the unlocked filesystem at `~/captures`:

- **Create a vault on USB**: run `sudo cz-vault init --size-mb 1024 --container /media/kali/USB/vault.img`. This creates the container on the USB mount and saves that path as the active container override.
- **Switch to an existing USB vault**: run `sudo cz-vault set-container /media/kali/USB/vault.img`. To switch back to `/var/lib/cz-vault/vault.img`, run `sudo cz-vault clear-container`.
- **One-off container path**: add `--container <path>` to `status`, `open`, `unlock`, `lock`, `passwd`, `set-wipe-pin`, `clear-wipe-pin`, or `reset --delete-data`.
- **Path validation**: the container path must be an absolute path to a regular file, without `.` or `..` segments or symlinks. It cannot point inside `/var/tmp`, `/proc`, `/sys`, `/dev`, `~/captures`, or directly inside `/tmp` or `/dev/shm`.
- **Unplugged USB drives**: if the USB drive is unplugged while locked, `cz-vault status` reports `missing`, and `open` or `unlock` refuses cleanly. If the USB drive is unplugged while open, `sudo cz-vault lock --force` detaches the stale mount and closes the mapping while keeping `~/captures` immutable (`FS_IMMUTABLE_FL`).

## Emergency Wipe PIN

You can set an optional emergency wipe PIN that permanently revokes every LUKS2 keyslot if the device is lost or seized. It is disabled by default.

On the device:

1. Unlock the vault.
2. Open `Menu -> Settings -> Security -> Encrypted Storage -> Wipe PIN`.
3. Enter your current vault passphrase, then enter the wipe PIN two times.
4. To turn the wipe PIN off later, select `Wipe PIN` again.

The menu shows this row only while the vault is unlocked, and `cz-vault status` never mentions the wipe PIN. Thus, a person who takes the locked device does not see that a wipe PIN is set.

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
3. It clears user files in `/tmp`, the recent values in `/run/user/1000/cz-targets.json`, the messages that wait for `Mesh`, the captures in `/run/user/1000/cz-loot`, and `~/.bash_history`, `~/.zsh_history`, and `~/.lesshst`. It also overwrites and deletes [saved boot records](hardware.md#find-the-cause-of-an-unexpected-restart).
4. It enables `Stealth` (`cz-stealth on`), or keeps `Passive` if it is on.
5. It runs `cz-boot-stock` to reboot into the original OS. If the card has only Kali, or if this fails, it restarts Kali. A restart also clears the RAM.

> [!CAUTION]
> Entering the emergency wipe PIN permanently erases all LUKS2 keyslots in the vault header. Even with your normal passphrase, nobody can recover the files in the container unless you kept a backup on another computer.
