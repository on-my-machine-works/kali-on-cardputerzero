# Hotspot and Network Sharing

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Hotspot and Network Sharing

The CardputerZero can share one network link over another. It works as a pocket travel router in two directions:

| Mode | The device shares | With | Use it to |
| :--- | :--- | :--- | :--- |
| `Hotspot` | Ethernet (`lan0`), USB-C (`usb0`), a USB Ethernet adapter, or a USB modem | A Wi-Fi network from the device | Plug the device into a wired port (a hotel room, a lab), then connect phones and laptops to its Wi-Fi. |
| `To LAN` | Wi-Fi (or USB-C, or a USB modem) | The Ethernet port `lan0` | Give one wired device, such as a printer, a game console, or a laptop with no Wi-Fi, a network through the Wi-Fi of the device. |

## Turn Sharing On

1. Open `Menu -> Network -> Net Sharing`.
2. Select `Mode`, and press `Left` or `Right` to choose `Hotspot` or `To LAN`. The device starts the mode when the row stays on it for 1.5 seconds, so you can step past `Hotspot` to `To LAN`.
3. Open `Sharing info`. It shows the hotspot name and password, the upstream link, and the devices that are connected.
4. On the hotspot, press `QR` in `Sharing info`. Scan the code with a phone camera to join the hotspot.

To stop sharing, set `Mode` in `Net Sharing` to `OFF`.

From a terminal:

```bash
sudo cz-share hotspot            # Wi-Fi hotspot that shares Ethernet, USB-C or a modem
sudo cz-share lan                # DHCP and NAT on lan0 that share the Wi-Fi
sudo cz-share off                # Stop sharing
cz-share status                  # Mode, upstream link and connected devices
sudo cz-share psk                # Show the hotspot password
sudo cz-share set-ssid "My CZ"   # Change the hotspot name
sudo cz-share set-psk "a long passphrase"
sudo cz-share new-psk            # Make a new random password
sudo cz-share set-uplink hotel-wg  # Route shared traffic through a cz-tunnel VPN profile
sudo cz-share set-uplink direct    # Return shared traffic to the direct upstream link
```

## Tunneled Uplink (VPN Travel Router)

By default, connected devices use your normal link (`Direct`). To route them through a VPN or proxy, open `Menu -> Network -> Net Sharing -> Uplink`, and select an imported `cz-tunnel` profile.

With a tunneled uplink, the badge shows `GW`, and the kill-switch blocks traffic from your devices outside the tunnel. If a hotel network shows a login page, run `Captive Portal Login (2m)` in `Menu -> Network -> Tunnel / VPN`. The first phone or laptop on your hotspot can then complete it. [Proxy, Tunnel and VPN](tunnel.md) covers profile import and the kill-switch.

## What to Know

- **The hotspot uses the onboard Wi-Fi.** While the hotspot is on, the device is not connected to a Wi-Fi network. When you turn the hotspot off, the device connects to its known Wi-Fi network again.
- **The hotspot is WPA2 on 2.4 GHz, channel 6.** The first time that it starts, the device makes a name (`CZ-` and four characters) and a random 12-character password. They stay in `/etc/default/cz-share`, which only root can read. To use a different channel, set `SHARE_CHANNEL` in that file.
- **Addresses:** devices on the shared side get addresses in `10.42.0.0/24`. The device is `10.42.0.1`.
- **Sharing never starts by itself.** It stops when the device restarts or shuts down. Turn it on again from the menu.
- **A tunneled `Uplink` stays after a restart if its profile is on the disk.** Profiles in RAM are gone after a restart, and `Uplink` goes back to `Direct`. To keep a profile, set [`Profile Storage`](tunnel.md#control-tunnel--vpn-on-the-screen) to `Save to disk`, before the import or while the profile is in use.
- **Speed:** the onboard Wi-Fi is 2.4 GHz with one antenna, and the Ethernet port is 100 Mb/s on USB 2.0. Sharing is good for web pages, messages, SSH and updates, but large downloads are slow.
- **Battery:** the hotspot keeps the Wi-Fi radio busy, so the battery lasts less time than the [estimates in the README](../README.md#boot-time-memory-disk-and-battery-life).

## Security

- **The shared side reaches the internet, not the device.** Devices on the shared side get addresses (DHCP), names (DNS), and ping from the device. SSH, the Web KVM, and all other services on the device are closed to them.
- **Manage the device from another link.** While the hotspot is on, SSH is open on the upstream side (when `Stealth mode` is `OFF`) and on USB-C (`ssh kali@10.55.0.1`). To open SSH to the shared side, set `SHARE_ALLOW_SSH="yes"` in `/etc/default/cz-share`, then start sharing again.
- **`Passive` locks the start of the hotspot**, because a hotspot shows its name to everyone near you. If the hotspot is already on, it stays on.
- **`Stealth` and `Passive` stay on for the other ports.** With one of them on, the upstream port drops incoming connections, and the shared port still gets only DHCP, DNS, and ping.
- **`To LAN` runs a DHCP server on `lan0`.** A second DHCP server on a network gives wrong addresses to the other devices on it. Connect `lan0` only to the device that you share with, or to a switch with no router on it. As a guard, `cz-share`:
  - refuses to start when another DHCP server answers on `lan0`;
  - stops sharing when another DHCP server answers later (it checks every minute);
  - stops sharing when the cable is unplugged, so it can not start again on a different network.

## When Sharing Does Not Start

The `Net Sharing` row shows why sharing stopped, and `Sharing info` gives the full reason.

| The row shows | Cause | Do this |
| :--- | :--- | :--- |
| `OFF (No Cable)` | `To LAN` needs a cable in `lan0`. | Connect the wired device, then select `To LAN` again. |
| `OFF (DHCP Found)` | `lan0` is on a network with its own router or DHCP server. | Use that network directly, or connect only the device that you share with. |
| `OFF (Wi-Fi OFF)` | Airplane mode is on. | Turn off `Airplane mode`, then select `Hotspot` again. |
| `OFF (Unplugged)` | The cable was disconnected while `To LAN` was on. | Connect the cable, then select `To LAN` again. |
| `OFF (Stopped)` | NetworkManager stopped the shared link. | Select the mode again. If it stops again, read `journalctl -u NetworkManager -b`. |
| `OFF (Failed)` | NetworkManager could not start the shared link. | Read `journalctl -u NetworkManager -b`. |
| `Upstream: None yet` in `Sharing info` | The device has no link to share. | For `Hotspot`, connect Ethernet, USB-C, or a modem. For `To LAN`, connect to Wi-Fi. |
