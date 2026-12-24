//! Discovery, category mapping, and `14x14` icon caching for M5 CardputerZero apps.
//!
//! M5 CardputerZero apps (both factory-preinstalled and installed via
//! `M5CardputerZero-AppStore`) register freedesktop `.desktop` files in
//! `/usr/share/APPLaunch/applications/`, except `Calculator` which lives at
//! `/usr/share/APPLaunch/bin/M5CardputerZero-Calculator` without a `.desktop` file.
//!
//! Each discovered entry is sorted into the same unified top-level folders used by
//! built-in Kali and Flipper apps (`Media`, `Network`, `System`, `Tools`, `USB`,
//! `Wireless`, `Games`), using a 3-tier offline metadata lookup:
//! 1. Local M5 AppStore cache (`~/.local/share/cardputerzero-appstore/installed.json`
//!    and `~/.cache/cardputerzero-appstore/**/registry*.json`).
//! 2. Known preinstalled `.desktop` stems and `.desktop` `Categories=` tags.
//! 3. Owning Debian package `Section:` from `dpkg-query` (cached alongside file mtime).

use std::cell::OnceCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::UNIX_EPOCH;

use crate::app::{self, assign_app_ids, AppEntry, DebMeta, FbdevExec};

/// Root directory of the M5 APPLaunch installation on CardputerZero.
pub const APPLAUNCH_ROOT: &str = "/usr/share/APPLaunch";

/// Standalone LVGL M5 AppStore binary (`320x170` `/dev/fb_lcd`).
pub const APPSTORE_BIN: &str = "/usr/share/APPLaunch/bin/M5CardputerZero-AppStore";

const CALCULATOR_REL: &str = "bin/M5CardputerZero-Calculator";
const CALCULATOR_ICON_REL: &str = "share/images/calculator.png";
const STAMP_FILE: &str = "m5.stamp";
const CACHED_ICON: &str = "icon.png";
const ICON_SIDE: usize = 14;

/// Whether the standalone M5 AppStore binary is present on disk.
pub fn appstore_available() -> bool {
    Path::new(APPSTORE_BIN).is_file()
}

/// Discover all installed M5 apps from `/usr/share/APPLaunch`.
pub fn discover_system() -> Vec<AppEntry> {
    let root = Path::new(APPLAUNCH_ROOT);
    if !root.is_dir() {
        return Vec::new();
    }
    let store_cats = load_store_categories();
    discover_from(root, &store_cats)
}

/// Discover M5 apps under `applaunch_root` using `store_cats` for Tier-1 Store metadata.
pub fn discover_from(
    applaunch_root: &Path,
    store_cats: &HashMap<String, Vec<String>>,
) -> Vec<AppEntry> {
    let mut out = Vec::new();
    let apps_dir = applaunch_root.join("applications");
    let mut has_calculator = false;

    if let Ok(entries) = fs::read_dir(&apps_dir) {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|ext| ext == "desktop")
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| !n.starts_with('.') && !is_skipped_desktop(n))
            })
            .collect();
        paths.sort();

        let owners = Owners::of(&paths);
        for path in &paths {
            if let Some(entry) = read_desktop_entry(path, applaunch_root, &owners, store_cats) {
                if entry.key == "m5-calculator"
                    || entry
                        .fbdev
                        .as_ref()
                        .is_some_and(|fb| fb.prog.ends_with("M5CardputerZero-Calculator"))
                {
                    has_calculator = true;
                }
                out.push(entry);
            }
        }
    }

    // `applaunch` ships `M5CardputerZero-Calculator` without a `.desktop` file.
    let calc_bin = applaunch_root.join(CALCULATOR_REL);
    if !has_calculator && calc_bin.is_file() {
        if let Some(calc) = synthesize_calculator(&calc_bin, applaunch_root, store_cats) {
            out.push(calc);
        }
    }

    assign_app_ids(&mut out);
    out.sort_by(app::cmp_menu_order);
    out
}

fn is_skipped_desktop(file_name: &str) -> bool {
    matches!(
        file_name,
        "kali-czctl.desktop" | "kali-boot-stock.desktop" | "kali-cyberdeck-installer.desktop"
    )
}

/// Parsed `[Desktop Entry]` fields relevant to launching and categorising an M5 app.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DesktopSpec {
    pub name: String,
    pub exec: String,
    pub try_exec: String,
    pub icon: String,
    pub categories: Vec<String>,
    pub terminal: bool,
    pub no_display: bool,
    pub entry_type: String,
}

/// Parse the `[Desktop Entry]` section of a freedesktop `.desktop` file.
pub fn parse_desktop(src: &str) -> Option<DesktopSpec> {
    let mut spec = DesktopSpec::default();
    let mut in_entry = false;

    for raw in src.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line == "[Desktop Entry]" {
                in_entry = true;
                continue;
            } else if in_entry {
                break;
            } else {
                continue;
            }
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let key = k.trim();
        let val = v.trim();
        match key {
            "Type" => spec.entry_type = val.to_string(),
            "Name" if spec.name.is_empty() => spec.name = val.to_string(),
            "Exec" => spec.exec = val.to_string(),
            "TryExec" => spec.try_exec = val.to_string(),
            "Icon" => spec.icon = val.to_string(),
            "Terminal" => spec.terminal = val.eq_ignore_ascii_case("true"),
            "NoDisplay" | "Hidden" => {
                if val.eq_ignore_ascii_case("true") {
                    spec.no_display = true;
                }
            }
            "Categories" => {
                spec.categories = val
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            _ => {}
        }
    }

    if !in_entry || spec.no_display || spec.name.is_empty() || spec.exec.is_empty() {
        return None;
    }
    if !spec.entry_type.is_empty() && spec.entry_type != "Application" {
        return None;
    }
    Some(spec)
}

/// Split a `.desktop` `Exec=` line into `(program, args)`, stripping `%f`/`%u` field codes.
pub fn parse_exec_tokens(exec: &str) -> Option<(String, Vec<String>)> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut in_tok = false;
    let mut chars = exec.chars().peekable();

    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                in_tok = true;
            }
            '\\' => {
                in_tok = true;
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            c if c.is_whitespace() => {
                if in_tok {
                    tokens.push(std::mem::take(&mut cur));
                    in_tok = false;
                }
            }
            _ => {
                in_tok = true;
                cur.push(c);
            }
        }
    }
    if in_tok {
        tokens.push(cur);
    }

    let cleaned: Vec<String> = tokens
        .into_iter()
        .filter_map(|t| {
            // Drop standalone freedesktop field codes (%f, %F, %u, %U, %i, %c, %k, %d, %D, %n, %N, %v, %m).
            if t.len() == 2 && t.starts_with('%') && t.as_bytes()[1] != b'%' {
                None
            } else {
                Some(t.replace("%%", "%"))
            }
        })
        .collect();

    let mut iter = cleaned.into_iter();
    let prog = iter.next()?;
    if prog.is_empty() {
        return None;
    }
    Some((prog, iter.collect()))
}

fn executable_exists(bin: &str, applaunch_root: &Path) -> bool {
    let p = Path::new(bin);
    if p.is_absolute() {
        return p.is_file();
    }
    if bin.contains('/') {
        return applaunch_root.join(p).is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(bin).is_file()))
}

fn exec_target_exists(prog: &str, args: &[String], try_exec: &str, applaunch_root: &Path) -> bool {
    if !try_exec.is_empty() && !executable_exists(try_exec, applaunch_root) {
        return false;
    }
    if !executable_exists(prog, applaunch_root) {
        return false;
    }
    // When launched through `sudo -n -- /path/to/app` or `/usr/bin/env VAR=1 /path/to/app`,
    // verify the underlying target binary is actually installed too.
    if prog == "sudo" || prog.ends_with("/sudo") {
        let target = if let Some(pos) = args.iter().position(|a| a == "--") {
            args.get(pos + 1)
        } else {
            args.iter().find(|a| !a.starts_with('-'))
        };
        if let Some(t) = target {
            if !executable_exists(t, applaunch_root) {
                return false;
            }
        }
    } else if prog == "env" || prog.ends_with("/env") {
        if let Some(t) = args.iter().find(|a| !a.starts_with('-') && !a.contains('=')) {
            if !executable_exists(t, applaunch_root) {
                return false;
            }
        }
    }
    true
}

/// Whether `pkg` (or fallback `stem`) belongs to the preinstalled M5 base image.
pub fn is_shipped_m5_package(pkg: &str, stem: &str) -> bool {
    let p = pkg.trim().to_ascii_lowercase();
    if p.is_empty() {
        return is_known_preinstalled_stem(stem);
    }
    p == "applaunch"
        || p == "camera"
        || p == "cz-rpi-libcamera"
        || p.starts_with("m5cardputerzero-")
        || p.starts_with("kali-")
}

fn is_known_preinstalled_stem(stem: &str) -> bool {
    matches!(
        stem.to_ascii_lowercase().as_str(),
        "calculator"
            | "camera_app"
            | "compass"
            | "files"
            | "ir-chat"
            | "ir-remote"
            | "ir_remote"
            | "recorder"
            | "zclaw"
            | "cap-cc1101-nfc"
            | "cap-cc1101-subg-chat"
            | "cap-lora-1262"
            | "cap-lora-1262-gps"
    )
}

/// Map an M5 app into our unified top-level `Apps` folders (`Media`, `Network`,
/// `System`, `Tools`, `USB`, `Wireless`, `Games`).
pub fn resolve_category(
    pkg: &str,
    stem: &str,
    title: &str,
    desktop_cats: &[String],
    dpkg_section: &str,
    store_cats: &HashMap<String, Vec<String>>,
) -> &'static str {
    // Tier 1: M5 AppStore registry / installed metadata.
    for key in [pkg.to_ascii_lowercase(), stem.to_ascii_lowercase(), title.to_ascii_lowercase()] {
        if key.is_empty() {
            continue;
        }
        if let Some(cats) = store_cats.get(&key) {
            if let Some(mapped) = map_store_categories(cats) {
                return mapped;
            }
        }
    }

    // Tier 2a: Known preinstalled M5 stems.
    let s = stem.to_ascii_lowercase();
    match s.as_str() {
        "camera_app" | "camera" | "recorder" => return "Media",
        "files" => return "System",
        "calculator" | "compass" | "zclaw" => return "Tools",
        "ir-remote"
        | "ir_remote"
        | "ir-chat"
        | "cap-lora-1262"
        | "cap-lora-1262-gps"
        | "cap-cc1101-nfc"
        | "cap-cc1101-subg-chat" => return "Wireless",
        _ if s.starts_with("cap-") || s.starts_with("ir-") => return "Wireless",
        _ => {}
    }

    // Tier 2b: `.desktop` `Categories=` tags.
    for cat in desktop_cats {
        match cat.trim().to_ascii_lowercase().as_str() {
            "game" | "games" | "emulator" => return "Games",
            "audiovideo" | "audio" | "video" | "music" | "photography" | "recorder" | "player" => {
                return "Media";
            }
            "hamradio" | "telephony" | "wireless" | "radio" => return "Wireless",
            "network" | "security" | "webbrowser" | "remoteaccess" | "p2p" | "filetransfer" => {
                return "Network";
            }
            "usb" => return "USB",
            "system" | "settings" | "monitor" | "filemanager" | "filetools"
            | "terminalemulator" => return "System",
            _ => {}
        }
    }

    // Tier 3: Debian package `Section:` fallback.
    let sec = dpkg_section.trim().rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    match sec.as_str() {
        "games" => return "Games",
        "sound" | "video" => return "Media",
        "comm" | "hamradio" => return "Wireless",
        "net" | "web" | "mail" => return "Network",
        "admin" | "shells" | "kernel" => return "System",
        _ => {}
    }

    "Tools"
}

fn map_store_categories(cats: &[String]) -> Option<&'static str> {
    // Check specific functional categories ahead of broad secondary tags.
    for cat in cats {
        match cat.trim().to_ascii_lowercase().as_str() {
            "games" | "game" | "emulators" | "emulator" => return Some("Games"),
            "media" => return Some("Media"),
            "radio & comms" | "radio" | "wireless" => return Some("Wireless"),
            "security" | "network" => return Some("Network"),
            "usb" => return Some("USB"),
            _ => {}
        }
    }
    for cat in cats {
        match cat.trim().to_ascii_lowercase().as_str() {
            "system tools" | "system" => return Some("System"),
            "hardware & iot" | "ai" | "creative & office" | "development" | "education"
            | "lifestyle" | "other" | "tools" => return Some("Tools"),
            _ => {}
        }
    }
    None
}

#[derive(Debug, Clone, Default)]
struct CachedPkgMeta {
    desktop_size: u64,
    desktop_mtime: u128,
    icon_mtime: u128,
    pkg_name: String,
    installed_bytes: u64,
    shipped: bool,
    section: String,
}

impl CachedPkgMeta {
    fn read(dir: &Path) -> Option<Self> {
        let text = fs::read_to_string(dir.join(STAMP_FILE)).ok()?;
        let mut lines = text.lines();
        let header = lines.next()?;
        let mut fields = header.split('\t');
        Some(Self {
            desktop_size: fields.next()?.parse().ok()?,
            desktop_mtime: fields.next()?.parse().ok()?,
            icon_mtime: fields.next()?.parse().ok()?,
            installed_bytes: fields.next()?.parse().ok()?,
            shipped: fields.next()? == "1",
            pkg_name: lines.next().unwrap_or_default().to_string(),
            section: lines.next().unwrap_or_default().to_string(),
        })
    }

    fn write(&self, dir: &Path) {
        let _ = fs::create_dir_all(dir);
        let body = format!(
            "{}\t{}\t{}\t{}\t{}\n{}\n{}\n",
            self.desktop_size,
            self.desktop_mtime,
            self.icon_mtime,
            self.installed_bytes,
            if self.shipped { 1 } else { 0 },
            self.pkg_name,
            self.section
        );
        let _ = fs::write(dir.join(STAMP_FILE), body);
    }
}

fn mtime_nanos(meta: &fs::Metadata) -> u128 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos())
}

/// The Debian packages that own `paths`. One question for all files, because dpkg reads the file
/// list of every package for each question, and that takes 0.2 s on the device.
struct Owners<'a> {
    paths: &'a [PathBuf],
    found: OnceCell<HashMap<PathBuf, PkgInfo>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PkgInfo {
    name: String,
    section: String,
    installed_bytes: u64,
}

impl<'a> Owners<'a> {
    fn of(paths: &'a [PathBuf]) -> Self {
        Self { paths, found: OnceCell::new() }
    }

    /// Asks dpkg only when the first file without a stamp comes up.
    fn get(&self, path: &Path) -> PkgInfo {
        self.found
            .get_or_init(|| query_dpkg_owners(self.paths))
            .get(path)
            .cloned()
            .unwrap_or_default()
    }
}

fn dpkg_query<S: AsRef<OsStr>>(args: impl IntoIterator<Item = S>) -> String {
    // It also fails when only one of the files has no owner, so the status says nothing here.
    Command::new("dpkg-query")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
}

fn query_dpkg_owners(paths: &[PathBuf]) -> HashMap<PathBuf, PkgInfo> {
    let system: Vec<&OsStr> =
        paths.iter().filter(|p| p.starts_with("/usr/")).map(|p| p.as_os_str()).collect();
    if system.is_empty() {
        return HashMap::new();
    }
    let owners = parse_dpkg_owners(&dpkg_query([OsStr::new("-S")].into_iter().chain(system)));
    if owners.is_empty() {
        return HashMap::new();
    }
    let format = "-f=${Package}\t${Section}\t${Installed-Size}\n";
    let names = owners.values().map(String::as_str);
    let infos = parse_dpkg_infos(&dpkg_query(["-W", format].into_iter().chain(names)));
    owners
        .into_iter()
        .map(|(path, name)| {
            let info = infos.get(&name).cloned();
            (path, info.unwrap_or(PkgInfo { name, ..Default::default() }))
        })
        .collect()
}

/// `dpkg-query -S`: `package[:arch][, package...]: /path`.
fn parse_dpkg_owners(out: &str) -> HashMap<PathBuf, String> {
    let mut owners = HashMap::new();
    for line in out.lines().filter(|l| !l.starts_with("diversion by ")) {
        let Some((packages, path)) = line.split_once(": ") else { continue };
        let name = packages.split([',', ':']).next().unwrap_or_default().trim();
        if !name.is_empty() {
            owners.entry(PathBuf::from(path)).or_insert_with(|| name.to_string());
        }
    }
    owners
}

/// `dpkg-query -W` with name, section and size in KiB, by name.
fn parse_dpkg_infos(out: &str) -> HashMap<String, PkgInfo> {
    out.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t').map(str::trim);
            let name = fields.next().filter(|n| !n.is_empty())?.to_string();
            let section = fields.next().unwrap_or_default().to_string();
            let kib: u64 = fields.next().and_then(|k| k.parse().ok()).unwrap_or(0);
            let info = PkgInfo { name, section, installed_bytes: kib.saturating_mul(1024) };
            Some((info.name.clone(), info))
        })
        .collect()
}

fn read_desktop_entry(
    path: &Path,
    applaunch_root: &Path,
    owners: &Owners,
    store_cats: &HashMap<String, Vec<String>>,
) -> Option<AppEntry> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let src = fs::read_to_string(path).ok()?;
    let spec = parse_desktop(&src)?;
    let (mut prog, mut args) = parse_exec_tokens(&spec.exec)?;
    if !exec_target_exists(&prog, &args, &spec.try_exec, applaunch_root) {
        return None;
    }
    if !Path::new(&prog).is_absolute() && prog.contains('/') {
        prog = applaunch_root.join(&prog).to_string_lossy().into_owned();
    }
    for arg in &mut args {
        if !Path::new(arg).is_absolute() && arg.starts_with("bin/") {
            let candidate = applaunch_root.join(&arg);
            if candidate.is_file() {
                *arg = candidate.to_string_lossy().into_owned();
            }
        }
    }

    let stem = path.file_stem()?.to_string_lossy().to_string();
    let key = format!("m5-{stem}");
    let cache = crate::bundle::cache_dir(&key);

    let icon_src = resolve_icon_source(&spec.icon, applaunch_root);
    let icon_mtime = icon_src
        .as_deref()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| mtime_nanos(&m))
        .unwrap_or(0);
    let d_size = meta.len();
    let d_mtime = mtime_nanos(&meta);

    let cached = CachedPkgMeta::read(&cache).filter(|c| {
        c.desktop_size == d_size && c.desktop_mtime == d_mtime && c.icon_mtime == icon_mtime
    });

    let pkg_meta = match cached {
        // By today's rule, not the one of the version that kept it.
        Some(c) => CachedPkgMeta { shipped: is_shipped_m5_package(&c.pkg_name, &stem), ..c },
        None => {
            let PkgInfo { name: pkg_name, section, installed_bytes } = owners.get(path);
            let shipped = is_shipped_m5_package(&pkg_name, &stem);
            let built = CachedPkgMeta {
                desktop_size: d_size,
                desktop_mtime: d_mtime,
                icon_mtime,
                pkg_name,
                installed_bytes,
                shipped,
                section,
            };
            built.write(&cache);
            if let Some(src_icon) = &icon_src {
                let _ = write_cached_icon_14(src_icon, &cache.join(CACHED_ICON));
            }
            built
        }
    };

    // Ensure cached icon exists if source icon exists (in case cache icon was deleted).
    let has_icon = if cache.join(CACHED_ICON).is_file() {
        true
    } else if let Some(src_icon) = &icon_src {
        let _ = fs::create_dir_all(&cache);
        write_cached_icon_14(src_icon, &cache.join(CACHED_ICON)).is_some()
    } else {
        false
    };

    let category = resolve_category(
        &pkg_meta.pkg_name,
        &stem,
        &spec.name,
        &spec.categories,
        &pkg_meta.section,
        store_cats,
    );

    let work_dir = applaunch_root.is_dir().then(|| applaunch_root.to_path_buf());
    Some(AppEntry {
        name: display_name_override(&stem, &spec.name),
        dir: cache,
        bundle: path.to_path_buf(),
        key,
        group: vec![category.to_string()],
        icon: if has_icon { CACHED_ICON.to_string() } else { String::new() },
        wayland: spec.exec,
        fbdev: Some(FbdevExec { prog, args, terminal: spec.terminal, work_dir }),
        deb_pkg: Some(DebMeta {
            name: pkg_meta.pkg_name,
            installed_bytes: pkg_meta.installed_bytes,
            shipped: pkg_meta.shipped,
        }),
        ..Default::default()
    })
}

fn display_name_override(stem: &str, declared: &str) -> String {
    match (stem, declared) {
        ("recorder", "Rec") => "Recorder".to_string(),
        _ => declared.to_string(),
    }
}

fn synthesize_calculator(
    calc_bin: &Path,
    applaunch_root: &Path,
    store_cats: &HashMap<String, Vec<String>>,
) -> Option<AppEntry> {
    let meta = fs::metadata(calc_bin).ok()?;
    let key = "m5-calculator".to_string();
    let cache = crate::bundle::cache_dir(&key);
    let icon_src = resolve_icon_source(CALCULATOR_ICON_REL, applaunch_root);
    let icon_mtime = icon_src
        .as_deref()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| mtime_nanos(&m))
        .unwrap_or(0);
    let b_size = meta.len();
    let b_mtime = mtime_nanos(&meta);

    let cached = CachedPkgMeta::read(&cache).filter(|c| {
        c.desktop_size == b_size && c.desktop_mtime == b_mtime && c.icon_mtime == icon_mtime
    });
    let pkg_meta = match cached {
        Some(c) => c,
        None => {
            let built = CachedPkgMeta {
                desktop_size: b_size,
                desktop_mtime: b_mtime,
                icon_mtime,
                pkg_name: "applaunch".to_string(),
                installed_bytes: meta.len(),
                shipped: true,
                section: "utils".to_string(),
            };
            built.write(&cache);
            if let Some(src_icon) = &icon_src {
                let _ = write_cached_icon_14(src_icon, &cache.join(CACHED_ICON));
            }
            built
        }
    };

    let has_icon = if cache.join(CACHED_ICON).is_file() {
        true
    } else if let Some(src_icon) = &icon_src {
        let _ = fs::create_dir_all(&cache);
        write_cached_icon_14(src_icon, &cache.join(CACHED_ICON)).is_some()
    } else {
        false
    };

    let category = resolve_category(
        &pkg_meta.pkg_name,
        "calculator",
        "Calculator",
        &[],
        &pkg_meta.section,
        store_cats,
    );
    let prog = calc_bin.to_string_lossy().into_owned();
    Some(AppEntry {
        name: "Calculator".to_string(),
        dir: cache,
        bundle: calc_bin.to_path_buf(),
        key,
        group: vec![category.to_string()],
        icon: if has_icon { CACHED_ICON.to_string() } else { String::new() },
        wayland: prog.clone(),
        fbdev: Some(FbdevExec {
            prog,
            args: Vec::new(),
            terminal: false,
            work_dir: Some(applaunch_root.to_path_buf()),
        }),
        deb_pkg: Some(DebMeta {
            name: pkg_meta.pkg_name,
            installed_bytes: pkg_meta.installed_bytes,
            shipped: true,
        }),
        ..Default::default()
    })
}

fn resolve_icon_source(icon: &str, applaunch_root: &Path) -> Option<PathBuf> {
    let trimmed = icon.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let mut candidates = vec![
        applaunch_root.join(trimmed),
        applaunch_root.join("share/images").join(trimmed),
        PathBuf::from("/usr/share/pixmaps").join(trimmed),
    ];
    if !trimmed.ends_with(".png") {
        let with_ext = format!("{trimmed}.png");
        candidates.push(applaunch_root.join("share/images").join(&with_ext));
        candidates.push(PathBuf::from("/usr/share/pixmaps").join(&with_ext));
        for sz in ["128x128", "64x64", "48x48"] {
            candidates.push(
                PathBuf::from("/usr/share/icons/hicolor").join(sz).join("apps").join(&with_ext),
            );
        }
    }
    candidates.into_iter().find(|c| c.is_file())
}

/// Decode an M5 PNG icon (`59x59`..`128x128` RGBA/RGB/Gray) and write a crisp `14x14`
/// silhouette RGBA PNG suitable for Slint's `colorize: root.content` row renderer.
pub fn write_cached_icon_14(src: &Path, dst: &Path) -> Option<()> {
    let file = fs::File::open(src).ok()?;
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let w = info.width as usize;
    let h = info.height as usize;
    if w == 0 || h == 0 {
        return None;
    }
    let raw = &buf[..info.buffer_size()];

    // Already a 14px-wide icon or animated strip: copy as-is.
    if w == ICON_SIDE && h >= ICON_SIDE && h.is_multiple_of(ICON_SIDE) {
        if let Some(parent) = dst.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::copy(src, dst).ok()?;
        return Some(());
    }

    let rgba: Vec<[u8; 4]> = match info.color_type {
        png::ColorType::Rgba => raw.as_chunks::<4>().0.to_vec(),
        png::ColorType::Rgb => {
            raw.as_chunks::<3>().0.iter().map(|&[r, g, b]| [r, g, b, 255]).collect()
        }
        png::ColorType::GrayscaleAlpha => {
            raw.as_chunks::<2>().0.iter().map(|&[g, a]| [g, g, g, a]).collect()
        }
        png::ColorType::Grayscale => raw.iter().map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    if rgba.len() != w * h {
        return None;
    }

    let out_rgba = downsample_rgba_to_14(&rgba, w, h);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).ok()?;
    }
    let out_file = fs::File::create(dst).ok()?;
    let mut encoder = png::Encoder::new(out_file, ICON_SIDE as u32, ICON_SIDE as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&out_rgba).ok()?;
    Some(())
}

fn luma(px: [u8; 4]) -> u16 {
    ((299u32 * u32::from(px[0]) + 587u32 * u32::from(px[1]) + 114u32 * u32::from(px[2])) / 1000)
        as u16
}

fn downsample_rgba_to_14(rgba: &[[u8; 4]], w: usize, h: usize) -> Vec<u8> {
    let total = w * h;
    let transparent_count = rgba.iter().filter(|p| p[3] < 64).count();
    let mostly_opaque = transparent_count * 100 < total * 15;

    let mut mask = vec![0u16; total];
    if mostly_opaque {
        // Opaque square icon: turn contrast against the border background into alpha.
        let mut border_sum = 0u64;
        let mut border_cnt = 0u64;
        for x in 0..w {
            border_sum += u64::from(luma(rgba[x])) + u64::from(luma(rgba[(h - 1) * w + x]));
            border_cnt += 2;
        }
        for y in 0..h {
            border_sum += u64::from(luma(rgba[y * w])) + u64::from(luma(rgba[y * w + (w - 1)]));
            border_cnt += 2;
        }
        let bg = (border_sum / border_cnt.max(1)) as u16;
        for (i, &px) in rgba.iter().enumerate() {
            let diff = luma(px).abs_diff(bg);
            mask[i] = (diff.saturating_mul(2)).min(255) * u16::from(px[3]) / 255;
        }
    } else {
        // Transparent silhouette icon: punch out high-contrast interior features
        // (camera lens, compass needle, chat dots) on filled badges so `colorize`
        // does not flatten them into solid blocks.
        let mut fg_lumas: Vec<u16> =
            rgba.iter().filter(|p| p[3] >= 128).map(|&p| luma(p)).collect();
        fg_lumas.sort_unstable();
        let solid_badge = fg_lumas.len() * 100 >= total * 30
            && fg_lumas
                .first()
                .zip(fg_lumas.last())
                .is_some_and(|(&lo, &hi)| hi.saturating_sub(lo) >= 150);
        let med = fg_lumas.get(fg_lumas.len() / 2).copied().unwrap_or(128);

        for (i, &px) in rgba.iter().enumerate() {
            let a = u16::from(px[3]);
            if a < 32 {
                mask[i] = 0;
            } else if solid_badge && luma(px).abs_diff(med) >= 90 {
                mask[i] = a / 6;
            } else {
                mask[i] = a;
            }
        }
    }

    // Crop tightly to the active silhouette bounding box and center in a square.
    let mut x0 = w;
    let mut x1 = 0usize;
    let mut y0 = h;
    let mut y1 = 0usize;
    for y in 0..h {
        for x in 0..w {
            if mask[y * w + x] > 24 {
                x0 = x0.min(x);
                x1 = x1.max(x + 1);
                y0 = y0.min(y);
                y1 = y1.max(y + 1);
            }
        }
    }

    let mut out = vec![0u8; ICON_SIDE * ICON_SIDE * 4];
    if x0 >= x1 || y0 >= y1 {
        return out;
    }

    let bw = x1 - x0;
    let bh = y1 - y0;
    let side = bw.max(bh).max(1);
    let ox = x0 as isize - ((side - bw) / 2) as isize;
    let oy = y0 as isize - ((side - bh) / 2) as isize;

    for ty in 0..ICON_SIDE {
        let sy0 = oy + ((ty * side) / ICON_SIDE) as isize;
        let sy1 = (oy + (((ty + 1) * side) / ICON_SIDE) as isize).max(sy0 + 1);
        for tx in 0..ICON_SIDE {
            let sx0 = ox + ((tx * side) / ICON_SIDE) as isize;
            let sx1 = (ox + (((tx + 1) * side) / ICON_SIDE) as isize).max(sx0 + 1);
            let mut sum = 0u32;
            let mut cnt = 0u32;
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    cnt += 1;
                    if sx >= 0 && sy >= 0 && (sx as usize) < w && (sy as usize) < h {
                        sum += u32::from(mask[sy as usize * w + sx as usize]);
                    }
                }
            }
            let avg = sum / cnt.max(1);
            let alpha = if avg >= 95 {
                255u8
            } else if avg >= 46 {
                160u8
            } else {
                0u8
            };
            let idx = (ty * ICON_SIDE + tx) * 4;
            out[idx] = 255;
            out[idx + 1] = 255;
            out[idx + 2] = 255;
            out[idx + 3] = alpha;
        }
    }
    out
}

// ── Local M5 AppStore JSON Cache Reader (dependency-free) ─────────────────────

const MAX_STORE_JSON_BYTES: u64 = 4 * 1024 * 1024;

/// Where the App Deck page keeps the categories of the store apps that it installed.
pub fn web_categories() -> PathBuf {
    app::xdg_home("XDG_CACHE_HOME", ".cache").join("flipctl/m5-store/categories.json")
}

/// Load package/slug/title -> categories from M5 AppStore's local cache files if present.
pub fn load_store_categories() -> HashMap<String, Vec<String>> {
    let mut out = HashMap::new();
    let mut files = Vec::new();

    let installed = app::xdg_home("XDG_DATA_HOME", ".local/share")
        .join("cardputerzero-appstore/installed.json");
    if installed.is_file() {
        files.push(installed);
    }
    files.push(web_categories());

    let cache_root = app::xdg_home("XDG_CACHE_HOME", ".cache").join("cardputerzero-appstore");
    collect_json_files(&cache_root, 2, &mut files);

    for path in files {
        let Ok(meta) = fs::metadata(&path) else { continue };
        if meta.len() > MAX_STORE_JSON_BYTES {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&path) {
            parse_store_registry_json(&text, &mut out);
        }
    }
    out
}

fn collect_json_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().is_some_and(|e| e == "json") {
            out.push(path);
        } else if depth > 0 && path.is_dir() {
            collect_json_files(&path, depth - 1, out);
        }
    }
}

/// Extract `(package | share_code | id | title) -> categories` from M5 AppStore
/// `registry.json` or `installed.json` without requiring `serde_json`.
pub fn parse_store_registry_json(src: &str, out: &mut HashMap<String, Vec<String>>) {
    // Walk brace-balanced objects; any object containing `"categories"` is indexed
    // by its `"package"`, `"package_name"`, `"share_code"`, `"id"`, and `"title"`.
    let bytes = src.as_bytes();
    let mut stack: Vec<usize> = Vec::new();
    let mut in_str = false;
    let mut esc = false;

    for (i, &b) in bytes.iter().enumerate() {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => stack.push(i),
            b'}' => {
                if let Some(start) = stack.pop() {
                    // Depth 1 or 2 objects inside `{"apps":[ {...} ]}` or `[ {...} ]`
                    if stack.len() <= 2 {
                        let slice = &src[start..=i];
                        index_store_object(slice, out);
                    }
                }
            }
            _ => {}
        }
    }
}

fn index_store_object(obj: &str, out: &mut HashMap<String, Vec<String>>) {
    let cats = json_string_array(obj, "categories")
        .unwrap_or_else(|| json_string_field(obj, "category").into_iter().collect());
    if cats.is_empty() {
        return;
    }
    for key_field in ["package", "package_name", "share_code", "id", "title"] {
        if let Some(val) = json_string_field(obj, key_field) {
            let trimmed = val.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                out.insert(trimmed, cats.clone());
            }
        }
    }
}

fn json_string_field(obj: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let mut search_from = 0usize;
    while let Some(rel) = obj[search_from..].find(&pat) {
        let after_key = search_from + rel + pat.len();
        let rest = obj[after_key..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            let val_start = after_colon.trim_start();
            if let Some(parsed) = parse_json_str_literal(val_start) {
                return Some(parsed.0);
            }
        }
        search_from = after_key;
    }
    None
}

fn json_string_array(obj: &str, key: &str) -> Option<Vec<String>> {
    let pat = format!("\"{key}\"");
    let at = obj.find(&pat)? + pat.len();
    let rest = obj[at..].trim_start().strip_prefix(':')?.trim_start();
    let body = rest.strip_prefix('[')?;
    let mut items = Vec::new();
    let mut cur = body;
    loop {
        cur = cur.trim_start();
        if cur.starts_with(']') || cur.is_empty() {
            break;
        }
        if let Some((s, rem)) = parse_json_str_literal(cur) {
            if !s.is_empty() {
                items.push(s);
            }
            cur = rem.trim_start();
            cur = cur.strip_prefix(',').unwrap_or(cur);
        } else {
            break;
        }
    }
    (!items.is_empty()).then_some(items)
}

fn parse_json_str_literal(s: &str) -> Option<(String, &str)> {
    let rest = s.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &rest[i + 1..])),
            '\\' => {
                let (_, esc) = chars.next()?;
                match esc {
                    '"' | '\\' | '/' => out.push(esc),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_parser_reads_main_entry_and_ignores_actions_and_hidden() {
        let camera = "\
[Desktop Entry]
Type=Application
Name=Camera
Exec=/usr/bin/camera_app %u
Icon=share/images/camera1.png
Terminal=false
Categories=Utility;Photography;

[Desktop Action Extra]
Name=WrongName
Exec=/bin/false
";
        let spec = parse_desktop(camera).expect("valid desktop");
        assert_eq!(spec.name, "Camera");
        assert_eq!(spec.icon, "share/images/camera1.png");
        assert_eq!(spec.categories, vec!["Utility", "Photography"]);
        assert!(!spec.terminal);
        assert_eq!(parse_exec_tokens(&spec.exec), Some(("/usr/bin/camera_app".into(), Vec::new())));

        let sudo_cap = "Exec=/usr/bin/sudo -n -- \"/usr/share/APPLaunch/bin/Cap App\" %F";
        let (_, val) = sudo_cap.split_once('=').unwrap();
        assert_eq!(
            parse_exec_tokens(val),
            Some((
                "/usr/bin/sudo".into(),
                vec!["-n".into(), "--".into(), "/usr/share/APPLaunch/bin/Cap App".into()]
            ))
        );

        let hidden = "[Desktop Entry]\nName=Secret\nExec=/bin/true\nNoDisplay=true\n";
        assert!(parse_desktop(hidden).is_none());
    }

    #[test]
    fn three_tier_category_resolution_sorts_m5_apps_cleanly() {
        let mut store = HashMap::new();
        let sample_registry = r#"{
          "schema_version": 2,
          "apps": [
            {
              "share_code": "2048",
              "title": "2048",
              "categories": ["Games"],
              "download": { "package": "cz-2048-game" }
            },
            {
              "share_code": "aprszero",
              "title": "APRS Zero",
              "categories": ["Radio & Comms"],
              "download": { "package": "aprszero" }
            },
            {
              "share_code": "netaudit",
              "title": "Net Audit",
              "categories": ["Security"],
              "download": { "package": "netaudit" }
            }
          ]
        }"#;
        parse_store_registry_json(sample_registry, &mut store);

        // Tier 1: Store registry categories
        assert_eq!(resolve_category("cz-2048-game", "2048", "2048", &[], "", &store), "Games");
        assert_eq!(
            resolve_category("aprszero", "aprszero", "APRS Zero", &[], "", &store),
            "Wireless"
        );
        assert_eq!(
            resolve_category("netaudit", "netaudit", "Net Audit", &[], "", &store),
            "Network"
        );

        // Tier 2: Preinstalled M5 stems & .desktop Categories
        let empty = HashMap::new();
        assert_eq!(resolve_category("camera", "camera_app", "Camera", &[], "", &empty), "Media");
        assert_eq!(
            resolve_category("m5cardputerzero-recorder", "recorder", "Rec", &[], "", &empty),
            "Media"
        );
        assert_eq!(
            resolve_category("m5cardputerzero-files", "files", "Files", &[], "", &empty),
            "System"
        );
        assert_eq!(
            resolve_category("m5cardputerzero-compass", "compass", "Compass", &[], "", &empty),
            "Tools"
        );
        assert_eq!(
            resolve_category("applaunch", "calculator", "Calculator", &[], "", &empty),
            "Tools"
        );
        assert_eq!(
            resolve_category(
                "m5cardputerzero-cap-cc1101-nfc",
                "cap-cc1101-nfc",
                "NFC",
                &[],
                "",
                &empty
            ),
            "Wireless"
        );
        assert_eq!(
            resolve_category("custom-emu", "emu", "Emu", &["Game".into()], "", &empty),
            "Games"
        );

        // Tier 3: Debian dpkg Section fallback
        assert_eq!(
            resolve_category("rogue", "rogue", "Rogue", &[], "universe/games", &empty),
            "Games"
        );
        assert_eq!(
            resolve_category("minicom", "minicom", "Minicom", &[], "comm", &empty),
            "Wireless"
        );
        assert_eq!(resolve_category("htop", "htop", "Htop", &[], "admin", &empty), "System");
    }

    #[test]
    fn shipped_detection_protects_base_packages_and_allows_store_packages() {
        assert!(is_shipped_m5_package("applaunch", "zclaw"));
        assert!(is_shipped_m5_package("camera", "camera_app"));
        assert!(is_shipped_m5_package("m5cardputerzero-ir-remote", "ir-remote"));
        assert!(!is_shipped_m5_package("2048", "2048"));
        assert!(!is_shipped_m5_package("asciicam", "asciicam"));
        assert!(!is_shipped_m5_package("aprszero", "aprszero"));
        // Ours has this name, and so have a dozen apps in the store.
        assert!(is_shipped_m5_package("cz-rpi-libcamera", ""));
        assert!(!is_shipped_m5_package("cz-audiobook", "cz-audiobook"));
    }

    #[test]
    fn preserves_authentic_m5_cap_display_names() {
        assert_eq!(display_name_override("recorder", "Rec"), "Recorder");
        assert_eq!(display_name_override("cap-cc1101-nfc", "NFC"), "NFC");
        assert_eq!(display_name_override("cap-cc1101-subg-chat", "SubG Chat"), "SubG Chat");
        assert_eq!(display_name_override("cap-lora-1262", "LoRa"), "LoRa");
        assert_eq!(display_name_override("cap-lora-1262-gps", "GPS"), "GPS");
        assert_eq!(display_name_override("compass", "Compass"), "Compass");
    }

    #[test]
    fn dpkg_answers_for_many_files_go_to_the_right_app() {
        let owners = parse_dpkg_owners(
            "diversion by dash from: /usr/share/a.desktop\n\
             camera: /usr/share/a.desktop\n\
             game:arm64, game-data: /usr/share/b: c.desktop\n\
             not an answer\n",
        );
        assert_eq!(owners.len(), 2, "{owners:?}");
        assert_eq!(owners[Path::new("/usr/share/a.desktop")], "camera");
        assert_eq!(owners[Path::new("/usr/share/b: c.desktop")], "game");

        let infos = parse_dpkg_infos("camera\tvideo\t12\ngame\t\t\n");
        let info = |name: &str, section: &str, installed_bytes| PkgInfo {
            name: name.into(),
            section: section.into(),
            installed_bytes,
        };
        assert_eq!(infos["camera"], info("camera", "video", 12 * 1024));
        assert_eq!(infos["game"], info("game", "", 0));
    }

    #[test]
    fn discover_from_finds_desktop_apps_synthesizes_calculator_and_downsamples_icons() {
        let tmp = std::env::temp_dir().join(format!("flipper-ui-m5-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("applications")).unwrap();
        fs::create_dir_all(tmp.join("bin")).unwrap();
        fs::create_dir_all(tmp.join("share/images")).unwrap();

        // Create fake binaries
        let calc = tmp.join("bin/M5CardputerZero-Calculator");
        let game = tmp.join("bin/2048-bin");
        fs::write(&calc, b"#!/bin/sh\n").unwrap();
        fs::write(&game, b"#!/bin/sh\n").unwrap();

        // Write a 32x32 PNG icon with a bright cross on transparent ground
        let icon_path = tmp.join("share/images/calculator.png");
        {
            let mut px = vec![0u8; 32 * 32 * 4];
            for y in 4..28 {
                for x in 4..28 {
                    if (13..19).contains(&x) || (13..19).contains(&y) {
                        let i = (y * 32 + x) * 4;
                        px[i] = 200;
                        px[i + 1] = 200;
                        px[i + 2] = 200;
                        px[i + 3] = 255;
                    }
                }
            }
            let f = fs::File::create(&icon_path).unwrap();
            let mut enc = png::Encoder::new(f, 32, 32);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&px).unwrap();
        }

        // Internal shim (must be skipped) + Store game (.desktop)
        fs::write(
            tmp.join("applications/kali-czctl.desktop"),
            "[Desktop Entry]\nName=Return\nExec=/bin/true\n",
        )
        .unwrap();
        fs::write(
            tmp.join("applications/2048.desktop"),
            format!(
                "[Desktop Entry]\nName=2048\nExec={}\nIcon=share/images/calculator.png\n",
                game.display()
            ),
        )
        .unwrap();

        let mut store = HashMap::new();
        store.insert("2048".into(), vec!["Games".into()]);

        let found = discover_from(&tmp, &store);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].name, "2048");
        assert_eq!(found[0].group, vec!["Games"]);
        assert_eq!(found[0].tag(), "m5");
        assert!(!found[0].shipped(), "user-installed M5 Store app is removable");

        assert_eq!(found[1].name, "Calculator");
        assert_eq!(found[1].group, vec!["Tools"]);
        assert_eq!(found[1].tag(), "m5");
        assert!(found[1].shipped(), "synthesized Calculator is part of the image");

        let cached_icon = found[1].icon_path().expect("cached 14x14 icon");
        let dec = png::Decoder::new(BufReader::new(fs::File::open(&cached_icon).unwrap()));
        let info = dec.read_info().unwrap().info().clone();
        assert_eq!((info.width, info.height), (14, 14));

        let _ = fs::remove_dir_all(&tmp);
    }
}
