# Over-the-Air and Offline Updates (`cz-ota`)

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Over-the-Air and Offline Updates (`cz-ota`)

You can update the Cyberdeck shell, apps, and scripts without this repository and without flashing the microSD card again.

- **Update from the screen**: open `Menu -> Settings -> Apps & Updates -> Update Kali CZ` and press `Update`.
  - The updater downloads the latest signed bundle (about 25 MiB) from GitHub Releases, and saves a rollback backup.
  - It updates the shell, the Sway runtime, the CLI tools, and the board drivers. It keeps your files and your Kali tools. In `~/Apps`, it moves or removes old copies of the built-in apps.
  - If the update has new board drivers or memory settings, a message asks you to restart. The old ones stay in use until then. If you press `Later`, `Update Kali CZ` shows `Restart needed`.
  - If the new shell fails its 8-second startup test, `cz-ota` restores the backup.
- **Update or roll back from a terminal**:
  ```bash
  cz-ota status                                       # Show installed version and rollback backup
  cz-ota check                                        # Check GitHub Releases for signed updates
  sudo cz-ota update                                  # Download, verify, back up, and install
  sudo cz-ota rollback                                # Revert to the previous backed-up version
  sudo cz-ota install ~/kali-cz-ota-v*.tar.xz         # Offline install (with ota-manifest.json + .sig)
  ```

## How Updates Keep Your Settings

- **Tracked `/etc` configs (`.cz-new`)**: `cz-ota` checks the SHA-256 hash of user-editable `/etc` files (such as `/etc/default/gpsd`, `/etc/default/earlyoom`, `/etc/umtprd/umtprd.conf`, `/etc/zsh/zshrc`, and `/etc/bash.bashrc`). If you edited a file and an update ships a newer default, `cz-ota` keeps your file, writes the new default to `<file>.cz-new`, and shows the count in `cz-ota status`.
- **Vendor drop-ins (`/usr/lib/*.d/`)**: system defaults for NetworkManager, `sysctl`, `journald`, and `modules-load.d` live under `/usr/lib/`. Put your own overrides in `/etc/*.d/90-local.conf` so updates never overwrite them.
- **Boot settings (`# BEGIN CZ-MANAGED`)**: `cz-board` and `cz-cap-uart` only edit lines between `# BEGIN CZ-MANAGED` and `# END CZ-MANAGED` in `/boot/firmware/config.txt`. Clock settings and extra overlays outside that block stay untouched, and `cmdline.txt` keeps any custom `loglevel=*` or `debug` option.

<p align="center">
  <img src="media/screen-ota-update.png" width="380" alt="Update Kali CZ screen showing installed version, available signed release, and Rollback and Update buttons" /><br />
  <sub><b><code>Update Kali CZ</code></b>: installed and rollback versions, signed release notes, and one-key update or rollback</sub>
</p>
