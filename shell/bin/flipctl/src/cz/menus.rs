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

pub fn crumb(stack: &[(&'static Menu, i32, i32)], leaf: &str) -> String {
    let mut parts: Vec<&str> =
        stack.iter().map(|(m, _, _)| m.title).filter(|t| !t.is_empty()).collect();
    parts.push(leaf);
    format!("> {}", parts.join(" > "))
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
    let modems = || modem_entries().len();
    menu.rows
        .iter()
        .filter(|r| match r.act {
            Act::Detail(Detail::Update) => flipper_ui::ota::available(),
            Act::Apps | Act::Manager | Act::HostApp(_) => can_host_apps(),
            Act::FbApp { check_bin: Some(p), .. } if Path::new("/usr/share/APPLaunch").exists() => {
                Path::new(p).exists()
            }
            Act::SearchEngine if Path::new("/usr/share/APPLaunch").exists() => {
                Path::new("/usr/bin/cha").exists()
            }
            // In a menu that uses the set, the offer goes once the set is in.
            Act::Package(i) if std::ptr::eq(menu, &BROWSER) => {
                Path::new("/usr/share/APPLaunch").exists() && !super::packages::installed(i)
            }
            // A submenu made only of programs this machine lacks would open empty.
            Act::Sub(sub)
                if sub.rows.iter().all(|r| {
                    matches!(r.act, Act::FbApp { check_bin: Some(_), .. } | Act::SearchEngine)
                }) =>
            {
                !rows(sub).is_empty()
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

pub fn apply_menu(screen: &Root, menu: &'static Menu, net: &flipper_ui::net::Net) {
    let modems = modem_entries();
    let mut nth_modem = 0;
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
                bar: false,
                bar_fill: 0.0,
                bar_text_x: 0.0,
            }
        })
        .collect();
    screen.set_total(items.len() as i32);
    screen.set_items(slint::ModelRc::new(slint::VecModel::from(items)));
    screen.set_breadcrumb(
        if menu.title.is_empty() { String::new() } else { format!("> {}", menu.title) }
            .as_str()
            .into(),
    );
}

/// Idle dashboard softkeys aligned 1:1 over physical keys `4`, `5`, `6`, `7`, `8`:
///   [4] Wi-Fi  [5] Menu  [6] Term (Flipper 45x14)  [7] SysMon  [8] Kali Arsenal
/// The app a [`Act::HostApp`] row names, among those found: by its key, a key
/// that ends in `-name` (the app sits in a folder), or its bundle's file name.
pub fn find_host_app(apps: &[flipper_ui::app::AppEntry], name: &str) -> Option<usize> {
    let fap = format!("{name}.fap.sh");
    let suffix = format!("-{name}");
    apps.iter().position(|a| {
        a.key == name
            || a.key.ends_with(&suffix)
            || a.bundle.file_name().is_some_and(|n| n == name || n == fap.as_str())
    })
}

#[allow(dead_code)]
pub enum Act {
    Sub(&'static Menu),
    Airplane,
    DebugMode,
    Apps,
    Manager,
    HostApp(&'static str),
    Reboot,
    Shutdown,
    Detail(Detail),
    Wifi,
    Theme,
    AppScale,
    Backlight,
    LcdTimeout,
    LockScreen,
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
    /// Type your own Web KVM PIN.
    KvmPinSet,
    /// Whether turning the Web KVM on makes a new PIN.
    KvmPinRotate,
    /// A new Web KVM PIN now.
    KvmPinNew,
    Sharing,
    CapUart,
    SearchEngine,
    /// A row of the Text Editor menu: select the editor, or offer to install it.
    Editor(usize),
    /// Offer to install `packages::PACKAGES[i]`. Installed, it does nothing.
    Package(usize),
    FbApp {
        prog: &'static str,
        args: &'static [&'static str],
        check_bin: Option<&'static str>,
    },
    Nothing,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Detail {
    System,
    Desktop,
    Ethernet,
    Routing,
    Disk,
    Battery,
    Modem,
    Update,
    Revisions,
    Sharing,
}

impl Detail {
    pub fn title(self) -> &'static str {
        match self {
            Detail::System => "System info",
            Detail::Desktop => "Desktop info",
            Detail::Ethernet => "Ethernet",
            Detail::Routing => "Routing info",
            Detail::Disk => "Disk info",
            Detail::Battery => "Battery info",
            Detail::Update => "Update Kali CZ",
            Detail::Modem => "5G Modem",
            Detail::Revisions => "Software Revisions",
            Detail::Sharing => "Sharing info",
        }
    }
}

#[allow(dead_code)]
pub enum Stat {
    None,
    Airplane,
    Wifi,
    Theme,
    AppScale,
    Backlight,
    LcdTimeout,
    Audio,
    Bluetooth,
    Rail(cz::Rail),
    UsbGadget,
    HdmiMode,
    KbdLayout,
    DesktopMain,
    DesktopVnc,
    DesktopWs,
    DesktopLayout,
    DesktopAudioSink,
    DesktopRes,
    Stealth,
    WebKvm,
    KvmPin,
    KvmPinRotate,
    KvmPinMenu,
    Sharing,
    CapUart,
    Ethernet,
    SearchEngine,
    TextEditor,
    Editor(usize),
    Package(usize),
    Modem,
    DebugMode,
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
pub static KALI: Menu = Menu {
    title: "Kali Arsenal",
    rows: &[
        Row { label: "Terminal (Zsh)", icon: 16, frames: 1, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &[], check_bin: None } },
        Row { label: "Looking Glass", icon: 17, frames: 1, stat: Stat::None, act: Act::HostApp("lookglass") },
        Row { label: "Jack Profiler", icon: 13, frames: 1, stat: Stat::None, act: Act::HostApp("jack") },
        Row { label: "Net Map", icon: 17, frames: 1, stat: Stat::None, act: Act::HostApp("netmap") },
        Row { label: "Packet Lens", icon: 5, frames: 10, stat: Stat::None, act: Act::HostApp("pktlens") },
        Row { label: "SPI Flash", icon: 18, frames: 1, stat: Stat::None, act: Act::HostApp("spiflash") },
        Row { label: "USB Arsenal", icon: 13, frames: 1, stat: Stat::UsbGadget, act: Act::HostApp("usb-arsenal") },
        Row { label: "Wi-Fi Recon", icon: 12, frames: 1, stat: Stat::None, act: Act::HostApp("wifi-recon") },
        Row { label: "Bluetooth & BLE", icon: 11, frames: 1, stat: Stat::Bluetooth, act: Act::HostApp("bt-arsenal") },
        Row { label: "IR Arsenal", icon: 11, frames: 1, stat: Stat::None, act: Act::HostApp("ir-arsenal") },
        Row { label: "Net Matrix", icon: 5, frames: 10, stat: Stat::None, act: Act::HostApp("net-matrix") },
        Row { label: "LAN Recon", icon: 17, frames: 1, stat: Stat::None, act: Act::HostApp("lan-scan") },
        Row { label: "Packet Capture", icon: 13, frames: 1, stat: Stat::None, act: Act::HostApp("pkt-sniff") },
        Row { label: "System Monitor", icon: 20, frames: 1, stat: Stat::None, act: Act::HostApp("sysmon") },
        Row { label: "Flipper Zero Unleashed", icon: 2, frames: 1, stat: Stat::None, act: Act::HostApp("flipper-unleashed") },
        Row { label: "Kali QuickMenu", icon: 6, frames: 9, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &["/usr/bin/cz-kali-menu"], check_bin: None } },
        Row { label: "BadUSB & ISOs", icon: 18, frames: 1, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &["/usr/bin/cz-badusb", "--menu"], check_bin: None } },
        Row { label: "Kali Packages", icon: 4, frames: 10, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &["/usr/bin/cz-kali-pkgs"], check_bin: None } },
    ],
};

#[rustfmt::skip]
pub static HARDWARE: Menu = Menu {
    title: "Cardputer HW",
    rows: &[
        Row { label: "Audio Volume", icon: 21, frames: 1, stat: Stat::Audio, act: Act::Audio },
        Row { label: "LCD Backlight", icon: 8, frames: 1, stat: Stat::Backlight, act: Act::Backlight },
        Row { label: "LCD Timeout", icon: 8, frames: 1, stat: Stat::LcdTimeout, act: Act::LcdTimeout },
        Row { label: "USB OTG Gadget", icon: 13, frames: 1, stat: Stat::UsbGadget, act: Act::UsbGadget },
        Row { label: "HDMI Desktop", icon: 1, frames: 1, stat: Stat::HdmiMode, act: Act::HdmiMode },
        Row { label: "EXT 5V Rail", icon: 20, frames: 1, stat: Stat::Rail(cz::Rail::Ext5v), act: Act::Rail(cz::Rail::Ext5v) },
        Row { label: "Grove 5V Out", icon: 20, frames: 1, stat: Stat::Rail(cz::Rail::Grove5v), act: Act::Rail(cz::Rail::Grove5v) },
        Row { label: "Grove Pin Mode", icon: 15, frames: 1, stat: Stat::Rail(cz::Rail::GroveMode), act: Act::Rail(cz::Rail::GroveMode) },
        Row { label: "USB-C OTG Mux", icon: 13, frames: 1, stat: Stat::Rail(cz::Rail::UsbMux), act: Act::Rail(cz::Rail::UsbMux) },
        Row { label: "14P Cap UART", icon: 11, frames: 1, stat: Stat::CapUart, act: Act::CapUart },
    ],
};

#[rustfmt::skip]
pub static KVM_PIN: Menu = Menu {
    title: "Web KVM PIN",
    rows: &[
        Row { label: "PIN", icon: 19, frames: 1, stat: Stat::KvmPin, act: Act::KvmPinSet },
        Row { label: "New PIN", icon: 19, frames: 1, stat: Stat::KvmPinRotate, act: Act::KvmPinRotate },
        Row { label: "Make a new PIN", icon: 19, frames: 1, stat: Stat::None, act: Act::KvmPinNew },
    ],
};

#[rustfmt::skip]
pub static NETWORK: Menu = Menu {
    title: "Network",
    rows: &[
        Row { label: "Stealth mode", icon: 19, frames: 1, stat: Stat::Stealth, act: Act::Stealth },
        Row { label: "Web KVM (:8899)", icon: 1, frames: 1, stat: Stat::WebKvm, act: Act::WebKvm },
        Row { label: "Web KVM PIN", icon: 19, frames: 1, stat: Stat::KvmPinMenu, act: Act::Sub(&KVM_PIN) },
        Row { label: "Airplane mode", icon: 9, frames: 10, stat: Stat::Airplane, act: Act::Airplane },
        Row { label: "Wi-Fi", icon: 12, frames: 1, stat: Stat::Wifi, act: Act::Wifi },
        Row { label: "Bluetooth", icon: 11, frames: 1, stat: Stat::Bluetooth, act: Act::HostApp("bt-arsenal") },
        Row { label: "Ethernet / OTG", icon: 13, frames: 1, stat: Stat::Ethernet, act: Act::Detail(Detail::Ethernet) },
        Row { label: "Net Sharing", icon: 12, frames: 1, stat: Stat::Sharing, act: Act::Sharing },
        Row { label: "Sharing info", icon: 17, frames: 1, stat: Stat::None, act: Act::Detail(Detail::Sharing) },
        Row { label: "5G Modem", icon: 11, frames: 1, stat: Stat::Modem, act: Act::Detail(Detail::Modem) },
        Row { label: "Routing info", icon: 17, frames: 1, stat: Stat::None, act: Act::Detail(Detail::Routing) },
        Row { label: "USB OTG Gadget", icon: 13, frames: 1, stat: Stat::UsbGadget, act: Act::UsbGadget },
    ],
};

#[rustfmt::skip]
pub static DESKTOP: Menu = Menu {
    title: "Kali Desktop",
    rows: &[
        Row { label: "Input (Kbd + Mouse)", icon: 1, frames: 1, stat: Stat::None, act: Act::DesktopInput },
        Row { label: "Desktop info", icon: 10, frames: 1, stat: Stat::None, act: Act::Detail(Detail::Desktop) },
        Row { label: "Desktop Mode", icon: 8, frames: 1, stat: Stat::HdmiMode, act: Act::HdmiMode },
        Row { label: "Remote VNC (:5900)", icon: 17, frames: 1, stat: Stat::DesktopVnc, act: Act::DesktopVnc },
        Row { label: "Workspace", icon: 14, frames: 1, stat: Stat::DesktopWs, act: Act::DesktopWs },
        Row { label: "Window Layout", icon: 8, frames: 1, stat: Stat::DesktopLayout, act: Act::DesktopLayout },
        Row { label: "Audio Output", icon: 21, frames: 1, stat: Stat::DesktopAudioSink, act: Act::DesktopAudioSink },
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
        Row { label: "Text Editors", icon: 16, frames: 1, stat: Stat::TextEditor, act: Act::Sub(&EDITORS) },
        Row { label: "Kali Packages", icon: 4, frames: 10, stat: Stat::None, act: Act::FbApp { prog: "/usr/bin/cz-flipper-term", args: &["/usr/bin/cz-kali-pkgs"], check_bin: None } },
    ],
};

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

#[rustfmt::skip]
pub static SETTINGS: Menu = Menu {
    title: "Settings",
    rows: &[
        Row { label: "UI Theme", icon: 22, frames: 1, stat: Stat::Theme, act: Act::Theme },
        Row { label: "App Scaling", icon: 22, frames: 1, stat: Stat::AppScale, act: Act::AppScale },
        Row { label: "Ext. Kbd Layout", icon: 15, frames: 1, stat: Stat::KbdLayout, act: Act::KbdLayout },
        Row { label: "Text Editor", icon: 16, frames: 1, stat: Stat::TextEditor, act: Act::Sub(&EDITORS) },
        Row { label: "Extra Packages", icon: 4, frames: 10, stat: Stat::None, act: Act::Sub(&PACKAGES) },
        Row { label: "Update Kali CZ", icon: 2, frames: 1, stat: Stat::None, act: Act::Detail(Detail::Update) },
        Row { label: "App Manager", icon: 4, frames: 10, stat: Stat::None, act: Act::Manager },
        Row { label: "System info", icon: 10, frames: 1, stat: Stat::None, act: Act::Detail(Detail::System) },
        Row { label: "Battery info", icon: 20, frames: 1, stat: Stat::None, act: Act::Detail(Detail::Battery) },
        Row { label: "Disk info", icon: 18, frames: 1, stat: Stat::None, act: Act::Detail(Detail::Disk) },
        Row { label: "Audio Volume", icon: 21, frames: 1, stat: Stat::Audio, act: Act::Audio },
        Row { label: "LCD Backlight", icon: 8, frames: 1, stat: Stat::Backlight, act: Act::Backlight },
        Row { label: "LCD Timeout", icon: 8, frames: 1, stat: Stat::LcdTimeout, act: Act::LcdTimeout },
        Row { label: "Lock Screen", icon: 19, frames: 1, stat: Stat::None, act: Act::LockScreen },
        Row { label: "Stealth mode", icon: 19, frames: 1, stat: Stat::Stealth, act: Act::Stealth },
        Row { label: "Web KVM (:8899)", icon: 1, frames: 1, stat: Stat::WebKvm, act: Act::WebKvm },
        Row { label: "Web KVM PIN", icon: 19, frames: 1, stat: Stat::KvmPinMenu, act: Act::Sub(&KVM_PIN) },
        Row { label: "HDMI Desktop", icon: 8, frames: 1, stat: Stat::HdmiMode, act: Act::HdmiMode },
        Row { label: "USB OTG Gadget", icon: 13, frames: 1, stat: Stat::UsbGadget, act: Act::UsbGadget },
        Row { label: "Open M5 Launcher", icon: 2, frames: 1, stat: Stat::None, act: Act::FbApp { prog: "/usr/share/APPLaunch/bin/M5CardputerZero-APPLaunch", args: &[], check_bin: Some("/usr/share/APPLaunch/bin/M5CardputerZero-APPLaunch") } },
        Row { label: "Reboot", icon: 20, frames: 1, stat: Stat::None, act: Act::Reboot },
        Row { label: "Shutdown", icon: 20, frames: 1, stat: Stat::None, act: Act::Shutdown },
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
        Row { label: "Web Browser", icon: 23, frames: 1, stat: Stat::None, act: Act::Sub(&BROWSER) },
        Row { label: "Apps", icon: 3, frames: 9, stat: Stat::None, act: Act::Apps },
        Row { label: "M5 Launcher", icon: 2, frames: 1, stat: Stat::None, act: Act::FbApp { prog: "/usr/share/APPLaunch/bin/M5CardputerZero-APPLaunch", args: &[], check_bin: Some("/usr/share/APPLaunch/bin/M5CardputerZero-APPLaunch") } },
        Row { label: "Settings", icon: 7, frames: 10, stat: Stat::None, act: Act::Sub(&SETTINGS) },
    ],
};

pub fn row_status(stat: &Stat, net: &flipper_ui::net::Net) -> String {
    if let Some(shown) = super::render_demo::row_status(stat) {
        return shown;
    }
    match stat {
        Stat::None => String::new(),
        Stat::Airplane => if net.airplane { "< ON >" } else { "< OFF >" }.into(),
        Stat::DebugMode => {
            if flipper_ui::settings::debug_mode() { "< ON >" } else { "< OFF >" }.into()
        }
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
        Stat::Audio => flipper_ui::audio::status(),
        Stat::Bluetooth => flipper_ui::audio::bluetooth_status(),
        Stat::Rail(rail) => rail.status(),
        Stat::UsbGadget => cz::usb_gadget_status(),
        Stat::HdmiMode => cz::hdmi_status(),
        Stat::KbdLayout => cz::kbd_layout_status(),
        Stat::DesktopMain => flipper_ui::desktop::main_menu_status(),
        Stat::DesktopVnc => flipper_ui::desktop::vnc_status(),
        Stat::DesktopWs => flipper_ui::desktop::workspace_status(),
        Stat::DesktopLayout => flipper_ui::desktop::layout_status(),
        Stat::DesktopAudioSink => flipper_ui::desktop::audio_sink_status(),
        Stat::DesktopRes => flipper_ui::desktop::resolution_status(),
        Stat::Stealth => cz::stealth_status(),
        Stat::WebKvm => cz::web_kvm_status(),
        Stat::KvmPin => super::kvm_pin::pin_status(),
        Stat::KvmPinRotate => super::kvm_pin::rotate_status(),
        Stat::KvmPinMenu => super::kvm_pin::menu_status(),
        Stat::Sharing => cz::share_status(),
        Stat::CapUart => cz::cap_uart_status(),
        Stat::SearchEngine => super::search_engine::status(),
        Stat::TextEditor => super::text_editor::status(),
        Stat::Editor(i) => super::text_editor::row_status(*i),
        Stat::Package(i) => super::packages::row_status(*i),
        Stat::Modem => String::new(),
    }
}

fn row_ends(stat: &Stat) -> (bool, bool) {
    match stat {
        Stat::Backlight => cz::backlight_ends(),
        Stat::LcdTimeout => cz::lcd_timeout_ends(),
        Stat::Audio => flipper_ui::audio::ends(),
        _ => (false, false),
    }
}

pub const SOFT_LABELS: [&str; 5] = ["Back", "", "", "", "Open"];

/// Context-aware softkey labels `[4..8]` for the currently highlighted menu row.
pub fn menu_buttons(menu: &'static Menu, selected: i32) -> [&'static str; 5] {
    let right = rows(menu)
        .get(selected.max(0) as usize)
        .map(|r| match r.act {
            Act::Airplane | Act::Rail(_) | Act::Stealth | Act::CapUart => "Toggle",
            Act::DesktopAudioSink => "Switch",
            // On `More...` it opens the picker rather than stepping on.
            Act::KbdLayout if cz::kbd_on_more() => "Search",
            Act::Audio => "Mute",
            Act::Theme
            | Act::AppScale
            | Act::Backlight
            | Act::LcdTimeout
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
            | Act::SearchEngine => "Cycle",
            Act::KvmPinSet => "Edit",
            Act::KvmPinNew => "New",
            Act::Editor(i) if super::text_editor::installed(i) => "Select",
            Act::Editor(_) => "Install",
            Act::Package(i) if super::packages::installed(i) => "",
            Act::Package(_) => "Install",
            Act::DesktopLaunch(_) => "Launch",
            Act::LockScreen => "Lock",
            Act::Reboot => "Reboot",
            Act::Shutdown => "Off",
            Act::Nothing => "",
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
}
