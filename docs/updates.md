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

<p align="center">
  <img src="media/screen-ota-update.png" width="380" alt="Update Kali CZ screen showing installed version, available signed release, and Rollback and Update buttons" /><br />
  <sub><b><code>Update Kali CZ</code></b>: installed and rollback versions, signed release notes, and one-key update or rollback</sub>
</p>
