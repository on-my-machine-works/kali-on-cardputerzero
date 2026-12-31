//! CardputerZero-specific extensions for `czctl` (`flipctl`), isolated from
//! upstream `flipctl` event-loop code so 3-way merges stay clean.

#[cfg(all(feature = "device", feature = "slint", feature = "wayland"))]
pub mod app_notes;
#[cfg(all(feature = "device", feature = "slint"))]
pub mod auth;
#[cfg(all(feature = "device", feature = "slint"))]
pub mod backlight;
#[cfg(feature = "slint")]
pub mod datetime;
pub mod desktop_bar;
#[cfg(feature = "slint")]
pub mod desktop_hud;
#[cfg(all(feature = "device", feature = "slint"))]
pub mod direct_kbd;
#[cfg(feature = "slint")]
pub mod dropdown;
#[cfg(feature = "slint")]
pub mod esc_hold;
#[cfg(all(feature = "device", feature = "slint"))]
pub mod fb_handoff;
#[cfg(feature = "slint")]
pub mod idle;
#[cfg(feature = "slint")]
pub mod idle_badges;
#[cfg(feature = "slint")]
pub mod kvm_pin;
#[cfg(all(feature = "device", feature = "slint"))]
pub mod lock;
#[cfg(feature = "slint")]
pub mod low_battery;
#[cfg(all(feature = "device", feature = "slint", feature = "wayland"))]
pub mod mem_guard;
#[cfg(feature = "slint")]
pub mod menus;
#[cfg(feature = "slint")]
pub mod net_glance;
#[cfg(feature = "slint")]
pub mod net_share;
#[cfg(feature = "slint")]
pub mod packages;
#[cfg(feature = "slint")]
pub mod prompt;
#[cfg(feature = "slint")]
pub mod qr_clipboard;
pub mod qr_ferry;
#[cfg(feature = "slint")]
pub mod qr_scanner;
#[cfg(feature = "slint")]
pub mod render_demo;
#[cfg(feature = "slint")]
pub mod restart_notice;
#[cfg(feature = "slint")]
pub mod search_engine;
#[cfg(feature = "slint")]
pub mod security;
pub mod session;
// Share the standalone, std-only implementation without importing the Deck workspace.
#[rustfmt::skip]
#[path = "../../../../../deck/crates/cz-os/src/sha256.rs"]
mod sha256;
#[cfg(feature = "slint")]
pub mod soft_keys;
#[cfg(feature = "slint")]
pub mod speaker;
#[cfg(feature = "slint")]
pub mod text_editor;
#[cfg(feature = "slint")]
pub mod tunnel;
#[cfg(all(feature = "device", feature = "slint"))]
pub mod unlock;
#[cfg(feature = "slint")]
pub mod update_lock;
#[cfg(feature = "slint")]
pub mod vault;
#[cfg(feature = "wayland")]
pub mod vkb;
#[cfg(feature = "slint")]
pub mod vnc_password;
#[cfg(feature = "slint")]
pub mod wifi_qr_ui;

/// CardputerZero hardware, XDG inotify watcher, and Web KVM runtime state held by `panel()`.
#[cfg(all(feature = "device", feature = "slint"))]
pub struct CzState {
    pub uinput: Option<flipper_ui::uinput::UinputInjector>,
    pub desktop_hid: Option<flipper_ui::uinput::DesktopHidInjector>,
    #[cfg(feature = "remote")]
    pub active_kvm_cfg: Option<(flipper_ui::leds::cz::WebKvmMode, String, usize)>,
    #[cfg(feature = "remote")]
    pub kvm_sync_now: bool,
    pub last_posture_shown: flipper_ui::leds::cz::Posture,
    pub was_desktop_live: bool,
    pub last_vnc_shown: &'static str,
    pub cfg_watch: flipper_ui::xdg::ConfigWatch,
    pub cfg_dirty: bool,
    pub backlight: backlight::Backlight,
}

#[cfg(all(feature = "device", feature = "slint"))]
impl CzState {
    pub fn new(headless: bool, wayland: bool) -> Self {
        let uinput = if headless || wayland {
            None
        } else {
            flipper_ui::uinput::UinputInjector::open()
                .map_err(|e| eprintln!("uinput         unavailable: {e}"))
                .ok()
        };
        let desktop_hid = if headless || wayland {
            None
        } else {
            flipper_ui::uinput::DesktopHidInjector::open()
                .map_err(|e| eprintln!("desktop-hid    unavailable: {e}"))
                .ok()
        };
        Self {
            uinput,
            desktop_hid,
            #[cfg(feature = "remote")]
            active_kvm_cfg: None,
            #[cfg(feature = "remote")]
            kvm_sync_now: false,
            last_posture_shown: flipper_ui::leds::cz::posture(),
            was_desktop_live: flipper_ui::desktop::socket_live(),
            last_vnc_shown: flipper_ui::desktop::vnc_mode(),
            cfg_watch: flipper_ui::xdg::ConfigWatch::new(),
            cfg_dirty: false,
            backlight: backlight::Backlight::new(backlight::Lcd, std::time::Instant::now()),
        }
    }
}

#[cfg(feature = "remote")]
pub fn sync_managed_web_kvm(
    web: &mut Option<flipper_ui::remote::RemoteView>,
    active_cfg: &mut Option<(flipper_ui::leds::cz::WebKvmMode, String, usize)>,
    assets_dir: &std::path::Path,
    try_usb_upgrade: bool,
) {
    use flipper_ui::leds::cz::{self, WebKvmMode};
    use flipper_ui::remote::{AuthConfig, RemoteView};

    let raw_mode = cz::web_kvm_mode();
    let posture = cz::posture();
    let effective = match raw_mode {
        WebKvmMode::Off => WebKvmMode::Off,
        WebKvmMode::Lan if posture != cz::Posture::Off => WebKvmMode::Off,
        other => other,
    };

    if effective == WebKvmMode::Off {
        if web.is_some() {
            *web = None;
            eprintln!(
                "remote view    disabled (mode={} posture={})",
                raw_mode.as_str(),
                posture.label()
            );
        }
        *active_cfg = None;
        return;
    }

    let pin = cz::web_kvm_pin();
    let need_rebind = match active_cfg.as_ref() {
        None => true,
        Some((cur_mode, cur_pin, _)) => {
            if *cur_mode != effective || *cur_pin != pin || web.is_none() {
                true
            } else if try_usb_upgrade && effective == WebKvmMode::Usb {
                web.as_ref().is_some_and(RemoteView::usb_binding_changed)
            } else {
                false
            }
        }
    };

    if !need_rebind {
        return;
    }

    *web = None;
    let (addrs, usb_only): (&[&str], bool) = match effective {
        WebKvmMode::Usb => (&["127.0.0.1:8899", "10.55.0.1:8899"], true),
        WebKvmMode::Lan => (&["[::]:8899"], false),
        WebKvmMode::Off => unreachable!(),
    };
    let certificate = flipper_ui::remote::Certificate::current();
    let auth = match certificate.configure(AuthConfig::new(pin.clone(), usb_only)) {
        Ok(auth) => auth,
        Err(e) => {
            eprintln!("remote view    TLS configuration failed: {e}");
            *active_cfg = None;
            return;
        }
    };
    match RemoteView::bind_secured(addrs, assets_dir.to_path_buf(), Some(auth)) {
        Ok(view) => {
            let cnt = view.bound_count();
            let scheme = if view.https() { "https" } else { "http" };
            eprintln!(
                "remote view    {scheme}://{}/ (mode={}, pin-protected, {} listener(s))",
                view.addr(),
                effective.as_str(),
                cnt
            );
            *active_cfg = Some((effective, pin, cnt));
            *web = Some(view);
        }
        Err(e) => {
            eprintln!("remote view    not serving ({}) yet: {e}", effective.as_str());
            *active_cfg = None;
        }
    }
}
