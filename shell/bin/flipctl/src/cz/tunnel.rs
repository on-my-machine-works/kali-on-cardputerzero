//! 320x170 6-row `Tunnel / VPN` controller & `Net Sharing -> Uplink` selector (`cz-tunnel`).
//!
//! Zero background threads while idle and zero synchronous subprocesses on the UI
//! render thread: `/run/cz-tunnel/state.json` is read directly, root-owned profile
//! directories are queried on a background thread (with generation notifications like
//! `security::audit`), and scene/profile/uplink/verify/portal transitions run
//! asynchronously off the UI thread.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub type TunnelJob = Box<dyn FnOnce() -> Option<Vec<String>> + Send>;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TunnelRow {
    Scene,
    Profile,
    ScanQr,
    Storage,
    VerifyExit,
    PortalGrace,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum SceneChoice {
    #[default]
    Off,
    Sidekick,
    Shield,
    Router,
    Surgical,
    Dropbox,
    IotTap,
}

impl SceneChoice {
    pub const ALL: [Self; 7] = [
        Self::Off,
        Self::Sidekick,
        Self::Shield,
        Self::Router,
        Self::Surgical,
        Self::Dropbox,
        Self::IotTap,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Sidekick => 1,
            Self::Shield => 2,
            Self::Router => 3,
            Self::Surgical => 4,
            Self::Dropbox => 5,
            Self::IotTap => 6,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Sidekick => "Sidekick",
            Self::Shield => "Shield",
            Self::Router => "Router",
            Self::Surgical => "Surgical",
            Self::Dropbox => "Dropbox",
            Self::IotTap => "IoT-Tap",
        }
    }

    pub const fn cli_name(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Sidekick => Some("sidekick"),
            Self::Shield => Some("shield"),
            Self::Router => Some("travel-router"),
            Self::Surgical => Some("surgical"),
            Self::Dropbox => Some("dropbox"),
            Self::IotTap => Some("iot-tap"),
        }
    }

    pub fn from_cli(s: &str) -> Self {
        match s {
            "sidekick" => Self::Sidekick,
            "shield" => Self::Shield,
            "travel-router" => Self::Router,
            "surgical" => Self::Surgical,
            "dropbox" => Self::Dropbox,
            "iot-tap" => Self::IotTap,
            _ => Self::Off,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveState {
    pub active: bool,
    pub status: String,
    pub badge: String,
    pub scene: Option<String>,
    pub profile: Option<String>,
    pub storage: Option<String>,
}

const STORAGE_PREF: &str = "tunnel_storage";

/// Where new profiles and sessions go. The choice of the user counts more than the
/// session that runs: that one can be from before the choice.
fn is_ram_only(choice: Option<&str>, live: &LiveState) -> bool {
    match choice.map(str::trim) {
        Some("disk") => false,
        Some("ram") => true,
        _ => !live.active || live.storage.as_deref() != Some("persistent"),
    }
}

struct UiDraft {
    synced_once: bool,
    profile: Option<String>,
    user_chose_auto: bool,
    ram_only: bool,
}

impl Default for UiDraft {
    fn default() -> Self {
        Self { synced_once: false, profile: None, user_chose_auto: false, ram_only: true }
    }
}

fn draft() -> &'static Mutex<UiDraft> {
    static DRAFT: OnceLock<Mutex<UiDraft>> = OnceLock::new();
    DRAFT.get_or_init(|| Mutex::new(UiDraft::default()))
}

fn pending_scene_note() -> &'static Mutex<Option<String>> {
    static PENDING: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(None))
}

fn set_pending_scene_note(note: Option<String>) {
    if let Ok(mut g) = pending_scene_note().lock() {
        *g = note;
    }
    TUNNEL_DONE.fetch_add(1, Ordering::Relaxed);
}

fn run_dir() -> PathBuf {
    std::env::var_os("CZ_TUNNEL_RUN_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/cz-tunnel"))
}

fn etc_dir() -> PathBuf {
    std::env::var_os("CZ_TUNNEL_ETC_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/cz-tunnel"))
}

fn json_field(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let at = text.find(&needle)? + needle.len();
    let rest = text[at..].trim_start().strip_prefix(':')?.trim_start();
    if rest.starts_with("null") {
        return None;
    }
    let inner = rest.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some(inner[..end].to_string())
}

fn json_bool(text: &str, key: &str) -> bool {
    let needle = format!("\"{key}\"");
    let Some(at) = text.find(&needle) else {
        return false;
    };
    let rest = text[at + needle.len()..].trim_start();
    let Some(val) = rest.strip_prefix(':') else {
        return false;
    };
    val.trim_start().starts_with("true")
}

fn json_int(text: &str, key: &str) -> Option<i64> {
    let needle = format!("\"{key}\"");
    let at = text.find(&needle)? + needle.len();
    let rest = text[at..].trim_start().strip_prefix(':')?.trim_start();
    let len = rest.bytes().take_while(|b| b.is_ascii_digit() || *b == b'-').count();
    (len > 0).then(|| rest[..len].parse().ok())?
}

pub fn parse_live_state(raw: &str) -> LiveState {
    let raw = raw.trim();
    if !raw.starts_with('{') {
        return LiveState::default();
    }
    LiveState {
        active: json_bool(raw, "active"),
        status: json_field(raw, "status").unwrap_or_else(|| "off".into()),
        badge: json_field(raw, "badge").unwrap_or_default(),
        scene: json_field(raw, "scene").filter(|s| !s.is_empty()),
        profile: json_field(raw, "profile").filter(|s| !s.is_empty() && s != "host-auto"),
        storage: json_field(raw, "storage").filter(|s| !s.is_empty()),
    }
}

pub fn read_live_state() -> LiveState {
    if super::render_demo::on() {
        return LiveState::default();
    }
    let raw = std::fs::read_to_string(run_dir().join("state.json")).unwrap_or_default();
    parse_live_state(&raw)
}

fn is_valid_profile_stem(stem: &str) -> bool {
    let b = stem.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_alphanumeric() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

pub fn discover_profiles_in(ephemeral_dir: &Path, persistent_dir: &Path) -> Vec<String> {
    let mut seen = BTreeSet::new();
    for dir in [ephemeral_dir, persistent_dir] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if !matches!(ext, "json" | "conf" | "yml" | "yaml") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                if is_valid_profile_stem(stem) {
                    seen.insert(stem.to_string());
                }
            }
        }
    }
    seen.into_iter().collect()
}

/// Parse profile stems from `cz-tunnel list-profiles --json` output.
pub fn parse_list_profiles_json(raw: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut rest = raw;
    let needle = "\"name\"";
    while let Some(pos) = rest.find(needle) {
        let after_key = &rest[pos + needle.len()..];
        rest = after_key;
        let Some(after_colon) = after_key.trim_start().strip_prefix(':') else {
            continue;
        };
        let Some(inner) = after_colon.trim_start().strip_prefix('"') else {
            continue;
        };
        let Some(end) = inner.find('"') else {
            break;
        };
        let cand = &inner[..end];
        if is_valid_profile_stem(cand) {
            seen.insert(cand.to_string());
        }
        rest = &inner[end + 1..];
    }
    seen.into_iter().collect()
}

// ── Async Profile Discovery (zero UI-thread subprocesses) ───────────────────

const PROFILE_FRESH: Duration = Duration::from_secs(15);

struct ProfileHeld {
    names: Option<Vec<String>>,
    at: Option<Instant>,
    running: bool,
    changes: u64,
}

impl ProfileHeld {
    /// The helper costs 1.5 s of CPU, so an old list waits until somebody is `watching`.
    fn wants_query(&self, watching: bool, now: Instant) -> bool {
        !self.running
            && self
                .at
                .is_none_or(|at| watching && now.saturating_duration_since(at) >= PROFILE_FRESH)
    }
}

static PROFILE_HELD: Mutex<ProfileHeld> =
    Mutex::new(ProfileHeld { names: None, at: None, running: false, changes: 0 });
static TUNNEL_DONE: AtomicU64 = AtomicU64::new(0);

/// Generation counter bumped whenever async profile discovery or a tunnel transition finishes.
pub fn generation() -> u64 {
    TUNNEL_DONE.load(Ordering::Relaxed)
}

/// Mark cached profiles stale so the next `profiles()` call refreshes asynchronously.
pub fn invalidate_profile_cache() {
    let mut held = PROFILE_HELD.lock().unwrap_or_else(|e| e.into_inner());
    held.at = None;
    held.changes += 1;
}

fn note_imported_profile(name: &str) {
    let mut held = PROFILE_HELD.lock().unwrap_or_else(|e| e.into_inner());
    let list = held.names.get_or_insert_with(Vec::new);
    if !list.iter().any(|p| p == name) {
        list.push(name.to_string());
        list.sort();
    }
    held.at = None;
    held.changes += 1;
    TUNNEL_DONE.fetch_add(1, Ordering::Relaxed);
}

fn query_profiles_blocking() -> Vec<String> {
    if let Some(override_bin) = std::env::var_os("CZ_TUNNEL_BIN").filter(|v| !v.is_empty()) {
        if let Ok(out) = Command::new(override_bin)
            .args(["list-profiles", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                return parse_list_profiles_json(&String::from_utf8_lossy(&out.stdout));
            }
        }
    }
    if let Some(tool) = flipper_ui::xdg::cz_bin("cz-tunnel") {
        let mut cmd = if unsafe { libc::geteuid() } == 0 {
            let mut c = Command::new(tool);
            c.args(["list-profiles", "--json"]);
            c
        } else {
            let mut c = Command::new("sudo");
            c.arg("-n").arg(tool).args(["list-profiles", "--json"]);
            c
        };
        if let Ok(out) =
            cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).output()
        {
            if out.status.success() {
                return parse_list_profiles_json(&String::from_utf8_lossy(&out.stdout));
            }
        }
    }
    discover_profiles_in(&run_dir().join("profiles"), &etc_dir().join("profiles"))
}

fn reconcile_draft_with_profiles(live: &LiveState, found: &[String]) {
    let Ok(mut d) = draft().lock() else { return };
    if live.active {
        if let Some(p) = &live.profile {
            d.profile = Some(p.clone());
            d.user_chose_auto = false;
        }
    } else if let Some(cur) = &d.profile {
        if !found.contains(cur) {
            d.profile = if d.user_chose_auto { None } else { found.first().cloned() };
        }
    } else if !d.user_chose_auto && !found.is_empty() {
        d.profile = found.first().cloned();
    }
}

/// Non-blocking profile lookup for UI rendering & dropdown opening.
/// Returns `None` only while the very first background helper query is in flight.
/// It does not follow later changes: see [`watch_profiles`].
pub fn profiles() -> Option<Vec<String>> {
    look_up_profiles(false)
}

#[cfg(any(feature = "device", test))]
pub fn watch_profiles() {
    let _ = look_up_profiles(true);
}

fn look_up_profiles(watching: bool) -> Option<Vec<String>> {
    if super::render_demo::on() {
        return Some(Vec::new());
    }
    if unsafe { libc::geteuid() } == 0
        && std::env::var_os("CZ_TUNNEL_FORCE_HELPER_DISCOVERY").is_none()
    {
        let found = discover_profiles_in(&run_dir().join("profiles"), &etc_dir().join("profiles"));
        reconcile_draft_with_profiles(&read_live_state(), &found);
        return Some(found);
    }

    let mut held = PROFILE_HELD.lock().unwrap_or_else(|e| e.into_inner());
    if held.wants_query(watching, Instant::now()) {
        held.running = true;
        let since = held.changes;
        std::thread::spawn(move || {
            let found = query_profiles_blocking();
            let live = read_live_state();
            reconcile_draft_with_profiles(&live, &found);
            let mut held = PROFILE_HELD.lock().unwrap_or_else(|e| e.into_inner());
            if held.changes == since {
                held.names = Some(found);
                held.at = Some(Instant::now());
            }
            held.running = false;
            TUNNEL_DONE.fetch_add(1, Ordering::Relaxed);
        });
    }
    held.names.clone()
}

/// Sync the UI draft from `/run/cz-tunnel/state.json` on submenu entry without blocking.
pub fn sync_from_live() {
    let live = read_live_state();
    if let Ok(mut d) = draft().lock() {
        d.synced_once = true;
        if live.active {
            if let Some(p) = &live.profile {
                d.profile = Some(p.clone());
                d.user_chose_auto = false;
            }
        }
        d.ram_only = is_ram_only(flipper_ui::xdg::read_pref(STORAGE_PREF).as_deref(), &live);
    }
    invalidate_profile_cache();
    let _ = profiles();
}

fn ensure_synced() {
    let need = draft().lock().map(|d| !d.synced_once).unwrap_or(false);
    if need {
        let live = read_live_state();
        if let Ok(mut d) = draft().lock() {
            d.synced_once = true;
            if live.active {
                if let Some(p) = &live.profile {
                    d.profile = Some(p.clone());
                }
            }
            d.ram_only = is_ram_only(flipper_ui::xdg::read_pref(STORAGE_PREF).as_deref(), &live);
        }
    }
}

fn elide_middle(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

/// Summary shown on the parent `Network -> Tunnel / VPN` and `Kali Arsenal -> Tunnel / VPN` rows.
pub fn summary_status() -> String {
    let live = read_live_state();
    if live.active {
        let sc = live.scene.as_deref().map(SceneChoice::from_cli).unwrap_or(SceneChoice::Shield);
        if live.badge.is_empty() {
            sc.label().into()
        } else {
            format!("{} ({})", live.badge, sc.label())
        }
    } else if live.badge == "KILL" {
        "OFF (KILL)".into()
    } else {
        "OFF".into()
    }
}

/// `(active_index_for_checkmark, initial_cursor_index)` for the `Scene` dropdown.
pub fn scene_dropdown_indices() -> (usize, usize) {
    let live = read_live_state();
    if live.active {
        let idx =
            live.scene.as_deref().map(SceneChoice::from_cli).unwrap_or(SceneChoice::Off).index();
        (idx, idx)
    } else if live.badge == "KILL" {
        // Kill-switch is holding while tunnel is down: start cursor on OFF with no
        // checkmark so confirming OFF dispatches `cz-tunnel down` to release the hold.
        (usize::MAX, SceneChoice::Off.index())
    } else {
        (SceneChoice::Off.index(), SceneChoice::Off.index())
    }
}

/// Plain right-aligned status on `Tunnel / VPN -> Scene` (paired with `drill: true`).
pub fn scene_status() -> String {
    if let Some(note) = pending_scene_note().lock().ok().and_then(|g| g.clone()) {
        return note;
    }
    let live = read_live_state();
    if live.active {
        let sc = live.scene.as_deref().map(SceneChoice::from_cli).unwrap_or(SceneChoice::Shield);
        if live.badge.is_empty() {
            sc.label().into()
        } else {
            format!("{} ({})", sc.label(), live.badge)
        }
    } else if live.badge == "KILL" {
        "OFF (KILL)".into()
    } else {
        "OFF".into()
    }
}

pub fn selected_profile_for_dropdown(available: &[String]) -> Option<String> {
    ensure_synced();
    let live = read_live_state();
    if live.active {
        if let Some(lp) = live.profile {
            if available.contains(&lp) {
                return Some(lp);
            }
        }
    }
    let d = draft().lock().ok()?;
    match &d.profile {
        Some(p) if available.contains(p) => Some(p.clone()),
        None if d.user_chose_auto => None,
        _ => available.first().cloned(),
    }
}

/// Plain right-aligned status on `Tunnel / VPN -> Profile` (paired with `drill: true`).
pub fn profile_status() -> String {
    let Some(available) = profiles() else {
        return "Checking".into();
    };
    match selected_profile_for_dropdown(&available) {
        Some(p) => elide_middle(&p, 20),
        None => "Auto".into(),
    }
}

/// Status string for each row in `Tunnel / VPN`.
pub fn row_status(row: TunnelRow) -> String {
    ensure_synced();
    match row {
        TunnelRow::Scene => scene_status(),
        TunnelRow::Profile => profile_status(),
        TunnelRow::ScanQr | TunnelRow::VerifyExit => String::new(),
        TunnelRow::Storage => {
            let ram_only = draft().lock().map(|d| d.ram_only).unwrap_or(true);
            if ram_only {
                "< RAM until power-off >".into()
            } else {
                "< Save to disk >".into()
            }
        }
        TunnelRow::PortalGrace => {
            let live = read_live_state();
            if live.active && live.status == "portal-grace" {
                "Active".into()
            } else {
                String::new()
            }
        }
    }
}

/// Right-hand softkey (`[8]`) verb for the highlighted row in `Tunnel / VPN`.
pub fn row_verb(row: TunnelRow) -> &'static str {
    match row {
        TunnelRow::Scene | TunnelRow::Profile => "Change",
        TunnelRow::ScanQr => "Scan",
        TunnelRow::Storage => "Cycle",
        TunnelRow::VerifyExit => "Verify",
        TunnelRow::PortalGrace => "Allow",
    }
}

/// Changes `Profile Storage`. With `Save to disk`, the job also saves the profile in use:
/// without that, it would still go at power-off.
pub fn step_storage() -> Option<TunnelJob> {
    ensure_synced();
    let (ram_only, chosen) = {
        let mut d = draft().lock().ok()?;
        d.ram_only = !d.ram_only;
        (d.ram_only, d.profile.clone())
    };
    let word = if ram_only { "ram" } else { "disk" };
    if let Err(e) = flipper_ui::xdg::write_pref(STORAGE_PREF, word) {
        eprintln!("tunnel         storage choice not saved: {e}");
    }
    let name = profile_to_save(ram_only, &read_live_state(), chosen)?;
    Some(Box::new(move || {
        // The rules for sudo allow this folder only.
        let path = format!("/run/cz-tunnel/profiles/{name}.json");
        let args = ["import", "--from", "file", &path, "--storage", "persistent"];
        saved_lines(&name, run_cz_tunnel_cmd(&args))
    }))
}

fn profile_to_save(ram_only: bool, live: &LiveState, chosen: Option<String>) -> Option<String> {
    let running = live.profile.clone().filter(|_| live.active);
    running.or(chosen).filter(|name| !ram_only && is_valid_profile_stem(name))
}

fn saved_lines(name: &str, done: Result<String, String>) -> Option<Vec<String>> {
    let name = elide_middle(name, 24);
    match done {
        Ok(_) => Some(vec![format!("Saved '{name}' to disk")]),
        // It has no copy in RAM, so it is on the disk.
        Err(why) if why.starts_with("File not found") => None,
        Err(why) => {
            Some(vec![format!("'{name}' is not on disk"), why, "It goes at power-off.".into()])
        }
    }
}

fn run_cz_tunnel_cmd(args: &[&str]) -> Result<String, String> {
    let Some(tool) = flipper_ui::xdg::cz_bin("cz-tunnel") else {
        return Err("cz-tunnel is not installed.".into());
    };
    let mut cmd = if unsafe { libc::geteuid() } == 0 {
        let mut c = Command::new(tool);
        c.args(args);
        c
    } else {
        let mut c = Command::new("sudo");
        c.arg("-n").arg(tool).args(args);
        c
    };
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cz-tunnel: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.trim().strip_prefix("cz-tunnel: ").unwrap_or(err.trim());
        if !msg.is_empty() {
            Err(msg.lines().next().unwrap_or(msg).to_string())
        } else {
            let out_s = String::from_utf8_lossy(&out.stdout);
            Err(out_s.trim().lines().next().unwrap_or("Command failed").to_string())
        }
    }
}

/// Apply a newly picked `SceneChoice` from the `Scene` dropdown on a background thread.
pub fn pick_scene(target: SceneChoice) -> Option<TunnelJob> {
    ensure_synced();
    let (profile, ram_only) = {
        let available = profiles().unwrap_or_default();
        let chosen = selected_profile_for_dropdown(&available);
        let ram = draft().lock().map(|d| d.ram_only).unwrap_or(true);
        (chosen, ram)
    };
    match target.cli_name() {
        None => {
            set_pending_scene_note(Some("Stopping...".into()));
            Some(Box::new(move || {
                let res = run_cz_tunnel_cmd(&["down"]);
                set_pending_scene_note(None);
                match res {
                    Ok(_) => None,
                    Err(why) => Some(vec!["Tunnel Stop Failed".into(), why]),
                }
            }))
        }
        Some(cli_scene) => {
            set_pending_scene_note(Some(format!("{}...", target.label())));
            Some(Box::new(move || {
                let storage = if ram_only { "ephemeral" } else { "persistent" };
                let mut args = vec!["up", "--scene", cli_scene];
                if let Some(p) = profile.as_deref() {
                    args.push("--profile");
                    args.push(p);
                }
                args.extend_from_slice(&["--storage", storage]);
                let res = run_cz_tunnel_cmd(&args);
                set_pending_scene_note(None);
                match res {
                    Ok(_) => None,
                    Err(why) => Some(vec![format!("{} Failed", target.label()), why]),
                }
            }))
        }
    }
}

/// Apply a newly picked profile (`None` = `Auto`) from the `Profile` dropdown.
/// Returns `None` when the tunnel is currently OFF (instant 0 ms selection), or a background
/// job to switch the live tunnel when a scene is active.
pub fn pick_profile(profile: Option<String>) -> Option<TunnelJob> {
    ensure_synced();
    let ram_only = if let Ok(mut d) = draft().lock() {
        d.user_chose_auto = profile.is_none();
        d.profile = profile.clone();
        d.ram_only
    } else {
        true
    };
    let live = read_live_state();
    if !live.active {
        TUNNEL_DONE.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let active_scene =
        live.scene.as_deref().map(SceneChoice::from_cli).unwrap_or(SceneChoice::Shield);
    let cli_scene = active_scene.cli_name()?;
    set_pending_scene_note(Some("Switching...".into()));
    Some(Box::new(move || {
        let storage = if ram_only { "ephemeral" } else { "persistent" };
        let mut args = vec!["up", "--scene", cli_scene];
        if let Some(p) = profile.as_deref() {
            args.push("--profile");
            args.push(p);
        }
        args.extend_from_slice(&["--storage", storage]);
        let res = run_cz_tunnel_cmd(&args);
        set_pending_scene_note(None);
        match res {
            Ok(_) => None,
            Err(why) => Some(vec![format!("{} Failed", active_scene.label()), why]),
        }
    }))
}

/// Returns `Some(ram_only)` when activating `row` should open the live 30 FPS IMX219 QR viewfinder GUI.
pub fn qr_scan_ram_only(row: TunnelRow) -> Option<bool> {
    if row != TunnelRow::ScanQr {
        return None;
    }
    ensure_synced();
    let d = draft().lock().ok()?;
    Some(d.ram_only)
}

pub fn qr_modal_copy(ram_only: bool) -> super::qr_scanner::QrModalCopy {
    super::qr_scanner::QrModalCopy {
        tab: "Import Tunnel QR",
        prompt_title: "Scan VPN / Proxy QR",
        prompt_lines: [
            "WireGuard / SOCKS5".into(),
            "VLESS / SS / HTTP".into(),
            if ram_only { "Clears on power-off" } else { "Saved on microSD" }.into(),
        ],
        busy_title: "Importing QR..",
        busy_lines: [
            "Validating profile".into(),
            if ram_only { "RAM until power-off" } else { "Saved on microSD" }.into(),
        ],
        timeout_hint: "WireGuard / Proxy",
    }
}

pub fn open_qr_session(ram_only: bool) -> super::qr_scanner::QrScanSession {
    super::qr_scanner::QrScanSession::open(
        super::qr_scanner::QrFilter::TunnelOnly,
        25.0,
        qr_modal_copy(ram_only),
        move |payload| {
            import_qr_payload(&payload, ram_only).map(super::qr_scanner::Import::Message)
        },
    )
}

pub fn demo_qr_session() -> super::qr_scanner::QrScanSession {
    super::qr_scanner::QrScanSession::demo(qr_modal_copy(true))
}

/// Pipe a decoded QR payload into `cz-tunnel import --from stdin` and update the active UI draft.
pub fn import_qr_payload(payload: &str, ram_only: bool) -> Result<Vec<String>, String> {
    use std::io::Write;
    let Some(tool) = flipper_ui::xdg::cz_bin("cz-tunnel") else {
        return Err("cz-tunnel is not installed.".into());
    };
    let storage = if ram_only { "ephemeral" } else { "persistent" };
    let args = ["import", "--from", "stdin", "--storage", storage, "--json"];
    let mut cmd = if unsafe { libc::geteuid() } == 0 {
        let mut c = Command::new(tool);
        c.args(args);
        c
    } else {
        let mut c = Command::new("sudo");
        c.arg("-n").arg(tool).args(args);
        c
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cz-tunnel: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| format!("cz-tunnel: {e}"))?;
    if out.status.success() {
        let raw = String::from_utf8_lossy(&out.stdout);
        let name = json_field(&raw, "name").unwrap_or_else(|| "qr-import".into());
        let engine = json_field(&raw, "engine").unwrap_or_else(|| "vpn".into());
        if let Ok(mut d) = draft().lock() {
            d.profile = Some(name.clone());
            d.user_chose_auto = false;
        }
        note_imported_profile(&name);
        let where_note = if ram_only { "RAM, clears on power-off" } else { "Saved to disk" };
        Ok(vec![
            format!("Imported '{name}'"),
            format!("Engine: {engine} ({where_note})"),
            "Pick a Scene to connect.".into(),
        ])
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.trim().strip_prefix("cz-tunnel: ").unwrap_or(err.trim());
        Err(msg.lines().next().unwrap_or("Unsupported QR profile").to_string())
    }
}

/// Action handler for the `Tunnel / VPN` rows `VerifyExit` and `PortalGrace`.
pub fn activate_row(row: TunnelRow) -> Option<TunnelJob> {
    ensure_synced();
    match row {
        TunnelRow::VerifyExit => Some(Box::new(move || Some(run_verify_dialog()))),
        TunnelRow::PortalGrace => Some(Box::new(move || {
            let res = run_cz_tunnel_cmd(&["portal-grace", "--seconds", "120"]);
            TUNNEL_DONE.fetch_add(1, Ordering::Relaxed);
            match res {
                Ok(_) => Some(vec![
                    "Portal Grace: 120s".into(),
                    "Complete splash login now.".into(),
                    "Strict DNS re-locks on 204.".into(),
                ]),
                Err(why) => Some(vec!["Portal Grace".into(), why]),
            }
        })),
        TunnelRow::Scene | TunnelRow::Profile | TunnelRow::ScanQr | TunnelRow::Storage => None,
    }
}

pub fn run_verify_dialog() -> Vec<String> {
    let Some(tool) = flipper_ui::xdg::cz_bin("cz-tunnel") else {
        return vec!["Verify Exit".into(), "cz-tunnel is not installed.".into()];
    };
    let mut cmd = if unsafe { libc::geteuid() } == 0 {
        let mut c = Command::new(tool);
        c.args(["verify", "--json"]);
        c
    } else {
        let mut c = Command::new("sudo");
        c.arg("-n").arg(tool).args(["verify", "--json"]);
        c
    };
    match cmd.stdin(Stdio::null()).output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if stdout.trim_start().starts_with('{') {
                format_verify_lines(&stdout)
            } else {
                let err = String::from_utf8_lossy(&out.stderr);
                vec!["Verify Exit: FAIL".into(), err.trim().to_string()]
            }
        }
        Err(e) => vec!["Verify Exit".into(), format!("cz-tunnel: {e}")],
    }
}

pub fn format_verify_lines(raw_json: &str) -> Vec<String> {
    if !json_bool(raw_json, "active") {
        return vec!["Tunnel Inactive".into(), "Pick a Scene to connect first.".into()];
    }
    let ok = json_bool(raw_json, "ok");
    let ip = json_field(raw_json, "exit_ip").unwrap_or_else(|| "-".into());
    let ms = json_int(raw_json, "latency_ms");
    let dns = json_field(raw_json, "dns").unwrap_or_else(|| "UNKNOWN".into());
    let badge = json_field(raw_json, "badge").unwrap_or_default();
    let head = if ok {
        if badge.is_empty() {
            "Verify Exit: OK".into()
        } else {
            format!("Verify [{badge}]: OK")
        }
    } else {
        "Verify Exit: FAIL".into()
    };
    let ip_line = match ms {
        Some(lat) if ip != "-" => format!("IP: {ip} ({lat} ms)"),
        _ if ip != "-" => format!("IP: {ip}"),
        _ => json_field(raw_json, "detail").unwrap_or_else(|| "Exit probe timed out".into()),
    };
    vec![head, ip_line, format!("DNS: {dns}")]
}

// ── Net Sharing (`Network -> Uplink: Direct | Tunneled (<profile>)`) ────────

fn pending_uplink() -> &'static Mutex<Option<String>> {
    static PENDING: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(None))
}

fn share_uplink_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CZ_SHARE_UPLINK_FILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    let dir = std::env::var_os("CZ_SHARE_RUN_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/cz-share"));
    dir.join("uplink")
}

pub fn read_saved_share_uplink_in(uplink_file: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(uplink_file).ok()?;
    let val = raw.lines().next()?.trim();
    if val.is_empty() {
        return None;
    }
    if val == "direct" || is_valid_profile_stem(val) {
        Some(val.to_string())
    } else {
        None
    }
}

pub fn current_share_uplink_target() -> String {
    if let Some(target) = pending_uplink().lock().ok().and_then(|g| g.clone()) {
        return target;
    }
    let live = read_live_state();
    if live.active && live.scene.as_deref() == Some("travel-router") {
        return live
            .profile
            .or_else(|| read_saved_share_uplink_in(&share_uplink_path()).filter(|u| u != "direct"))
            .unwrap_or_else(|| "tunneled".into());
    }
    read_saved_share_uplink_in(&share_uplink_path()).unwrap_or_else(|| "direct".into())
}

pub fn share_uplink_plain() -> String {
    let target = current_share_uplink_target();
    if target == "direct" {
        "Direct".into()
    } else {
        format!("Tunneled ({})", elide_middle(&target, 16))
    }
}

pub fn share_uplink_status() -> String {
    if let Some(target) = pending_uplink().lock().ok().and_then(|g| g.clone()) {
        return if target == "direct" {
            "Direct...".into()
        } else {
            format!("Tunneled ({})...", elide_middle(&target, 14))
        };
    }
    if profiles().is_none() {
        return "Checking".into();
    }
    share_uplink_plain()
}

/// Apply a newly picked `Network -> Uplink` target (`"direct"` or profile name) asynchronously.
pub fn pick_share_uplink(target: String) -> TunnelJob {
    if let Ok(mut g) = pending_uplink().lock() {
        *g = Some(target.clone());
    }
    TUNNEL_DONE.fetch_add(1, Ordering::Relaxed);
    Box::new(move || {
        let Some(tool) = flipper_ui::xdg::cz_bin("cz-share") else {
            if let Ok(mut g) = pending_uplink().lock() {
                *g = None;
            }
            TUNNEL_DONE.fetch_add(1, Ordering::Relaxed);
            return Some(vec!["Uplink Switch Failed".into(), "cz-share is not installed.".into()]);
        };
        let mut cmd = if unsafe { libc::geteuid() } == 0 {
            let mut c = Command::new(tool);
            c.args(["set-uplink", &target]);
            c
        } else {
            let mut c = Command::new("sudo");
            c.arg("-n").arg(tool).args(["set-uplink", &target]);
            c
        };
        let res = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).output();
        if let Ok(mut g) = pending_uplink().lock() {
            *g = None;
        }
        TUNNEL_DONE.fetch_add(1, Ordering::Relaxed);
        match res {
            Ok(out) if out.status.success() => None,
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                let msg = err.trim().strip_prefix("cz-share: ").unwrap_or(err.trim());
                let line = if !msg.is_empty() {
                    msg.lines().next().unwrap_or(msg).to_string()
                } else {
                    "Failed to switch sharing uplink.".into()
                };
                Some(vec!["Uplink Switch Failed".into(), line])
            }
            Err(e) => Some(vec!["Uplink Switch Failed".into(), format!("cz-share: {e}")]),
        }
    })
}

/// `LOW_BATT_THRESHOLD_PCT` in `cz-tunnel`.
#[cfg(any(feature = "device", test))]
const HOOK_LOW_PERCENT: i64 = 20;
#[cfg(feature = "device")]
const HOOK_EVERY: Duration = Duration::from_secs(5);

/// For the `low_batt` hook scripts: `cz-tunnel` itself runs only when something calls it.
#[cfg(any(feature = "device", test))]
#[derive(Default)]
pub struct BatteryHook {
    /// The badge of the tunnel that was told about a low battery.
    told: Option<&'static str>,
    looked: Option<Instant>,
}

#[cfg(any(feature = "device", test))]
impl BatteryHook {
    /// Also true when the battery recovers, so that `cz-tunnel` arms the hook again.
    fn observe(&mut self, badge: &'static str, low: bool) -> bool {
        let now = (low && !badge.is_empty()).then_some(badge);
        let look = now != self.told && (now.is_some() || !low);
        self.told = now;
        look
    }
}

#[cfg(feature = "device")]
impl BatteryHook {
    pub fn poll(&mut self) {
        if self.looked.is_some_and(|at| at.elapsed() < HOOK_EVERY) {
            return;
        }
        self.looked = Some(Instant::now());
        let low = flipper_ui::battery::latest().is_some_and(|pack| {
            pack.get("status").is_some_and(|s| s == "Discharging")
                && pack
                    .get("capacity")
                    .and_then(|s| s.parse::<i64>().ok())
                    .is_some_and(|percent| percent <= HOOK_LOW_PERCENT)
        });
        let (badge, _) = flipper_ui::status::tunnel_badge();
        let has_hooks = || {
            std::fs::read_dir("/etc/cz-hooks/tunnel-event.d").is_ok_and(|mut f| f.next().is_some())
        };
        if !self.observe(badge, low) || !has_hooks() {
            return;
        }
        let Some(tool) = flipper_ui::xdg::cz_bin("cz-tunnel") else { return };
        let _ = std::thread::Builder::new().name("tunnel-battery".into()).spawn(move || {
            let _ = Command::new("sudo")
                .arg("-n")
                .arg(tool)
                .arg("_reconcile")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_profile_list_is_asked_for_again_only_while_watched() {
        let now = Instant::now();
        let mut held = ProfileHeld { names: None, at: None, running: false, changes: 0 };
        assert!(held.wants_query(false, now), "never asked");
        held.running = true;
        assert!(!held.wants_query(true, now), "one at a time");
        held.running = false;
        held.at = Some(now);
        assert!(!held.wants_query(true, now), "fresh");
        let later = now + PROFILE_FRESH;
        assert!(held.wants_query(true, later));
        assert!(!held.wants_query(false, later), "nobody looks at it");
        held.at = None;
        assert!(held.wants_query(false, later), "invalidated");
    }

    #[test]
    fn a_low_battery_is_reported_once_for_each_tunnel() {
        let mut hook = BatteryHook::default();
        assert!(!hook.observe("", true), "no tunnel");
        assert!(!hook.observe("VPN", false));
        assert!(hook.observe("VPN", true));
        assert!(!hook.observe("VPN", true), "once");
        assert!(hook.observe("SSH", true), "another tunnel");
        assert!(!hook.observe("", true), "off");
        assert!(hook.observe("VPN", true), "on again");
        assert!(hook.observe("VPN", false), "charging: arm it again");
        assert!(!hook.observe("VPN", false));
        assert!(hook.observe("VPN", true));
    }

    #[test]
    fn save_to_disk_stays_chosen_and_saves_the_profile_of_a_ram_session() {
        let live = parse_live_state(
            r#"{"active":true,"scene":"shield","profile":"hotel-wg","storage":"ephemeral"}"#,
        );
        let off = LiveState::default();
        assert!(is_ram_only(None, &live) && is_ram_only(None, &off));
        assert!(is_ram_only(Some("ram\n"), &live));
        assert!(!is_ram_only(Some("disk"), &live), "opening the menu again keeps the choice");
        assert!(!is_ram_only(Some("disk"), &off));
        let on_disk = LiveState { storage: Some("persistent".into()), ..live.clone() };
        assert!(!is_ram_only(None, &on_disk) && is_ram_only(Some("ram"), &on_disk));

        let other = || Some("other".to_string());
        assert_eq!(profile_to_save(false, &live, other()).as_deref(), Some("hotel-wg"));
        assert_eq!(profile_to_save(false, &off, other()).as_deref(), Some("other"));
        assert_eq!(profile_to_save(true, &live, other()), None);
        assert_eq!(profile_to_save(false, &off, None), None);
        assert_eq!(profile_to_save(false, &off, Some("../x".into())), None);

        assert_eq!(saved_lines("a", Ok("Imported".into())).unwrap(), ["Saved 'a' to disk"]);
        assert_eq!(saved_lines("a", Err("File not found: /run/x.json".into())), None);
        let lines = saved_lines("a", Err("a password is required".into())).unwrap();
        assert_eq!(lines[0], "'a' is not on disk");
        assert_eq!(lines[2], "It goes at power-off.");
    }

    #[test]
    fn scene_choices_use_uppercase_off_and_map_cli_names() {
        assert_eq!(SceneChoice::Off.label(), "OFF");
        assert_eq!(SceneChoice::Off.cli_name(), None);
        for (idx, choice) in SceneChoice::ALL.iter().copied().enumerate() {
            assert_eq!(choice.index(), idx);
            if let Some(cli) = choice.cli_name() {
                assert_eq!(SceneChoice::from_cli(cli), choice);
            }
        }
    }

    #[test]
    fn discovers_deduplicated_profiles_and_formats_verify_output() {
        let td = std::env::temp_dir().join(format!("cz-ui-tun-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        let eph = td.join("eph");
        let per = td.join("per");
        std::fs::create_dir_all(&eph).unwrap();
        std::fs::create_dir_all(&per).unwrap();
        std::fs::write(eph.join("hotel-wg.conf"), "[Interface]\n").unwrap();
        std::fs::write(eph.join("hotel-wg.json"), "{}\n").unwrap();
        std::fs::write(per.join("hk-vless.json"), "{}\n").unwrap();
        std::fs::write(per.join("../ignored.txt"), "x").ok();

        let found = discover_profiles_in(&eph, &per);
        assert_eq!(found, vec!["hk-vless".to_string(), "hotel-wg".to_string()]);

        let lines = format_verify_lines(
            "{\"ok\":true,\"active\":true,\"badge\":\"WG\",\"exit_ip\":\"203.0.113.9\",\"latency_ms\":38,\"dns\":\"OK\"}",
        );
        assert_eq!(lines, vec!["Verify [WG]: OK", "IP: 203.0.113.9 (38 ms)", "DNS: OK"]);
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn parses_privileged_list_profiles_json_and_persists_share_uplink_when_off() {
        let json = r#"[
          {"name": "eph-socks", "storage": "ephemeral", "scene": "shield", "engine": "hev", "upstream": "socks5h://1.2.3.4:1080"},
          {"name": "saved-wg", "storage": "persistent", "scene": "shield", "engine": "wg", "upstream": "wg://5.6.7.8:51820"},
          {"name": "../bad", "storage": "ephemeral", "scene": "shield", "engine": "wg", "upstream": ""}
        ]"#;
        assert_eq!(
            parse_list_profiles_json(json),
            vec!["eph-socks".to_string(), "saved-wg".to_string()]
        );

        let td = std::env::temp_dir().join(format!("cz-ui-uplink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let up_file = td.join("uplink");
        assert_eq!(read_saved_share_uplink_in(&up_file), None);

        std::fs::write(&up_file, "saved-wg\n").unwrap();
        assert_eq!(read_saved_share_uplink_in(&up_file).as_deref(), Some("saved-wg"));

        std::env::set_var("CZ_SHARE_UPLINK_FILE", &up_file);
        std::env::set_var("CZ_TUNNEL_RUN_DIR", td.join("inactive-run"));
        assert_eq!(current_share_uplink_target(), "saved-wg");
        assert_eq!(share_uplink_plain(), "Tunneled (saved-wg)");

        std::fs::write(&up_file, "direct\n").unwrap();
        assert_eq!(current_share_uplink_target(), "direct");
        assert_eq!(share_uplink_plain(), "Direct");

        std::env::remove_var("CZ_SHARE_UPLINK_FILE");
        std::env::remove_var("CZ_TUNNEL_RUN_DIR");
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn the_status_badge_is_drawn_from_whole_pixels() {
        use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
        use slint::ComponentHandle;

        let window = FlipperSlintPlatform::install();
        let screen = super::super::menus::build();
        screen.show().unwrap();
        for theme in flipper_ui::theme_choice::ThemeChoice::ALL {
            flipper_ui::apply_slint_palette!(
                screen.global::<flipper_ui::ui::FlipperTheme>(),
                theme.palette()
            );
            for tone in 1..=3 {
                let bar = screen.global::<flipper_ui::ui::PanelStatus>();
                bar.set_tunnel_badge("WG".into());
                bar.set_tunnel_tone(tone);
                window.request_redraw();
                slint::platform::update_timers_and_animations();
                let frame = render_frame(&window).unwrap();
                let at = |x: usize, y: usize| frame[y * usize::from(flipper_ui::PANEL_W) + x];
                let (ground, edge) = (at(0, 0), at(2, 6));
                assert_ne!(ground, edge);
                assert_eq!(
                    [at(2, 1), at(3, 1), at(2, 2)],
                    [ground, edge, edge],
                    "{theme:?} {tone}"
                );
                let seen: std::collections::BTreeSet<_> = (0..12)
                    .flat_map(|y| (0..30).map(move |x| (x, y)))
                    .map(|(x, y)| at(x, y))
                    .collect();
                assert!(seen.len() <= 3, "{theme:?} {tone}: smoothed edges, {seen:x?}");
            }
        }
    }
}
