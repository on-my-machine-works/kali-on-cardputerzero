//! Running user applications.
//!
//! An app is an AppImage in the user's `Apps` folder with an `app.toml` at its root
//! (`bundle` reads them). It draws its own screen: flipctl runs a compositor, gives
//! the app an output of its own and reads its frames, and nothing describes a screen
//! to flipctl or asks it to lay one out. What an app takes from us is the look,
//! through the widget library in crates/flipctl-app, and that is a dependency of the
//! app rather than a protocol between us.
//!
//! The manifest names what the app needs installed and how it wants to be shown. It
//! is read by scanning the file, never by running anything: a bundle is whatever a
//! person dropped into the folder, and the list has to open before its packages
//! exist. Scanning also means the list is available without starting anything.
//!
//! What used to be here was a protocol: an app wrote scenes as JSON lines and
//! flipctl laid them out as rows, cards, logs or a blitted canvas. It is gone, with
//! the screens that drew it. An app that wants those widgets links them.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::key::FlipperKey;

/// The manifest, at the root of a bundle.
pub const MANIFEST: &str = "app.toml";

/// Which edge of the panel is the app's own top.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum Rotate {
    /// Landscape, like the panel and like flipctl.
    #[default]
    None,
    /// Portrait, read with the device turned so the panel's left edge is up.
    Left,
    /// Portrait the other way, the panel's right edge up.
    Right,
}

impl Rotate {
    /// A key as the app sees it, given the way the panel is turned.
    pub fn turn_key(self, key: FlipperKey) -> FlipperKey {
        match (self, key) {
            (Self::Left, FlipperKey::Up) => FlipperKey::Right,
            (Self::Left, FlipperKey::Right) => FlipperKey::Down,
            (Self::Left, FlipperKey::Down) => FlipperKey::Left,
            (Self::Left, FlipperKey::Left) => FlipperKey::Up,
            (Self::Right, FlipperKey::Up) => FlipperKey::Left,
            (Self::Right, FlipperKey::Left) => FlipperKey::Down,
            (Self::Right, FlipperKey::Down) => FlipperKey::Right,
            (Self::Right, FlipperKey::Right) => FlipperKey::Up,
            _ => key,
        }
    }
}

/// Direct `/dev/fb_lcd` launch specification for native M5 CardputerZero apps.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct FbdevExec {
    /// Executable path (e.g. `/usr/bin/camera_app` or `/usr/bin/sudo`).
    pub prog: String,
    /// Command-line arguments (stripped of freedesktop `%u`/`%f` field codes).
    pub args: Vec<String>,
    /// Whether `.desktop` requested `Terminal=true` (wrapped in `cz-flipper-term`).
    pub terminal: bool,
    /// Optional working directory override.
    pub work_dir: Option<PathBuf>,
}

/// Debian package ownership metadata for `.deb`-installed M5 apps.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DebMeta {
    /// Debian package name (`dpkg-query -S`), or empty when unowned.
    pub name: String,
    /// Installed package size in bytes (`Installed-Size * 1024`).
    pub installed_bytes: u64,
    /// True for preinstalled base packages (`applaunch`, `camera`, `m5cardputerzero-*`).
    pub shipped: bool,
}

/// Source namespace of an installed application (`cz:<slug>`, `fap:<slug>`, `m5:<slug>`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AppNamespace {
    /// Native Kali Cyberdeck launcher or tool (`cz:<slug>`).
    Cz = 0,
    /// Flipper `.fap.AppImage` bundle or runtime script (`fap:<slug>`).
    Fap = 1,
    /// M5 `.deb` / APPLaunch `.desktop` application (`m5:<slug>`).
    M5 = 2,
}

impl AppNamespace {
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Cz => "cz",
            Self::Fap => "fap",
            Self::M5 => "m5",
        }
    }

    pub fn parse_prefixed(query: &str) -> Option<(Self, &str)> {
        let (ns, rest) = query.trim().split_once(':')?;
        let rest = rest.trim();
        if rest.is_empty() {
            return None;
        }
        let kind = match ns.to_ascii_lowercase().as_str() {
            "cz" => Self::Cz,
            "fap" => Self::Fap,
            "m5" => Self::M5,
            _ => return None,
        };
        Some((kind, rest))
    }
}

/// Normalize a name, stem, or query into a lowercase hyphenated slug.
pub fn slugify(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    if out.ends_with('-') {
        out.pop();
    }
    out
}

/// Deterministic menu sort order: folder path, case-insensitive title, namespace
/// (`CZ` -> `FAP` -> `M5`), then canonical `AppId`.
pub fn cmp_menu_order(a: &AppEntry, b: &AppEntry) -> std::cmp::Ordering {
    a.group
        .cmp(&b.group)
        .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.namespace().cmp(&b.namespace()))
        .then_with(|| a.app_id().cmp(&b.app_id()))
}

/// Populate unique `entry.id` (`cz:<slug>`, `fap:<slug>`, `m5:<slug>`) across a
/// discovered slice, disambiguating any within-namespace slug collision by bundle key.
pub fn assign_app_ids(apps: &mut [AppEntry]) {
    let primaries: Vec<String> = apps.iter().map(AppEntry::default_app_id).collect();
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for id in &primaries {
        *counts.entry(id.clone()).or_insert(0) += 1;
    }
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (app, primary) in apps.iter_mut().zip(primaries) {
        let mut chosen = if counts.get(&primary).copied().unwrap_or(0) > 1 {
            app.fallback_app_id()
        } else {
            primary
        };
        if !seen.insert(chosen.clone()) {
            let base = app.fallback_app_id();
            let mut n = 2usize;
            chosen = base.clone();
            while !seen.insert(chosen.clone()) {
                chosen = format!("{base}-{n}");
                n += 1;
            }
        }
        app.id = chosen;
    }
}

/// Resolve an explicit (`cz:nfc`, `m5:nfc`, `fap:doom`) or unprefixed (`nfc`, `cz-nfc`)
/// target query across `apps` in deterministic namespace priority (`cz:` -> `fap:` -> `m5:`).
pub fn resolve_target(apps: &[AppEntry], query: &str) -> Option<usize> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((ns, sub)) = AppNamespace::parse_prefixed(trimmed) {
        return resolve_in_namespace(apps, ns, sub);
    }
    for ns in [AppNamespace::Cz, AppNamespace::Fap, AppNamespace::M5] {
        if let Some(idx) = resolve_in_namespace(apps, ns, trimmed) {
            return Some(idx);
        }
    }
    None
}

fn resolve_in_namespace(apps: &[AppEntry], ns: AppNamespace, raw_sub: &str) -> Option<usize> {
    let q_low = raw_sub.trim().to_ascii_lowercase();
    let q_slug = slugify(raw_sub);
    if q_slug.is_empty() {
        return None;
    }
    let want_id = format!("{}:{q_slug}", ns.prefix());
    let mut best: Option<(u8, usize)> = None;
    for (idx, app) in apps.iter().enumerate() {
        if !app.provides.is_empty() || app.namespace() != ns {
            continue;
        }
        let id = app.app_id();
        let stem = app.raw_bundle_stem();
        let stem_clean = strip_arch_and_fap(&stem);
        let key_slug = slugify(app.key.strip_prefix("m5-").unwrap_or(&app.key));
        let title_slug = slugify(&app.name);
        let rank = if id.eq_ignore_ascii_case(&want_id) {
            0
        } else if stem_clean.eq_ignore_ascii_case(&q_low)
            || slugify(&stem_clean) == q_slug
            || app.key.eq_ignore_ascii_case(&q_low)
            || key_slug == q_slug
            || app
                .bundle
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(&q_low))
        {
            1
        } else if let Some(stripped) = q_slug.strip_prefix("cz-") {
            if id == format!("{}:{stripped}", ns.prefix()) || slugify(&stem_clean) == stripped {
                1
            } else {
                continue;
            }
        } else if title_slug == q_slug {
            2
        } else {
            continue;
        };
        if best.is_none_or(|(best_rank, _)| rank < best_rank) {
            best = Some((rank, idx));
            if rank == 0 {
                break;
            }
        }
    }
    best.map(|(_, idx)| idx)
}

fn strip_arch_and_fap(stem: &str) -> String {
    let s = stem.strip_suffix(".fap").unwrap_or(stem);
    let s = s.strip_suffix("-aarch64").or_else(|| s.strip_suffix("-x86_64")).unwrap_or(s);
    s.to_string()
}

/// An app found on disk, before it runs.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AppEntry {
    /// Stable namespaced identifier (`cz:<slug>`, `fap:<slug>`, `m5:<slug>`).
    /// Computed on the fly via [`Self::app_id`] when left empty in unit-test literals.
    pub id: String,
    /// The declared name, or the bundle's file name when it says nothing.
    pub name: String,
    /// Where the manifest and the icon are: the bundle's cache directory, which is
    /// also what names its working directory.
    pub dir: PathBuf,
    /// The file this was read from: an `.AppImage`, or a script.
    pub bundle: PathBuf,
    /// What the app is filed under: its path below the Apps folder with the
    /// separators turned into dashes and the extension dropped. Two apps of one name
    /// in two folders keep their own cache and their own working directory.
    pub key: String,
    /// The folders this app sits in under `Apps`, outermost first, empty at the
    /// top level. Apps are grouped by where they live rather than by a category in
    /// the manifest: the folder is already the answer, and two apps cannot
    /// disagree about which folder they are in.
    pub group: Vec<String>,
    /// A file in `dir`. Empty when absent.
    pub icon: String,
    /// Debian packages the app needs from the device.
    pub apt: Vec<String>,
    /// The command line inside the bundle. AppRun is what runs it; here it only has
    /// to be non-empty, which is what says the manifest describes an app.
    pub wayland: String,
    /// The size the program insists on drawing, when it is not the panel's.
    ///
    /// Doom is the case this exists for: it renders 320x200 and will not accept a
    /// smaller window, so tiling it into a 256x144 output shows a corner of the
    /// frame rather than the frame. Declaring the size lets flipctl scale the
    /// output while that app is in front, so the compositor fits the whole picture
    /// onto the panel instead.
    pub size: Option<(u32, u32)>,
    /// Whether the app is allowed to reach the sound server.
    ///
    /// Off by default, because a hosted app gets a runtime directory of its own and
    /// the sockets live in the real one: silence is what absence produces. Declaring
    /// it links PipeWire's sockets in and pins the app to the panel's own speaker, so
    /// it plays there rather than following whatever sink the desktop chose, which on
    /// this device is usually HDMI.
    ///
    /// It covers capture as well as playback: a client that can reach the socket can
    /// record, and separating the two would mean PipeWire access rules rather than
    /// anything of ours.
    pub audio: bool,
    /// Whether flipctl paints its own status bar over the app's picture.
    ///
    /// For an app that cannot draw the bar itself: it has no idea what the battery or
    /// the radios are doing, so it asks flipctl for the panel's usual top row rather
    /// than drawing a picture of one, and simply loses its top 13 pixels. An app on the
    /// framework fills the real bar in itself and leaves this off.
    pub status: bool,
    /// Whether the app reads CardputerZero's physical 46-key `EvdevSource` directly
    /// (so `czctl` reserves only `KEY_ESC` to leave and `KEY_TAB` for the switcher).
    pub raw_keyboard: bool,
    /// Whether the app gets the keypad's letters and digits as they are typed, as after
    /// `Ctrl+K`, and Esc too: `typed_keys = true`. Only AppSwitch is kept from it.
    pub typed_keys: bool,
    /// Whether the panel's soft keys arrive as `F1..F5` and not as the letters `z x c v b`,
    /// so that an app with a search field can tell them from typed text:
    /// `fn_softkeys = true`. The app sees `FLIPCTL_FN_SOFTKEYS` in its environment.
    pub fn_softkeys: bool,
    /// Whether Back sends the app straight to the background, `back_leaves = true`.
    pub back_leaves: bool,
    /// Which way the app's picture is turned relative to the panel.
    ///
    /// The panel is landscape and some apps are drawn portrait, to be read with the
    /// device turned. flipctl needs to know because it paints over their frames: a
    /// status bar belongs on the edge that is the app's top, not on the panel's.
    pub rotate: Rotate,
    /// Environment for the command, each entry `NAME=value`.
    pub env: Vec<String>,
    /// The runtime this app is run through, e.g. `python`. Empty for a program of
    /// its own. A launcher bundle declaring the same word in `provides` is what runs
    /// it; the launchers themselves are not written yet, so today this only names
    /// what is missing.
    pub runtime: String,
    /// The runtime this bundle provides. Only a launcher says anything here.
    pub provides: String,
    /// How a comment starts in the language this launcher runs, for a language whose
    /// scripts flipctl could not otherwise find the manifest in. Only needed for a
    /// marker outside the handful tried by default.
    pub comment: String,
    /// Direct `/dev/fb_lcd` execution spec when this entry is a native M5 fbdev app.
    pub fbdev: Option<FbdevExec>,
    /// Owning Debian package metadata when this entry comes from an M5 `.deb`.
    pub deb_pkg: Option<DebMeta>,
}

impl AppEntry {
    /// Source namespace (`cz`, `fap`, or `m5`) of this application.
    pub fn namespace(&self) -> AppNamespace {
        if let Some((ns, _)) = AppNamespace::parse_prefixed(&self.id) {
            return ns;
        }
        let is_desktop = self.bundle.extension().is_some_and(|e| e == "desktop");
        if self.deb_pkg.is_some()
            || self.key.starts_with("m5-")
            || (self.fbdev.is_some() && (is_desktop || !crate::bundle::shipped(&self.bundle)))
        {
            AppNamespace::M5
        } else if crate::bundle::is_bundle(&self.bundle)
            || !self.runtime.is_empty()
            || !self.provides.is_empty()
        {
            AppNamespace::Fap
        } else {
            AppNamespace::Cz
        }
    }

    fn raw_bundle_stem(&self) -> String {
        self.bundle.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
    }

    fn default_app_id(&self) -> String {
        let ns = self.namespace();
        let stem = strip_arch_and_fap(&self.raw_bundle_stem());
        let slug = match ns {
            AppNamespace::Cz => {
                let base = if !stem.is_empty() {
                    stem.as_str()
                } else if !self.key.is_empty() {
                    self.key.as_str()
                } else {
                    self.name.as_str()
                };
                let s = slugify(base);
                s.strip_prefix("cz-").filter(|r| !r.is_empty()).unwrap_or(&s).to_string()
            }
            AppNamespace::Fap => {
                let base = if !stem.is_empty() {
                    stem.as_str()
                } else if !self.key.is_empty() {
                    self.key.as_str()
                } else {
                    self.name.as_str()
                };
                slugify(base)
            }
            AppNamespace::M5 => {
                let by_title = slugify(&self.name);
                if !by_title.is_empty() {
                    by_title
                } else {
                    let raw_key = self.key.strip_prefix("m5-").unwrap_or(&self.key);
                    let base = if !raw_key.is_empty() { raw_key } else { stem.as_str() };
                    slugify(base)
                }
            }
        };
        let final_slug = if slug.is_empty() { "app".to_string() } else { slug };
        format!("{}:{final_slug}", ns.prefix())
    }

    fn fallback_app_id(&self) -> String {
        let ns = self.namespace();
        let raw_key = self.key.strip_prefix("m5-").unwrap_or(&self.key);
        let stem = strip_arch_and_fap(&self.raw_bundle_stem());
        let base = if !raw_key.is_empty() {
            raw_key
        } else if !stem.is_empty() {
            stem.as_str()
        } else {
            self.name.as_str()
        };
        let slug = slugify(base);
        let final_slug = if slug.is_empty() { "app".to_string() } else { slug };
        format!("{}:{final_slug}", ns.prefix())
    }

    /// Canonical namespaced identifier (`cz:<slug>`, `fap:<slug>`, or `m5:<slug>`).
    pub fn app_id(&self) -> String {
        if !self.id.is_empty() {
            self.id.clone()
        } else {
            self.default_app_id()
        }
    }

    /// Subtle origin/package hint shown when two entries in the same list share a title.
    pub fn origin_hint(&self) -> String {
        match self.namespace() {
            AppNamespace::Cz => format!("kali · {}", self.app_id()),
            AppNamespace::Fap => format!("catalog · {}", self.app_id()),
            AppNamespace::M5 => {
                if let Some(pkg) =
                    self.deb_pkg.as_ref().map(|d| d.name.trim()).filter(|s| !s.is_empty())
                {
                    format!("m5 · {pkg}")
                } else {
                    format!("m5 · {}", self.app_id())
                }
            }
        }
    }

    /// Whether Back goes to the app when it runs through `via`. A script's keys are
    /// its launcher's code, so the launcher's manifest is the one that says.
    pub fn takes_back(&self, via: Option<&AppEntry>) -> bool {
        !via.unwrap_or(self).back_leaves
    }

    /// The program to run and the arguments to pass it.
    ///
    /// Through a shell, because what runs is a command line: the bundle, quoted, or
    /// the launcher with the bundle as its argument.
    pub fn command(&self) -> (PathBuf, Vec<PathBuf>) {
        (
            PathBuf::from("/bin/sh"),
            vec![PathBuf::from("-c"), PathBuf::from(self.launch_line(None, &[]))],
        )
    }

    /// The command line the shell runs: the bundle, or `via` with the bundle as its
    /// argument, and then `args` for the app itself, each single-quoted so a space in
    /// a file name stays in the name and nothing in an argument is the shell's.
    pub fn launch_line(&self, via: Option<&AppEntry>, args: &[String]) -> String {
        let mut line = match via {
            Some(launcher) => format!("{} {}", quoted(&launcher.bundle), quoted(&self.bundle)),
            None => quoted(&self.bundle),
        };
        for arg in args {
            line.push(' ');
            line.push_str(&quoted(Path::new(arg)));
        }
        line
    }

    /// A writable directory of the app's own, which is where it runs.
    ///
    /// A bundle is a read-only image and a script's folder is the user's, so a
    /// program that writes beside itself needs somewhere else, and this is the same
    /// place every launch.
    pub fn work_dir(&self) -> PathBuf {
        xdg_home("XDG_DATA_HOME", ".local/share").join("flipctl/apps").join(&self.key)
    }

    /// Right-hand badge shared by Apps and App Manager. Built-in Kali launchers
    /// also have an empty runtime, so check the bundle format explicitly.
    pub fn tag(&self) -> &str {
        if !self.runtime.is_empty() {
            &self.runtime
        } else if self.fbdev.is_some() && !crate::bundle::shipped(&self.bundle) {
            "m5"
        } else if self
            .bundle
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().ends_with(b".fap.AppImage"))
        {
            "fap"
        } else {
            ""
        }
    }

    pub fn icon_path(&self) -> Option<PathBuf> {
        (!self.icon.is_empty()).then(|| self.dir.join(&self.icon))
    }

    /// Whether the image put this here. A shipped app is the profile's, updates
    /// with it, and is not the user's to remove.
    pub fn shipped(&self) -> bool {
        if let Some(deb) = &self.deb_pkg {
            deb.shipped
        } else {
            crate::bundle::shipped(&self.bundle)
        }
    }

    /// What this app occupies: the file itself, what it has written while running,
    /// and what flipctl keeps about it.
    pub fn footprint(&self) -> Footprint {
        let file = self
            .deb_pkg
            .as_ref()
            .filter(|d| d.installed_bytes > 0)
            .map_or_else(|| tree_size(&self.bundle), |d| d.installed_bytes);
        Footprint {
            file,
            data: tree_size(&self.work_dir()),
            cache: tree_size(&crate::bundle::cache_dir(&self.key)),
        }
    }

    /// Remove the app: its file (or user-installed M5 `.deb` package), its working
    /// directory and its cache.
    ///
    /// Only the user's own. A shipped app is refused rather than attempted, because
    /// the failure would otherwise be a permissions error on a path the person did
    /// not choose, and the fact worth telling them is that the image owns it.
    ///
    /// A script's folder is left alone: it is the user's Apps tree, and may hold
    /// other apps.
    pub fn uninstall(&self) -> std::io::Result<()> {
        self.remove(false)
    }

    /// The panel and PIN-authenticated HTTPS App Deck may request a password.
    /// Plain HTTP uses the noninteractive path above.
    pub fn uninstall_from_panel(&self) -> std::io::Result<()> {
        self.remove(true)
    }

    fn remove(&self, interactive: bool) -> std::io::Result<()> {
        if self.shipped() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "part of the image",
            ));
        }
        if let Some(deb) = &self.deb_pkg {
            if !valid_deb_name(&deb.name) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "invalid package name",
                ));
            }
            let args = ["/usr/bin/apt-get", "remove", "-y", "--", &deb.name];
            crate::admin::run_from_page(
                crate::admin::Action::Remove,
                &args,
                interactive,
                "Remove this package in App Manager on the device.",
            )
            .map_err(std::io::Error::other)?;
        } else {
            std::fs::remove_file(&self.bundle)?;
        }
        for dir in [self.work_dir(), crate::bundle::cache_dir(&self.key)] {
            if dir.is_dir() {
                std::fs::remove_dir_all(&dir)?;
            }
        }
        Ok(())
    }
}

/// Bytes an app accounts for, in the three places it can.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Footprint {
    /// The AppImage or the script.
    pub file: u64,
    /// Its working directory: saves, configuration, whatever it wrote.
    pub data: u64,
    /// The manifest and icon flipctl copied out of a bundle.
    pub cache: u64,
}

impl Footprint {
    pub fn total(&self) -> u64 {
        self.file + self.data + self.cache
    }
}

/// Bytes under `path`: the file's own size, or the sum of everything below a
/// directory. Symlinks are counted as themselves and not followed, so a link out of
/// the tree cannot make an app look like the disk. A path that is not there is 0,
/// which is the right answer for a work directory the app never created.
pub fn tree_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
    if !meta.is_dir() {
        return meta.len();
    }
    let Ok(entries) = std::fs::read_dir(path) else { return 0 };
    entries.flatten().map(|e| tree_size(&e.path())).sum()
}

/// A byte count in the few characters a row's right edge allows: whole units, one
/// decimal only below ten so "1.5 MB" survives and "40 MB" does not become "40.3".
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// A path as one shell word.
fn quoted(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

/// The user's home, or the device's user when the environment does not say.
pub(crate) fn home() -> PathBuf {
    crate::xdg::user_home()
}

/// An XDG base directory: the variable, else its documented default under home.
pub(crate) fn xdg_home(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(fallback))
}

/// How an icon carried inline starts: in a script's block, or in a catalogue entry.
pub const EMBEDDED_PNG: &str = "data:image/png;base64,";

/// The PNG inside an inline icon, or None for one that is not a base64 PNG.
pub fn embedded_png(icon: &str) -> Option<Vec<u8>> {
    use base64::Engine;

    let data = icon.strip_prefix(EMBEDDED_PNG)?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()?;
    bytes.starts_with(b"\x89PNG\r\n\x1a\n").then_some(bytes)
}

/// Put an icon at `file`, so the rest of flipctl sees a file like any other. Written
/// only when it changed, since the list's icon cache goes by the file's mtime.
pub(crate) fn keep_icon(file: &Path, png: &[u8]) -> bool {
    if std::fs::read(file).ok().as_deref() == Some(png) {
        return true;
    }
    let dir = file.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).and_then(|_| std::fs::write(file, png)).is_ok()
}

/// The launcher `entry` runs through, if it asks for one.
///
/// `Ok(None)` for a program of its own, the first bundle providing the runtime
/// otherwise, and an error naming the runtime when nothing does: said up front in
/// the install dialog, the way a missing package is.
pub fn launcher_for<'a>(
    apps: &'a [AppEntry],
    entry: &AppEntry,
) -> Result<Option<&'a AppEntry>, String> {
    if entry.runtime.is_empty() {
        return Ok(None);
    }
    apps.iter()
        .find(|a| a.provides == entry.runtime)
        .map(Some)
        .ok_or_else(|| format!("needs the {} runtime, which is not installed", entry.runtime))
}

pub fn has_flipper_rgb_leds() -> bool {
    Path::new("/sys/class/leds/flipper-one:rgb:eth0").exists()
}

pub fn has_rk3576_board() -> bool {
    Path::new("/sys/bus/i2c/drivers/nau8822").exists()
        || std::fs::read_to_string("/proc/device-tree/compatible")
            .is_ok_and(|c| c.contains("rk3576") || c.contains("rockchip"))
}

pub fn has_mt7921_usb() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/bus/usb/devices") else { return false };
    for e in entries.flatten() {
        let p = e.path();
        let vid = std::fs::read_to_string(p.join("idVendor")).unwrap_or_default();
        let pid = std::fs::read_to_string(p.join("idProduct")).unwrap_or_default();
        if vid.trim().eq_ignore_ascii_case("0e8d") && pid.trim().eq_ignore_ascii_case("7961") {
            return true;
        }
    }
    false
}

pub fn has_raw_gadget() -> bool {
    if Path::new("/dev/raw-gadget").exists() {
        return true;
    }
    let Ok(uts) = std::fs::read_to_string("/proc/sys/kernel/osrelease") else { return false };
    let mod_dir = Path::new("/lib/modules").join(uts.trim()).join("kernel/drivers/usb/gadget");
    [
        "raw_gadget.ko",
        "raw_gadget.ko.xz",
        "raw_gadget.ko.zst",
        "legacy/raw_gadget.ko",
        "legacy/raw_gadget.ko.xz",
    ]
    .iter()
    .any(|rel| mod_dir.join(rel).exists())
}

/// Strict Debian package name check (`[a-z0-9][a-z0-9.+-]+`).
pub(crate) fn valid_deb_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else { return false };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    name.len() >= 2
        && bytes.all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.')
        })
}

/// Inspect an installed script or bundle before launch to detect RGB LED and RK3576
/// hardware dependencies that do not exist on this board (even for future Store apps or
/// manually copied scripts). Bypassed when `FLIPCTL_ALLOW_UNSUPPORTED=1` is set.
pub fn unsupported_hardware(entry: &AppEntry) -> Option<String> {
    if entry.fbdev.is_some() || std::env::var("FLIPCTL_ALLOW_UNSUPPORTED").as_deref() == Ok("1") {
        return None;
    }
    let file = entry
        .bundle
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    if (file.starts_with("fpv-") || file.contains("mt7921")) && !has_mt7921_usb() {
        return Some("Needs MT7921U USB Wi-Fi adapter".into());
    }
    if file.starts_with("usb-device-bridge") && !has_raw_gadget() {
        return Some("Requires kernel USB raw-gadget".into());
    }

    if !crate::bundle::is_bundle(&entry.bundle) && !entry.shipped() {
        if let Ok(mut f) = std::fs::File::open(&entry.bundle) {
            use std::io::Read;
            let mut buf = vec![0u8; 65_536];
            if let Ok(n) = f.read(&mut buf) {
                let src = String::from_utf8_lossy(&buf[..n]);
                if src.contains("/sys/class/leds/flipper-one:") && !has_flipper_rgb_leds() {
                    return Some(crate::catalogue::NO_RGB_LEDS.into());
                }
                if (src.contains("/sys/bus/i2c/drivers/nau8822")
                    || src.contains("i2ctransfer -y 6"))
                    && !has_rk3576_board()
                {
                    return Some(crate::catalogue::NO_RK3576.into());
                }
                if (src.contains("/dev/raw-gadget") || src.contains("/claim/udc"))
                    && !has_raw_gadget()
                {
                    return Some("Requires kernel USB raw-gadget".into());
                }
                if src.contains("/claim/mt7921") && !has_mt7921_usb() {
                    return Some("Needs MT7921U USB Wi-Fi adapter".into());
                }
            }
        }
    }
    None
}

/// A module-level string assignment, e.g. `name = "Ping"`.
///
/// Only column zero counts, so an assignment inside a table is not mistaken for the
/// manifest. Both quote styles are accepted, and a trailing comment is ignored.
pub(crate) fn py_string(src: &str, key: &str) -> Option<String> {
    src.lines().filter(|l| !l.starts_with(char::is_whitespace)).find_map(|line| {
        let (k, v) = line.split_once('=')?;
        if k.trim() != key {
            return None;
        }
        let v = v.trim();
        let quote = v.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let rest = &v[1..];
        let end = rest.find(quote)?;
        Some(rest[..end].to_string())
    })
}

/// A module-level whole number, e.g. `size = 31230472`. Unquoted, unlike
/// [`py_string`], and so read separately rather than parsed out of one.
pub(crate) fn py_u64(src: &str, key: &str) -> Option<u64> {
    src.lines().filter(|l| !l.starts_with(char::is_whitespace)).find_map(|line| {
        let (k, v) = line.split_once('=')?;
        if k.trim() != key {
            return None;
        }
        let digits: String = v.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse().ok()
    })
}

/// A boolean field, e.g. `audio = true`. None when the key is absent, so a
/// caller can tell "said no" from "said nothing".
fn py_bool(src: &str, key: &str) -> Option<bool> {
    src.lines().filter(|l| !l.starts_with(char::is_whitespace)).find_map(|line| {
        let (k, v) = line.split_once('=')?;
        if k.trim() != key {
            return None;
        }
        match v.trim().trim_end_matches(',').to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => Some(true),
            "false" | "no" | "0" => Some(false),
            _ => None,
        }
    })
}

/// A module-level list of strings, e.g. `apt = ["a", "b"]`.
///
/// Written across as many lines as the author likes, with or without a trailing
/// comma, because that is how a list of packages tends to grow.
fn py_list(src: &str, key: &str) -> Vec<String> {
    let Some(at) =
        src.find(&format!("\n{key}")).map(|i| i + 1).or_else(|| src.starts_with(key).then_some(0))
    else {
        return Vec::new();
    };
    let rest = &src[at..];
    let Some(open) = rest.find('[') else {
        return Vec::new();
    };
    // A list of string literals cannot contain a bracket, so the first one closes
    // it.
    let Some(close) = rest[open..].find(']') else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let body = &rest[open + 1..open + close];
    let mut chars = body.char_indices();
    while let Some((i, c)) = chars.next() {
        if c != '"' && c != '\'' {
            continue;
        }
        if let Some(end) = body[i + 1..].find(c) {
            let item = &body[i + 1..i + 1 + end];
            if !item.is_empty() {
                out.push(item.to_string());
            }
            // Skip past the closing quote.
            for _ in 0..=end {
                chars.next();
            }
        }
    }
    out
}

/// A `size = "320x200"` field, as a pair.
fn py_size(src: &str, key: &str) -> Option<(u32, u32)> {
    let raw = py_string(src, key)?;
    let (w, h) = raw.split_once(['x', 'X'])?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// One app from the text of its manifest, or `None` when the text does not
/// describe one: a manifest with no command is not an app.
///
/// `dir` is where the manifest and the icon can be found again, `bundle` the file
/// they were read from, and `fallback` the name to show when the manifest gives
/// none.
pub fn parse_manifest(
    src: &str,
    fallback: String,
    group: &[String],
    dir: PathBuf,
    bundle: PathBuf,
    key: String,
) -> Option<AppEntry> {
    let wayland = py_string(src, "wayland").unwrap_or_default();
    if wayland.is_empty() {
        return None;
    }
    Some(AppEntry {
        id: String::new(),
        name: py_string(src, "name").unwrap_or(fallback),
        icon: py_string(src, "icon").unwrap_or_default(),
        apt: py_list(src, "apt"),
        wayland,
        size: py_size(src, "size"),
        audio: py_bool(src, "audio").unwrap_or(false),
        status: py_bool(src, "status").unwrap_or(false),
        raw_keyboard: py_bool(src, "raw_keyboard").unwrap_or(false),
        typed_keys: py_bool(src, "typed_keys").unwrap_or(false),
        fn_softkeys: py_bool(src, "fn_softkeys").unwrap_or(false),
        back_leaves: py_bool(src, "back_leaves").unwrap_or(false),
        rotate: match py_string(src, "rotate").unwrap_or_default().as_str() {
            "left" => Rotate::Left,
            "right" => Rotate::Right,
            _ => Rotate::None,
        },
        env: py_list(src, "env"),
        runtime: py_string(src, "runtime").unwrap_or_default(),
        provides: py_string(src, "provides").unwrap_or_default(),
        comment: py_string(src, "comment").unwrap_or_default(),
        fbdev: py_string(src, "fbdev").filter(|s| !s.is_empty()).map(|prog| FbdevExec {
            prog,
            args: py_list(src, "fbdev_args"),
            terminal: false,
            work_dir: None,
        }),
        deb_pkg: None,
        group: group.to_vec(),
        dir,
        bundle,
        key,
    })
}

/// What an app still needs before it can run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Missing {
    /// Debian packages that are not installed.
    pub apt: Vec<String>,
}

impl Missing {
    pub fn is_empty(&self) -> bool {
        self.apt.is_empty()
    }

    /// One line for a log, e.g. "2 packages: curl, mpv".
    pub fn summary(&self) -> String {
        let n = self.apt.len();
        if n == 0 {
            return String::new();
        }
        format!("{n} package{}: {}", if n == 1 { "" } else { "s" }, self.apt.join(", "))
    }
}

/// Which of `packages` dpkg does not have installed.
///
/// One query for the lot: dpkg-query takes several names and reports a line each,
/// and an unknown package makes it exit non-zero while still printing the ones it
/// does know, so the output is parsed either way.
fn missing_apt(packages: &[String]) -> Vec<String> {
    if packages.is_empty() {
        return Vec::new();
    }
    let out = Command::new("dpkg-query")
        .arg("-W")
        .arg("-f=${binary:Package} ${db:Status-Status}\n")
        .args(packages)
        .stderr(Stdio::null())
        .output();
    let Ok(out) = out else {
        // No dpkg at all: nothing can be checked, so claim nothing is missing
        // rather than blocking every app behind an install that cannot work.
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let installed: Vec<&str> = text
        .lines()
        .filter_map(|l| {
            let (name, status) = l.split_once(' ')?;
            // Without the architecture: dpkg prints `qt6-wayland:arm64` for anything
            // marked Multi-Arch: same, and a manifest names the package, not the
            // build of it. Comparing the two verbatim reported every multi-arch
            // dependency as missing however many times it was installed.
            let name = name.split(':').next()?;
            (status.trim() == "installed").then_some(name)
        })
        .collect();
    packages.iter().filter(|p| !installed.contains(&p.as_str())).cloned().collect()
}

/// Stop a program and everything it started.
///
/// The direct child of a launch is `/bin/sh`, and the program is its child, so
/// killing the child leaves the program running: with a window still on a workspace
/// flipctl then believes is free, which is how a game ended up tiled beside a file
/// manager. Launches put the app in its own process group so the whole group can be
/// signalled here.
///
/// TERM first, because a program that has a chance to exit tidily takes its
/// temporary files with it, then KILL for whatever ignored it. Returns at once when
/// nothing is left in the group, as after an app that quit by itself.
pub fn stop_group(pid: u32) {
    let signal = |sig| {
        // SAFETY: kill takes no pointers.
        let sent = unsafe { libc::kill(-(pid as i32), sig) } == 0;
        sent || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    };
    let mut left = signal(libc::SIGTERM);
    for _ in 0..20 {
        if !left {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        left = signal(0);
    }
    signal(libc::SIGKILL);
}

/// The parents of `pid`, nearest first, up to init.
///
/// Read from `/proc/<pid>/stat`, field four. A bundle's window belongs to a
/// grandchild of the process flipctl started: the AppImage runtime forks AppRun,
/// which execs the program. Walking up from the window's owner is how the two are
/// matched, since the kernel here was built without `/proc/<pid>/task/*/children`.
pub fn ancestors(pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut at = pid;
    while at > 1 && out.len() < 64 {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{at}/stat")) else {
            break;
        };
        // The command name is in parentheses and may hold spaces, so the fields are
        // counted from the closing one.
        let Some(after) = stat.rfind(')') else { break };
        let Some(parent) =
            stat[after + 1..].split_whitespace().nth(1).and_then(|p| p.parse::<u32>().ok())
        else {
            break;
        };
        out.push(parent);
        at = parent;
    }
    out
}

/// What `entry` still needs.
///
/// Blocking: it runs dpkg-query, so callers put it on a thread rather than in a
/// render loop.
pub fn missing(entry: &AppEntry) -> Missing {
    let mut pkgs = entry.apt.clone();
    if pkgs.iter().any(|p| p == "chromium") && !pkgs.iter().any(|p| p == "chromium-headless-shell")
    {
        pkgs.push("chromium-headless-shell".into());
    }
    Missing { apt: missing_apt(&pkgs) }
}

/// Install what an app needs, reporting progress as lines.
///
/// Blocking and slow: apt reaches the network. `log` is called per output line so
/// a caller can show it while it runs, which matters because this can take a
/// minute and a frozen screen looks broken.
pub fn install(missing: &Missing, mut log: impl FnMut(String)) -> Result<(), String> {
    if !missing.apt.is_empty() {
        // Always update first. A device flashed from a stock image has no package
        // lists at all, and one that has sat for a while has stale ones, so the
        // install fails with "unable to locate package" for a package that is in
        // the archive. The cost is one round trip against a minute of installing.
        if !missing.apt.iter().all(|p| valid_deb_name(p)) {
            return Err("Invalid package name".into());
        }
        log(format!("apt: {}", missing.apt.join(" ")));
        // One approval for the whole transaction. Package names are positional
        // arguments, never interpolated into the shell program.
        let mut args = vec![
            "/bin/sh",
            "-ec",
            r#"export DEBIAN_FRONTEND=noninteractive
/usr/bin/apt-get update
exec /usr/bin/apt-get install -y --no-install-recommends -- "$@""#,
            "cz-install",
        ];
        args.extend(missing.apt.iter().map(String::as_str));
        crate::admin::run(crate::admin::Action::Install, &args, &mut log)?;
    }
    log("done".into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One scratch tree per process, with the data and cache homes pointed into it
    /// once. Tests run on threads of one process and the environment is shared, so a
    /// home set per test is a home another test reads half way through; each test
    /// takes a subdirectory and a key of its own instead.
    fn scratch(name: &str) -> PathBuf {
        static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        let root = ROOT.get_or_init(|| {
            let root = std::env::temp_dir().join(format!("flipper-ui-app-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            std::env::set_var("XDG_DATA_HOME", root.join("data"));
            std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
            root
        });
        let mine = root.join(name);
        std::fs::create_dir_all(&mine).unwrap();
        mine
    }

    fn entry_at(bundle: PathBuf, key: &str) -> AppEntry {
        AppEntry {
            name: "Thing".into(),
            dir: bundle.parent().unwrap().to_path_buf(),
            key: key.into(),
            bundle,
            ..Default::default()
        }
    }

    #[test]
    fn stopping_a_group_waits_only_for_what_is_left_in_it() {
        use std::os::unix::process::CommandExt;
        let run = |script: &str| {
            let mut sh = std::process::Command::new("sh");
            let mut child = sh.args(["-c", script]).process_group(0).spawn().unwrap();
            child.wait().unwrap();
            let began = std::time::Instant::now();
            stop_group(child.id());
            began.elapsed().as_millis()
        };
        assert!(run("exit 0") < 100);
        let waited = run("trap '' TERM; sleep 30 & exit 0");
        assert!(waited >= 200, "a process that ignores TERM gets its time: {waited} ms");
    }

    #[test]
    fn a_footprint_counts_the_file_and_what_the_app_left_behind() {
        let root = scratch("footprint");
        let file = root.join("Apps/thing.py");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, vec![0u8; 300]).unwrap();
        let app = entry_at(file, "footprint");
        assert_eq!(app.footprint(), Footprint { file: 300, data: 0, cache: 0 }, "nothing run yet");

        let work = app.work_dir();
        std::fs::create_dir_all(work.join("deep")).unwrap();
        std::fs::write(work.join("save"), vec![0u8; 1000]).unwrap();
        std::fs::write(work.join("deep/more"), vec![0u8; 24]).unwrap();
        let cache = crate::bundle::cache_dir(&app.key);
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("app.toml"), vec![0u8; 50]).unwrap();
        let fp = app.footprint();
        assert_eq!((fp.file, fp.data, fp.cache), (300, 1024, 50));
        assert_eq!(fp.total(), 1374);
    }

    #[test]
    fn a_symlink_out_of_the_tree_is_not_followed() {
        let root = scratch("symlink");
        let dir = root.join("d");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(root.join("big"), vec![0u8; 4096]).unwrap();
        std::os::unix::fs::symlink(root.join("big"), dir.join("link")).unwrap();
        assert!(tree_size(&dir) < 4096, "the link's own size, not its target's");
        assert_eq!(tree_size(&root.join("absent")), 0);
    }

    #[test]
    fn uninstall_removes_the_file_and_the_directories_and_nothing_else() {
        let root = scratch("uninstall");
        let apps = root.join("Apps");
        std::fs::create_dir_all(&apps).unwrap();
        let file = apps.join("thing.py");
        std::fs::write(&file, b"x").unwrap();
        std::fs::write(apps.join("other.py"), b"y").unwrap();
        let app = entry_at(file.clone(), "uninstall");
        std::fs::create_dir_all(app.work_dir()).unwrap();
        std::fs::create_dir_all(crate::bundle::cache_dir(&app.key)).unwrap();

        app.uninstall().unwrap();
        assert!(!file.exists());
        assert!(!app.work_dir().exists());
        assert!(!crate::bundle::cache_dir(&app.key).exists());
        assert!(apps.join("other.py").exists(), "the folder and its other apps stay");
    }

    #[test]
    fn a_shipped_app_is_refused_not_attempted() {
        let app = entry_at(
            PathBuf::from(crate::bundle::SYSTEM).join("radio-aarch64.fap.AppImage"),
            "shipped",
        );
        assert!(app.shipped());
        let err = app.uninstall().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(err.to_string(), "part of the image");
        assert!(!entry_at(PathBuf::from("/home/user/Apps/x.py"), "mine").shipped());
    }

    #[test]
    fn sizes_read_in_whole_units() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(900), "900 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(41_716_736), "40 MB");
        assert_eq!(human_size(1_400_000), "1.3 MB");
    }

    #[test]
    fn reject_invalid_package_names_before_requesting_approval() {
        for name in ["--help", "pkg other", "../local.deb", "pkg;true"] {
            let missing = Missing { apt: vec![name.into()] };
            assert_eq!(
                install(&missing, |_| panic!("unexpected install")),
                Err("Invalid package name".into())
            );
            let app = AppEntry {
                deb_pkg: Some(DebMeta { name: name.into(), ..Default::default() }),
                ..Default::default()
            };
            for result in [app.uninstall(), app.uninstall_from_panel()] {
                assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
            }
        }
    }

    #[test]
    fn the_summary_counts_packages() {
        let mut m = Missing::default();
        assert!(m.is_empty());
        assert_eq!(m.summary(), "");
        m.apt = vec!["libfoo".into()];
        assert_eq!(m.summary(), "1 package: libfoo");
        m.apt.push("libbar".into());
        assert_eq!(m.summary(), "2 packages: libfoo, libbar");
    }

    /// The window's owner is a grandchild of what flipctl started, so the chain
    /// upward has to be readable. This process's parent is the first link.
    #[test]
    fn ancestors_walk_up_to_init() {
        let mine = std::process::id();
        let up = ancestors(mine);
        let parent = unsafe { libc::getppid() } as u32;
        assert_eq!(up.first(), Some(&parent), "{up:?}");
        assert!(up.last().is_some_and(|p| *p <= 1 || up.len() == 64), "{up:?}");
        assert!(ancestors(1).is_empty());
    }

    #[test]
    fn app_badges_distinguish_scripts_bundles_launchers_and_m5() {
        let script = AppEntry { runtime: "py".into(), ..Default::default() };
        assert_eq!(script.tag(), "py");
        let native = AppEntry {
            bundle: PathBuf::from("/home/user/Apps/radio-aarch64.fap.AppImage"),
            ..Default::default()
        };
        assert_eq!(native.tag(), "fap");
        let plain = AppEntry { bundle: PathBuf::from("radio.AppImage"), ..Default::default() };
        assert_eq!(plain.tag(), "");
        let launcher = AppEntry {
            bundle: PathBuf::from("/usr/share/czctl/apps/System/sysmon.fap.sh"),
            ..Default::default()
        };
        assert_eq!(launcher.tag(), "");
        let shipped_fbdev = AppEntry {
            bundle: PathBuf::from("/usr/share/czctl/apps/System/terminal.fap.sh"),
            fbdev: Some(FbdevExec { prog: "/usr/bin/cz-term".into(), ..Default::default() }),
            ..Default::default()
        };
        assert_eq!(shipped_fbdev.tag(), "");
        assert!(shipped_fbdev.shipped());
        let m5 = AppEntry {
            fbdev: Some(FbdevExec { prog: "/usr/bin/camera_app".into(), ..Default::default() }),
            deb_pkg: Some(DebMeta {
                name: "camera".into(),
                installed_bytes: 512_000,
                shipped: true,
            }),
            ..Default::default()
        };
        assert_eq!(m5.tag(), "m5");
        assert!(m5.shipped());
        assert_eq!(m5.footprint().file, 512_000);
        assert!(valid_deb_name("2048"));
        assert!(valid_deb_name("m5cardputerzero-ir-remote"));
        assert!(!valid_deb_name("-bad"));
        assert!(!valid_deb_name("bad name"));
    }

    /// A launcher is found by what it provides, and its absence is a sentence.
    #[test]
    fn a_runtime_names_its_launcher_or_its_absence() {
        let python =
            AppEntry { name: "Python".into(), provides: "python".into(), ..Default::default() };
        let script =
            AppEntry { name: "Script".into(), runtime: "python".into(), ..Default::default() };
        let plain = AppEntry::default();
        let apps = vec![python.clone(), script.clone()];
        assert_eq!(launcher_for(&apps, &plain), Ok(None));
        assert_eq!(launcher_for(&apps, &script).unwrap().map(|l| &l.name), Some(&python.name));
        assert_eq!(
            launcher_for(std::slice::from_ref(&script), &script),
            Err("needs the python runtime, which is not installed".into())
        );
    }

    #[test]
    fn a_manifest_can_ask_for_softkeys_as_function_keys() {
        let parse = |line: &str| {
            let src = format!("wayland = \"x\"\n{line}\n");
            let dir = PathBuf::from("/a");
            parse_manifest(&src, "A".into(), &[], dir.clone(), dir, "a".into()).unwrap()
        };
        assert!(!parse("").fn_softkeys);
        let app = parse("fn_softkeys = true");
        assert!(app.fn_softkeys && !app.typed_keys);
    }

    /// Back goes to a script when its launcher takes it, whatever the script says.
    #[test]
    fn a_script_takes_back_as_its_launcher_does() {
        let python = AppEntry { provides: "python".into(), ..Default::default() };
        let old = AppEntry { back_leaves: true, ..Default::default() };
        let script = AppEntry { runtime: "python".into(), back_leaves: true, ..Default::default() };
        assert!(script.takes_back(Some(&python)));
        assert!(!AppEntry::default().takes_back(Some(&old)));
        assert!(AppEntry::default().takes_back(None));
        assert!(!old.takes_back(None));
    }

    /// A space in a file name stays inside one shell word, with or without a launcher.
    #[test]
    fn the_launch_line_quotes_the_bundle() {
        let app = AppEntry {
            bundle: PathBuf::from("/home/user/Apps/My Radio.AppImage"),
            key: "My Radio".into(),
            ..Default::default()
        };
        assert_eq!(app.launch_line(None, &[]), "'/home/user/Apps/My Radio.AppImage'");
        let via = AppEntry {
            bundle: PathBuf::from("/home/user/Apps/python.AppImage"),
            ..Default::default()
        };
        assert_eq!(
            app.launch_line(Some(&via), &[]),
            "'/home/user/Apps/python.AppImage' '/home/user/Apps/My Radio.AppImage'"
        );
        // An argument for the app goes after it, quoted like the rest, so a URL's own
        // `&` and a quote inside it reach the app as they are.
        assert_eq!(
            app.launch_line(None, &["http://a.test/?x=1&y='2'".into()]),
            "'/home/user/Apps/My Radio.AppImage' 'http://a.test/?x=1&y='\\''2'\\'''"
        );
        let (program, args) = app.command();
        assert_eq!(program, Path::new("/bin/sh"));
        assert_eq!(args[0], Path::new("-c"));
        assert_eq!(args[1], Path::new("'/home/user/Apps/My Radio.AppImage'"));
        assert!(app.work_dir().ends_with("flipctl/apps/My Radio"));
    }

    /// A portrait app's d-pad is a quarter turn from the panel's.
    ///
    /// The compositor turns the app's frame onto the glass, so the panel's Up is the page's
    /// Right. Forwarding the four directions unturned is a page whose up and down do
    /// nothing and whose left and right walk the list, which reads as a broken app.
    #[test]
    fn a_turned_app_gets_its_directions_turned() {
        use FlipperKey::{Down, Left, Right, Up};
        const DIRS: [FlipperKey; 4] = [Up, Right, Down, Left];
        const TURNED_LEFT: [FlipperKey; 4] = [Right, Down, Left, Up];
        for (panel, page) in DIRS.iter().zip(TURNED_LEFT) {
            assert_eq!(Rotate::Left.turn_key(*panel), page, "left: {panel:?}");
        }
        // The other turn is the opposite rotation, so its four run the other way:
        // Up -> Left, Right -> Up, Down -> Right, Left -> Down.
        const TURNED_RIGHT: [FlipperKey; 4] = [Left, Up, Right, Down];
        for (panel, page) in DIRS.iter().zip(TURNED_RIGHT) {
            assert_eq!(Rotate::Right.turn_key(*panel), page, "right: {panel:?}");
        }
        // A quarter turn is its own inverse after four presses, which is what makes the two
        // directions a rotation rather than an arbitrary table.
        let mut k = Up;
        for _ in 0..4 {
            k = Rotate::Left.turn_key(k);
        }
        assert_eq!(k, Up, "four turns of a key are the key again");
        // And the two directions undo each other, which is what a device held the other way
        // up needs them to do.
        for k in DIRS {
            assert_eq!(Rotate::Left.turn_key(Rotate::Right.turn_key(k)), k);
        }
    }

    /// Everything that is not a direction keeps its meaning through the turn.
    #[test]
    fn a_turned_app_keeps_its_named_buttons() {
        use FlipperKey::{AppSwitch, Back, Edit, Escape, Ok, Power, Ptt, Run, View};
        let named = [Ok, Back, Escape, View, Power, Edit, Run, Ptt, AppSwitch];
        for turn in [Rotate::None, Rotate::Left, Rotate::Right] {
            for key in named {
                assert_eq!(turn.turn_key(key), key, "{turn:?} moved {key:?}");
            }
        }
        // Landscape is the identity on every key.
        for key in FlipperKey::ALL {
            assert_eq!(Rotate::None.turn_key(key), key);
        }
    }
}
