# Proxy, Tunnel and VPN

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Proxy, Tunnel and VPN

`cz-tunnel` routes traffic from the CardputerZero through proxies, SSH tunnels, and VPN connections. `systemd` starts worker processes only while a tunnel is active, so `cz-tunnel` uses no RAM when it is off.

Traffic on loopback (`lo`) and USB-C Ethernet (`usb0`) always stays open. A kill-switch is a firewall rule that blocks unencrypted traffic. If a server fails while the kill-switch is active, you can still connect over USB-C, to `ssh kali@10.55.0.1` or the [Web KVM](web-kvm.md).

By default, profiles stay in RAM, under `/run/cz-tunnel/`. When you flip the power switch off, no keys or proxy credentials stay on the microSD card. If you choose disk storage, profiles go to `/etc/cz-tunnel/profiles/`, where only `root` can read them.

A tunnel and its kill-switch do not start by themselves after a restart. Start the scene again.

## Six Scenes

Each scene is a preset of routing, DNS, firewall, and USB rules. You can override any switch from the terminal.

| Scene | Badge | Physical USB switch | Default engine | What it does |
| :--- | :--- | :--- | :--- | :--- |
| `sidekick` | `HPRX` | `SLAVE` (`usb0`) | `none` (or `hev`) | Borrows an HTTP or SOCKS5 proxy on your tethered computer (`10.55.0.2`) for shells, `apt`, `git`, `curl`, and `cz-ota`. |
| `shield` | `WG` / `TUN` | `HOST` or battery | `wg` (or `hev`, `sing-box`, `tor`) | Routes all device traffic and DNS through an encrypted TUN interface, with a strict kill-switch on Wi-Fi and Ethernet. |
| `travel-router` | `GW` | `HOST` | `wg` (or `hev`, `sing-box`, `tor`) | Couples [Net Sharing](sharing.md) with an encrypted tunnel so hotspot or `lan0` clients exit through the VPN. |
| `surgical` | `PX` | Either | `ssh` (or `none`, `hev`, `sing-box`, `tor`) | Keeps system routes and DNS unchanged, and wraps single commands through `px <command>` with remote DNS resolution. |
| `dropbox` | `DROP` | `HOST` (`lan0`) | `wg` (or `ssh`, `ligolo`, `tailscale`) | Calls out to an operator server for reverse SSH or Layer 3 access while incoming ports on `lan0` and `wlan0` stay closed. |
| `iot-tap` | `TAP` | `HOST` (`lan0`) | `hev` (or `redsocks`) | Isolates a wired target device on `lan0` (`10.66.0.0/24`) and forwards its TCP and DNS traffic to a remote proxy such as Burp Suite or `mitmproxy`. |

## Control `Tunnel / VPN` on the Screen

Open `Menu -> Network -> Tunnel / VPN` or `Menu -> Kali Arsenal -> Packets & Tunnels -> Tunnel / VPN`. All six controls fit on one screen without scrolling. While a scene runs, the top status bar and the Sway desktop bar show its badge pill.

<table>
  <tr>
    <td width="50%" align="center">
      <img src="media/screen-tunnel-vpn.png" width="380" alt="Tunnel and VPN menu showing Scene, Profile, Scan QR to Import Profile, Profile Storage, Verify Tunnel Exit and DNS, and Captive Portal Login" /><br />
      <sub><code>Tunnel / VPN</code>: scene and profile dropdowns, QR camera import, RAM or disk storage, exit test, and captive portal grace</sub>
    </td>
    <td width="50%" align="center">
      <img src="media/screen-tunnel-qr.png" width="380" alt="Import Tunnel QR camera viewfinder scanning a VPN or proxy QR code" /><br />
      <sub><code>Import Tunnel QR</code>: live camera scanner for WireGuard and proxy QR codes</sub>
    </td>
  </tr>
</table>

Use the six rows on the `Tunnel / VPN` screen to import profiles and run scenes:

1. Select `Profile Storage`, and press `Left`, `Right`, or `Enter` to toggle between `RAM until power-off` and `Save to disk`. The device keeps your choice. `Save to disk` also saves the profile that is in use.
2. Select `Scan QR to Import Profile`, press `Enter`, and point the camera at a WireGuard or proxy QR code. Press **[6] Zoom** for 2×. The scanner stops after 25 seconds, and **[8] +10s** adds time.
3. Select `Profile`, press `Enter`, and choose `Auto` or an imported profile from the dropdown list.
4. Select `Scene`, press `Enter`, and pick a scene to start it, or pick `OFF` to stop the active tunnel.
5. Select `Verify Tunnel Exit & DNS`, and press `Enter` to see the public exit IP, round-trip latency, and DNS leak state.
6. If a network shows a web login page, select `Captive Portal Login (2m)`, and press `Enter` for a 120-second login window.

Three other screens also connect to `cz-tunnel`:

- `Menu -> Kali Arsenal -> USB & Hardware -> USB Arsenal`: includes a one-step `Borrow Host Proxy` toggle for `sidekick` over `usb0`. `Menu -> Network -> Links & Radios -> Routing info` shows active links, tunnel state, and neighbors.
- `Menu -> Network -> Net Sharing -> Uplink`: opens a dropdown that switches [Net Sharing](sharing.md) between `Direct` and `Tunneled (<profile>)`.
- `:8899` [Web KVM](web-kvm.md#tunnel-profile-import): the `Tunnel` button starts, checks, and stops each scene, and saves a RAM profile to disk. Over HTTPS, it also imports a URI, WireGuard text, or a `.conf` or `.json` file from your browser.

## Import Profiles from QR, URIs, or Files

`cz-tunnel` accepts standard WireGuard `.conf` files and proxy URIs (`socks5://`, `socks5h://`, `socks4://`, `http://`, `https://`, `ss://`, `vless://`, `trojan://`, and `hy2://`). You can also import a `sing-box` outbound JSON file. Every profile file uses `0600` permissions, and `list-profiles` masks passwords and tokens in its output.

Do not put secret tokens or passwords in shell arguments. Shells record them in `~/.zsh_history` on the microSD card, also with `--storage ephemeral`. Instead, scan a QR code, use the Web KVM `Tunnel` drawer, or pipe the URI into `sudo cz-tunnel import --from stdin --storage ephemeral`.

Run these commands in a terminal to import and list profiles:

```bash
# Scan a WireGuard or proxy QR code from the rear camera into RAM:
sudo cz-tunnel import --from qr --name hotel-wg --storage ephemeral

# Read a secret URI from standard input into RAM so nothing enters ~/.zsh_history:
sudo cz-tunnel import --from stdin --name c2-ts --storage ephemeral

# Import a local proxy URI or save a profile on disk across reboots:
sudo cz-tunnel import --from uri "socks5h://10.55.0.2:1080" --name laptop-s5 --storage ephemeral
sudo cz-tunnel import --from uri "http://192.0.2.20:8080" --name lab-http --storage persistent
sudo cz-tunnel import --from file ~/wg0.conf --name office-wg --storage persistent

# Detect an open proxy on a USB-C host computer (10.55.0.2) and save it in RAM:
sudo cz-tunnel import --from host-auto --storage ephemeral

# List available ephemeral and persistent profiles (credentials stay redacted):
sudo cz-tunnel list-profiles
```

## Scene Guide

### Scene 1: `sidekick` (Borrow a Host Proxy over USB-C)

Use `sidekick` when the CardputerZero connects to your computer over one USB-C cable (`10.55.0.1`). Tools such as `apt`, `cz-ota`, `git`, `curl`, and Chawan then use the VPN or proxy on your computer. You do not need to connect `wlan0` on the CardputerZero.

1. Set the physical USB switch on the left side to `SLAVE`, and connect the right-side `USB-C2` port to your computer.
2. On your computer, bind your HTTP or SOCKS5 proxy to `10.55.0.2` (or open an SSH reverse SOCKS tunnel with `ssh -R 1080 kali@10.55.0.1`).
3. On the CardputerZero, select `Sidekick` in `Tunnel / VPN -> Scene`, or run `sudo cz-tunnel up --scene sidekick`.

Without `--upstream`, `sidekick` looks for a proxy on `10.55.0.2` (ports `1080`, `7890`, `10808`, and `8080`) and on `127.0.0.1:1080`.

Open Zsh and Bash shells load the proxy settings from `/run/cz-tunnel/proxy.env` at the next prompt, and `apt` uses `/run/cz-tunnel/apt-proxy.conf`. If you unplug USB-C or switch USB to `HOST`, both files disappear within one second, so terminal commands do not hang.

If you run tools that ignore proxy environment variables, pass `--scope global-tun --engine hev` to route full Layer 3 traffic over `usb0` through `hev-socks5-tunnel`:

```bash
sudo cz-tunnel up --scene sidekick
sudo cz-tunnel up --scene sidekick --upstream http://10.55.0.2:7890
sudo cz-tunnel up --scene sidekick --scope global-tun --engine hev --upstream socks5://10.55.0.2:1080
```

### Scenes 2 and 3: `shield` and `travel-router` (Full-Device VPN and Pocket Router)

`shield` routes traffic from the CardputerZero itself through a WireGuard, SOCKS5 TUN (`hev`), `sing-box`, or `tor` interface. `travel-router` forwards [Net Sharing](sharing.md) traffic (`Hotspot` or `To LAN`) into the tunnel. It also clamps TCP MSS values to match the tunnel MTU.

Both scenes load an isolated `nftables` table named `inet cz_tunnel`. The table never flushes Stealth or Net Sharing rules. Under `--killswitch strict` and `--dns tunnel-strict`, `cz_tunnel` drops direct DNS on ports `53` and `853` and unencrypted packets on physical links. Loopback (`lo`) and `usb0` (`10.55.0.0/24`) stay open.

```bash
# Start full-device WireGuard protection with strict kill-switch and DNS rules:
sudo cz-tunnel up --scene shield --profile office-wg

# Keep local RFC1918 subnets reachable while external traffic uses the tunnel:
sudo cz-tunnel up --scene shield --profile office-wg --lan-bypass on

# Share a VPN tunnel over the WPA2 Wi-Fi hotspot:
sudo cz-tunnel up --scene travel-router --profile hotel-wg --share-mode hotspot

# Open a 120-second window to clear a hotel captive portal, then re-lock automatically:
sudo cz-tunnel portal-grace --seconds 120
```

During `portal-grace`, the status badge shows `PORTAL`. On `travel-router`, the first phone or laptop on your hotspot can complete the hotel login page.

When the login succeeds (an HTTP `204` probe) or the timer ends, `cz-tunnel` restores the strict DNS and kill-switch rules. If it cannot restore them under `--killswitch strict`, it changes to `KILL` (`killswitch-hold`), so traffic cannot leak.

### Scene 4: `surgical` and `px` (Per-Command Proxy Wrapping)

Use `surgical` when you run local subnet tools (`nmap`, `arp-scan`, `bettercap`) directly and route only chosen commands through a proxy. Selected commands (`curl`, `ffuf`, `git`, `cha`) can exit through SSH, SOCKS5, HTTP, `sing-box`, or Tor. `surgical` never alters the kernel routing table or `/etc/resolv.conf`.

`surgical` writes `/run/cz-tunnel/proxychains.conf` with `proxy_dns` enabled so wrapped commands resolve hostnames through the proxy. It also writes a short marker such as `[px:ssh]` to `/run/cz-tunnel/prompt.tag` for shell prompts. Prefix any command with `px`:

```bash
# Start an SSH dynamic SOCKS listener on 127.0.0.1:1080:
sudo cz-tunnel up --scene surgical --engine ssh --upstream ssh://op@198.51.100.10:22

# Or use an imported HTTP or SOCKS profile without starting a local daemon:
sudo cz-tunnel up --scene surgical --profile lab-http

# Wrap individual commands while local subnet routes stay untouched:
px curl -s https://ifconfig.me
px git clone https://github.com/example/repo.git
```

### Scene 5: `dropbox` (Headless Reverse Pivot)

Use `dropbox` when you leave the CardputerZero on USB-C wall power in `HOST` mode with `lan0` plugged into a switch. The CardputerZero keeps its `lan0` DHCP default gateway for local VLANs and your external server. An outbound worker calls home with automatic retry backoff. After a power cut, the scene stays off until you start it again.

`dropbox` turns on `--stealth-couple on` and `--storage ephemeral` by default. Incoming packets to ports `22`, `5900`, and `8899` on `lan0` and `wlan0` drop at the firewall. Web KVM in `USB` mode listens on loopback, USB-C (`usb0`), and the tunnel, so you can [reach it through the tunnel](web-kvm.md#use-the-web-kvm-through-a-tunnel) with the PIN. Global Stealth still disables `LAN` mode.

For `--engine ssh`, the worker runs without prompts. You can pass `--ssh-key` and `--ssh-known-hosts`. Without `--ssh-key`, `cz-tunnel` uses the keys in the `.ssh` directory of the `sudo` user or of `root`, and stages them in `/run/cz-tunnel/workers/` with `0600` permissions.

```bash
# Reverse WireGuard call-home (adds PersistentKeepalive = 25 automatically):
sudo cz-tunnel up --scene dropbox --engine wg --profile c2-wg

# Reverse SSH port forward (-R 2222:127.0.0.1:22 and -R 1080) with a pinned host key:
sudo cz-tunnel up --scene dropbox --engine ssh --upstream ssh://op@203.0.113.50:22 --ssh-key ~/.ssh/id_ed25519 --ssh-known-hosts ~/c2_known_hosts

# Ligolo-ng TLS agent or Tailscale subnet router (import tokens via stdin first):
sudo cz-tunnel up --scene dropbox --engine ligolo --upstream ligolo://203.0.113.50:443?fingerprint=<sha256>
sudo cz-tunnel import --from stdin --name c2-ts --storage ephemeral
sudo cz-tunnel up --scene dropbox --profile c2-ts
```

### Scene 6: `iot-tap` (`lan0` Quarantine and Remote MITM Forwarder)

Use `iot-tap` to inspect an IoT device on `lan0` without running heavy Java or Python proxies in the 430 MiB RAM. Connect `wlan0` (or a VPN) to your lab network, set the physical USB switch to `HOST`, and plug the target device into `lan0`.

`cz-tunnel` assigns `10.66.0.1/24` to `lan0`, and gives the target an address from `10.66.0.10` to `10.66.0.50` (DHCP). Then these rules apply to the target:

- TCP and DNS go to your workstation: through `hev` for SOCKS5, or through `redsocks` (`http-connect`) for Burp Suite and `mitmproxy`.
- The firewall rejects QUIC (`udp/443`) and encrypted DNS (`:853`), so the target uses TCP `:443` instead.
- The target cannot reach private subnets (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`).
- On the CardputerZero, the target reaches only DHCP, DNS, and the optional port `8088`.

If you pass `--ca-cert`, `cz-tunnel` serves the public certificate file at `http://10.66.0.1:8088/ca.crt` so you can install it on the target device:

```bash
# Forward lan0 target traffic to a workstation SOCKS5 listener:
sudo cz-tunnel up --scene iot-tap --engine hev --upstream socks5://192.168.1.50:1080

# Forward lan0 target traffic to an HTTP transparent listener and host ca.crt on :8088:
sudo cz-tunnel up --scene iot-tap --engine redsocks --upstream http://192.168.1.50:8080 --ca-cert ~/burp-ca.crt
```

## Command-Line Reference and Switches

You can inspect, test, or override any scene from a terminal. `cz-tunnel status` works for the unprivileged `kali` user and reconciles worker crashes into `KILL` when `--killswitch strict` is active.

```bash
sudo cz-tunnel up --scene <scene> [SWITCH OVERRIDES...]
sudo cz-tunnel down [--keep-killswitch]
cz-tunnel status [--json | --badge]
sudo cz-tunnel verify [--json]
sudo cz-tunnel import --from <qr|uri|file|stdin|host-auto> [--name <id>] [--storage <ephemeral|persistent>]
sudo cz-tunnel list-profiles [--json]
sudo cz-tunnel portal-grace [--seconds 120]
```

| Switch | Allowed values | Behavior |
| :--- | :--- | :--- |
| `--scene` | `sidekick`, `shield`, `travel-router`, `dropbox`, `surgical`, `iot-tap` | Loads the default switch bundle for that scene. |
| `--scope` | `env-only`, `local-socks`, `global-tun`, `gateway-share`, `reverse-pivot`, `ingress-tap` | Selects which traffic enters the proxy or tunnel. |
| `--engine` | Base: `none`, `hev`, `wg`, `ssh`, `redsocks`<br />Extra: `sing-box`, `ligolo`, `tailscale`, `tor` | Selects the worker unit. If an Extra binary is missing, `cz-tunnel` prints the `Extra Packages` install name. |
| `--profile` / `--upstream` | `<profile-name>` or `<proto>://host:port` | Uses a named profile or an inline endpoint URI. |
| `--dns` | `untouched`, `tunnel-strict`, `portal-grace=<sec>` | Controls `/etc/resolv.conf` and outbound `:53`/`:853` firewall rules. |
| `--killswitch` | `off`, `strict` | `strict` drops non-tunnel output on physical interfaces while keeping `lo` and `usb0` open. |
| `--lan-bypass` | `on`, `off` | `on` keeps directly attached RFC1918 subnets reachable outside the tunnel. |
| `--stealth-couple` | `on`, `off` | `on` drops unsolicited inbound `:22`, `:5900`, and `:8899` on physical interfaces while allowing `usb0` and tunnel interfaces. |
| `--storage` | `ephemeral`, `persistent` | `ephemeral` writes only to `/run/cz-tunnel/` in RAM. `persistent` saves profiles to `/etc/cz-tunnel/profiles/`. |
| `--on-usb-flip` | `auto-teardown`, `pause-wait`, `ignore` | Controls what happens when the physical USB switch toggles between `SLAVE` (`usb0`) and `HOST` (`lan0` and USB-A). |
| `--import` | `host-auto` | Probes `10.55.0.2` and `127.0.0.1:1080` for an open host proxy during `sidekick` bring-up. |
| `--share-mode` | `hotspot`, `lan`, `to-lan` | Selects the [Net Sharing](sharing.md) mode when `travel-router` starts downstream sharing automatically. |
| `--ca-cert` | `<path>` | Serves a public MITM CA certificate file at `http://10.66.0.1:8088/ca.crt` in `iot-tap`. |
| `--ssh-key` | `<path>` | Stages an SSH private key file into `/run/cz-tunnel/workers/` (`0600`) for `--engine ssh`. |
| `--ssh-known-hosts` | `<path>` | Pins an SSH `known_hosts` file with `StrictHostKeyChecking=yes` for `--engine ssh`. |
| `--keep-killswitch` | Flag on `down` | Stops tunnel workers while holding the strict `inet cz_tunnel` kill-switch (`KILL` badge). |
| `--from` | `qr`, `uri`, `file`, `stdin`, `host-auto` | Selects the input source for `cz-tunnel import`. |
| `--name` | `<id>` | Sets the profile name during `cz-tunnel import`. |
| `--seconds` | `5`..`3600` (default `120`) | Sets the captive portal login window duration for `cz-tunnel portal-grace`. |
| `--json` / `--badge` | Output flags | `--json` prints machine-readable JSON on `status`, `verify`, `import`, and `list-profiles`. `--badge` prints the compact HUD token on `status`. |

## Run Scripts on Tunnel Events

`cz-tunnel` can run your scripts when the tunnel changes. For example, a script can send a message or turn off a service.

Put a script in `/etc/cz-hooks/tunnel-event.d`, which is empty at first. Then make it executable: `sudo chmod 755 /etc/cz-hooks/tunnel-event.d/50-log`.

This example writes each event to the system log:

```sh
#!/bin/sh
logger -t tunnel-hook "$CZ_TUNNEL_EVENT scene=$CZ_TUNNEL_SCENE interface=$CZ_TUNNEL_IFACE"
```

| `CZ_TUNNEL_EVENT` | When |
| :--- | :--- |
| `up` | A scene starts or resumes |
| `down` | A scene stops |
| `reconnect_fail` | The interface of the tunnel disappeared. With the strict kill-switch, also when `cz-tunnel status` finds that the tunnel failed |
| `low_batt` | The battery is at 20% or less, and it is not charging. The scripts run one time, and again only after you charged the device |

- The scripts run as `root`, one after another, in the order of their names. Only `root` must be able to change them.
- Each script has 3 seconds. After that, `cz-tunnel` stops it.
- `cz-tunnel` ignores links, hidden files, `.bak` files, and files that are not executable. It does not show the output of a script.

## Base Engines and Extra Packages

The base image includes `wireguard-tools`, `hev-socks5-tunnel`, `redsocks`, `proxychains4`, `nftables`, and the `IMX219` QR scanner (`cz-qr-scan`). These packages add less than 2 MiB to the base root filesystem and use 0 MiB of RAM when no tunnel is active. The image also includes `openssh-client` (3.5 MiB) for `--engine ssh`. OTA updates do not add it to an older card. If `/usr/bin/ssh` is missing, `cz-tunnel` tells you to run `sudo apt install openssh-client`.

Four optional engines live in `Menu -> Settings -> Apps & Updates -> Extra Packages` (or `sudo cz-pkg install <Name> <pkg>`):

- `sing-box` (`sing-box`): Shadowsocks, VLESS, Trojan, and Hysteria2 client for censorship-resistant TCP/443 and QUIC tunnels.
- `Ligolo-ng` (`ligolo-ng`): outbound TLS reverse Layer 3 agent (`ligolo-agent`) for red-team `dropbox` pivoting.
- `Tailscale` (`tailscale`): WireGuard mesh reachback and subnet routing for `dropbox`.
- `Tor` (`tor`): SOCKS5 onion routing for `surgical`, `shield`, and `travel-router`.

Optional packages do not start at boot, so idle RAM does not grow. The Go workers (`sing-box`, `ligolo-ng`, `tailscale`) start with `GOMEMLIMIT=48MiB`. Go then frees memory earlier, but this is not a hard limit.

## Physical USB Switch Behavior

The left-side `SLAVE` / `HOST` switch selects what the USB bus connects. In `SLAVE` mode, the right-side USB-C port gives `usb0` (`10.55.0.1`), and `lan0` and USB-A are off. In `HOST` mode, `lan0` and USB-A are on, and `usb0` is off.

When `usb0` or `lan0` appears or disappears, `cz-tunnel` does what `--on-usb-flip` says:

- `auto-teardown` (`sidekick`): switching to `HOST` stops `sidekick` and removes its proxy settings.
- `pause-wait` (`travel-router`, `dropbox`, `iot-tap`): switching to `SLAVE` while a scene uses `lan0` shows the `WAIT-LAN` badge. Switching back to `HOST` resumes the scene. `usb0` stays open.
- `ignore` (`shield`, `surgical`): the Wi-Fi tunnel or the local SOCKS wrapper keeps running.
