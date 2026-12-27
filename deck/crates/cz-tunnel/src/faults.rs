//! A network and a `systemd` that break on demand, for `scripts/tests/test_cz_tunnel.py`.
//! Release builds have `no_faults.rs` in its place.

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::device::Device;
use super::error::{failed, Error, Result};
use super::files::{remove, replace};
use super::net::is_address;
use super::text::quoted;
use super::units::WATCHER;
use super::uri::Uri;

static WRITES: AtomicI64 = AtomicI64::new(0);
/// Rules that came through `nft -f -`.
static PIPED_RULES: Mutex<Option<String>> = Mutex::new(None);

fn lists(device: &Device, variable: &str, separator: &str, want: &str) -> bool {
    let list = device.var(variable).unwrap_or_default();
    list.split(separator).any(|item| item.trim() == want)
}

pub fn is_unprivileged(device: &Device) -> bool {
    device.is_on("CZ_TUNNEL_SIMULATE_UNPRIVILEGED")
}

pub fn is_denied(device: &Device, tool: &str) -> bool {
    !device.is_root() && lists(device, "CZ_TUNNEL_FAKE_PERM_DENIED", ",", tool)
}

pub fn is_missing_link(device: &Device, link: &str) -> bool {
    lists(device, "CZ_TUNNEL_FAKE_MISSING_IFACES", ",", link)
}

/// A full `/run` after some writes.
pub fn write(device: &Device, path: &Path) -> Result<()> {
    let budget = device.var("CZ_TUNNEL_FAKE_ENOSPC_AFTER");
    let Some(budget) = budget.and_then(|text| text.parse::<i64>().ok()) else {
        return Ok(());
    };
    if path.starts_with(&device.run_dir) && WRITES.fetch_add(1, Ordering::Relaxed) >= budget {
        return Err(Error::Os {
            errno: libc::ENOSPC,
            path: Some(path.display().to_string()),
        });
    }
    Ok(())
}

pub fn refuses(device: &Device, command: &str) -> bool {
    let patterns = device
        .var("CZ_TUNNEL_FAKE_NET_FAIL_MATCH")
        .unwrap_or_default();
    let mut patterns = patterns
        .split("||")
        .map(str::trim)
        .filter(|p| !p.is_empty());
    if !patterns.any(|pattern| command.contains(pattern)) {
        return false;
    }
    let mark = device.run_file(".fake_net_failed_once");
    let once = device.is_on("CZ_TUNNEL_FAKE_NET_FAIL_ONCE");
    if once && mark.exists() {
        return false;
    }
    if once {
        let _ = fs::write(mark, "1\n");
    }
    true
}

/// `wg setconf` asks the DNS servers for the name of the endpoint.
pub fn before(device: &Device, argv: &[&str]) -> Result<()> {
    let ["/usr/bin/wg", "setconf", _, file] = argv else {
        return Ok(());
    };
    let text = fs::read_to_string(file).unwrap_or_default();
    for line in text.lines() {
        if let Some((_, endpoint)) = line.split_once('=').filter(|(k, _)| k.trim() == "Endpoint") {
            let host = Uri::parse(&format!("wg://{}", endpoint.trim())).map(|uri| uri.host());
            if let Some(host) = host.filter(|host| !is_address(host)) {
                resolve(device, &host).unwrap_or(Ok(String::new()))?;
            }
        }
    }
    Ok(())
}

fn state_file(device: &Device) -> Option<PathBuf> {
    device.given("CZ_TUNNEL_FAKE_NET_STATE")
}

fn load(device: &Device) -> Option<Value> {
    let mut state = json!({
        "ifaces": {},
        "rules": {"-4": [], "-6": []},
        "routes": {"-4": {"main": {}}, "-6": {"main": {}}},
        "nft_table": null,
        "ip_forward": "0",
    });
    let text = fs::read_to_string(state_file(device)?).ok();
    let saved = text.and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok());
    for (key, value) in saved.unwrap_or_default() {
        state[key] = value;
    }
    Some(state)
}

/// The change that a command makes in `CZ_TUNNEL_FAKE_NET_STATE`.
pub fn after(device: &Device, argv: &[&str], input: Option<&str>) {
    let rules = match argv {
        [_, "-f", "-"] => {
            *PIPED_RULES.lock().unwrap() = input.map(str::to_string);
            Some(json!(input))
        }
        [_, "-f", file] => {
            *PIPED_RULES.lock().unwrap() = None;
            fs::read_to_string(file).ok().map(Value::from)
        }
        [_, "delete", "table", "inet", _] => {
            *PIPED_RULES.lock().unwrap() = None;
            Some(Value::Null)
        }
        _ => None,
    };
    let (Some(path), Some(mut state)) = (state_file(device), load(device)) else {
        return;
    };
    if let Some(rules) = rules {
        state["nft_table"] = rules;
        state.as_object_mut().unwrap().remove("nft_stdin_only");
        if argv.ends_with(&["-"]) {
            state["nft_stdin_only"] = json!(true);
        }
    }
    match argv {
        ["/usr/sbin/ip", family @ ("-4" | "-6"), rest @ ..] => change(&mut state, family, rest),
        ["/usr/sbin/ip", rest @ ..] => change(&mut state, "-4", rest),
        ["/usr/sbin/sysctl", _, setting] => {
            state["ip_forward"] = json!(setting.rsplit('=').next());
        }
        _ => {}
    }
    let text = serde_json::to_string_pretty(&state).unwrap();
    let _ = replace(&path, format!("{text}\n").as_bytes(), 0o644, None);
}

fn change(state: &mut Value, family: &str, command: &[&str]) {
    let none_up = || json!({"addrs": [], "up": false});
    let links = state["ifaces"].as_object_mut().unwrap();
    match command {
        ["link", "add", "dev", link, ..] => {
            links.entry(*link).or_insert_with(none_up);
        }
        ["link", "del", "dev", link] => {
            links.remove(*link);
        }
        ["link", "set", rest @ ..] if rest.contains(&"up") => {
            if let Some(link) = links
                .iter_mut()
                .find(|(link, _)| rest.contains(&link.as_str()))
            {
                link.1["up"] = json!(true);
            }
        }
        ["addr", "add", address, "dev", link] => {
            let link = links.entry(*link).or_insert_with(none_up);
            link["addrs"].as_array_mut().unwrap().push(json!(address));
        }
        ["addr", "flush", "dev", link] => {
            if let Some(link) = links.get_mut(*link) {
                link["addrs"] = json!([]);
            }
        }
        ["rule", "add", "priority", number, rule @ ..] => {
            let number: i64 = number.parse().unwrap();
            let rules = state["rules"][family].as_array_mut().unwrap();
            rules.push(json!({"priority": number, "spec": rule.join(" ")}));
            rules.sort_by_key(|rule| rule["priority"].as_i64());
        }
        ["rule", "del", "priority", number] => {
            let number: i64 = number.parse().unwrap();
            let rules = state["rules"][family].as_array_mut().unwrap();
            if let Some(at) = rules.iter().position(|rule| rule["priority"] == number) {
                rules.remove(at);
            }
        }
        ["route", what, rest @ ..] => {
            let (words, table) = match rest.iter().position(|word| *word == "table") {
                Some(at) => (&rest[..at], rest[at + 1]),
                None => (rest, "main"),
            };
            let tables = state["routes"][family].as_object_mut().unwrap();
            let routes = tables.entry(table).or_insert_with(|| json!({}));
            let routes = routes.as_object_mut().unwrap();
            if *what == "replace" {
                routes.insert(words[0].into(), json!(words));
                return;
            }
            let link = |words: &[Value]| {
                let at = words.iter().position(|word| word == "dev")?;
                words.get(at + 1).cloned()
            };
            let words: Vec<_> = words.iter().map(|word| json!(word)).collect();
            let route = routes
                .get(words[0].as_str().unwrap())
                .and_then(Value::as_array);
            if route.is_some_and(|route| link(route) == link(&words)) {
                routes.remove(words[0].as_str().unwrap());
            }
            if routes.is_empty() && table != "main" {
                tables.remove(table);
            }
        }
        _ => {}
    }
}

/// Rules that are only in the kernel, because `/run` was full.
pub fn table(_: &Device) -> Option<String> {
    PIPED_RULES.lock().unwrap().clone()
}

pub fn rule_priorities(device: &Device, family: &str) -> Vec<u32> {
    let variable = match family {
        "-6" => "CZ_TUNNEL_FOREIGN_RULE_PRIOS_V6",
        _ => "CZ_TUNNEL_FOREIGN_RULE_PRIOS",
    };
    let foreign = device.var(variable).unwrap_or_default().split(',');
    let mut found: Vec<u32> = foreign.filter_map(|p| p.trim().parse().ok()).collect();
    let state = load(device).unwrap_or_default();
    let rules = state["rules"][family].as_array().into_iter().flatten();
    found.extend(rules.filter_map(|rule| u32::try_from(rule["priority"].as_u64()?).ok()));
    found
}

pub fn routes(device: &Device, family: &str, table: &str, prefix: &str) -> Vec<Vec<String>> {
    let state = load(device).unwrap_or_default();
    let words = state["routes"][family][table][prefix].as_array().cloned();
    let text = |word: Value| word.as_str().map(str::to_string);
    let route = words.map(|words| words.into_iter().filter_map(text).collect());
    route.into_iter().collect()
}

/// Answers from `CZ_TUNNEL_FAKE_DNS_FILE`, and writes each question into it.
pub fn resolve(device: &Device, host: &str) -> Option<Result<String>> {
    let path = device.given("CZ_TUNNEL_FAKE_DNS_FILE")?;
    let mut dns: Value = serde_json::from_str(&fs::read_to_string(&path).ok()?).ok()?;
    let state = device.state();
    let in_hold = state.status == "killswitch-hold";
    let rules = fs::read_to_string(device.run_file("nftables.conf")).unwrap_or_default();
    let is_closed = in_hold || (!state.active && rules.contains("dport { 53, 853 } drop"));
    let online = dns["online"] != false
        && !(is_closed
            && dns["block_under_killswitch_hold"]
                .as_bool()
                .unwrap_or_default());
    let found = dns["hosts"][host]
        .as_str()
        .filter(|_| online)
        .map(str::to_string);
    if !dns["queries"].is_array() {
        dns["queries"] = json!([]);
    }
    let query = json!({"host": host, "online": online, "in_hold": in_hold, "ok": found.is_some()});
    dns["queries"].as_array_mut().unwrap().push(query);
    let _ = replace(&path, format!("{dns}\n").as_bytes(), 0o644, None);
    let why = match online {
        true => "NXDOMAIN",
        false => "DNS unavailable during transition",
    };
    Some(found.map_or_else(
        || {
            failed(format!(
                "Could not resolve upstream tunnel host {}: {why}",
                quoted(host)
            ))
        },
        Ok,
    ))
}

pub fn start_unit(device: &Device, verb: &str, unit: &str) -> Result<()> {
    if lists(device, "CZ_TUNNEL_FAKE_FAIL_UNITS", ",", unit) {
        return failed(format!("systemctl {verb} {unit} failed (simulated)"));
    }
    if unit == WATCHER
        && device.is_on("CZ_TUNNEL_FAKE_SPAWN_WATCHER")
        && !lists(device, "CZ_TUNNEL_FAKE_SKIP_UNITS", ",", unit)
    {
        stop_unit(device, unit);
        let program = std::env::current_exe()?.display().to_string();
        let mut command = device.command(&program, &[]);
        command
            .arg0("cz-tunnel")
            .arg("_portal-grace-watch")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let watcher = command.spawn()?;
        let pid = format!("{}\n", watcher.id());
        device.write(&watcher_file(device), &pid, 0o600)?;
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn watcher_file(device: &Device) -> PathBuf {
    device.run_file(".fake-portal-watcher.pid")
}

fn watcher(device: &Device) -> Option<libc::pid_t> {
    let pid = fs::read_to_string(watcher_file(device))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    // SAFETY: plain values. It reaps the watcher when this process started it.
    unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let is_zombie = stat.rsplit(')').next()?.trim().starts_with('Z');
    (!is_zombie).then_some(pid)
}

/// The watcher of a test calls this at its end.
pub fn watcher_ended(device: &Device) {
    let _ = remove(&watcher_file(device));
}

pub fn stop_unit(device: &Device, unit: &str) {
    if unit != WATCHER {
        return;
    }
    if let Some(pid) = watcher(device) {
        // SAFETY: plain values. A test is the only one that has a watcher file.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        for _ in 0..25 {
            if watcher(device).is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = remove(&watcher_file(device));
}

pub fn is_active(device: &Device, unit: &str) -> bool {
    let is_listed = |variable| lists(device, variable, ",", unit);
    if is_listed("CZ_TUNNEL_FAKE_DEAD_UNITS") || is_listed("CZ_TUNNEL_FAKE_SKIP_UNITS") {
        return false;
    }
    let is_real = unit == WATCHER && device.is_on("CZ_TUNNEL_FAKE_SPAWN_WATCHER");
    !is_real || watcher(device).is_some()
}

/// What `sudo` does outside a test.
pub fn reconcile_as_root(device: &Device) -> bool {
    if !device.is_on("CZ_TUNNEL_ALLOW_SANDBOX_PRIV_RECONCILE") {
        return false;
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .arg0("cz-tunnel")
        .arg("_reconcile")
        .envs(device.environment())
        .env_remove("CZ_TUNNEL_SIMULATE_UNPRIVILEGED")
        .env_remove("CZ_TUNNEL_FAKE_PERM_DENIED");
    command.output().is_ok_and(|done| done.status.success())
}
