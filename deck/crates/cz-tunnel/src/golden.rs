//! Compares the text that this crate writes with `scripts/tests/data/cz-tunnel`.
//! `scripts/tests/test_cz_tunnel_golden.py` checks the same files through the whole program.

use std::collections::BTreeMap;
use std::path::Path;

use super::cli::{self, Command, Up};
use super::endpoint::{Ligolo, Proxy, Ssh, Tailscale};
use super::json::{parse, Map, Value};
use super::nft::{Rules, HEV_DNS};
use super::profile::{from_content, Kind, Profile};
use super::share::Share;
use super::singbox;
use super::state::State;
use super::switches::{badge, Switches};
use super::wireguard::{with_endpoint, with_keepalive};
use super::workers::{self, SshConfig, TailscaleScript};

fn read(name: &str) -> String {
    let folder = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../scripts/tests/data/cz-tunnel"
    );
    std::fs::read_to_string(Path::new(folder).join(name)).unwrap()
}

#[derive(Default)]
struct Step {
    args: Vec<String>,
    stdin: String,
    out: String,
    err: String,
    failed: bool,
}

#[derive(Default)]
struct Scenario {
    name: String,
    given: Vec<Map>,
    steps: Vec<Step>,
    files: BTreeMap<String, String>,
}

impl Scenario {
    fn all() -> Vec<Scenario> {
        let folder = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../scripts/tests/data/cz-tunnel"
        );
        let names = std::fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.filter(|name| name != "switches.txt").collect();
        names.sort();
        assert!(names.len() > 50);
        names
            .iter()
            .map(|name| Scenario::parse(name, &read(name)))
            .collect()
    }

    fn parse(name: &str, text: &str) -> Scenario {
        let mut scenario = Scenario {
            name: name.into(),
            ..Scenario::default()
        };
        let mut file = None;
        for line in text.split_inclusive('\n') {
            if let Some(title) = line.strip_prefix("=== ") {
                let path = title.split(' ').next().unwrap().trim_end();
                file = Some(scenario.files.entry(path.into()).or_default());
                continue;
            }
            if let Some(file) = &mut file {
                file.push_str(line);
                continue;
            }
            if let Some(given) = line.strip_prefix("% ") {
                let Ok(Value::Map(given)) = parse(given) else {
                    panic!("{name}: {given}");
                };
                scenario.given.push(given);
                continue;
            }
            if let Some(args) = line.strip_prefix("$ ") {
                let args = parse(args).unwrap().as_texts().unwrap();
                scenario.steps.push(Step {
                    args,
                    ..Step::default()
                });
                continue;
            }
            let step = scenario.steps.last_mut().unwrap();
            if let Some(line) = line.strip_prefix("< ") {
                step.stdin += line;
            } else if let Some(line) = line.strip_prefix("! ") {
                step.err += line;
            } else if line.starts_with("exit ") {
                step.failed = true;
            } else {
                step.out += line;
            }
        }
        scenario
    }

    /// The last content of a file that a step got or wrote before the program ran.
    fn input(&self, file: &str) -> Option<&str> {
        let maps = self
            .given
            .iter()
            .rev()
            .flat_map(|given| [given.get("write"), given.get("files")]);
        maps.flatten().find_map(|files| files.as_map()?.text(file))
    }

    fn state(&self) -> State {
        State::from_text(&self.files["run/state.json"])
    }

    fn up(&self) -> Up {
        let mut last = self.steps.iter().rev();
        let last = last.find(|step| step.args[0] == "up" && !step.failed);
        match cli::parse(last.unwrap().args.iter().map(Into::into)).unwrap() {
            Command::Up(up) => *up,
            other => panic!("{other:?}"),
        }
    }

    fn profile(&self) -> Option<Profile> {
        let name = self.up().profile?;
        let from = self
            .steps
            .iter()
            .filter(|step| step.args[0] == "import")
            .find_map(|step| {
                let profile = import(step, self).ok()?;
                (profile.name == name).then_some(profile)
            });
        Some(from.unwrap_or_else(|| panic!("{}: no profile {name}", self.name)))
    }

    fn proxy(&self) -> Proxy {
        if self.state().switches.engine == "tor" {
            return Proxy::parse("127.0.0.1:9050").unwrap();
        }
        match self.profile().map(|profile| profile.kind) {
            Some(Kind::Proxy(proxy)) => proxy,
            None => Proxy::parse(&self.up().upstream.unwrap()).unwrap(),
            Some(other) => panic!("{other:?}"),
        }
    }
}

fn import(step: &Step, scenario: &Scenario) -> super::error::Result<Profile> {
    let Command::Import(import) = cli::parse(step.args.iter().map(Into::into))? else {
        panic!("{:?}", step.args);
    };
    let name = import.name.as_deref();
    let from = match import
        .target
        .as_deref()
        .and_then(|target| target.strip_prefix("@BASE@/"))
    {
        Some(file) => {
            let content = scenario.input(file).unwrap_or_default();
            let stem = super::text::slug(file.rsplit_once('.').map_or(file, |(stem, _)| stem));
            from_content(content, name.or(Some(&stem)), &stem)?
        }
        None => from_content(&step.stdin, name, "kvm-import")?,
    };
    Profile::checked(&from)
}

#[test]
fn a_state_is_written_as_it_was() {
    for scenario in Scenario::all() {
        let Some(text) = scenario.files.get("run/state.json") else {
            continue;
        };
        let mut state = State::from_text(text);
        let written = state.to_text();
        let stamp = |at: i64| format!("\"updated_at\": {at},");
        assert_eq!(
            written.replace(&stamp(state.updated_at), &stamp(1_700_000_000)),
            *text,
            "{}",
            scenario.name
        );

        let status = state.status.clone();
        let before = (state.badge.clone(), state.badge_tone.clone());
        state.set_status(&status);
        assert_eq!((state.badge, state.badge_tone), before, "{}", scenario.name);
    }
}

#[test]
fn firewall_tables() {
    let mut seen = 0;
    for scenario in Scenario::all() {
        let Some(text) = scenario.files.get("run/nftables.conf") else {
            continue;
        };
        let state = scenario.state();
        let share = scenario.input("share-state").and_then(Share::parse);
        let rules = Rules {
            switches: state.switches.clone(),
            status: &state.status,
            tunnel_dns: &state.tunnel_dns,
            upstream: state.upstream_allow.as_ref(),
            share: share.as_ref(),
            bypass_uid: state.bypass_uid,
        };
        assert_eq!(rules.render(), *text, "{}", scenario.name);
        seen += 1;
    }
    assert!(seen >= 39);
}

#[test]
fn profiles() {
    let mut seen = 0;
    for scenario in Scenario::all() {
        for step in scenario
            .steps
            .iter()
            .filter(|step| step.args[0] == "import")
        {
            let why = format!("{} {:?} {}", scenario.name, step.args, step.stdin);
            if step.args.iter().any(|arg| arg == "@BASE@/none")
                || step.args.ends_with(&["file".into()])
            {
                continue;
            }
            let profile = match import(step, &scenario) {
                Ok(profile) => profile,
                Err(e) => {
                    assert!(step.failed, "{why}: {e}");
                    // The reason of the JSON library is not in the file, and an empty input is
                    // not for this function.
                    let want = step.err.trim_end().strip_prefix("cz-tunnel: ").unwrap();
                    let told = e.to_string();
                    assert!(
                        told == want
                            || step.stdin.trim().is_empty()
                            || (told.starts_with(want) && want.starts_with("Invalid JSON profile")),
                        "{why}: {told}, not {want}"
                    );
                    continue;
                }
            };
            assert!(!step.failed, "{why}: {}", step.err);
            assert!(
                step.out.contains(&profile.name) && step.out.contains(&profile.engine),
                "{why}"
            );
            for (name, text) in profile.files() {
                let folder = if step.args.iter().any(|a| a == "persistent") {
                    "etc"
                } else {
                    "run"
                };
                if let Some(want) = scenario.files.get(&format!("{folder}/profiles/{name}")) {
                    assert_eq!(text, *want, "{why}");
                    seen += 1;
                }
            }
            let again = Profile::checked(&profile.to_json()).unwrap();
            assert_eq!(again, profile, "a saved profile gives the same one: {why}");
        }
    }
    let saved = Scenario::all()
        .iter()
        .flat_map(|s| s.files.clone())
        .filter(|(p, _)| p.contains("/profiles/"))
        .count();
    assert_eq!(seen, saved);
}

/// The text that this crate gives for a file of a tunnel program.
fn worker(scenario: &Scenario, path: &str) -> Option<String> {
    let state = scenario.state();
    let scene = state.scene().to_string();
    let allowed = state.upstream_allow.clone().unwrap_or_default();
    let base = "@BASE@/run/workers";
    let title = |unit: &str| format!("Generated by cz-tunnel for cz-tunnel-{unit}@{scene}.service");
    let text = match path.strip_prefix("run/")? {
        "workers/wg0.conf" => {
            let Kind::Wg(wg) = scenario.profile()?.kind else {
                panic!("{}", scenario.name);
            };
            let (_, port) = wg.server()?;
            let ip = if allowed.ip.is_empty() {
                "203.0.113.1"
            } else {
                &allowed.ip
            };
            let conf = with_endpoint(&wg.setconf, ip, port);
            if scene == "dropbox" {
                with_keepalive(&conf, 25)
            } else {
                conf
            }
        }
        name if name.starts_with("workers/hev-") => {
            let proxy = scenario.proxy();
            let ip = if allowed.ip.is_empty() {
                &proxy.host
            } else {
                &allowed.ip
            };
            workers::hev_yaml(&title("hev"), &state.tun_iface, &proxy, ip)
        }
        "workers/redsocks-iot-tap.conf" => workers::redsocks_conf(&scenario.proxy(), &allowed.ip),
        "workers/dnsmasq-iot-tap.conf" => {
            let dns = if state.switches.engine == "hev" {
                HEV_DNS
            } else {
                "1.1.1.1"
            };
            workers::dnsmasq_conf("@BASE@/run/workers/iot-tap.leases", dns)
        }
        name if name.starts_with("workers/singbox-") => {
            let outbound = match scenario.profile().map(|profile| profile.kind) {
                Some(Kind::SingBox { outbound, .. }) => outbound,
                _ => {
                    singbox::from_uri(&scenario.up().upstream?)
                        .unwrap()
                        .outbound
                }
            };
            let old = scenario
                .given
                .iter()
                .any(|given| given.get("env").is_some());
            let version = if old { (1, 11) } else { singbox::NEW_FORMAT };
            let server = singbox::with_server(&outbound, &allowed.ip);
            let config = match state.local_port {
                Some(port) => singbox::local_proxy_config(
                    &singbox::with_server(&outbound, "203.0.113.1"),
                    port,
                ),
                None => singbox::tunnel_config(&server, "tun0", version),
            };
            super::json::pretty(&config) + "\n"
        }
        name if name.ends_with(".torrc") => {
            let data = if scene == "surgical" {
                "tor-data".into()
            } else {
                format!("tor-{scene}-data")
            };
            // Only root can switch to the user of Tor.
            workers::torrc(
                &format!("{base}/{data}"),
                state.local_port.unwrap_or(9050),
                false,
            )
        }
        name if name.ends_with("ligolo-dropbox.sh") => {
            let ligolo = match scenario.profile().map(|profile| profile.kind) {
                Some(Kind::Ligolo(ligolo)) => ligolo,
                _ => Ligolo::parse(&scenario.up().upstream?).unwrap(),
            };
            workers::ligolo_script("@BASE@/bin/ligolo", &ligolo)
        }
        name if name.ends_with("tailscale-dropbox.sh") => {
            let tailscale = match scenario.profile().map(|profile| profile.kind) {
                Some(Kind::Tailscale(tailscale)) => tailscale,
                _ => Tailscale::parse(&scenario.up().upstream?).unwrap(),
            };
            TailscaleScript {
                tailscale: &tailscale,
                client: "@BASE@/bin/tailscale",
                daemon: "@BASE@/bin/tailscaled",
                key_file: &format!("{base}/tailscale-dropbox.key"),
                state_dir: &format!("{base}/tailscale-dropbox-state"),
                socket: &format!("{base}/tailscaled-dropbox.sock"),
                in_memory: state.switches.storage != "persistent",
            }
            .render()
        }
        name if name.ends_with(".config") => {
            let (ssh, own_key, pinned) = match scenario.profile().map(|profile| profile.kind) {
                Some(Kind::Ssh {
                    ssh,
                    private_key,
                    known_hosts,
                }) => (ssh, private_key.is_some(), known_hosts.is_some()),
                _ => (Ssh::parse(&scenario.up().upstream?).unwrap(), false, false),
            };
            let key = |name: &String| name.ends_with(".key").then(|| format!("@BASE@/{name}"));
            let keys: Vec<_> = scenario.files.keys().filter_map(key).collect();
            assert_eq!(
                own_key,
                keys.iter().any(|key| key.ends_with("ssh-dropbox.key"))
            );
            let mut remote_forwards = ssh.remote_forwards;
            if remote_forwards.is_empty() && scene == "dropbox" {
                remote_forwards = workers::DROPBOX_FORWARDS.map(String::from).to_vec();
            }
            SshConfig {
                instance: &scene,
                ssh: &Ssh {
                    remote_forwards,
                    ..ssh
                },
                socks: state.local_port,
                keys: &keys,
                known_hosts: &format!("{base}/known_hosts"),
                pinned,
            }
            .render()
            .unwrap()
        }
        "proxychains.conf" => match state.switches.engine.as_str() {
            "none" | "hev" => {
                let proxy = scenario.proxy();
                workers::proxychains_conf(
                    &proxy.scheme,
                    &proxy.host,
                    proxy.port,
                    &proxy.user,
                    &proxy.password,
                )
            }
            _ => workers::proxychains_conf("socks5h", "127.0.0.1", state.local_port?, "", ""),
        },
        "proxy.env" => workers::proxy_env(&scenario.proxy().uri),
        "apt-proxy.conf" => workers::apt_conf(&scenario.proxy().uri),
        _ => return None,
    };
    Some(text)
}

#[test]
fn files_of_the_tunnel_programs() {
    let mut other = Vec::new();
    for scenario in Scenario::all() {
        for (path, want) in &scenario.files {
            if path.contains("/profiles/") {
                continue;
            }
            match worker(&scenario, path) {
                Some(text) => assert_eq!(text, *want, "{} {path}", scenario.name),
                None => other.push(path.rsplit('/').next().unwrap().to_string()),
            }
        }
    }
    other.sort();
    other.dedup();
    assert_eq!(
        other,
        [
            "ca.crt",
            "commands",
            "known_hosts",
            "nftables.conf",
            "prompt.tag",
            "resolv.conf",
            "resolv.conf.bak",
            "resolv.conf.meta.json",
            "ssh-dropbox-id_0.key",
            "ssh-dropbox-id_1.key",
            "ssh-dropbox.key",
            "state.json",
            "tailscale-dropbox.key",
        ]
    );
}

#[test]
fn every_combination_of_switches() {
    for line in read("switches.txt").lines() {
        let (given, want) = line.split_once(" -> ").unwrap();
        let mut words = given.split(' ').filter(|word| !word.is_empty());
        let scene = words.next().unwrap();
        let mut switches = Switches::preset(scene).unwrap_or_default();
        for word in words {
            let (key, value) = word.split_once('=').unwrap();
            switches.set(key, value);
        }
        let got = match switches.checked(scene) {
            Ok(sw) => {
                let (name, tone) = badge(scene, &sw, "up");
                [
                    "ok:",
                    &sw.scope,
                    &sw.engine,
                    &sw.dns,
                    &sw.killswitch,
                    &sw.lan_bypass,
                    &sw.stealth_couple,
                    &sw.storage,
                    &sw.on_usb_flip,
                    name,
                    tone,
                ]
                .join(" ")
            }
            Err(e) => format!("no: {e}"),
        };
        assert_eq!(got, want, "{given}");
    }
}
