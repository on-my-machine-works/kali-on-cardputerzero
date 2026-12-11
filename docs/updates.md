# Over-the-Air and Offline Updates (`cz-ota`)

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Over-the-Air and Offline Updates (`cz-ota`)

You do not need to clone this repository or re-flash your microSD card to update the Cyberdeck shell, apps, or scripts:

- Update from the screen: Open `Menu -> Settings -> Update Kali CZ` and press `Update`. The updater downloads the latest Ed25519-signed bundle (about 25 MiB) from GitHub Releases and saves a rollback backup. It updates the shell, Sway runtime, CLI tools, and board drivers (`powerfail_suo.ko`) and keeps `/home/kali` and your installed Kali tools intact. If the new shell fails its 8-second startup test, `cz-ota` restores the backup automatically.
- **Update or roll back from a terminal**:
  ```bash
  cz-ota status                                       # Show installed version and rollback backup
  cz-ota check                                        # Check GitHub Releases for signed updates
  sudo cz-ota update                                  # Download, verify, back up, and install
  sudo cz-ota rollback                                # Revert to the previous backed-up version
  sudo cz-ota install ~/kali-cz-ota-v*.tar.xz         # Offline install (with ota-manifest.json + .sig)
  ```
