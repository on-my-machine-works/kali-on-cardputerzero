//! CardputerZero menu hierarchy (`Kali Arsenal`, `Kali Desktop`, `Cardputer HW`,
//! `Network`, `Settings`), softkey labels, and live status strings.

use std::path::Path;

use flipper_ui::leds::cz;
use flipper_ui::ui::{ListItem, Root};

pub fn labels(list: &[&str]) -> slint::ModelRc<slint::SharedString> {
    slint::ModelRc::new(slint::VecModel::from(
        list.iter().map(|s| slint::SharedString::from(*s)).collect::<Vec<_>>(),
    ))
}

pub fn build() -> Root {
    use slint::ComponentHandle as _;
    let screen = Root::new().expect("create Root");
    let choice = flipper_ui::theme_choice::load();
    flipper_ui::apply_slint_palette!(
        screen.global::<flipper_ui::ui::FlipperTheme>(),
        choice.palette()
    );
    apply_menu(&screen, &MAIN, &flipper_ui::net::Net::default());
    screen.set_real_frame(true);
    screen.set_idle_buttons(labels(&super::idle::labels()));
    screen.set_menu_buttons(labels(&SOFT_LABELS));
    screen
}

pub fn chevrons_of(status: &str) -> (i32, String) {
    if status == "< ON >" || status == "< OFF >" {
        return (1, status.trim_matches(['<', '>', ' ']).to_string());
    }
    let inner = status
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match inner {
        Some(v) => (2, v.to_string()),
        None => (0, status.to_string()),
    }
}

/// Fit a breadcrumb trail (`> A > B > C`) within the panel's horizontal margin,
/// eliding leading ancestors with `...` (and right-truncating an oversized leaf)
/// only when a deep or extra-long trail would otherwise clip.
pub fn fit_trail(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts
        .iter()
        .flat_map(|s| s.split(" > "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if parts.is_empty() {
        return String::new();
    }
    let room = i32::from(flipper_ui::PANEL_W) - 2 * flipper_ui::theme::metric::MARGIN_H;
    let full = format!("> {}", parts.join(" > "));
    if flipper_ui::font::tw(&full) <= room {
        return full;
    }
    for skip in 1..parts.len() {
        let trimmed = format!("> ... > {}", parts[skip..].join(" > "));
        if flipper_ui::font::tw(&trimmed) <= room {
            return trimmed;
        }
    }
    let last = parts.last().copied().unwrap_or_default();
    let solo = format!("> {last}");
    if flipper_ui::font::tw(&solo) <= room {
        return solo;
    }
    let prefix = if parts.len() > 1 { "> ... > " } else { "> " };
    let mut chars: Vec<char> = last.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let stem: String = chars.iter().collect();
        let cand = format!("{prefix}{stem}...");
        if flipper_ui::font::tw(&cand) <= room {
            return cand;
        }
    }
    "...".into()
}

pub fn crumb(stack: &[(&'static Menu, i32, i32)], leaf: &str) -> String {
    let mut parts: Vec<&str> =
        stack.iter().map(|(m, _, _)| m.title).filter(|t| !t.is_empty()).collect();
    parts.push(leaf);
    fit_trail(&parts)
}

/// Full breadcrumb trail along an active navigation stack, e.g.
/// `"> Settings > Security > Network & USB > Web KVM (:8899)"`.
pub fn stack_trail(stack: &[(&'static Menu, i32, i32)]) -> String {
    let parts: Vec<&str> =
        stack.iter().map(|(m, _, _)| m.title).filter(|t| !t.is_empty()).collect();
    fit_trail(&parts)
}

/// Canonical (shortest) breadcrumb trail from `MAIN` down to `menu`, e.g.
/// `"> Settings > Security > Device Lock"` or `"> Network > Tunnel / VPN"`.
pub fn menu_trail(menu: &'static Menu) -> String {
    if menu.title.is_empty() {
        return String::new();
    }
    let mut queue: std::collections::VecDeque<(&'static Menu, Vec<&'static str>)> =
        std::collections::VecDeque::new();
    queue.push_back((&MAIN, Vec::new()));
    while let Some((cur, trail)) = queue.pop_front() {
        if std::ptr::eq(cur, menu) {
            return if trail.is_empty() { fit_trail(&[menu.title]) } else { fit_trail(&trail) };
        }
        for row in cur.rows {
            if let Act::Sub(next) = row.act {
                let mut next_trail = trail.clone();
                next_trail.push(next.title);
                queue.push_back((next, next_trail));
            }
        }
    }
    fit_trail(&[menu.title])
}

pub fn can_host_apps() -> bool {
    #[cfg(feature = "wayland")]
    {
        flipper_ui::sway::available()
    }
    #[cfg(not(feature = "wayland"))]
    {
        false
    }
}

/// The rows of `menu` this machine has: everything, less what it cannot do.
pub fn rows(menu: &'static Menu) -> Vec<&'static Row> {
    rows_on(menu, flipper_ui::system::has_stock_os)
}

fn rows_on(menu: &'static Menu, has_stock_os: fn() -> bool) -> Vec<&'static Row> {
    #[cfg(feature = "remote")]
    if std::ptr::eq(menu, &WEB_KVM) {
        return kvm_rows(&flipper_ui::remote::Certificate::current());
    }
    let mut vault = None;
    let modems = || modem_entries().len();
    menu.rows
        .iter()
        .filter(|r| match r.act {
            Act::RebootToStock => has_stock_os(),
            Act::Detail(Detail::Update) => flipper_ui::ota::available() || super::render_demo::on(),
            Act::Apps | Act::Manager | Act::HostApp(_) => {
                can_host_apps() || super::render_demo::on()
            }
            Act::FbApp { check_bin: Some(p), .. } if Path::new("/usr/share/APPLaunch").exists() => {
                Path::new(p).exists() || super::render_demo::on()
            }
            Act::SearchEngine if Path::new("/usr/share/APPLaunch").exists() => {
                Path::new("/usr/bin/cha").exists() || super::render_demo::on()
            }
            // In a menu that uses the set, the offer goes once the set is in.
            Act::Package(i) if std::ptr::eq(menu, &BROWSER) => {
                if super::render_demo::on() {
                    false
                } else {
                    Path::new("/usr/share/APPLaunch").exists() && !super::packages::installed(i)
                }
            }
            // A submenu made only of programs or hosted apps this machine lacks would open empty.
            Act::Sub(sub) if !std::ptr::eq(sub, &WEB_KVM) && !sub.rows.is_empty() => {
                !rows(sub).is_empty()
            }
            Act::Vault(row) => {
                let (state, login) = *vault
                    .get_or_insert_with(|| (super::vault::state(), super::vault::with_login()));
                row.shown(state, login)
            }
            Act::Detail(Detail::Modem) => {
                !modem_entries().is_empty() && !flipper_ui::mm::modems().is_empty()
            }
            _ => true,
        })
        .flat_map(|r| {
            std::iter::repeat_n(r, if matches!(r.stat, Stat::Modem) { modems() } else { 1 })
        })
        .collect()
}

/// The Network menu's `5G Modem` entries, from what ModemManager last said.
pub fn modem_entries() -> Vec<flipper_ui::modem::Entry> {
    type Held = Option<(u64, std::time::Instant, Vec<flipper_ui::modem::Entry>)>;
    thread_local! {
        static HELD: std::cell::RefCell<Held> = const { std::cell::RefCell::new(None) };
    }
    let generation = flipper_ui::mm::generation();
    HELD.with_borrow_mut(|held| match held {
        Some((at, read, entries))
            if *at == generation && read.elapsed() < std::time::Duration::from_secs(1) =>
        {
            entries.clone()
        }
        _ => {
            let entries =
                flipper_ui::modem::entries(&flipper_ui::mm::modems(), flipper_ui::mm::m2_blocked());
            *held = Some((generation, std::time::Instant::now(), entries.clone()));
            entries
        }
    })
}

/// Which modem the `5G Modem` row at `selected` opens: the entry's port name,
/// or empty when there is no modem.
pub fn modem_key(visible: &[&'static Row], selected: i32) -> String {
    let nth = visible
        .iter()
        .take(selected.max(0) as usize)
        .filter(|r| matches!(r.stat, Stat::Modem))
        .count();
    modem_entries().get(nth).map(|e| e.key.clone()).unwrap_or_default()
}

/// [`apply_menu`] for the menu on top of `stack`, with the path that was taken to it:
/// a menu under more than one parent (Web KVM) keeps the one the user came by.
pub fn apply_stack(screen: &Root, stack: &[(&'static Menu, i32, i32)], net: &flipper_ui::net::Net) {
    let Some(&(menu, _, _)) = stack.last() else { return };
    apply_menu(screen, menu, net);
    screen.set_breadcrumb(stack_trail(stack).as_str().into());
}

pub fn refresh_stack(
    screen: &Root,
    stack: &[(&'static Menu, i32, i32)],
    net: &flipper_ui::net::Net,
) {
    let heading = screen.get_breadcrumb();
    apply_stack(screen, stack, net);
    if screen.get_screen() != flipper_ui::ui::Screen::Menu {
        screen.set_breadcrumb(heading);
    }
}

/// The menu icon of an app category, by its folder's name.
pub fn folder_glyph(name: &str) -> i32 {
    match name {
        "Games" => 27,
        "Media" => 21,
        "Network" => 17,
        "Runtimes" => 35,
        "SDR" => 11,
        "System" => 22,
        "Test Tools" => 6,
        "Tools" => 50,
        "USB" => 37,
        "Wireless" => 12,
        _ => 14,
    }
}

pub fn apply_menu(screen: &Root, menu: &'static Menu, net: &flipper_ui::net::Net) {
    let modems = modem_entries();
    let mut nth_modem = 0;
    let scrolls = rows(menu).len() > flipper_ui::theme::count::LIST_VISIBLE_ROWS as usize;
    let items: Vec<ListItem> = rows(menu)
        .iter()
        .map(|r| {
            let (tag, status) = if matches!(r.stat, Stat::Modem) {
                nth_modem += 1;
                let (tag, status) = modems
                    .get(nth_modem - 1)
                    .map(|e| (e.tag.clone(), e.status.clone()))
                    .unwrap_or_default();
                (tag, if net.airplane { "Airplane Mode".into() } else { status })
            } else {
                (String::new(), row_status(&r.stat, net))
            };
            let (chevrons, value) = chevrons_of(&status);
            let (at_start, at_end) = row_ends(&r.stat);
            let status = if chevrons == 0 {
                let room = flipper_ui::layout::menu_status_room(r.label, &tag, r.icon > 0, scrolls);
                flipper_ui::layout::menu_status(&status, room)
            } else {
                status
            };
            ListItem {
                label: r.label.into(),
                tag: tag.as_str().into(),
                status: status.as_str().into(),
                icon: r.icon,
                picture: Default::default(),
                frames: r.frames,
                chevrons,
                value: value.as_str().into(),
                at_start,
                at_end,
                dim: false,
                off: false,
                bar: false,
                bar_fill: 0.0,
                bar_text_x: 0.0,
                drill: is_dropdown(&r.act),
            }
        })
        .collect();
    screen.set_total(items.len() as i32);
    screen.set_items(slint::ModelRc::new(slint::VecModel::from(items)));
    screen.set_breadcrumb(menu_trail(menu).as_str().into());
}

/// Idle dashboard softkeys aligned 1:1 over physical keys `4`, `5`, `6`, `7`, `8`:
///   [4] Wi-Fi  [5] Menu  [6] Term (Flipper 45x14)  [7] SysMon  [8] Kali Arsenal
/// The app a [`Act::HostApp`] row names, among those found: resolved strictly by
/// namespaced `AppId`, key, or bundle file name (never by display `title`, and never
/// matching an `m5:` `.deb` entry).
pub fn find_host_app(apps: &[flipper_ui::app::AppEntry], name: &str) -> Option<usize> {
    use flipper_ui::app::AppNamespace;
    if let Some((ns, _)) = AppNamespace::parse_prefixed(name) {
        if ns == AppNamespace::M5 {
            return None;
        }
        return flipper_ui::app::resolve_target(apps, name);
    }
    let fap = format!("{name}.fap.sh");
    let suffix = format!("-{name}");
    let want_cz =
        format!("cz:{}", flipper_ui::app::slugify(name.strip_prefix("cz-").unwrap_or(name)));
    let want_fap = format!("fap:{}", flipper_ui::app::slugify(name));
    apps.iter().position(|a| {
        a.namespace() != AppNamespace::M5
            && (a.app_id() == want_cz
                || a.app_id() == want_fap
                || a.key == name
                || a.key.ends_with(&suffix)
                || a.bundle.file_name().is_some_and(|n| n == name || n == fap.as_str()))
    })
}

pub enum Act {
    Sub(&'static Menu),
    Airplane,
    Apps,
    Manager,
    HostApp(&'static str),
    Reboot,
    RebootToStock,
    Shutdown,
    Detail(Detail),
    Wifi,
    Theme,
    AppScale,
    Backlight,
    LcdTimeout,
    EscHold,
    TempUnit,
    PowerUnit,
    LowBattery,
    LockScreen,
    /// `Security -> Unlock With`: keys, or the login password.
    LockMode,
    /// `Security -> Auto-Lock`: how long unused before the device locks.
    AutoLock,
    /// `Security -> Lock at Boot`.
    LockAtBoot,
    ShowClock,
    Speaker,
    TimeZone,
    TimeFormat,
    AutoTime,
    SetTime,
    /// `Security -> Login Password`: change it.
    ChangePassword,
    /// `Security -> SSH`: keys only, passwords too, or off.
    SshLogin,
    GeneratePassword,
    ChangeVncPassword,
    GenerateVncPassword,
    ShowVncPassword,
    VncEncryption,
    QrClipboard,
    RotateHostKeys,
    /// `Security -> sudo`: asks for the password, or not.
    SudoMode,
    /// `Security -> Harden`: the drop-box preset, all at once.
    Harden,
    /// `Security -> Undo Harden`: the image defaults again, for testing.
    UndoHarden,
    Audio,
    Rail(cz::Rail),
    UsbGadget,
    HdmiMode,
    KbdLayout,
    DesktopInput,
    DesktopVnc,
    DesktopWs,
    DesktopLayout,
    DesktopAudioSink,
    DesktopRes,
    DesktopLaunch(&'static str),
    Stealth,
    WebKvm,
    #[cfg(feature = "remote")]
    KvmHttps(HttpsAction),
    /// Type your own Web KVM PIN.
    KvmPinSet,
    /// Whether turning the Web KVM on makes a new PIN.
    KvmPinRotate,
    /// A new Web KVM PIN now.
    KvmPinNew,
    Sharing,
    ShareUplink,
    TunnelRow(super::tunnel::TunnelRow),
    Vault(super::vault::Row),
    CapUart,
    SearchEngine,
    /// Open the commit-matched documentation tree in Chawan (`cz-browser`).
    HelpDocs,
    /// A row of the Text Editor menu: select the editor, or offer to install it.
    Editor(usize),
    /// Offer to install `packages::PACKAGES[i]`. Installed, it does nothing.
    Package(usize),
    FbApp {
        prog: &'static str,
        args: &'static [&'static str],
        check_bin: Option<&'static str>,
    },
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Detail {
    System,
    About,
    Desktop,
    Ethernet,
    Routing,
    Disk,
    Battery,
    Modem,
    Update,
    Revisions,
    Sharing,
    Session,
    QrFerry,
}

impl Detail {
    pub fn title(self) -> &'static str {
        match self {
            Detail::System => "System info",
            Detail::About => "About",
            Detail::Desktop => "Desktop info",
            Detail::Ethernet => "Ethernet",
            Detail::Routing => "Routing info",
            Detail::Disk => "Disk info",
            Detail::Battery => "Battery info",
            Detail::Update => "Update Kali CZ",
            Detail::Modem => "5G Modem",
            Detail::Revisions => "Software Revisions",
            Detail::Sharing => "Sharing info",
            Detail::Session => "Engagement Session",
            Detail::QrFerry => "QR Ferry",
        }
    }
}

pub enum Stat {
    None,
    Airplane,
    Wifi,
    Theme,
    AppScale,
    Backlight,
    LcdTimeout,
    EscHold,
    TempUnit,
    PowerUnit,
    LowBattery,
    Update,
    Audio,
    Bluetooth,
    Rail(cz::Rail),
    UsbGadget,
    UsbSummary,
    HdmiMode,
    KbdLayout,
    DesktopMain,
    DesktopVnc,
    VncPassword,
    VncEncryption,
    DesktopWs,
    DesktopLayout,
    DesktopAudioSink,
    DesktopRes,
    Stealth,
    WebKvm,
    #[cfg(feature = "remote")]
    KvmHttps,
    KvmPin,
    KvmPinRotate,
    KvmMenu,
    #[cfg(feature = "remote")]
    KvmCertificate,
    Sharing,
    SharingSummary,
    ShareUplink,
    LinksSummary,
    TunnelSummary,
    TunnelRow(super::tunnel::TunnelRow),
    Vault(super::vault::Row),
    CapUart,
    Ethernet,
    SearchEngine,
    TextEditor,
    Editor(usize),
    Package(usize),
    Modem,
    LockMode,
    AutoLock,
    LockAtBoot,
    ShowClock,
    Speaker,
    TimeZone,
    TimeFormat,
    AutoTime,
    Date,
    /// A line of the Security menu's status part.
    Security(super::security::Item),
    /// A summary status on a top-level `Settings -> Security` category row.
    SecuritySummary(super::security::Summary),
    /// The active session's name, or that the vault is locked.
    SessionSummary,
}

pub struct Row {
    pub label: &'static str,
    pub icon: i32,
    pub frames: i32,
    pub stat: Stat,
    pub act: Act,
}

pub struct Menu {
    pub title: &'static str,
    pub rows: &'static [Row],
}

#[rustfmt::skip]
const FIELD_CAMERA_ENTRY: Row = Row { label: "Field Camera", icon: 60, frames: 1, stat: Stat::None, act: Act::HostApp("field-camera") };

/// Network reconnaissance and topology discovery
/// (`Kali Arsenal -> Recon & Mapping`).
#[rustfmt::skip]
pub static KALI_RECON: Menu = Menu {
    title: "Recon & Mapping",
    rows: &[
        Row { label: "Looking Glass", icon: 23, frames: 1, stat: Stat::None, act: Act::HostApp("lookglass") },
        Row { label: "Net Map", icon: 56, frames: 1, stat: Stat::None, act: Act::HostApp("netmap") },
        Row { label: "Jack Profiler", icon: 13, frames: 1, stat: Stat::None, act: Act::HostApp("jack") },
        FIELD_CAMERA_ENTRY,
    ],
};

/// Packet inspection and capture, and VPN/proxy pivoting
/// (`Kali Arsenal -> Packets & Tunnels`).
#[rustfmt::skip]
pub static KALI_PACKETS: Menu = Menu {
    title: "Packets & Tunnels",
    rows: &[
        Row { label: "Packet Lens", icon: 24, frames: 1, stat: Stat::None, act: Act::HostApp("pktlens") },
        TUNNEL_VPN_ENTRY,
    ],
};

#[rustfmt::skip]
pub static KALI_CAPS: Menu = Menu {
    title: "Cap Expansion",
    rows: &[
        Row { label: "NFC", icon: 61, frames: 1, stat: Stat::None, act: Act::HostApp("cz:nfc") },
        Row { label: "Sub-GHz Scout", icon: 62, frames: 1, stat: Stat::None, act: Act::HostApp("cz:subghz") },
        Row { label: "GNSS & Time", icon: 63, frames: 1, stat: Stat::None, act: Act::HostApp("cz:timesync") },
        Row { label: "Mesh", icon: 64, frames: 1, stat: Stat::None, act: Act::HostApp("cz:mesh") },
        Row { label: "Wardrive", icon: 65, frames: 1, stat: Stat::None, act: Act::HostApp("cz:wardrive") },
        Row { label: "LoRa Inspector", icon: 66, frames: 1, stat: Stat::None, act: Act::HostApp("cz:loramon") },
    ],
};

/// Bluetooth/BLE, LIRC infrared, RTL-SDR, and 14-pin Cap RF tools
/// (`Kali Arsenal -> Wireless & RF`).
#[rustfmt::skip]
pub static KALI_WIRELESS: Menu = Menu {
    title: "Wireless & RF",
    rows: &[
        Row { label: "Bluetooth & BLE", icon: 58, frames: 1, stat: Stat::Bluetooth, act: Act::HostApp("bt-arsenal") },
        Row { label: "IR Arsenal", icon: 59, frames: 1, stat: Stat::None, act: Act::HostApp("ir-arsenal") },
        Row { label: "Radio SDR", icon: 11, frames: 1, stat: Stat::None, act: Act::HostApp("cz:radio") },
        Row { label: "Cap Expansion", icon: 35, frames: 1, stat: Stat::None, act: Act::Sub(&KALI_CAPS) },
    ],
};

/// Composite USB-C OTG attacks, live BT/USB HID injection, SPI flash, and bus probing
/// (`Kali Arsenal -> USB & Hardware`).
#[rustfmt::skip]
pub static KALI_USB_HW: Menu = Menu {
    title: "USB & Hardware",
    rows: &[
        Row { label: "USB Arsenal", icon: 37, frames: 1, stat: Stat::UsbSummary, act: Act::HostApp("usb-arsenal") },
        Row { label: "BT/USB HID Pad", icon: 38, frames: 1, stat: Stat::None, act: Act::HostApp("bt-hid-remote") },
        Row { label: "SPI Flash", icon: 35, frames: 1, stat: Stat::None, act: Act::HostApp("spiflash") },
        Row { label: "Probe Bench", icon: 15, frames: 1, stat: Stat::None, act: Act::HostApp("cz:probe") },
    ],
};

/// Terminal quick-launchers and Kali metapackage installer
/// (`Kali Arsenal -> CLI Toolsets`).
#[rustfmt::skip]
pub static KALI_CLI: Menu = Menu {
    title: "CLI Toolsets",
    rows: &[
        Row { label: "Engagement Session", icon: 18, frames: 1, stat: Stat::SessionSummary, act: Act::Detail(Detail::Session) },
        Row { label: "QR Ferry", icon: 51, frames: 1, stat: Stat::None, act: Act::Detail(Detail::QrFerry) },
        Row { label: "Kali QuickMenu", icon: 6, frames: 9, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &["/usr/bin/cz-kali-menu"], check_bin: None } },
        Row { label: "Kali Packages", icon: 4, frames: 10, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &["/usr/bin/cz-kali-pkgs"], check_bin: None } },
    ],
};

/// Single-screen 6-row `Kali Arsenal` hub (`LIST_VISIBLE_ROWS = 6`, zero scrolling),
/// with five focused offensive categories and `Flipper Zero Unleashed` at the bottom.
#[rustfmt::skip]
pub static KALI: Menu = Menu {
    title: "Kali Arsenal",
    rows: &[
        Row { label: "Recon & Mapping", icon: 5, frames: 10, stat: Stat::None, act: Act::Sub(&KALI_RECON) },
        Row { label: "Packets & Tunnels", icon: 49, frames: 1, stat: Stat::TunnelSummary, act: Act::Sub(&KALI_PACKETS) },
        Row { label: "Wireless & RF", icon: 12, frames: 1, stat: Stat::None, act: Act::Sub(&KALI_WIRELESS) },
        Row { label: "USB & Hardware", icon: 37, frames: 1, stat: Stat::UsbSummary, act: Act::Sub(&KALI_USB_HW) },
        Row { label: "CLI Toolsets", icon: 16, frames: 1, stat: Stat::None, act: Act::Sub(&KALI_CLI) },
        Row { label: "Flipper Zero Unleashed", icon: 2, frames: 1, stat: Stat::None, act: Act::HostApp("flipper-unleashed") },
    ],
};

#[rustfmt::skip]
pub static HARDWARE: Menu = Menu {
    title: "Cardputer HW",
    rows: &[
        Row { label: "Audio Volume", icon: 39, frames: 1, stat: Stat::Audio, act: Act::Audio },
        Row { label: "LCD Backlight", icon: 32, frames: 1, stat: Stat::Backlight, act: Act::Backlight },
        Row { label: "LCD Timeout", icon: 40, frames: 1, stat: Stat::LcdTimeout, act: Act::LcdTimeout },
        Row { label: "USB OTG Gadget", icon: 37, frames: 1, stat: Stat::UsbGadget, act: Act::UsbGadget },
        Row { label: "HDMI Desktop", icon: 1, frames: 1, stat: Stat::HdmiMode, act: Act::HdmiMode },
        Row { label: "EXT 5V Rail", icon: 33, frames: 1, stat: Stat::Rail(cz::Rail::Ext5v), act: Act::Rail(cz::Rail::Ext5v) },
        Row { label: "Grove 5V Out", icon: 33, frames: 1, stat: Stat::Rail(cz::Rail::Grove5v), act: Act::Rail(cz::Rail::Grove5v) },
        Row { label: "Grove Pin Mode", icon: 15, frames: 1, stat: Stat::Rail(cz::Rail::GroveMode), act: Act::Rail(cz::Rail::GroveMode) },
        Row { label: "14P USB Mux", icon: 37, frames: 1, stat: Stat::Rail(cz::Rail::UsbMux), act: Act::Rail(cz::Rail::UsbMux) },
        Row { label: "14P Cap UART", icon: 11, frames: 1, stat: Stat::CapUart, act: Act::CapUart },
    ],
};

#[cfg(feature = "remote")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpsAction {
    Enable,
    Disable,
    Fingerprint,
    Regenerate,
}

#[cfg(feature = "remote")]
impl HttpsAction {
    fn available(self, cert: &flipper_ui::remote::Certificate) -> bool {
        use flipper_ui::remote::Certificate;
        match self {
            Self::Enable => matches!(cert, Certificate::Off | Certificate::Saved),
            Self::Disable => matches!(cert, Certificate::Local),
            Self::Fingerprint => !matches!(cert, Certificate::Off),
            Self::Regenerate => matches!(cert, Certificate::Local | Certificate::Saved),
        }
    }
}

#[cfg(feature = "remote")]
fn kvm_rows(cert: &flipper_ui::remote::Certificate) -> Vec<&'static Row> {
    WEB_KVM
        .rows
        .iter()
        .filter(|row| match row.act {
            Act::KvmHttps(action) => action.available(cert),
            _ => true,
        })
        .collect()
}

#[rustfmt::skip]
pub static WEB_KVM: Menu = Menu {
    title: "Web KVM (:8899)",
    rows: &[
        Row { label: "Mode", icon: 1, frames: 1, stat: Stat::WebKvm, act: Act::WebKvm },
        Row { label: "PIN", icon: 25, frames: 1, stat: Stat::KvmPin, act: Act::KvmPinSet },
        Row { label: "New PIN", icon: 26, frames: 1, stat: Stat::KvmPinRotate, act: Act::KvmPinRotate },
        Row { label: "Regenerate PIN", icon: 27, frames: 1, stat: Stat::None, act: Act::KvmPinNew },
        #[cfg(feature = "remote")]
        Row { label: "HTTPS", icon: 28, frames: 1, stat: Stat::KvmHttps, act: Act::KvmHttps(HttpsAction::Enable) },
        #[cfg(feature = "remote")]
        Row { label: "HTTPS", icon: 29, frames: 1, stat: Stat::KvmHttps, act: Act::KvmHttps(HttpsAction::Disable) },
        #[cfg(feature = "remote")]
        Row { label: "View fingerprint", icon: 24, frames: 1, stat: Stat::KvmCertificate, act: Act::KvmHttps(HttpsAction::Fingerprint) },
        #[cfg(feature = "remote")]
        Row { label: "Regenerate certificate", icon: 30, frames: 1, stat: Stat::None, act: Act::KvmHttps(HttpsAction::Regenerate) },
    ],
};

const WEB_KVM_ENTRY: Row =
    Row { label: "Web KVM", icon: 1, frames: 1, stat: Stat::KvmMenu, act: Act::Sub(&WEB_KVM) };

/// Single-screen 6-row `Tunnel / VPN` controller (`LIST_VISIBLE_ROWS = 6`, zero scrolling).
#[rustfmt::skip]
pub static TUNNEL_VPN: Menu = Menu {
    title: "Tunnel / VPN",
    rows: &[
        Row { label: "Scene", icon: 50, frames: 1, stat: Stat::TunnelRow(super::tunnel::TunnelRow::Scene), act: Act::TunnelRow(super::tunnel::TunnelRow::Scene) },
        Row { label: "Profile", icon: 42, frames: 1, stat: Stat::TunnelRow(super::tunnel::TunnelRow::Profile), act: Act::TunnelRow(super::tunnel::TunnelRow::Profile) },
        Row { label: "Scan QR to Import Profile", icon: 51, frames: 1, stat: Stat::None, act: Act::TunnelRow(super::tunnel::TunnelRow::ScanQr) },
        Row { label: "Profile Storage", icon: 18, frames: 1, stat: Stat::TunnelRow(super::tunnel::TunnelRow::Storage), act: Act::TunnelRow(super::tunnel::TunnelRow::Storage) },
        Row { label: "Verify Tunnel Exit & DNS", icon: 47, frames: 1, stat: Stat::None, act: Act::TunnelRow(super::tunnel::TunnelRow::VerifyExit) },
        Row { label: "Captive Portal Login (2m)", icon: 52, frames: 1, stat: Stat::TunnelRow(super::tunnel::TunnelRow::PortalGrace), act: Act::TunnelRow(super::tunnel::TunnelRow::PortalGrace) },
    ],
};

const TUNNEL_VPN_ENTRY: Row = Row {
    label: "Tunnel / VPN",
    icon: 49,
    frames: 1,
    stat: Stat::TunnelSummary,
    act: Act::Sub(&TUNNEL_VPN),
};

/// Wired Ethernet/OTG, Bluetooth, cellular modem, USB gadget, airplane kill-switch,
/// and routing diagnostics (`Network -> Links & Radios`).
#[rustfmt::skip]
pub static NETWORK_LINKS: Menu = Menu {
    title: "Links & Radios",
    rows: &[
        Row { label: "Airplane mode", icon: 9, frames: 10, stat: Stat::Airplane, act: Act::Airplane },
        Row { label: "Ethernet / OTG", icon: 13, frames: 1, stat: Stat::Ethernet, act: Act::Detail(Detail::Ethernet) },
        Row { label: "Bluetooth", icon: 58, frames: 1, stat: Stat::Bluetooth, act: Act::HostApp("bt-arsenal") },
        Row { label: "5G Modem", icon: 11, frames: 1, stat: Stat::Modem, act: Act::Detail(Detail::Modem) },
        Row { label: "USB OTG Gadget", icon: 37, frames: 1, stat: Stat::UsbGadget, act: Act::UsbGadget },
        Row { label: "Routing info", icon: 55, frames: 1, stat: Stat::None, act: Act::Detail(Detail::Routing) },
    ],
};

/// Wi-Fi hotspot / LAN connection sharing, uplink routing, and connected clients / QR
/// (`Network -> Net Sharing`).
#[rustfmt::skip]
pub static NET_SHARING: Menu = Menu {
    title: "Net Sharing",
    rows: &[
        Row { label: "Mode", icon: 17, frames: 1, stat: Stat::Sharing, act: Act::Sharing },
        Row { label: "Uplink", icon: 53, frames: 1, stat: Stat::ShareUplink, act: Act::ShareUplink },
        Row { label: "Sharing info", icon: 10, frames: 1, stat: Stat::None, act: Act::Detail(Detail::Sharing) },
    ],
};

/// Single-screen 6-row `Network` hub (`LIST_VISIBLE_ROWS = 6`, zero scrolling),
/// keeping `Wi-Fi` and `Stealth mode` direct at top and bottom.
#[rustfmt::skip]
pub static NETWORK: Menu = Menu {
    title: "Network",
    rows: &[
        Row { label: "Wi-Fi", icon: 12, frames: 1, stat: Stat::Wifi, act: Act::Wifi },
        Row { label: "Links & Radios", icon: 13, frames: 1, stat: Stat::LinksSummary, act: Act::Sub(&NETWORK_LINKS) },
        Row { label: "Net Sharing", icon: 17, frames: 1, stat: Stat::SharingSummary, act: Act::Sub(&NET_SHARING) },
        TUNNEL_VPN_ENTRY,
        WEB_KVM_ENTRY,
        Row { label: "Stealth mode", icon: 48, frames: 1, stat: Stat::Stealth, act: Act::Stealth },
    ],
};

#[rustfmt::skip]
pub static VNC_PASSWORD: Menu = Menu {
    title: "VNC Password",
    rows: &[
        Row { label: "Show Password", icon: 10, frames: 1, stat: Stat::None, act: Act::ShowVncPassword },
        Row { label: "Change Password", icon: 42, frames: 1, stat: Stat::None, act: Act::ChangeVncPassword },
        Row { label: "Generate Password", icon: 27, frames: 1, stat: Stat::None, act: Act::GenerateVncPassword },
        Row { label: "Encryption", icon: 35, frames: 1, stat: Stat::VncEncryption, act: Act::VncEncryption },
    ],
};

#[rustfmt::skip]
pub static DESKTOP: Menu = Menu {
    title: "Kali Desktop",
    rows: &[
        Row { label: "Input (Kbd + Mouse)", icon: 38, frames: 1, stat: Stat::None, act: Act::DesktopInput },
        Row { label: "Desktop info", icon: 10, frames: 1, stat: Stat::None, act: Act::Detail(Detail::Desktop) },
        Row { label: "Desktop Mode", icon: 32, frames: 1, stat: Stat::HdmiMode, act: Act::HdmiMode },
        Row { label: "Remote VNC (:5900)", icon: 17, frames: 1, stat: Stat::DesktopVnc, act: Act::DesktopVnc },
        Row { label: "VNC Password", icon: 42, frames: 1, stat: Stat::VncPassword, act: Act::Sub(&VNC_PASSWORD) },
        Row { label: "Workspace", icon: 14, frames: 1, stat: Stat::DesktopWs, act: Act::DesktopWs },
        Row { label: "Window Layout", icon: 8, frames: 1, stat: Stat::DesktopLayout, act: Act::DesktopLayout },
        Row { label: "Audio Output", icon: 39, frames: 1, stat: Stat::DesktopAudioSink, act: Act::DesktopAudioSink },
        Row { label: "Display Mode", icon: 8, frames: 1, stat: Stat::DesktopRes, act: Act::DesktopRes },
        Row { label: "Open Terminal", icon: 16, frames: 1, stat: Stat::None, act: Act::DesktopLaunch("launch-term") },
        Row { label: "Open App Menu", icon: 3, frames: 9, stat: Stat::None, act: Act::DesktopLaunch("launch-menu") },
        Row { label: "Open Web Browser", icon: 5, frames: 10, stat: Stat::None, act: Act::DesktopLaunch("launch-browser") },
        Row { label: "Tiling Tutorial", icon: 10, frames: 1, stat: Stat::None, act: Act::DesktopLaunch("launch-tutorial") },
    ],
};

/// Chawan, the text web browser, in cz-term. Its soft keys there are Back, URL,
/// Links and Search; `--hud` shows them, as apps from the menu open full screen.
#[rustfmt::skip]
pub static BROWSER: Menu = Menu {
    title: "Web Browser",
    rows: &[
        Row { label: "Install Browser", icon: 23, frames: 1, stat: Stat::Package(super::packages::BROWSER), act: Act::Package(super::packages::BROWSER) },
        Row { label: "Start Page", icon: 23, frames: 1, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &["--hud", "/usr/bin/cz-browser"], check_bin: Some("/usr/bin/cha") } },
        Row { label: "Bookmarks", icon: 14, frames: 1, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &["--hud", "/usr/bin/cz-browser", "--bookmarks"], check_bin: Some("/usr/bin/cha") } },
        Row { label: "Search Engine", icon: 24, frames: 1, stat: Stat::SearchEngine, act: Act::SearchEngine },
        Row { label: "Browser Help", icon: 10, frames: 1, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &["--hud", "/usr/bin/cz-browser", "about:chawan"], check_bin: Some("/usr/bin/cha") } },
        Row { label: "Browser Settings", icon: 22, frames: 1, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &["/usr/bin/cz-browser", "--settings"], check_bin: Some("/usr/bin/cha") } },
    ],
};

/// The editors that terminal programs can open. Their order is `text_editor::EDITORS`.
#[rustfmt::skip]
pub static EDITORS: Menu = Menu {
    title: "Text Editor",
    rows: &[
        Row { label: "vim", icon: 16, frames: 1, stat: Stat::Editor(0), act: Act::Editor(0) },
        Row { label: "nano", icon: 16, frames: 1, stat: Stat::Editor(1), act: Act::Editor(1) },
        Row { label: "Neovim", icon: 16, frames: 1, stat: Stat::Editor(2), act: Act::Editor(2) },
        Row { label: "micro", icon: 16, frames: 1, stat: Stat::Editor(3), act: Act::Editor(3) },
        Row { label: "Helix", icon: 16, frames: 1, stat: Stat::Editor(4), act: Act::Editor(4) },
    ],
};

/// Software the system does not need, to install by choice. The first rows are
/// `packages::PACKAGES`, in its order.
#[rustfmt::skip]
pub static PACKAGES: Menu = Menu {
    title: "Extra Packages",
    rows: &[
        Row { label: "Web Browser", icon: 23, frames: 1, stat: Stat::Package(0), act: Act::Package(0) },
        Row { label: "Man Pages", icon: 10, frames: 1, stat: Stat::Package(1), act: Act::Package(1) },
        Row { label: "tldr Pages", icon: 10, frames: 1, stat: Stat::Package(2), act: Act::Package(2) },
        Row { label: "Git", icon: 16, frames: 1, stat: Stat::Package(3), act: Act::Package(3) },
        Row { label: "Build Tools", icon: 16, frames: 1, stat: Stat::Package(4), act: Act::Package(4) },
        Row { label: "Search Tools", icon: 24, frames: 1, stat: Stat::Package(5), act: Act::Package(5) },
        Row { label: "Python Dev", icon: 16, frames: 1, stat: Stat::Package(6), act: Act::Package(6) },
        Row { label: "sing-box", icon: 54, frames: 1, stat: Stat::Package(7), act: Act::Package(7) },
        Row { label: "Ligolo-ng", icon: 55, frames: 1, stat: Stat::Package(8), act: Act::Package(8) },
        Row { label: "Tailscale", icon: 56, frames: 1, stat: Stat::Package(9), act: Act::Package(9) },
        Row { label: "Tor", icon: 57, frames: 1, stat: Stat::Package(10), act: Act::Package(10) },
        Row { label: "Meshtastic Daemon", icon: 64, frames: 1, stat: Stat::Package(11), act: Act::Package(11) },
        Row { label: "NFC Freefare Tools", icon: 61, frames: 1, stat: Stat::Package(12), act: Act::Package(12) },
        Row { label: "Text Editors", icon: 16, frames: 1, stat: Stat::TextEditor, act: Act::Sub(&EDITORS) },
        Row { label: "Kali Packages", icon: 4, frames: 10, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &["/usr/bin/cz-kali-pkgs"], check_bin: None } },
    ],
};

/// Device lock behaviour (`Settings -> Security -> Device Lock`).
/// Holding `Tab` locks the device from anywhere, so this submenu focuses on how
/// and when the lock engages.
#[rustfmt::skip]
pub static SECURITY_LOCK: Menu = Menu {
    title: "Device Lock",
    rows: &[
        Row { label: "Unlock With", icon: 28, frames: 1, stat: Stat::LockMode, act: Act::LockMode },
        Row { label: "Auto-Lock", icon: 40, frames: 1, stat: Stat::AutoLock, act: Act::AutoLock },
        Row { label: "Lock at Boot", icon: 41, frames: 1, stat: Stat::LockAtBoot, act: Act::LockAtBoot },
    ],
};

/// Account credentials, `sudo` password enforcement, and SSH login policy
/// (`Settings -> Security -> Login & Access`).
#[rustfmt::skip]
pub static SECURITY_ACCESS: Menu = Menu {
    title: "Login & Access",
    rows: &[
        Row { label: "Login Password", icon: 42, frames: 1, stat: Stat::Security(super::security::Item::Password), act: Act::ChangePassword },
        Row { label: "Generate Password", icon: 27, frames: 1, stat: Stat::None, act: Act::GeneratePassword },
        Row { label: "sudo", icon: 35, frames: 1, stat: Stat::Security(super::security::Item::Sudo), act: Act::SudoMode },
        Row { label: "SSH", icon: 43, frames: 1, stat: Stat::Security(super::security::Item::Ssh), act: Act::SshLogin },
        Row { label: "Regenerate SSH Host Keys", icon: 30, frames: 1, stat: Stat::None, act: Act::RotateHostKeys },
        Row { label: "VNC Password", icon: 42, frames: 1, stat: Stat::VncPassword, act: Act::Sub(&VNC_PASSWORD) },
    ],
};

/// External network and USB attack surface (`Settings -> Security -> Network & USB`),
/// with live status and direct controls for Stealth Mode, Web KVM, and USB OTG Gadget.
#[rustfmt::skip]
pub static SECURITY_PORTS: Menu = Menu {
    title: "Network & USB",
    rows: &[
        Row { label: "Stealth mode", icon: 48, frames: 1, stat: Stat::Stealth, act: Act::Stealth },
        Row { label: "Web KVM", icon: 1, frames: 1, stat: Stat::Security(super::security::Item::WebKvm), act: Act::Sub(&WEB_KVM) },
        Row { label: "USB Gadget", icon: 37, frames: 1, stat: Stat::UsbGadget, act: Act::UsbGadget },
    ],
};

/// One-step drop-box hardening preset and factory-default reset
/// (`Settings -> Security -> Hardening`).
#[rustfmt::skip]
pub static SECURITY_HARDEN: Menu = Menu {
    title: "Hardening",
    rows: &[
        Row { label: "Harden", icon: 47, frames: 1, stat: Stat::None, act: Act::Harden },
        Row { label: "Undo Harden", icon: 44, frames: 1, stat: Stat::None, act: Act::UndoHarden },
    ],
};

#[rustfmt::skip]
pub static SECURITY_VAULT: Menu = Menu {
    title: "Encrypted Storage",
    rows: &[
        Row { label: "~/captures", icon: 18, frames: 1, stat: Stat::Vault(super::vault::Row::Status), act: Act::Vault(super::vault::Row::Status) },
        Row { label: "Vault Size", icon: 35, frames: 1, stat: Stat::Vault(super::vault::Row::Size), act: Act::Vault(super::vault::Row::Size) },
        Row { label: "Passphrase", icon: 42, frames: 1, stat: Stat::Vault(super::vault::Row::Passphrase), act: Act::Vault(super::vault::Row::Passphrase) },
        Row { label: "Create Vault", icon: 47, frames: 1, stat: Stat::None, act: Act::Vault(super::vault::Row::Create) },
        Row { label: "Unlock Vault", icon: 28, frames: 1, stat: Stat::None, act: Act::Vault(super::vault::Row::Unlock) },
        Row { label: "Lock Vault Now", icon: 29, frames: 1, stat: Stat::None, act: Act::Vault(super::vault::Row::Lock) },
        Row { label: "Lock with Screen", icon: 40, frames: 1, stat: Stat::Vault(super::vault::Row::LockWithScreen), act: Act::Vault(super::vault::Row::LockWithScreen) },
        Row { label: "Unlock with Screen", icon: 41, frames: 1, stat: Stat::Vault(super::vault::Row::UnlockWithScreen), act: Act::Vault(super::vault::Row::UnlockWithScreen) },
        Row { label: "Change Passphrase", icon: 42, frames: 1, stat: Stat::None, act: Act::Vault(super::vault::Row::Change) },
        Row { label: "Use Login Password", icon: 28, frames: 1, stat: Stat::None, act: Act::Vault(super::vault::Row::UseLogin) },
        Row { label: "Wipe PIN", icon: 29, frames: 1, stat: Stat::Vault(super::vault::Row::WipePin), act: Act::Vault(super::vault::Row::WipePin) },
        Row { label: "Remove Vault", icon: 44, frames: 1, stat: Stat::None, act: Act::Vault(super::vault::Row::Remove) },
    ],
};

#[rustfmt::skip]
pub static SECURITY: Menu = Menu {
    title: "Security",
    rows: &[
        Row { label: "Device Lock", icon: 29, frames: 1, stat: Stat::SecuritySummary(super::security::Summary::Lock), act: Act::Sub(&SECURITY_LOCK) },
        Row { label: "Login & Access", icon: 42, frames: 1, stat: Stat::SecuritySummary(super::security::Summary::Access), act: Act::Sub(&SECURITY_ACCESS) },
        Row { label: "Network & USB", icon: 17, frames: 1, stat: Stat::SecuritySummary(super::security::Summary::Ports), act: Act::Sub(&SECURITY_PORTS) },
        Row { label: "Encrypted Storage", icon: 18, frames: 1, stat: Stat::SecuritySummary(super::security::Summary::Vault), act: Act::Sub(&SECURITY_VAULT) },
        Row { label: "Hardening", icon: 47, frames: 1, stat: Stat::SecuritySummary(super::security::Summary::Harden), act: Act::Sub(&SECURITY_HARDEN) },
    ],
};

/// The menu with the rows of the 5V rails and the muxes.
pub fn is_hardware_menu(menu: &'static Menu) -> bool {
    std::ptr::eq(menu, &HARDWARE)
}

pub fn is_security_menu(menu: &'static Menu) -> bool {
    std::ptr::eq(menu, &SECURITY)
        || std::ptr::eq(menu, &SECURITY_LOCK)
        || std::ptr::eq(menu, &SECURITY_ACCESS)
        || std::ptr::eq(menu, &SECURITY_PORTS)
        || std::ptr::eq(menu, &SECURITY_VAULT)
        || std::ptr::eq(menu, &SECURITY_HARDEN)
}

pub fn is_network_menu(menu: &'static Menu) -> bool {
    std::ptr::eq(menu, &NETWORK)
        || std::ptr::eq(menu, &NETWORK_LINKS)
        || std::ptr::eq(menu, &NET_SHARING)
        || std::ptr::eq(menu, &TUNNEL_VPN)
        || std::ptr::eq(menu, &WEB_KVM)
}

pub fn lists_tunnel_profiles(menu: &'static Menu) -> bool {
    std::ptr::eq(menu, &TUNNEL_VPN) || std::ptr::eq(menu, &NET_SHARING)
}

pub fn is_kali_menu(menu: &'static Menu) -> bool {
    std::ptr::eq(menu, &KALI)
        || std::ptr::eq(menu, &KALI_RECON)
        || std::ptr::eq(menu, &KALI_PACKETS)
        || std::ptr::eq(menu, &KALI_WIRELESS)
        || std::ptr::eq(menu, &KALI_CAPS)
        || std::ptr::eq(menu, &KALI_USB_HW)
        || std::ptr::eq(menu, &KALI_CLI)
}

pub fn is_card_menu(menu: &'static Menu) -> bool {
    std::ptr::eq(menu, &KALI)
        || std::ptr::eq(menu, &DESKTOP)
        || std::ptr::eq(menu, &HARDWARE)
        || std::ptr::eq(menu, &NETWORK)
        || std::ptr::eq(menu, &BROWSER)
        || std::ptr::eq(menu, &SETTINGS)
}

pub fn card_menu(title: &str) -> Option<&'static Menu> {
    [&KALI, &DESKTOP, &HARDWARE, &NETWORK, &BROWSER, &SETTINGS]
        .into_iter()
        .find(|menu| menu.title == title)
}

/// Display brightness/timeout, volume and speaker, theme, and Flipper app scaling
/// (`Settings -> Display & Sound`).
#[rustfmt::skip]
pub static SETTINGS_DISPLAY: Menu = Menu {
    title: "Display & Sound",
    rows: &[
        Row { label: "LCD Backlight", icon: 32, frames: 1, stat: Stat::Backlight, act: Act::Backlight },
        Row { label: "LCD Timeout", icon: 40, frames: 1, stat: Stat::LcdTimeout, act: Act::LcdTimeout },
        Row { label: "Audio Volume", icon: 39, frames: 1, stat: Stat::Audio, act: Act::Audio },
        Row { label: "Speaker", icon: 39, frames: 1, stat: Stat::Speaker, act: Act::Speaker },
        Row { label: "UI Theme", icon: 32, frames: 1, stat: Stat::Theme, act: Act::Theme },
        Row { label: "App Scaling", icon: 32, frames: 1, stat: Stat::AppScale, act: Act::AppScale },
    ],
};

/// `Settings -> System -> Date & Time`.
#[rustfmt::skip]
pub static DATE_TIME: Menu = Menu {
    title: "Date & Time",
    rows: &[
        Row { label: "Show Clock", icon: 31, frames: 1, stat: Stat::ShowClock, act: Act::ShowClock },
        Row { label: "Time Zone", icon: 68, frames: 1, stat: Stat::TimeZone, act: Act::TimeZone },
        Row { label: "Time Format", icon: 69, frames: 1, stat: Stat::TimeFormat, act: Act::TimeFormat },
        Row { label: "Automatic Time", icon: 70, frames: 1, stat: Stat::AutoTime, act: Act::AutoTime },
        Row { label: "Set Date & Time", icon: 71, frames: 1, stat: Stat::Date, act: Act::SetTime },
    ],
};

/// External USB keyboard layout, how long `Esc` is held to quit an app, and the default
/// terminal text editor (`Settings -> Input & Editor`).
#[rustfmt::skip]
pub static SETTINGS_INPUT: Menu = Menu {
    title: "Input & Editor",
    rows: &[
        Row { label: "Ext. Kbd Layout", icon: 38, frames: 1, stat: Stat::KbdLayout, act: Act::KbdLayout },
        Row { label: "Hold Esc to Quit", icon: 40, frames: 1, stat: Stat::EscHold, act: Act::EscHold },
        Row { label: "Text Editor", icon: 16, frames: 1, stat: Stat::TextEditor, act: Act::Sub(&EDITORS) },
    ],
};

/// Installed app management, optional CLI package sets, and signed OTA updates
/// (`Settings -> Apps & Updates`).
#[rustfmt::skip]
pub static SETTINGS_APPS: Menu = Menu {
    title: "Apps & Updates",
    rows: &[
        Row { label: "App Manager", icon: 3, frames: 9, stat: Stat::None, act: Act::Manager },
        Row { label: "Extra Packages", icon: 4, frames: 10, stat: Stat::None, act: Act::Sub(&PACKAGES) },
        Row { label: "Update Kali CZ", icon: 45, frames: 1, stat: Stat::Update, act: Act::Detail(Detail::Update) },
    ],
};

/// Hardware/OS telemetry, battery health, storage usage, the clock, online help, and credits
/// (`Settings -> System`).
#[rustfmt::skip]
pub static SETTINGS_INFO: Menu = Menu {
    title: "System",
    rows: &[
        Row { label: "System info", icon: 35, frames: 1, stat: Stat::None, act: Act::Detail(Detail::System) },
        Row { label: "Battery info", icon: 33, frames: 1, stat: Stat::None, act: Act::Detail(Detail::Battery) },
        Row { label: "Disk info", icon: 18, frames: 1, stat: Stat::None, act: Act::Detail(Detail::Disk) },
        Row { label: "Date & Time", icon: 67, frames: 1, stat: Stat::None, act: Act::Sub(&DATE_TIME) },
        Row { label: "Help", icon: 10, frames: 1, stat: Stat::None, act: Act::HelpDocs },
        Row { label: "About", icon: 36, frames: 1, stat: Stat::None, act: Act::Detail(Detail::About) },
    ],
};

#[rustfmt::skip]
pub static SETTINGS_POWER: Menu = Menu {
    title: "Power",
    rows: &[
        Row { label: "Temperature", icon: 15, frames: 1, stat: Stat::TempUnit, act: Act::TempUnit },
        Row { label: "Power Flow", icon: 20, frames: 1, stat: Stat::PowerUnit, act: Act::PowerUnit },
        Row { label: "Low Battery Warning", icon: 33, frames: 1, stat: Stat::LowBattery, act: Act::LowBattery },
        Row { label: "Lock Screen", icon: 29, frames: 1, stat: Stat::None, act: Act::LockScreen },
        Row { label: "Reboot", icon: 26, frames: 1, stat: Stat::None, act: Act::Reboot },
        Row { label: "Reboot to M5 Stock OS", icon: 44, frames: 1, stat: Stat::None, act: Act::RebootToStock },
        Row { label: "Shutdown", icon: 41, frames: 1, stat: Stat::None, act: Act::Shutdown },
    ],
};

/// Top-level `Settings` hub: six focused categories fitting on the 6-row viewport
/// without scrolling.
#[rustfmt::skip]
pub static SETTINGS: Menu = Menu {
    title: "Settings",
    rows: &[
        Row { label: "Display & Sound", icon: 32, frames: 1, stat: Stat::None, act: Act::Sub(&SETTINGS_DISPLAY) },
        Row { label: "Input & Editor", icon: 38, frames: 1, stat: Stat::None, act: Act::Sub(&SETTINGS_INPUT) },
        Row { label: "Apps & Updates", icon: 3, frames: 9, stat: Stat::None, act: Act::Sub(&SETTINGS_APPS) },
        Row { label: "Security", icon: 46, frames: 1, stat: Stat::None, act: Act::Sub(&SECURITY) },
        Row { label: "System", icon: 35, frames: 1, stat: Stat::None, act: Act::Sub(&SETTINGS_INFO) },
        Row { label: "Power", icon: 41, frames: 1, stat: Stat::None, act: Act::Sub(&SETTINGS_POWER) },
    ],
};

/// Main menu combining Kali Linux (primary), Kali Desktop, CardputerZero HW, unified Apps, and Settings.
#[rustfmt::skip]
pub static MAIN: Menu = Menu {
    title: "",
    rows: &[
        Row { label: "Kali Arsenal", icon: 6, frames: 9, stat: Stat::None, act: Act::Sub(&KALI) },
        Row { label: "Kali Desktop", icon: 8, frames: 1, stat: Stat::DesktopMain, act: Act::Sub(&DESKTOP) },
        Row { label: "Cardputer HW", icon: 15, frames: 1, stat: Stat::None, act: Act::Sub(&HARDWARE) },
        Row { label: "Network", icon: 5, frames: 10, stat: Stat::None, act: Act::Sub(&NETWORK) },
        Row { label: "Apps", icon: 3, frames: 9, stat: Stat::None, act: Act::Apps },
        Row { label: "Web Browser", icon: 23, frames: 1, stat: Stat::None, act: Act::Sub(&BROWSER) },
        Row { label: "Camera", ..FIELD_CAMERA_ENTRY },
        Row { label: "QR Scanner", icon: 51, frames: 1, stat: Stat::None, act: Act::QrClipboard },
        Row { label: "QR Ferry", icon: 50, frames: 1, stat: Stat::None, act: Act::Detail(Detail::QrFerry) },
        Row { label: "Engagement Session", icon: 18, frames: 1, stat: Stat::SessionSummary, act: Act::Detail(Detail::Session) },
        Row { label: "M5 Launcher", icon: 2, frames: 1, stat: Stat::None, act: Act::FbApp { prog: "/usr/share/APPLaunch/bin/M5CardputerZero-APPLaunch", args: &[], check_bin: Some("/usr/share/APPLaunch/bin/M5CardputerZero-APPLaunch") } },
        Row { label: "Settings", icon: 7, frames: 10, stat: Stat::None, act: Act::Sub(&SETTINGS) },
    ],
};

pub(super) fn kvm_summary(mode: &str) -> String {
    #[cfg(feature = "remote")]
    if matches!(mode, "USB" | "LAN") {
        use flipper_ui::remote::Certificate;
        let protocol = match Certificate::current() {
            Certificate::Off | Certificate::Saved => "HTTP",
            Certificate::Local | Certificate::Managed => "HTTPS",
        };
        return format!("{mode} / {protocol}");
    }
    mode.into()
}

fn sharing_summary_status() -> String {
    let raw = cz::share_status();
    let mode = raw.trim_matches(['<', '>', ' ']);
    if matches!(mode, "Hotspot" | "To LAN")
        && super::tunnel::current_share_uplink_target() != "direct"
    {
        format!("{mode} + VPN")
    } else {
        mode.to_string()
    }
}

fn links_summary_status(net: &flipper_ui::net::Net) -> String {
    if net.airplane {
        return "Airplane".into();
    }
    let mut active = Vec::new();
    match flipper_ui::status::ethernet() {
        flipper_ui::Ethernet::Real => {
            active.push("ETH");
            if cz::usb_gadget_mode() != "off" {
                active.push("USB");
            }
        }
        flipper_ui::Ethernet::Usb => active.push("USB"),
        flipper_ui::Ethernet::Down => {
            if cz::usb_gadget_mode() != "off" {
                active.push("USB");
            }
        }
    }
    if modem_entries().iter().any(|e| e.status == "Connected") {
        active.push("5G");
    }
    if flipper_ui::audio::bluetooth_status() != "OFF" {
        active.push("BT");
    }
    active.join(" + ")
}

pub fn row_status(stat: &Stat, net: &flipper_ui::net::Net) -> String {
    if let Some(shown) = super::render_demo::row_status(stat) {
        return shown;
    }
    match stat {
        Stat::None => String::new(),
        Stat::Airplane => if net.airplane { "< ON >" } else { "< OFF >" }.into(),
        Stat::Ethernet => match flipper_ui::status::ethernet() {
            flipper_ui::Ethernet::Real => "Connected".into(),
            flipper_ui::Ethernet::Usb => "Connected (USB)".into(),
            flipper_ui::Ethernet::Down => "Not connected".into(),
        },
        Stat::Wifi => {
            if !net.wifi_enabled {
                "OFF".into()
            } else if !net.wifi_connected {
                "Not connected".into()
            } else if net.ssid.is_empty() {
                "Connected".into()
            } else {
                net.ssid.clone()
            }
        }
        Stat::Theme => flipper_ui::theme_choice::status_text(),
        Stat::AppScale => flipper_ui::scale::status_text(),
        Stat::Backlight => cz::backlight_status(),
        Stat::LcdTimeout => cz::lcd_timeout_status(),
        Stat::EscHold => super::esc_hold::status(),
        Stat::TempUnit => flipper_ui::status::temp_unit().status_text(),
        Stat::PowerUnit => flipper_ui::status::power_unit().status_text(),
        Stat::LowBattery => super::dropdown::Choice::LowBattery.status(),
        Stat::Update => super::restart_notice::row_status().into(),
        Stat::Audio => flipper_ui::audio::status(),
        Stat::Bluetooth => flipper_ui::audio::bluetooth_status(),
        Stat::Rail(rail) => rail.status(),
        Stat::UsbGadget => cz::usb_gadget_status(),
        Stat::UsbSummary => cz::usb_gadget_mode().to_uppercase(),
        Stat::HdmiMode => cz::hdmi_status(),
        Stat::KbdLayout => cz::kbd_layout_status(),
        Stat::DesktopMain => flipper_ui::desktop::main_menu_status(),
        Stat::DesktopVnc => flipper_ui::desktop::vnc_status(),
        Stat::VncPassword => super::vnc_password::status().into(),
        Stat::VncEncryption => super::dropdown::Choice::VncEncryption.status(),
        Stat::DesktopWs => flipper_ui::desktop::workspace_status(),
        Stat::DesktopLayout => flipper_ui::desktop::layout_status(),
        Stat::DesktopAudioSink => flipper_ui::desktop::audio_sink_status(),
        Stat::DesktopRes => flipper_ui::desktop::resolution_status(),
        Stat::Stealth => super::dropdown::Choice::Posture.status(),
        Stat::KvmMenu => kvm_summary(cz::web_kvm_status()),
        Stat::WebKvm => format!("< {} >", cz::web_kvm_status()),
        #[cfg(feature = "remote")]
        Stat::KvmHttps => {
            use flipper_ui::remote::Certificate;
            match Certificate::current() {
                Certificate::Off | Certificate::Saved => "< OFF >",
                Certificate::Local | Certificate::Managed => "< ON >",
            }
            .into()
        }
        #[cfg(feature = "remote")]
        Stat::KvmCertificate => {
            use flipper_ui::remote::Certificate;
            match Certificate::current() {
                Certificate::Managed => "Managed HTTPS",
                Certificate::Local | Certificate::Saved => "Self-signed",
                Certificate::Off => "",
            }
            .into()
        }
        Stat::KvmPin => super::kvm_pin::pin_status(),
        Stat::KvmPinRotate => super::kvm_pin::rotate_status(),
        Stat::Sharing => cz::share_status(),
        Stat::SharingSummary => sharing_summary_status(),
        Stat::ShareUplink => super::tunnel::share_uplink_status(),
        Stat::LinksSummary => links_summary_status(net),
        Stat::TunnelSummary => super::tunnel::summary_status(),
        Stat::TunnelRow(row) => super::tunnel::row_status(*row),
        Stat::Vault(row) => super::vault::row_status(*row),
        Stat::CapUart => cz::cap_uart_status(),
        Stat::SearchEngine => super::search_engine::status(),
        Stat::TextEditor => super::text_editor::status(),
        Stat::Editor(i) => super::text_editor::row_status(*i),
        Stat::Package(i) => super::packages::row_status(*i),
        Stat::Modem => String::new(),
        Stat::LockMode => super::dropdown::Choice::Unlock.status(),
        Stat::AutoLock => super::security::auto_lock_status(),
        Stat::LockAtBoot => super::security::lock_at_boot_status(),
        Stat::ShowClock => if flipper_ui::clock::shown() { "< ON >" } else { "< OFF >" }.into(),
        Stat::Speaker => if cz_hub::speaker::on() { "< ON >" } else { "< OFF >" }.into(),
        Stat::TimeZone => super::dropdown::Choice::TimeZone.status(),
        Stat::TimeFormat => {
            if flipper_ui::clock::twelve_hour() { "< 12h >" } else { "< 24h >" }.into()
        }
        Stat::AutoTime => super::datetime::automatic_status().into(),
        Stat::Date => super::datetime::date_status(),
        Stat::Security(item) => super::security::item_status(*item),
        Stat::SecuritySummary(summary) => super::security::summary_status(*summary),
        Stat::SessionSummary => super::session::menu_summary(),
    }
}

fn row_ends(stat: &Stat) -> (bool, bool) {
    match stat {
        Stat::Backlight => cz::backlight_ends(),
        Stat::LcdTimeout => cz::lcd_timeout_ends(),
        Stat::EscHold => super::esc_hold::ends(),
        Stat::AutoLock => super::security::auto_lock_ends(),
        Stat::Audio => flipper_ui::audio::ends(),
        _ => (false, false),
    }
}

/// The rows whose value is picked from a dropdown rather than stepped through.
pub fn dropdown_of(act: &Act) -> Option<super::dropdown::Choice> {
    match act {
        Act::LockMode => Some(super::dropdown::Choice::Unlock),
        Act::SshLogin => Some(super::dropdown::Choice::Ssh),
        Act::SudoMode => Some(super::dropdown::Choice::Sudo),
        Act::VncEncryption => Some(super::dropdown::Choice::VncEncryption),
        Act::LowBattery => Some(super::dropdown::Choice::LowBattery),
        Act::Stealth => Some(super::dropdown::Choice::Posture),
        Act::TimeZone => Some(super::dropdown::Choice::TimeZone),
        Act::TunnelRow(super::tunnel::TunnelRow::Scene) => {
            Some(super::dropdown::Choice::TunnelScene)
        }
        Act::TunnelRow(super::tunnel::TunnelRow::Profile) => {
            Some(super::dropdown::Choice::TunnelProfile)
        }
        Act::ShareUplink => Some(super::dropdown::Choice::ShareUplink),
        Act::Vault(super::vault::Row::Size) => Some(super::dropdown::Choice::VaultSize),
        Act::Vault(super::vault::Row::Passphrase) => Some(super::dropdown::Choice::VaultPassphrase),
        _ => None,
    }
}

fn is_dropdown(act: &Act) -> bool {
    dropdown_of(act).is_some()
}

pub const SOFT_LABELS: [&str; 5] = ["Back", "", "", "", "Open"];

/// Context-aware softkey labels `[4..8]` for the currently highlighted menu row.
pub fn menu_buttons(menu: &'static Menu, selected: i32) -> [&'static str; 5] {
    let right = rows(menu)
        .get(selected.max(0) as usize)
        .map(|r| match r.act {
            Act::Airplane
            | Act::Rail(_)
            | Act::CapUart
            | Act::LockAtBoot
            | Act::ShowClock
            | Act::Speaker
            | Act::AutoTime => "Toggle",
            Act::DesktopAudioSink => "Switch",
            Act::LockMode
            | Act::ChangePassword
            | Act::ChangeVncPassword
            | Act::VncEncryption
            | Act::SshLogin
            | Act::SudoMode
            | Act::LowBattery
            | Act::Stealth
            | Act::ShareUplink
            | Act::TimeZone => "Change",
            Act::GenerateVncPassword
            | Act::ShowVncPassword
            | Act::Harden
            | Act::UndoHarden
            | Act::GeneratePassword
            | Act::RotateHostKeys => "Open",
            // On `More...` it opens the picker rather than stepping on.
            Act::KbdLayout if cz::kbd_on_more() => "Search",
            Act::Audio => "Mute",
            Act::Theme
            | Act::AppScale
            | Act::Backlight
            | Act::LcdTimeout
            | Act::EscHold
            | Act::AutoLock
            | Act::UsbGadget
            | Act::HdmiMode
            | Act::KbdLayout
            | Act::DesktopVnc
            | Act::DesktopWs
            | Act::DesktopLayout
            | Act::DesktopRes
            | Act::WebKvm
            | Act::KvmPinRotate
            | Act::Sharing
            | Act::SearchEngine
            | Act::TempUnit
            | Act::PowerUnit
            | Act::TimeFormat => "Cycle",
            Act::TunnelRow(row) => super::tunnel::row_verb(row),
            Act::Vault(row) => row.verb(),
            #[cfg(feature = "remote")]
            Act::KvmHttps(action) => match action {
                HttpsAction::Enable => "Enable",
                HttpsAction::Disable => "Disable",
                HttpsAction::Fingerprint => "View",
                HttpsAction::Regenerate => "Replace",
            },
            Act::KvmPinSet | Act::SetTime => "Edit",
            Act::KvmPinNew => "New",
            Act::Editor(i) if super::text_editor::installed(i) => "Select",
            Act::Editor(_) => "Install",
            Act::Package(i)
                if super::render_demo::package_installed(i)
                    .unwrap_or_else(|| super::packages::installed(i)) =>
            {
                ""
            }
            Act::Package(_) => "Install",
            Act::DesktopLaunch(_) => "Launch",
            Act::LockScreen => "Lock",
            Act::Reboot | Act::RebootToStock => "Reboot",
            Act::Shutdown => "Off",
            _ => "Open",
        })
        .unwrap_or("Open");
    ["Back", "", "", "", right]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_app_is_found_by_key_folder_or_file() {
        use flipper_ui::app::AppEntry;
        let app = |key: &str, file: &str| AppEntry {
            key: key.into(),
            bundle: std::path::PathBuf::from("/apps").join(file),
            ..Default::default()
        };
        let apps = [
            app("doom", "doom.AppImage"),
            app("tools-sysmon", "x.fap.sh"),
            app("other", "sysmon.fap.sh"),
        ];
        assert_eq!(find_host_app(&apps, "doom"), Some(0), "by key");
        assert_eq!(find_host_app(&apps, "sysmon"), Some(1), "in a folder: the first match");
        assert_eq!(find_host_app(&apps[2..], "sysmon"), Some(0), "by file name");
        assert_eq!(find_host_app(&apps, "mon"), None, "not part of a name");
        assert_eq!(find_host_app(&[], "sysmon"), None);

        let m5_entry = AppEntry {
            key: "m5-cap-cc1101-nfc".into(),
            name: "NFC".into(),
            bundle: std::path::PathBuf::from(
                "/usr/share/APPLaunch/applications/cap-cc1101-nfc.desktop",
            ),
            deb_pkg: Some(flipper_ui::app::DebMeta {
                name: "m5cardputerzero-cap-cc1101-nfc".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let legacy = [m5_entry.clone(), app("Wireless-nfc", "nfc.fap.sh")];
        assert_eq!(find_host_app(&legacy, "nfc"), Some(1), "never shadows with M5 app");
        let native = [m5_entry.clone(), app("Wireless-cz-nfc", "cz-nfc.fap.sh")];
        assert_eq!(find_host_app(&native, "cz-nfc"), Some(1), "exact native fap match");
        assert_eq!(find_host_app(&native, "cz:nfc"), Some(1), "namespaced AppId match");
        let probe = [app("Tools-cz-probe", "cz-probe.fap.sh")];
        assert_eq!(find_host_app(&probe, "cz:probe"), Some(0));
        assert_eq!(find_host_app(&probe, "cz-probe"), Some(0));
        assert_eq!(find_host_app(&probe, "probe"), Some(0));
        assert!(KALI_USB_HW
            .rows
            .iter()
            .any(|r| r.label == "Probe Bench" && matches!(r.act, Act::HostApp("cz:probe"))));
        let radio = [app("SDR-cz-radio", "cz-radio.fap.sh")];
        assert_eq!(find_host_app(&radio, "cz:radio"), Some(0));
        assert_eq!(find_host_app(&radio, "cz-radio"), Some(0));
        assert_eq!(find_host_app(&radio, "radio"), Some(0));
        assert!(KALI_WIRELESS
            .rows
            .iter()
            .any(|r| r.label == "Radio SDR" && matches!(r.act, Act::HostApp("cz:radio"))));
        assert_eq!(find_host_app(&[m5_entry], "nfc"), None, "ignores M5 app alone");
    }

    #[test]
    fn duplicate_titled_nfc_entries_route_by_namespaced_app_id_without_title_mangling() {
        use flipper_ui::app::{
            assign_app_ids, cmp_menu_order, resolve_target, AppEntry, DebMeta, FbdevExec,
        };
        let mut list = vec![
            AppEntry {
                name: "NFC".into(),
                key: "m5-cap-cc1101-nfc".into(),
                group: vec!["Wireless".into()],
                bundle: std::path::PathBuf::from(
                    "/usr/share/APPLaunch/applications/cap-cc1101-nfc.desktop",
                ),
                fbdev: Some(FbdevExec {
                    prog: "/usr/share/APPLaunch/bin/M5CardputerZero-Cap-CC1101-NFC".into(),
                    ..Default::default()
                }),
                deb_pkg: Some(DebMeta {
                    name: "m5cardputerzero-cap-cc1101-nfc".into(),
                    shipped: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
            AppEntry {
                name: "NFC".into(),
                key: "Wireless-cz-nfc".into(),
                group: vec!["Wireless".into()],
                bundle: std::path::PathBuf::from("/usr/share/czctl/apps/Wireless/cz-nfc.fap.sh"),
                wayland: "/usr/bin/cz-deck --nfc".into(),
                ..Default::default()
            },
        ];
        assign_app_ids(&mut list);
        list.sort_by(cmp_menu_order);

        // Both keep authentic display title "NFC", sorted CZ -> M5.
        assert_eq!(list[0].name, "NFC");
        assert_eq!(list[1].name, "NFC");
        assert_eq!(list[0].app_id(), "cz:nfc");
        assert_eq!(list[1].app_id(), "m5:nfc");
        assert_eq!(list[0].wayland, "/usr/bin/cz-deck --nfc");
        assert!(list[1].fbdev.as_ref().unwrap().prog.ends_with("M5CardputerZero-Cap-CC1101-NFC"));
        assert_eq!(list[0].origin_hint(), "kali · cz:nfc");
        assert_eq!(list[1].origin_hint(), "m5 · m5cardputerzero-cap-cc1101-nfc");

        // Namespaced & unprefixed resolution (`cz:` -> `fap:` -> `m5:`).
        assert_eq!(resolve_target(&list, "cz:nfc"), Some(0));
        assert_eq!(resolve_target(&list, "m5:nfc"), Some(1));
        assert_eq!(resolve_target(&list, "nfc"), Some(0));
        assert_eq!(resolve_target(&list, "cz-nfc"), Some(0));
        assert_eq!(resolve_target(&list, "cap-cc1101-nfc"), Some(1));
    }

    #[test]
    fn network_and_security_open_the_same_web_kvm_menu() {
        for parent in [&NETWORK, &SECURITY_PORTS] {
            let mut entries = parent.rows.iter().filter(|row| row.label.starts_with("Web KVM"));
            let row = entries.next().unwrap();
            assert!(matches!(row.act, Act::Sub(menu) if std::ptr::eq(menu, &WEB_KVM)));
            assert!(entries.next().is_none());
        }
        assert_eq!(kvm_summary("OFF"), "OFF");
        for off in ["OFF (Stealth)", "OFF (Passive)"] {
            assert_eq!(kvm_summary(off), off);
        }
    }

    #[test]
    fn stealth_mode_is_picked_from_a_dropdown_and_never_stepped() {
        use super::super::dropdown::Choice;
        for menu in [&NETWORK, &SECURITY_PORTS] {
            let at = menu.rows.iter().position(|row| row.label == "Stealth mode").unwrap();
            assert_eq!(dropdown_of(&menu.rows[at].act), Some(Choice::Posture));
            assert_eq!(menu_buttons(menu, at as i32)[4], "Change");
        }
        let status = Choice::Posture.status();
        assert!(Choice::Posture.options().contains(&status.as_str()), "no < > around {status}");
    }

    #[test]
    fn tunnel_vpn_screen_fits_one_viewport_and_is_linked_from_network_and_kali() {
        assert_eq!(TUNNEL_VPN.rows.len(), 6);
        assert!(TUNNEL_VPN.rows.len() <= flipper_ui::theme::count::LIST_VISIBLE_ROWS as usize);
        assert_eq!(
            TUNNEL_VPN.rows.iter().map(|r| r.label).collect::<Vec<_>>(),
            [
                "Scene",
                "Profile",
                "Scan QR to Import Profile",
                "Profile Storage",
                "Verify Tunnel Exit & DNS",
                "Captive Portal Login (2m)",
            ]
        );
        assert_eq!(
            dropdown_of(&TUNNEL_VPN.rows[0].act),
            Some(super::super::dropdown::Choice::TunnelScene)
        );
        assert_eq!(
            dropdown_of(&TUNNEL_VPN.rows[1].act),
            Some(super::super::dropdown::Choice::TunnelProfile)
        );
        for parent in [&NETWORK, &KALI_PACKETS] {
            let mut entries = parent.rows.iter().filter(|row| row.label == "Tunnel / VPN");
            let row = entries.next().expect("Tunnel / VPN entry");
            assert!(matches!(row.act, Act::Sub(menu) if std::ptr::eq(menu, &TUNNEL_VPN)));
            assert_eq!(row.icon, 49);
            assert!(entries.next().is_none());
        }
        // Every row in Tunnel / VPN and the four tunnel Extra Packages entries has a distinct icon.
        let tun_icons: Vec<i32> = TUNNEL_VPN.rows.iter().map(|r| r.icon).collect();
        assert_eq!(tun_icons, vec![50, 42, 51, 18, 47, 52]);
        assert!(NET_SHARING.rows.iter().any(|row| row.label == "Uplink"
            && row.icon == 53
            && dropdown_of(&row.act) == Some(super::super::dropdown::Choice::ShareUplink)));
        let extra_tun_icons: Vec<i32> = PACKAGES.rows[7..11].iter().map(|r| r.icon).collect();
        assert_eq!(extra_tun_icons, vec![54, 55, 56, 57]);
    }

    #[test]
    fn network_and_kali_arsenal_fit_on_one_screen_with_distinct_icons() {
        let max_visible = flipper_ui::theme::count::LIST_VISIBLE_ROWS as usize;

        assert_eq!(
            NETWORK.rows.iter().map(|r| r.label).collect::<Vec<_>>(),
            ["Wi-Fi", "Links & Radios", "Net Sharing", "Tunnel / VPN", "Web KVM", "Stealth mode"]
        );
        assert_eq!(
            KALI.rows.iter().map(|r| r.label).collect::<Vec<_>>(),
            [
                "Recon & Mapping",
                "Packets & Tunnels",
                "Wireless & RF",
                "USB & Hardware",
                "CLI Toolsets",
                "Flipper Zero Unleashed",
            ]
        );
        assert!(!KALI.rows.iter().any(|r| r.label.contains("Terminal")));
        assert!(!KALI.rows.iter().any(|r| r.label == "System Monitor"));

        for menu in [
            &NETWORK,
            &NETWORK_LINKS,
            &NET_SHARING,
            &KALI,
            &KALI_RECON,
            &KALI_PACKETS,
            &KALI_WIRELESS,
            &KALI_CAPS,
            &KALI_USB_HW,
            &KALI_CLI,
        ] {
            assert!(
                menu.rows.len() <= max_visible,
                "{} has {} rows, exceeding {} visible rows",
                menu.title,
                menu.rows.len(),
                max_visible
            );
            let mut icons: Vec<i32> = menu.rows.iter().map(|r| r.icon).collect();
            let total = icons.len();
            icons.sort_unstable();
            icons.dedup();
            assert_eq!(icons.len(), total, "{} has duplicate icons", menu.title);
        }

        for menu in [&NETWORK, &NETWORK_LINKS, &NET_SHARING, &TUNNEL_VPN, &WEB_KVM] {
            assert!(is_network_menu(menu), "{} should be tracked as network", menu.title);
        }
        for menu in
            [&KALI, &KALI_RECON, &KALI_PACKETS, &KALI_WIRELESS, &KALI_CAPS, &KALI_USB_HW, &KALI_CLI]
        {
            assert!(is_kali_menu(menu), "{} should be tracked as kali", menu.title);
        }

        assert_eq!(menu_trail(&NETWORK_LINKS), "> Network > Links & Radios");
        assert_eq!(menu_trail(&NET_SHARING), "> Network > Net Sharing");
        assert_eq!(menu_trail(&TUNNEL_VPN), "> Network > Tunnel / VPN");
        assert_eq!(menu_trail(&WEB_KVM), "> Network > Web KVM (:8899)");
        assert_eq!(menu_trail(&KALI_RECON), "> Kali Arsenal > Recon & Mapping");
        assert_eq!(menu_trail(&KALI_PACKETS), "> Kali Arsenal > Packets & Tunnels");
        assert_eq!(menu_trail(&KALI_WIRELESS), "> Kali Arsenal > Wireless & RF");
        assert_eq!(
            KALI_CAPS.rows.iter().map(|r| r.icon).collect::<Vec<_>>(),
            vec![61, 62, 63, 64, 65, 66]
        );
        assert_eq!(menu_trail(&KALI_USB_HW), "> Kali Arsenal > USB & Hardware");
        assert_eq!(menu_trail(&KALI_CLI), "> Kali Arsenal > CLI Toolsets");
    }

    /// What these did is in another app's page or in Routing info, and the apps are still
    /// in the Apps list.
    #[test]
    fn kali_arsenal_has_one_entry_for_each_job() {
        let labels: Vec<&str> =
            [&KALI_RECON, &KALI_PACKETS, &KALI_WIRELESS, &KALI_CAPS, &KALI_USB_HW, &KALI_CLI]
                .iter()
                .flat_map(|menu| menu.rows.iter().map(|r| r.label))
                .collect();
        for gone in ["Net Matrix", "BadUSB & ISOs", "LAN Recon", "Packet Capture", "Wi-Fi Recon"] {
            assert!(!labels.contains(&gone), "{gone}");
        }
        for kept in ["Net Map", "Packet Lens", "USB Arsenal", "GNSS & Time"] {
            assert_eq!(labels.iter().filter(|l| **l == kept).count(), 1, "{kept}");
        }
        assert!(NETWORK_LINKS.rows.iter().any(|r| matches!(r.act, Act::Detail(Detail::Routing))));
    }

    #[cfg(feature = "remote")]
    #[test]
    fn https_actions_match_the_installed_certificate() {
        use flipper_ui::remote::Certificate;
        use HttpsAction::*;
        let actions = |cert| {
            let rows = kvm_rows(&cert);
            assert!(matches!(rows[0].act, Act::WebKvm));
            assert!(matches!(rows[1].act, Act::KvmPinSet));
            assert!(matches!(rows[2].act, Act::KvmPinRotate));
            assert!(matches!(rows[3].act, Act::KvmPinNew));
            rows[4..]
                .iter()
                .map(|row| match row.act {
                    Act::KvmHttps(a) => a,
                    _ => panic!("unexpected Web KVM row"),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(actions(Certificate::Off), [Enable]);
        assert_eq!(actions(Certificate::Local), [Disable, Fingerprint, Regenerate]);
        assert_eq!(actions(Certificate::Saved), [Enable, Fingerprint, Regenerate]);
        assert_eq!(actions(Certificate::Managed), [Fingerprint]);
    }

    #[test]
    fn each_app_category_has_its_own_icon() {
        let names = [
            "Games",
            "Media",
            "Network",
            "Runtimes",
            "SDR",
            "System",
            "Test Tools",
            "Tools",
            "USB",
            "Wireless",
        ];
        let icons: std::collections::BTreeSet<i32> =
            names.iter().map(|name| folder_glyph(name)).collect();
        assert_eq!(icons.len(), names.len());
        assert!(!icons.contains(&folder_glyph("My Apps")), "the plain folder is for the rest");
    }

    #[test]
    fn chevrons_parse_toggle_and_cycle_values() {
        assert_eq!(chevrons_of("< ON >"), (1, "ON".to_string()));
        assert_eq!(chevrons_of("< OFF >"), (1, "OFF".to_string()));
        assert_eq!(chevrons_of("< Kali Dark >"), (2, "Kali Dark".to_string()));
        assert_eq!(chevrons_of("Connected"), (0, "Connected".to_string()));
    }

    #[test]
    fn card_menus_round_trip_by_title() {
        for m in [&KALI, &DESKTOP, &HARDWARE, &NETWORK, &BROWSER, &SETTINGS] {
            assert!(is_card_menu(m));
            assert!(std::ptr::eq(card_menu(m.title).expect("card menu"), m));
        }
        assert!(!is_card_menu(&MAIN));
        assert!(card_menu("").is_none());
    }

    #[test]
    fn package_rows_follow_the_package_list() {
        use super::super::packages::{BROWSER as CHAWAN, PACKAGES as SETS};
        for (i, set) in SETS.iter().enumerate() {
            let row = &PACKAGES.rows[i];
            assert_eq!(row.label, set.name);
            assert!(
                matches!((&row.act, &row.stat), (Act::Package(a), Stat::Package(b)) if *a == i && *b == i)
            );
        }
        assert!(matches!(BROWSER.rows[0].act, Act::Package(i) if i == CHAWAN));
    }

    #[test]
    fn settings_and_all_its_submenus_fit_on_one_screen() {
        let max_visible = flipper_ui::theme::count::LIST_VISIBLE_ROWS as usize;
        assert_eq!(
            SETTINGS.rows.iter().map(|r| r.label).collect::<Vec<_>>(),
            ["Display & Sound", "Input & Editor", "Apps & Updates", "Security", "System", "Power",]
        );
        for menu in [
            &SETTINGS,
            &SETTINGS_DISPLAY,
            &DATE_TIME,
            &SETTINGS_INPUT,
            &SETTINGS_APPS,
            &SECURITY,
            &SETTINGS_INFO,
        ] {
            assert!(
                menu.rows.len() <= max_visible,
                "{} has {} rows, exceeding {} visible rows",
                menu.title,
                menu.rows.len(),
                max_visible
            );
        }
        // A card with two systems has one row more, and that list scrolls.
        assert!(rows_on(&SETTINGS_POWER, || false).len() <= max_visible);
        for menu in [&SECURITY, &SECURITY_LOCK, &SECURITY_ACCESS, &SECURITY_PORTS, &SECURITY_HARDEN]
        {
            assert!(is_security_menu(menu), "{} should be tracked as security", menu.title);
            assert!(
                menu.rows.len() <= max_visible,
                "{} has {} rows, exceeding {} visible rows",
                menu.title,
                menu.rows.len(),
                max_visible
            );
        }
        assert_eq!(menu_trail(&SETTINGS_DISPLAY), "> Settings > Display & Sound");
        assert_eq!(menu_trail(&DATE_TIME), "> Settings > System > Date & Time");
        assert_eq!(menu_trail(&SETTINGS_INPUT), "> Settings > Input & Editor");
        assert_eq!(menu_trail(&SETTINGS_APPS), "> Settings > Apps & Updates");
        assert_eq!(menu_trail(&SECURITY), "> Settings > Security");
        assert_eq!(menu_trail(&SECURITY_LOCK), "> Settings > Security > Device Lock");
        assert_eq!(menu_trail(&SECURITY_ACCESS), "> Settings > Security > Login & Access");
        assert_eq!(menu_trail(&SECURITY_PORTS), "> Settings > Security > Network & USB");
        assert!(is_security_menu(&SECURITY_VAULT));
        assert_eq!(menu_trail(&SECURITY_VAULT), "> Settings > Security > Encrypted Storage");
        assert_eq!(menu_trail(&SECURITY_HARDEN), "> Settings > Security > Hardening");
        assert_eq!(menu_trail(&SETTINGS_INFO), "> Settings > System");
        assert_eq!(menu_trail(&SETTINGS_POWER), "> Settings > Power");
        assert_eq!(SETTINGS_POWER.rows[0].label, "Temperature");
        assert_eq!(SETTINGS_POWER.rows[0].icon, 15);
        assert_eq!(menu_buttons(&SETTINGS_POWER, 0)[4], "Cycle");
        assert_eq!(SETTINGS_POWER.rows[1].label, "Power Flow");
        assert_eq!(SETTINGS_POWER.rows[1].icon, 20);
        assert_eq!(menu_buttons(&SETTINGS_POWER, 1)[4], "Cycle");
        let mut power_icons: Vec<i32> = SETTINGS_POWER.rows.iter().map(|r| r.icon).collect();
        power_icons.sort_unstable();
        power_icons.dedup();
        assert_eq!(power_icons.len(), SETTINGS_POWER.rows.len());
        assert!(SETTINGS_INFO
            .rows
            .iter()
            .any(|r| r.label == "Help" && matches!(r.act, Act::HelpDocs)));
        assert!(SETTINGS_INFO
            .rows
            .iter()
            .any(|r| r.label == "About" && matches!(r.act, Act::Detail(Detail::About))));
    }

    #[test]
    fn only_a_card_with_two_systems_offers_the_other_one() {
        let labels = |has_stock_os: fn() -> bool| {
            let rows = rows_on(&SETTINGS_POWER, has_stock_os);
            rows.iter().skip(3).map(|r| r.label).collect::<Vec<_>>()
        };
        assert_eq!(labels(|| false), ["Lock Screen", "Reboot", "Shutdown"]);
        assert_eq!(labels(|| true), ["Lock Screen", "Reboot", "Reboot to M5 Stock OS", "Shutdown"]);
    }

    #[cfg(feature = "slint")]
    #[test]
    fn a_network_change_leaves_the_heading_of_an_open_page_alone() {
        use flipper_ui::ui::Screen;
        let _window = flipper_ui::slint_render::FlipperSlintPlatform::install();
        let screen = build();
        let net = flipper_ui::net::Net::default();
        let stack = [(&MAIN, 0, 0), (&NETWORK, 0, 0)];
        screen.set_screen(Screen::Wifi);
        screen.set_breadcrumb("> Wi-Fi".into());
        refresh_stack(&screen, &stack, &net);
        assert_eq!(screen.get_breadcrumb(), "> Wi-Fi");
        screen.set_screen(Screen::Menu);
        refresh_stack(&screen, &stack, &net);
        assert_eq!(screen.get_breadcrumb(), stack_trail(&stack).as_str());
    }

    #[test]
    fn fit_trail_keeps_short_trails_and_elides_overflowing_ancestors() {
        let room = i32::from(flipper_ui::PANEL_W) - 2 * flipper_ui::theme::metric::MARGIN_H;
        let normal = fit_trail(&["Settings", "System", "About"]);
        assert_eq!(normal, "> Settings > System > About");
        assert!(flipper_ui::font::tw(&normal) <= room);

        let deep = fit_trail(&[
            "Settings",
            "Apps & Updates",
            "App Manager",
            "Flipper Zero Unleashed Community Edition Extra Long Name",
        ]);
        assert!(flipper_ui::font::tw(&deep) <= room, "trail exceeded {room}px: {deep}");
        assert!(deep.ends_with("Flipper Zero Unleashed Community Edition Extra Long Name"));

        let compound = fit_trail(&["Settings > System", "System info > Software Revisions"]);
        assert!(flipper_ui::font::tw(&compound) <= room, "compound exceeded {room}px: {compound}");
        assert!(compound.ends_with("Software Revisions"));

        let huge_leaf = fit_trail(&[
            "Settings",
            "A Very Long Application Title That Exceeds The Three Hundred Pixel Breadcrumb Margin By Itself",
        ]);
        assert!(flipper_ui::font::tw(&huge_leaf) <= room, "leaf exceeded {room}px: {huge_leaf}");
        assert!(huge_leaf.ends_with("..."));
    }
}
