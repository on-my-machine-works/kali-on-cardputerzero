//! Brings the scenes up. The new `State` always lists what is there already, so that a failure
//! or a signal at any step can undo it.

use std::os::unix::fs::chown;
use std::time::Duration;

use cz_os::signals::{self, uninterrupted};
use cz_os::users;

use super::cli::Up;
use super::device::Device;
use super::endpoint::Proxy;
use super::error::Result;
use super::files::make_dir;
use super::hooks::LOST;
use super::json::{pretty, Map};
use super::network::{IP, LAN, TAP_NET, WG};
use super::nft::{Rules, HEV_DNS};
use super::plan::{Login, Plan, Target};
use super::routes::{Wanted, TAP_LINK};
use super::session::Before;
use super::share::Share;
use super::state::{now, State, Upstream, WgLink};
use super::store::EPHEMERAL;
use super::units::is_open;
use super::uri::redact;
use super::wireguard::{with_endpoint, with_keepalive, Wg, DEFAULT_MTU};
use super::workers::{
    apt_conf, dnsmasq_conf, hev_yaml, ligolo_script, proxy_env, proxychains_conf, redsocks_conf,
    torrc, SshConfig, TailscaleScript, DROPBOX_FORWARDS,
};
use super::{endpoint, out, singbox};

/// The files for programs of the user.
pub const PROXY_ENV: &str = "proxy.env";
pub const APT_CONF: &str = "apt-proxy.conf";
pub const PROXYCHAINS: &str = "proxychains.conf";
pub const PROMPT_TAG: &str = "prompt.tag";

pub const DNSMASQ: &str = "cz-tunnel-dnsmasq@iot-tap.service";
pub const CA_SERVER: &str = "cz-tunnel-ca-http.service";
const TOR_PORT: u16 = 9050;
const SOCKS_PORT: u16 = 1080;
/// Public DNS servers, which are asked through the tunnel.
const PUBLIC_DNS: [&str; 2] = ["1.1.1.1", "9.9.9.9"];

pub fn up(device: &Device, up: &Up) -> Result<()> {
    device.recover_dns(&device.state());
    let before = Before::take(device);
    let plan = Plan::new(device, up, &before.state)?;
    let mut state = State {
        active: true,
        scene: Some(plan.scene.clone()),
        profile: plan.profile.clone(),
        switches: plan.switches.clone(),
        since: Some(now()),
        ..State::default()
    };
    let old = &before.state;
    let started = (|| {
        if old.active || old.status != "off" {
            uninterrupted(|| device.end(old.clone(), before.is_closed(), "scene-switch"))?;
        }
        signals::check()?;
        Start {
            device,
            plan: &plan,
        }
        .scene(&mut state)
    })();
    if let Err(e) = started {
        if let Err(worse) = uninterrupted(|| device.roll_back(&mut state, &before)) {
            out::error(&e);
            return Err(worse);
        }
        return Err(e);
    }
    device.mark(LOST, false);
    device.changed();
    device.event("up", &state);
    out::line(format!(
        "[{}] {} UP: {}",
        state.badge,
        state.scene(),
        state.detail
    ));
    Ok(())
}

struct Start<'a> {
    device: &'a Device,
    plan: &'a Plan,
}

impl Start<'_> {
    fn scene(&self, state: &mut State) -> Result<()> {
        // The CA server and `tor` run as other users, and only need to get through the folder.
        let is_shared = self.plan.ca_cert.is_some()
            || matches!(self.plan.target, Target::Tor if self.device.tor_uid().is_some());
        let mode = if is_shared { 0o711 } else { 0o700 };
        make_dir(&self.device.run_file("workers"), mode)?;
        match (self.plan.scene.as_str(), &self.plan.target) {
            ("sidekick", Target::Proxy(proxy)) if self.plan.link().is_none() => {
                self.sidekick(state, proxy)?;
            }
            ("sidekick" | "shield" | "travel-router", _) => return self.device_tunnel(state),
            ("iot-tap", Target::Proxy(proxy)) => self.tap(state, proxy)?,
            ("dropbox", _) => self.dropbox(state)?,
            _ => self.surgical(state)?,
        }
        self.device.save(state)
    }

    /// Only proxy variables for new programs.
    fn sidekick(&self, state: &mut State, proxy: &Proxy) -> Result<()> {
        state.owned.sidekick_shims = true;
        let has_login = proxy.has_login();
        self.device
            .write_shim(PROXY_ENV, &proxy_env(&proxy.uri), has_login)?;
        self.device
            .write_shim(APT_CONF, &apt_conf(&proxy.uri), has_login)?;
        self.device.remove_rules();
        let is_here = matches!(proxy.host.as_str(), "127.0.0.1" | "localhost" | "::1");
        state.interface = if is_here { "lo" } else { "usb0" }.into();
        state.upstream.clone_from(&proxy.uri);
        state.detail = format!("Borrowing host proxy {}", redact(&proxy.uri));
        state.set_status("up");
        Ok(())
    }

    /// All traffic of the device goes through the tunnel, for a travel router also the traffic of
    /// its clients.
    fn device_tunnel(&self, state: &mut State) -> Result<()> {
        let device = self.device;
        let is_router = self.plan.scene == "travel-router";
        state.wg_link = Some(None);
        let mut share = device.share().filter(|_| is_router);
        if is_router {
            state.owned.prev_ip_forward = device.forward();
        }
        self.engine(state)?;
        state.interface.clone_from(&state.tun_iface);
        let in_grace = state.switches.in_grace();
        if let Some(seconds) = state.switches.grace_seconds() {
            state.portal_grace_until = Some(now() + i64::from(seconds));
            state.portal_grace_prev_dns = Some("tunnel-strict".into());
        }

        self.route(state, share.as_ref())?;
        if state.switches.dns == "tunnel-strict" {
            state.owned.dns_modified = true;
            device.use_dns(&state.tunnel_dns, &state.switches.storage, false)?;
        }
        self.guard(state, share.as_ref())?;

        // Clients come after the kill switch.
        let is_wanted = device.var("CZ_TUNNEL_AUTO_SHARE").unwrap_or("1") == "1";
        if is_router && share.is_none() && device.has_cz_share() && is_wanted {
            device.start_share(state, &self.plan.share_mode)?;
            share = device.share();
            self.route(state, share.as_ref())?;
            self.guard(state, share.as_ref())?;
        }
        let shown = redact(&state.upstream);
        state.detail = if self.plan.scene == "sidekick" {
            state.interface = "usb0".into();
            format!("Sidekick C-TUN ({}) over usb0 -> {shown}", state.tun_iface)
        } else {
            let sharing = share.map(|s| format!(" (sharing {} {})", s.iface, s.address));
            format!(
                "{} active on {} -> {shown}{}",
                self.plan.scene,
                state.tun_iface,
                sharing.unwrap_or_default()
            )
        };
        device.save(state)?;
        if in_grace {
            device.start_watcher()?;
        }
        Ok(())
    }

    fn route(&self, state: &mut State, share: Option<&Share>) -> Result<()> {
        let is_paused = share.is_some_and(|share| share.iface == LAN)
            && state.switches.on_usb_flip == "pause-wait"
            && !self.device.has_link(LAN);
        state.set_status(match state.switches.in_grace() {
            _ if is_paused => "wait-lan",
            true => "portal-grace",
            false => "up",
        });
        let server = state
            .upstream_allow
            .as_ref()
            .map(|server| server.ip.clone());
        let is_usb = |ip: &String| self.plan.scene == "sidekick" && ip.starts_with("10.55.0.");
        let wanted = Wanted::device(state, share, server.filter(is_usb).as_deref());
        self.device.set_routes(&wanted, &mut state.owned.routing)?;
        state
            .pinned_routes
            .clone_from(&state.owned.routing.pinned_routes);
        Ok(())
    }

    fn guard(&self, state: &mut State, share: Option<&Share>) -> Result<()> {
        self.device.load_rules(&Rules::of(state, share))?;
        state.owned.nft_table = true;
        Ok(())
    }

    fn start(&self, state: &mut State, name: &str, instance: &str) -> Result<String> {
        let unit = format!("cz-tunnel-{name}@{instance}.service");
        state.worker_unit = Some(unit.clone());
        self.device.start_unit("start", &unit)?;
        Ok(unit)
    }

    /// The program makes `link` itself.
    fn start_with_link(&self, state: &mut State, name: &str, link: &str) -> Result<()> {
        state.owned.ifaces.push(link.into());
        state.tun_iface = link.into();
        let unit = self.start(state, name, &self.plan.scene)?;
        self.device.wait_for_link(link, &unit)
    }

    fn start_hev(&self, state: &mut State, proxy: &Proxy, ip: &str, link: &str) -> Result<()> {
        let instance = &self.plan.scene;
        let title = format!("Generated by cz-tunnel for cz-tunnel-hev@{instance}.service");
        let yaml = hev_yaml(&title, link, proxy, ip);
        self.device
            .write_worker(&format!("hev-{instance}.yml"), &yaml, 0o600)?;
        self.start_with_link(state, "hev", link)
    }

    fn address(&self) -> &str {
        self.plan.address.as_deref().unwrap_or_default()
    }

    /// The tunnel interface of a device tunnel.
    fn engine(&self, state: &mut State) -> Result<()> {
        let link = self.plan.link().unwrap_or("tun0");
        self.device.check_link_is_free(link, &[])?;
        let ip = self.address();
        match &self.plan.target {
            Target::Wg(wg) => {
                self.wireguard(state, wg, false)?;
                let port = wg.server().map(|(_, port)| port);
                state.upstream_allow = port.map(|port| allow(ip, port, "udp"));
                state.tunnel_dns.clone_from(&wg.dns_servers);
                state.has_ipv6_tun = wg.has_ipv6();
                if state.tunnel_dns.is_empty() {
                    state.tunnel_dns = PUBLIC_DNS.map(str::to_string).into();
                }
            }
            Target::Proxy(proxy) => {
                self.start_hev(state, proxy, ip, link)?;
                state.upstream.clone_from(&proxy.uri);
                state.upstream_allow = Some(allow(ip, proxy.port, "both"));
                state.tunnel_dns = vec![HEV_DNS.into()];
            }
            Target::SingBox { outbound, shown } => {
                let version = self.device.sing_box_version(&self.plan.program);
                let server = singbox::with_server(outbound, ip);
                self.write_sing_box(&singbox::tunnel_config(&server, link, version))?;
                self.start_with_link(state, "singbox", link)?;
                let is_udp = outbound.text("type") == Some("hysteria2");
                let port = singbox::server(outbound).1;
                state.upstream.clone_from(shown);
                state.upstream_allow = Some(allow(ip, port, if is_udp { "udp" } else { "both" }));
                state.tunnel_dns = PUBLIC_DNS.map(str::to_string).into();
            }
            _ => {
                let port = self.port("CZ_TUNNEL_TOR_PORT", TOR_PORT);
                state.bypass_uid = self.device.tor_uid();
                let unit = self.start_tor(state, port)?;
                state.aux_units.push(unit);
                let proxy = Proxy::parse(&format!("socks5h://127.0.0.1:{port}"))?;
                self.start_hev(state, &proxy, "127.0.0.1", link)?;
                state.upstream = format!("tor://127.0.0.1:{port}");
                state.tunnel_dns = vec![HEV_DNS.into()];
            }
        }
        Ok(())
    }

    fn port(&self, variable: &str, default: u16) -> u16 {
        let own = self.device.var(variable).and_then(|port| port.parse().ok());
        own.unwrap_or(default)
    }

    fn write_sing_box(&self, config: &Map) -> Result<()> {
        let name = format!("singbox-{}.json", self.plan.scene);
        let text = pretty(config) + "\n";
        self.device.write_worker(&name, &text, 0o600).map(drop)
    }

    fn start_tor(&self, state: &mut State, port: u16) -> Result<String> {
        let device = self.device;
        let instance = &self.plan.scene;
        let data = match instance.as_str() {
            "surgical" => device.worker_file("tor-data"),
            _ => device.worker_file(&format!("tor-{instance}-data")),
        };
        make_dir(&data, 0o700)?;
        let user = users::user("debian-tor").filter(|_| users::euid() == 0);
        if let Some(user) = &user {
            let _ = chown(&data, Some(user.uid), Some(user.gid));
        }
        let conf = torrc(&data.display().to_string(), port, user.is_some());
        let mode = if device.tor_uid().is_some() {
            0o644
        } else {
            0o600
        };
        device.write_worker(&format!("tor-{instance}.torrc"), &conf, mode)?;
        let unit = self.start(state, "tor", instance)?;
        device.wait_for_port(port, &unit, Duration::from_secs(10))?;
        Ok(unit)
    }

    /// `for_dropbox` keeps the connection open through NAT, and can wait for a network.
    fn wireguard(&self, state: &mut State, wg: &Wg, for_dropbox: bool) -> Result<()> {
        let mut conf = wg.setconf.clone();
        if for_dropbox {
            conf = with_keepalive(&conf, 25);
        }
        if let (Some((_, port)), Some(ip)) = (wg.server(), &self.plan.address) {
            conf = with_endpoint(&conf, ip, port);
        }
        // `wg setconf` fails on a name that has no address yet.
        let is_ready = wg.server().is_none() || self.plan.address.is_some();
        let path = self.device.write_worker("wg0.conf", &conf, 0o600)?;
        let link = WgLink {
            addresses: wg.addresses.clone(),
            mtu: wg.mtu,
        };
        state.tun_iface = "wg0".into();
        state.upstream = wg.upstream();
        state.wg_link = Some(Some(link.clone()));
        let conf = is_ready.then_some(&path);
        self.device.make_wg(&link, conf, &mut state.owned.ifaces)
    }

    /// One program at a time goes through the proxy, with `px`.
    fn surgical(&self, state: &mut State) -> Result<()> {
        let device = self.device;
        let limit = Duration::from_secs(6);
        let port = self.port("CZ_TUNNEL_LOCAL_PORT", SOCKS_PORT);
        let mut tag = state.switches.engine.clone();
        let local = |port| Proxy::parse(&format!("socks5h://127.0.0.1:{port}"));
        let proxy = match &self.plan.target {
            Target::Ssh { ssh, login } => {
                self.write_ssh(ssh, login, Some(port))?;
                let unit = self.start(state, "ssh", "surgical")?;
                device.wait_for_port(port, &unit, limit)?;
                state.upstream = ssh.uri();
                local(port)?
            }
            Target::SingBox { outbound, shown } => {
                let server = match &self.plan.address {
                    Some(ip) => singbox::with_server(outbound, ip),
                    None => outbound.clone(),
                };
                self.write_sing_box(&singbox::local_proxy_config(&server, port))?;
                let unit = self.start(state, "singbox", "surgical")?;
                device.wait_for_port(port, &unit, limit)?;
                state.upstream.clone_from(shown);
                local(port)?
            }
            Target::Proxy(proxy) => {
                if tag != "hev" {
                    let is_http = proxy.scheme.starts_with("http");
                    tag = if is_http { "http" } else { "socks" }.into();
                }
                state.upstream.clone_from(&proxy.uri);
                proxy.clone()
            }
            _ => {
                let port = self.port("CZ_TUNNEL_TOR_PORT", TOR_PORT);
                if !is_open(port) {
                    self.start_tor(state, port)?;
                }
                let proxy = local(port)?;
                state.upstream.clone_from(&proxy.uri);
                proxy
            }
        };
        let is_here = matches!(proxy.host.as_str(), "127.0.0.1" | "localhost");
        state.local_port = is_here.then_some(proxy.port);
        self.write_proxychains(state, &proxy)?;
        device.write_shim(PROMPT_TAG, &format!("[px:{tag}]\n"), false)?;
        state.interface = "lo".into();
        state.detail = format!(
            "Surgical px active ([px:{tag}]) via {}",
            redact(&state.upstream)
        );
        state.set_status("up");
        if state.switches.stealth_couple == "on" {
            return self.guard(state, None);
        }
        device.remove_rules();
        Ok(())
    }

    fn write_proxychains(&self, state: &mut State, proxy: &Proxy) -> Result<()> {
        let Proxy {
            scheme,
            host,
            port,
            user,
            password,
            ..
        } = proxy;
        let conf = proxychains_conf(scheme, host, *port, user, password);
        state.owned.surgical_shims = true;
        self.device
            .write_shim(PROXYCHAINS, &conf, proxy.has_login())
    }

    fn write_ssh(&self, ssh: &endpoint::Ssh, login: &Login, socks: Option<u16>) -> Result<()> {
        let instance = &self.plan.scene;
        let device = self.device;
        let mut keys = Vec::new();
        for (name, key) in &login.keys {
            keys.push(device.write_worker(&format!("ssh-{instance}{name}.key"), key, 0o600)?);
        }
        let config = SshConfig {
            instance,
            ssh,
            socks,
            keys: &keys,
            known_hosts: &device.write_worker("known_hosts", &login.known_hosts, 0o600)?,
            pinned: login.is_pinned,
        };
        let name = format!("ssh-{instance}.config");
        device
            .write_worker(&name, &config.render()?, 0o600)
            .map(drop)
    }

    /// The device stays behind, and its owner comes in through the tunnel. The default route
    /// does not change.
    fn dropbox(&self, state: &mut State) -> Result<()> {
        let device = self.device;
        state.wg_link = Some(None);
        if let Some(link) = self.plan.link() {
            device.check_link_is_free(link, &[])?;
        }
        state.owned.prev_ip_forward = device.forward();
        let has_lan = device.has_link(LAN);
        if has_lan {
            state.interface = LAN.into();
        }
        match &self.plan.target {
            Target::Wg(wg) => {
                self.wireguard(state, wg, true)?;
                let routing = &mut state.owned.routing;
                device.add_pivot_routes(&wg.allowed_ips, "wg0", routing)?;
                state.pinned_routes.clone_from(&routing.pinned_routes);
                state.interface = "wg0".into();
            }
            Target::Ssh { ssh, login } => {
                let mut ssh = ssh.clone();
                state.upstream = ssh.uri();
                if ssh.remote_forwards.is_empty() {
                    ssh.remote_forwards = DROPBOX_FORWARDS.map(str::to_string).into();
                }
                self.write_ssh(&ssh, login, None)?;
                self.start(state, "ssh", "dropbox")?;
            }
            Target::Ligolo(ligolo) => {
                let script = ligolo_script(&self.plan.program, ligolo);
                device.write_worker("ligolo-dropbox.sh", &script, 0o700)?;
                state.upstream = ligolo.uri();
                self.start(state, "ligolo", "dropbox")?;
            }
            Target::Tailscale(tailscale) => {
                let path = |name: &str| device.worker_file(name).display().to_string();
                let key = format!("{}\n", tailscale.authkey);
                let script = TailscaleScript {
                    tailscale,
                    client: &self.plan.program,
                    daemon: &device.tailscaled(),
                    key_file: &device.write_worker("tailscale-dropbox.key", &key, 0o600)?,
                    state_dir: &path("tailscale-dropbox-state"),
                    socket: &path("tailscaled-dropbox.sock"),
                    in_memory: state.switches.storage == EPHEMERAL,
                };
                device.write_worker("tailscale-dropbox.sh", &script.render(), 0o700)?;
                state.owned.ifaces.push("tailscale0".into());
                state.tun_iface = "tailscale0".into();
                state.interface = "tailscale0".into();
                state.upstream = endpoint::TAILSCALE_SHOWN.into();
                self.start(state, "tailscale", "dropbox")?;
            }
            _ => {}
        }
        let engine = &state.switches.engine;
        let is_paused = state.switches.on_usb_flip == "pause-wait" && !has_lan;
        state.detail = if is_paused {
            format!("Dropbox ({engine}) armed; waiting for lan0 (flip USB switch to Host mode)")
        } else {
            format!(
                "Dropbox reverse-pivot ({engine}) -> {}",
                redact(&state.upstream)
            )
        };
        state.set_status(if is_paused { "wait-lan" } else { "up" });
        self.guard(state, None)
    }

    /// A device under test on `lan0` gets an address here, and all its traffic goes to the proxy
    /// of a workstation.
    fn tap(&self, state: &mut State, proxy: &Proxy) -> Result<()> {
        let device = self.device;
        let ip = self.address();
        let is_hev = state.switches.engine == "hev";
        if let Some(cert) = &self.plan.ca_cert {
            device.write_worker("ca.crt", cert, 0o644)?;
        }
        let has_lan = device.has_link(LAN);
        if has_lan {
            device.connect_tap(state)?;
        }
        if is_hev {
            device.check_link_is_free(TAP_LINK, &[])?;
            self.start_hev(state, proxy, ip, TAP_LINK)?;
            device.set_routes(&Wanted::tap(), &mut state.owned.routing)?;
        } else {
            device.write_worker("redsocks-iot-tap.conf", &redsocks_conf(proxy, ip), 0o600)?;
            // It listens on the address of `lan0`.
            state.worker_unit = Some("cz-tunnel-redsocks@iot-tap.service".into());
            if has_lan {
                self.start(state, "redsocks", "iot-tap")?;
            }
        }
        state.upstream_allow = Some(allow(ip, proxy.port, if is_hev { "both" } else { "tcp" }));
        let leases = device.worker_file("iot-tap.leases").display().to_string();
        let dns = if is_hev { HEV_DNS } else { PUBLIC_DNS[0] };
        device.write_worker("dnsmasq-iot-tap.conf", &dnsmasq_conf(&leases, dns), 0o600)?;
        if has_lan {
            device.start_tap_servers(state)?;
        }
        state.upstream.clone_from(&proxy.uri);
        state.interface = if is_hev { TAP_LINK } else { LAN }.into();
        state.detail = if has_lan {
            format!(
                "IoT-Tap quarantine on {LAN} ({TAP_NET}) -> {}",
                redact(&proxy.uri)
            )
        } else {
            format!("Paused waiting for {LAN} (flip USB switch to Host mode)")
        };
        state.set_status(if has_lan { "up" } else { "wait-lan" });
        self.guard(state, None)
    }
}

fn allow(ip: &str, port: u16, proto: &str) -> Upstream {
    Upstream {
        ip: ip.into(),
        port,
        proto: proto.into(),
    }
}

impl Device {
    /// Makes `wg0`. Without `conf` it has no key yet.
    pub fn make_wg(
        &self,
        link: &WgLink,
        conf: Option<&String>,
        ours: &mut Vec<String>,
    ) -> Result<()> {
        // When this fails, another program can have a `wg0`, which must stay.
        ours.retain(|link| link != "wg0");
        self.net(&[IP, "link", "add", "dev", "wg0", "type", "wireguard"])?;
        ours.push("wg0".into());
        if let Some(conf) = conf {
            self.net(&[WG, "setconf", "wg0", conf])?;
        }
        for address in &link.addresses {
            self.add_address(address, "wg0")?;
        }
        let mtu = if link.mtu == 0 { DEFAULT_MTU } else { link.mtu };
        self.net(&[
            IP,
            "link",
            "set",
            "mtu",
            &mtu.to_string(),
            "up",
            "dev",
            "wg0",
        ])
    }

    pub fn connect_tap(&self, state: &mut State) -> Result<()> {
        state.lan0_unmanaged = true;
        state.owned.lan0_unmanaged = true;
        self.take_lan()?;
        let before = self.forward();
        state.owned.prev_ip_forward = state.owned.prev_ip_forward.take().or(before);
        Ok(())
    }

    /// DHCP, DNS and the CA certificate for the device under test. Starts both, also when the first
    /// one fails.
    pub fn start_tap_servers(&self, state: &mut State) -> Result<()> {
        let has_cert = self.worker_file("ca.crt").is_file();
        let mut done = Ok(());
        for unit in [DNSMASQ, CA_SERVER]
            .into_iter()
            .take(1 + usize::from(has_cert))
        {
            if !state.aux_units.iter().any(|known| known == unit) {
                state.aux_units.push(unit.into());
            }
            done = done.and(self.start_unit("start", unit));
        }
        done
    }
}
