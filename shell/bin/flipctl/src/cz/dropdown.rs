//! A dropdown on a menu row: a framed list of the row's values, opened from a
//! row that shows the value in use and carries the drill-in bar.
//!
//! The list is our own `MenuDrop` (ui/menu_drop.slint) rather than upstream's
//! `DropPicker`, whose chip grows out of a `DropLine`: the shell's list rows show
//! their value as plain status, and the popup is one framed panel over that value.

use super::vnc_password::Encryption;
use flipper_ui::font::tw;
use flipper_ui::key::FlipperKey;
use flipper_ui::theme::{count, metric, PANEL_H};
use flipper_ui::ui::{MenuDropItem, Root};

/// Maximum options shown at once inside `MenuDrop` so tall lists fit cleanly on 320x170.
pub const MAX_VISIBLE: usize = 7;

/// What the dropdown chooses. Each has its own options, and its own way of taking
/// one: the caller acts on [`Open::pick`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Settings > Security > Unlock With.
    Unlock,
    /// Settings > Security > SSH.
    Ssh,
    /// Settings > Security > sudo.
    Sudo,
    /// VNC Password > Encryption.
    VncEncryption,
    /// Network / Kali Arsenal > Tunnel / VPN > Scene.
    TunnelScene,
    /// Network / Kali Arsenal > Tunnel / VPN > Profile.
    TunnelProfile,
    /// Network > Uplink.
    ShareUplink,
    /// Settings > Power > Low Battery Warning.
    LowBattery,
    VaultSize,
    VaultPassphrase,
    /// Network / Settings > Security > Network & USB > Stealth mode.
    Posture,
    /// Date & Time > Time Zone: the region. It leads to `City`.
    TimeZone,
    /// The cities of the region at this place in `TimeZone`.
    City(usize),
}

/// What each SSH entry sets, in the order of [`Choice::options`].
pub const SSH_AT: [super::security::Ssh; 3] =
    [super::security::Ssh::Password, super::security::Ssh::Keys, super::security::Ssh::Off];
/// Whether each sudo entry needs no password, in the order of [`Choice::options`].
pub const SUDO_OPEN_AT: [bool; 2] = [true, false];
/// What each VNC entry sets, in the order of [`Choice::options`].
pub const VNC_ENCRYPTION_AT: [Encryption; 2] = [Encryption::Default, Encryption::Required];

fn clamp_option_label(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_string();
    }
    let mut out: String = raw.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

impl Choice {
    pub fn options(self) -> &'static [&'static str] {
        match self {
            // As the lock screen puts it.
            Choice::Unlock => &["TAB or ENTER", "Password"],
            // As the Security status puts it.
            Choice::Ssh => &["Password login", "Keys only", "OFF"],
            Choice::Sudo => &["No password", "Asks password"],
            Choice::VncEncryption => &["Default", "Required"],
            Choice::TunnelScene => {
                &["OFF", "Sidekick", "Shield", "Router", "Surgical", "Dropbox", "IoT-Tap"]
            }
            Choice::LowBattery => &["OFF", "5%", "10%", "15%", "20%"],
            Choice::VaultPassphrase => &super::vault::PASSPHRASES,
            Choice::Posture => &["OFF", "Stealth", "Passive"],
            Choice::TunnelProfile
            | Choice::ShareUplink
            | Choice::VaultSize
            | Choice::TimeZone
            | Choice::City(_) => &[],
        }
    }

    /// Dynamic `(display_labels, raw_values, active_index, initial_cursor)` for this dropdown.
    /// Returns `None` while an async background query is still finding the current state.
    pub fn resolved(self) -> Option<(Vec<String>, Vec<String>, usize, usize)> {
        match self {
            Choice::Unlock
            | Choice::Ssh
            | Choice::Sudo
            | Choice::LowBattery
            | Choice::VaultPassphrase
            | Choice::Posture => {
                let cur = self.current()?;
                let opts: Vec<String> = self.options().iter().map(|s| (*s).to_string()).collect();
                let vals = opts.clone();
                Some((opts, vals, cur, cur))
            }
            Choice::VaultSize => {
                let opts = super::vault::size_labels();
                let at = super::vault::size_at()?;
                Some((opts.clone(), opts, at, at))
            }
            Choice::TimeZone => {
                let (names, at) = super::datetime::region_options();
                Some((names.clone(), names, at, at))
            }
            Choice::City(region) => {
                let (names, zones, at) = super::datetime::city_options(region);
                Some((names, zones, at.unwrap_or(usize::MAX), at.unwrap_or(0)))
            }
            Choice::VncEncryption => {
                let now = super::vnc_password::encryption()?;
                let opts: Vec<String> = self.options().iter().map(|s| (*s).to_string()).collect();
                let vals = opts.clone();
                // Custom is neither of the two, so either can be picked.
                let at = VNC_ENCRYPTION_AT.iter().position(|&at| at == now);
                Some((opts, vals, at.unwrap_or(usize::MAX), at.unwrap_or(0)))
            }
            Choice::TunnelScene => {
                let opts: Vec<String> = self.options().iter().map(|s| (*s).to_string()).collect();
                let vals = opts.clone();
                let (was, cursor) = super::tunnel::scene_dropdown_indices();
                Some((opts, vals, was, cursor))
            }
            Choice::TunnelProfile => {
                let profiles = super::tunnel::profiles()?;
                let selected = super::tunnel::selected_profile_for_dropdown(&profiles);
                let mut opts = vec![String::from("Auto")];
                let mut vals = vec![String::new()];
                let mut cur = 0;
                for (i, p) in profiles.iter().enumerate() {
                    if selected.as_deref() == Some(p.as_str()) {
                        cur = i + 1;
                    }
                    opts.push(clamp_option_label(p, 24));
                    vals.push(p.clone());
                }
                Some((opts, vals, cur, cur))
            }
            Choice::ShareUplink => {
                let profiles = super::tunnel::profiles()?;
                let target = super::tunnel::current_share_uplink_target();
                let mut opts = vec![String::from("Direct")];
                let mut vals = vec![String::from("direct")];
                let mut cur = 0;
                for p in &profiles {
                    if target == *p {
                        cur = vals.len();
                    }
                    opts.push(clamp_option_label(p, 24));
                    vals.push(p.clone());
                }
                if cur == 0 && target != "direct" {
                    cur = vals.len();
                    opts.push(clamp_option_label(&target, 24));
                    vals.push(target);
                }
                Some((opts, vals, cur, cur))
            }
        }
    }

    /// The option in use now. `None` while the device is still being looked at:
    /// SSH, sudo, and tunnel profiles are found on a thread, and found again after each change.
    pub fn current(self) -> Option<usize> {
        use super::security::audit;
        match self {
            Choice::Unlock => Some(match super::security::unlock() {
                super::security::Unlock::Keys => 0,
                super::security::Unlock::Password => 1,
            }),
            Choice::LowBattery => {
                let level = super::low_battery::threshold();
                super::low_battery::THRESHOLDS.iter().position(|&at| at == level)
            }
            Choice::VaultPassphrase => Some(usize::from(super::vault::own_passphrase())),
            Choice::Posture => Some(flipper_ui::leds::cz::posture() as usize),
            Choice::Ssh => {
                audit().and_then(|a| a.ssh).and_then(|ssh| SSH_AT.iter().position(|&at| at == ssh))
            }
            Choice::Sudo => audit()
                .and_then(|a| a.sudo_open)
                .and_then(|open| SUDO_OPEN_AT.iter().position(|&at| at == open)),
            Choice::VncEncryption
            | Choice::VaultSize
            | Choice::TunnelScene
            | Choice::TunnelProfile
            | Choice::ShareUplink
            | Choice::TimeZone
            | Choice::City(_) => self
                .resolved()
                .map(|(_, _, was, cursor)| if was == usize::MAX { cursor } else { was }),
        }
    }

    /// The row's value, as its chip shows it.
    pub fn status(self) -> String {
        match self {
            Choice::VaultSize => super::vault::size_label().into(),
            Choice::TunnelScene => super::tunnel::scene_status(),
            Choice::TunnelProfile => super::tunnel::profile_status(),
            Choice::ShareUplink => super::tunnel::share_uplink_status(),
            Choice::TimeZone | Choice::City(_) => super::datetime::zone_status(),
            Choice::VncEncryption => match super::vnc_password::encryption() {
                Some(Encryption::Default) => "Default",
                Some(Encryption::Required) => "Required",
                Some(Encryption::Custom) => "Custom",
                None => "Unknown",
            }
            .into(),
            _ => self.current().map_or("Checking", |at| self.options()[at]).to_string(),
        }
    }
}

/// An open dropdown, on the menu row it was opened from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Open {
    pub choice: Choice,
    /// Display labels for each option.
    pub options: Vec<String>,
    /// Canonical value identifiers corresponding 1:1 with `options`.
    pub values: Vec<String>,
    /// The row, in the menu's own numbering.
    pub row: usize,
    /// The option the selector is on.
    pub at: usize,
    /// Top visible index when `options.len() > MAX_VISIBLE`.
    pub scroll: usize,
    /// The option in use when it opened (`usize::MAX` when no option is active, e.g. `KILL` hold).
    pub was: usize,
}

impl Open {
    /// `None` while the option in use is not known yet: nothing can be picked
    /// against it.
    pub fn new(choice: Choice, row: usize) -> Option<Self> {
        let (options, values, was, at) = choice.resolved()?;
        if options.is_empty() {
            return None;
        }
        let at = at.min(options.len() - 1);
        let visible = options.len().min(MAX_VISIBLE);
        let scroll = at.saturating_sub(visible - 1);
        Some(Self { choice, options, values, row, at, scroll, was })
    }

    /// Up and down move the selector, and stop at the ends: two options are not
    /// worth wrapping around, and a stop says where the list ends.
    pub fn step(&mut self, down: bool) -> bool {
        if self.options.is_empty() {
            return false;
        }
        let last = self.options.len() - 1;
        self.go(if down { (self.at + 1).min(last) } else { self.at.saturating_sub(1) })
    }

    pub fn jump(&mut self, key: FlipperKey) -> bool {
        let last = self.options.len() as i32 - 1;
        let Some(to) = key.jump(self.at as i32, last, MAX_VISIBLE as i32) else { return false };
        self.go(to as usize);
        true
    }

    fn go(&mut self, to: usize) -> bool {
        let moved = to != self.at;
        self.at = to;
        let visible = self.options.len().min(MAX_VISIBLE);
        if self.at < self.scroll {
            self.scroll = self.at;
        } else if self.at >= self.scroll + visible {
            self.scroll = self.at + 1 - visible;
        }
        moved
    }

    /// Moves to the next option with another first letter, or back to the start of this
    /// one's or the one before it.
    pub fn step_letter(&mut self, down: bool) -> bool {
        let letter = |at: usize| self.options[at].chars().next();
        let to = if down {
            (self.at..self.options.len()).find(|&at| letter(at) != letter(self.at))
        } else {
            let before = self.at.saturating_sub(1);
            (0..=before).find(|&at| letter(at) == letter(before))
        };
        to.is_some_and(|to| self.go(to))
    }

    /// The list that Ok opens in place of this one: a region's cities.
    pub fn deeper(&self) -> Option<Self> {
        (self.choice == Choice::TimeZone).then(|| Self::new(Choice::City(self.at), self.row))?
    }

    /// The list that this one was opened from, on the same option.
    pub fn shallower(&self) -> Option<Self> {
        let Choice::City(region) = self.choice else { return None };
        let mut open = Self::new(Choice::TimeZone, self.row)?;
        open.go(region);
        Some(open)
    }

    /// The option chosen, or `None` when it is the one already in use.
    pub fn pick(&self) -> Option<usize> {
        (self.at != self.was).then_some(self.at)
    }

    fn visible_slice(&self) -> (usize, &[String]) {
        let visible = self.options.len().min(MAX_VISIBLE);
        let max_scroll = self.options.len().saturating_sub(visible);
        let start = self.scroll.min(max_scroll);
        (start, &self.options[start..start + visible])
    }
}

/// Where an open dropdown's frame goes on the panel, and its row's selector, which
/// the wash leaves clear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub row_x: i32,
    pub row_y: i32,
    pub row_w: i32,
    pub row_h: i32,
}

/// How tall a dropdown of `n` options is.
pub fn height(n: usize) -> i32 {
    n as i32 * metric::MENU_DROP_ITEM_H + 2 * metric::MENU_DROP_PAD
}

/// Lays `open` out over its row of a list scrolled to `scroll`, `total` rows long,
/// in a submenu (with a breadcrumb) or not. It opens on the row's value, inside the
/// row's selector and just left of the drill-in bar, which stays in view beside it;
/// moved up as far as it has to be to clear the soft buttons.
pub fn layout(open: &Open, scroll: i32, total: i32, submenu: bool) -> Layout {
    let top = if submenu { metric::SUBMENU_CONTAINER_Y } else { metric::LIST_CONTAINER_Y };
    let row_y = top + (open.row as i32 - scroll) * (metric::MENU_LINE_H + 1);
    let sel_w = if total > count::LIST_VISIBLE_ROWS {
        metric::SELECTOR_W_SCROLL
    } else {
        metric::SELECTOR_W_FULL
    };
    let sel_y = row_y + metric::SELECTOR_Y_OFFSET;
    let (_, shown) = open.visible_slice();
    let widest = open.options.iter().map(|o| tw(o)).max().unwrap_or(0);
    let right = metric::SELECTOR_X + sel_w - metric::CARD_CHEVRON_W - metric::MENU_DROP_GAP;
    let max_w = (right - metric::SELECTOR_X).max(metric::MENU_DROP_MIN_W);
    let bar = if open.options.len() > MAX_VISIBLE { metric::SCROLLBAR_W + 1 } else { 0 };
    let w = (metric::MENU_DROP_TEXT_X + widest + metric::MENU_DROP_PAD_R + bar)
        .max(metric::MENU_DROP_MIN_W)
        .min(max_w);
    let h = height(shown.len());
    // The frame's shadow is a pixel below it, and has to clear the soft buttons too.
    let floor = PANEL_H as i32 - metric::BUTTON_H - 1;
    let y = (sel_y + metric::MENU_DROP_GAP + 1).min(floor - h).max(metric::BREADCRUMB_Y);
    // The selector's drop shadow is a pixel below it and to its right.
    Layout {
        x: (right - w).max(metric::SELECTOR_X),
        y,
        w,
        h,
        row_x: metric::SELECTOR_X,
        row_y: sel_y,
        row_w: sel_w + 1,
        row_h: metric::SELECTOR_H + 1,
    }
}

/// Puts `open` on the screen, or takes the dropdown away.
pub fn show(screen: &Root, open: Option<&Open>) {
    let Some(open) = open else {
        screen.set_drop_open(false);
        return;
    };
    let submenu = !screen.get_breadcrumb().is_empty();
    let l = layout(open, screen.get_scroll(), screen.get_total(), submenu);
    let current = open.was;
    let (start, shown) = open.visible_slice();
    let items: Vec<MenuDropItem> = shown
        .iter()
        .enumerate()
        .map(|(i, o)| MenuDropItem { text: o.as_str().into(), current: start + i == current })
        .collect();
    screen.set_drop_items(slint::ModelRc::new(slint::VecModel::from(items)));
    screen.set_drop_x(l.x as f32);
    screen.set_drop_y(l.y as f32);
    screen.set_drop_w(l.w as f32);
    screen.set_drop_selected(open.at.saturating_sub(start) as i32);
    screen.set_drop_total(open.options.len() as i32);
    screen.set_drop_offset(start as i32);
    screen.set_drop_row_x(l.row_x as f32);
    screen.set_drop_row_y(l.row_y as f32);
    screen.set_drop_row_w(l.row_w as f32);
    screen.set_drop_row_h(l.row_h as f32);
    screen.set_drop_open(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_entry_has_one_value() {
        assert_eq!(SSH_AT.len(), Choice::Ssh.options().len());
        assert_eq!(SUDO_OPEN_AT.len(), Choice::Sudo.options().len());
        assert_eq!(Choice::Ssh.options()[0], "Password login");
        assert_eq!(SSH_AT[0], super::super::security::Ssh::Password);
        assert_eq!(Choice::Sudo.options()[1], "Asks password");
        assert_eq!(super::super::low_battery::THRESHOLDS.len(), Choice::LowBattery.options().len());
        assert!(!SUDO_OPEN_AT[1]);
        use flipper_ui::leds::cz::Posture;
        assert_eq!(Choice::Posture.options(), Posture::ALL.map(Posture::label));
        for (i, posture) in Posture::ALL.into_iter().enumerate() {
            assert_eq!(posture as usize, i, "the entry in use is found by this order");
        }
    }

    fn open(row: usize) -> Open {
        Open::new(Choice::Unlock, row).expect("unlock dropdown")
    }

    #[test]
    fn paging_keys_move_a_long_list_and_stop_at_its_ends() {
        let mut o = open(0);
        o.options = (0..20).map(|i| i.to_string()).collect();
        for (key, at, scroll) in [
            (FlipperKey::PageDown, 7, 1),
            (FlipperKey::End, 19, 13),
            (FlipperKey::PageDown, 19, 13),
            (FlipperKey::PageUp, 12, 12),
            (FlipperKey::Home, 0, 0),
        ] {
            assert!(o.jump(key));
            assert_eq!((o.at, o.scroll), (at, scroll), "{key:?}");
        }
        assert!(!o.jump(FlipperKey::Down));
    }

    #[test]
    fn the_selector_stops_at_both_ends() {
        let mut o = open(1);
        assert!(!o.step(false));
        assert!(o.step(true));
        assert_eq!(o.at, 1);
        assert!(!o.step(true));
        assert_eq!(o.at, 1);
    }

    #[test]
    fn a_long_list_is_crossed_by_first_letters() {
        let names = ["Adak", "Anchorage", "Belem", "Boise", "Bogota", "Chicago"];
        let options: Vec<String> = names.map(String::from).to_vec();
        let mut o = Open { choice: Choice::City(1), values: options.clone(), options, ..open(1) };
        for (down, to) in [
            (true, "Belem"),
            (true, "Chicago"),
            (true, "Chicago"),
            (false, "Belem"),
            (false, "Adak"),
            (false, "Adak"),
        ] {
            let was = o.at;
            assert_eq!(o.step_letter(down), o.at != was);
            assert_eq!(o.options[o.at], to);
        }
        o.step(true);
        assert!(o.step_letter(false), "from the middle of a letter to its start");
        assert_eq!(o.at, 0);
    }

    /// It opens on the row's value, inside the selector and clear of the drill-in bar.
    #[test]
    fn it_opens_on_the_rows_value() {
        let l = layout(&open(1), 0, 9, true);
        let row_y = metric::SUBMENU_CONTAINER_Y + metric::MENU_LINE_H + 1;
        assert!(l.y >= row_y + metric::SELECTOR_Y_OFFSET && l.y < row_y + metric::MENU_LINE_H);
        let bar = metric::SELECTOR_X + metric::SELECTOR_W_SCROLL - metric::CARD_CHEVRON_W;
        assert!(l.x + l.w < bar);
        assert!(l.w >= metric::MENU_DROP_MIN_W);
    }

    /// Low in the list it moves up rather than covering the soft buttons, and tall
    /// dynamic lists window cleanly within MAX_VISIBLE rows on 320x170.
    #[test]
    fn it_moves_up_clear_of_the_soft_buttons() {
        let last = count::LIST_VISIBLE_ROWS as usize - 1;
        let l = layout(&open(last), 0, 9, true);
        assert!(l.y + l.h <= PANEL_H as i32 - metric::BUTTON_H);

        let opts: Vec<String> = (0..12).map(|i| format!("profile-{i:02}")).collect();
        let mut tall = Open {
            choice: Choice::TunnelProfile,
            values: opts.clone(),
            options: opts,
            row: 1,
            at: 0,
            scroll: 0,
            was: 0,
        };
        let lt = layout(&tall, 0, 6, true);
        assert_eq!(lt.h, height(MAX_VISIBLE));
        assert!(lt.y >= metric::BREADCRUMB_Y);
        assert!(lt.y + lt.h <= PANEL_H as i32 - metric::BUTTON_H);
        for _ in 0..10 {
            assert!(tall.step(true));
        }
        assert_eq!(tall.at, 10);
        assert_eq!(tall.scroll, 10 + 1 - MAX_VISIBLE);
    }
}
