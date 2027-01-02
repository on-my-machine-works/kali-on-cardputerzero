//! Walks the flipper-ui component set on the panel, or headlessly to a PNG.
//!
//! Modes:
//!   --panel        DRM/KMS + evdev on the device (needs the `device` feature)
//!   --wayland      a compositor owns the panel; we are a client of it
//!   --png <path>   render one frame and exit (needs the `slint` feature)
//!
//! On the panel: up and down move the selection, ok flashes the press state,
//! back or esc exits.

#![cfg_attr(not(feature = "device"), allow(dead_code, unused_imports))]

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [arg] = args.as_slice() {
        if let Some(result) = flipper_ui::admin::askpass(arg) {
            return if result.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
        }
    }
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let value =
        |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();

    if has("--help") || args.is_empty() {
        eprintln!("{}", USAGE);
        return ExitCode::SUCCESS;
    }

    // Hand a bundle to the flipctl that owns the panel. What a bundle's AppRun does
    // when a desktop starts it, so it is in every build.
    if args.first().map(String::as_str) == Some("open") {
        return open_bundle(args.get(1).map(String::as_str));
    }
    if args.first().map(String::as_str) == Some("session") {
        return cz::session::cli(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("desktop-bar") {
        return cz::desktop_bar::run();
    }
    if args.first().map(String::as_str) == Some("reload") {
        return match flipper_ui::ipc::send(&flipper_ui::ipc::Request::Reload) {
            flipper_ui::ipc::Reply::Ok(_) => ExitCode::SUCCESS,
            _ => ExitCode::from(1),
        };
    }
    if args.first().map(String::as_str) == Some("unseal") {
        return match flipper_ui::ipc::send(&flipper_ui::ipc::Request::Unseal) {
            flipper_ui::ipc::Reply::Ok(_) => ExitCode::SUCCESS,
            flipper_ui::ipc::Reply::Refused(why) => {
                eprintln!("czctl: {why}");
                ExitCode::from(1)
            }
            flipper_ui::ipc::Reply::NotRunning => ExitCode::from(2),
        };
    }
    if args.first().map(String::as_str) == Some("release-hardware") {
        let [_, name] = args.as_slice() else { return ExitCode::FAILURE };
        return match flipper_ui::claim::release_hardware(name) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("release-hardware: {e}");
                ExitCode::FAILURE
            }
        };
    }
    #[cfg(feature = "slint")]
    if args.first().is_some_and(|arg| arg == "prepare-vnc") {
        use cz::vnc_password::Preset;
        let preset = match &args[1..] {
            [] => None,
            [arg] if arg == "harden" => Some(Preset::Harden),
            [arg] if arg == "undo" => Some(Preset::Undo),
            _ => return ExitCode::FAILURE,
        };
        return match cz::vnc_password::prepare(preset) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("Could not prepare WayVNC credentials: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if args.as_slice() == ["sd-modes"] {
        return sd_modes();
    }
    if args.first().map(String::as_str) == Some("sim-sel") {
        return sim_sel(args.get(1).map(String::as_str));
    }
    if has("--warm-bundles") {
        let list = flipper_ui::bundle::discover_all(&flipper_ui::bundle::roots());
        eprintln!("apps           warmed {} bundle cache entries", list.len());
        return ExitCode::SUCCESS;
    }

    if let Some(raw_theme) = value("--theme") {
        if let Some(choice) = flipper_ui::theme_choice::ThemeChoice::parse(&raw_theme) {
            if has("--png") {
                std::env::set_var("FLIPCTL_THEME", choice.slug());
                flipper_ui::theme_choice::set_ephemeral(choice);
            } else {
                flipper_ui::theme_choice::save(choice);
            }
        } else {
            eprintln!(
                "czctl: unknown --theme {raw_theme:?} (expected kali-dark, og-flipper, flipper-mono, \
                 or catppuccin-mocha)"
            );
            return ExitCode::FAILURE;
        }
    }

    let result = if has("--panel") || has("--headless") || has("--wayland") {
        let frames = value("--frames").and_then(|v| v.parse::<u64>().ok());
        panel(PanelArgs {
            kms_device: value("--kms-device"),
            max_frames: frames,
            auto: has("--auto") || has("--bench"),
            bench: has("--bench"),
            remote: value("--remote"),
            assets: value("--assets"),
            headless: has("--headless"),
            wayland: has("--wayland"),
        })
    } else if let Some(path) = value("--png") {
        png(
            &path,
            value("--press").and_then(|v| v.parse::<i32>().ok()),
            value("--screen"),
            value("--select").and_then(|v| v.parse::<i32>().ok()),
            has("--modal"),
        )
    } else {
        eprintln!("{}", USAGE);
        return ExitCode::FAILURE;
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("czctl: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `czctl sd-modes`: what the SD card supports and has selected, for System info,
/// which runs it through sudo. Takes no device: it asks the SD card and nothing else.
fn sd_modes() -> ExitCode {
    use flipper_ui::sysinfo;
    match sysinfo::sd_disk().and_then(|disk| sysinfo::sd_switch_status(&disk)) {
        Some(status) => {
            print!("{}", sysinfo::sd_switch_of(&status).to_text());
            ExitCode::SUCCESS
        }
        None => ExitCode::FAILURE,
    }
}

/// `czctl sim-sel [physical|esim]`: which card the board's SIM selector has the M.2
/// modem on, or put it on one. The 5G Modem app runs it through sudo, since only
/// root may open the SoC's GPIO chips.
fn sim_sel(to: Option<&str>) -> ExitCode {
    use flipper_ui::simsel::{self, Card};
    let Some(to) = to else {
        return match simsel::read_here() {
            Some(card) => {
                println!("{}", card.word());
                ExitCode::SUCCESS
            }
            None => ExitCode::FAILURE,
        };
    };
    let Some(card) = Card::from_word(to) else {
        eprintln!("usage: czctl sim-sel [physical|esim]");
        return ExitCode::from(2);
    };
    match simsel::set_here(card) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("czctl: sim-sel: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `czctl open <FILE|APP_ID|SLUG>`: desktop or CLI hand-off to the running `czctl`.
///
/// Supports bundle/script paths as well as namespaced targets (`cz:nfc`, `m5:nfc`,
/// `fap:doom`) and unprefixed slugs (`nfc`, `cz-nfc`, resolved `cz:` -> `fap:` -> `m5:`).
/// Exit 0 when the app is on the panel, 1 when flipctl refused, 2 when nothing is
/// listening, so AppRun can tell the three apart.
fn open_bundle(target: Option<&str>) -> ExitCode {
    use flipper_ui::ipc::{send, Reply, Request};
    let Some(target) = target.map(str::trim).filter(|s| !s.is_empty()) else {
        eprintln!("usage: czctl open <FILE|cz:slug|fap:slug|m5:slug|slug>");
        return ExitCode::from(1);
    };
    let looks_like_path = target.contains('/')
        || target.ends_with(".AppImage")
        || target.ends_with(".sh")
        || target.ends_with(".desktop")
        || std::path::Path::new(target).exists();
    let req = if looks_like_path {
        match std::fs::canonicalize(target) {
            Ok(path) => Request::Open(path),
            Err(e) => {
                eprintln!("czctl: {target}: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        Request::OpenTarget(target.to_string())
    };
    match send(&req) {
        Reply::Ok(what) => {
            eprintln!("ok {what}");
            ExitCode::SUCCESS
        }
        Reply::Refused(why) => {
            eprintln!("czctl: {why}");
            ExitCode::from(1)
        }
        Reply::NotRunning => {
            eprintln!("czctl: not running");
            ExitCode::from(2)
        }
    }
}

/// The app list's soft keys: Back, which leaves a folder or the list, and Open, which
/// walks into a folder or starts an app, when there is a row to press it on.
#[cfg(feature = "slint")]
fn app_list_buttons(rows: usize) -> Vec<String> {
    let open = if rows > 0 { "Open" } else { "" };
    ["Back", "", "", "", open].iter().map(|s| s.to_string()).collect()
}

const USAGE: &str = "\
Kali Cyberdeck Shell for M5Stack CardputerZero (320x170 RGB565 + :8899 Web KVM)

usage: czctl [--panel [--kms-device PATH]] [--png PATH]
       czctl open <FILE|cz:slug|fap:slug|m5:slug|slug>
       czctl session <start [NAME]|stop|status|report [NAME]|list>
       czctl reload
       czctl desktop-bar
       czctl sd-modes
       czctl sim-sel [physical|esim]

  open TARGET    put a bundle or installed app (e.g. cz:nfc, m5:nfc, nfc) on the panel
  session CMD    manage engagement session blackbox and offline REPORT.md
  reload         refresh managed Web KVM, Stealth, theme, and desktop state immediately
  desktop-bar    the status line of the HDMI desktop, in the i3bar protocol
  sd-modes       what the SD card supports and has selected: speeds, power
                 limit, current, command system. Asks the card with CMD6 in
                 check mode, which needs root
  sim-sel        which card the board's SIM selector puts the M.2 modem on, or
                 move it to one. Needs root; the modem reads the card again
                 only when it restarts

  --panel        drive the real 320x170 SPI panel and CardputerZero keypad
  --wayland      present to the compositor that owns the panel, and take its keys
  --kms-device   override device autodetection (e.g. /dev/dri/cardputer-zero-internal)
  --frames N     exit after N committed frames, reporting timings
  --auto         advance the selection on a timer, so frames are produced
                 without anyone pressing a button
  --bench        redraw as fast as the panel accepts, to measure the ceiling
  --remote ADDR  also serve the browser Web KVM, e.g. [::]:8899
  --headless     serve the browser view only: no KMS, no hardware buttons
  --assets DIR   where remote Web KVM assets live (/usr/share/czctl/assets/remote)
  --png PATH     render one frame headlessly and write a PNG
  --screen NAME  with --png, render a menu level (main, kali, hardware, network,
                 settings), a detail screen (system, ethernet, routing, disk,
                 battery, update, update-run1..5, update-done), or manager /
                 manager-info / manager-install
  --select N     with --screen, which row is selected
  --demo         with --png, show made-up values in place of this device's
                 addresses, network name, PIN and sensor readings
  --modal        with --png, draw a sample modal dialog over the screen
  --press SLOT   with --png, draw soft slot SLOT in its pressed state. The real
                 flash is 30ms, too brief to catch over the remote view

Switches read from the environment, all off unless set:
  FLIPCTL_KEYLOG    every key, and where it was sent
  FLIPCTL_PERFLOG   the per-second cost of hosting an app and of taking cards
  FLIPCTL_FRAMELOG  how much of a captured frame is not black, every tenth one";

mod cz;
#[cfg(feature = "slint")]
use cz::menus;

/// The five detail screens: their pollers and their row builders.
///
/// Each screen owns a `Watch` at the cadence its prototype scene uses, so opening
/// a screen starts polling and leaving it stops. The row builders mirror what the
/// scenes draw, in the same order, restyled onto label/value rows.
#[cfg(feature = "slint")]
mod detail {
    use std::time::Duration;

    use flipper_ui::ota::{self, Build, Channel, Listing, Offer, Progress, Step};
    use flipper_ui::sysinfo::{self, Battery, Disk, System};
    use flipper_ui::ui::DetailRow;
    use flipper_ui::watch::Watch;

    use super::menus::Detail;

    fn row(label: &str, value: &str) -> DetailRow {
        DetailRow { kind: 0, label: label.into(), value: value.into(), percent: 0, dim: false }
    }

    fn divider() -> DetailRow {
        DetailRow { kind: 1, ..row("", "") }
    }

    fn gauge(label: &str, percent: i32) -> DetailRow {
        DetailRow { kind: 2, percent: percent.clamp(0, 100), ..row(label, "") }
    }

    /// A full-width line with no value column.
    fn text(label: &str) -> DetailRow {
        DetailRow { kind: 3, ..row(label, "") }
    }

    /// One step of a run, marked as still to come, under way (the spinner) or done.
    #[derive(Copy, Clone, PartialEq, Eq)]
    enum Mark {
        ToCome = 0,
        Now = 1,
        Done = 2,
    }

    fn step_row(label: &str, value: &str, mark: Mark) -> DetailRow {
        DetailRow { kind: 12, percent: mark as i32, dim: mark == Mark::ToCome, ..row(label, value) }
    }

    /// A label and its value, or, when the two do not fit on one row, the label on
    /// its own and the value wrapped onto full-width lines under it: tokens.toml's
    /// rule is that long text wraps on a detail screen rather than being cut. An
    /// unknown value is a dash, since the fonts have nothing else to show it with.
    fn long(label: &str, value: &str) -> Vec<DetailRow> {
        use flipper_ui::font::ROW;
        use flipper_ui::theme::metric::MARGIN_H;
        let value = if value.is_empty() { "-" } else { value };
        let room = i32::from(flipper_ui::PANEL_W) - 2 * MARGIN_H;
        let width = |t: &str| i32::from(ROW.text_width(t));
        if width(label) + MARGIN_H + width(value) <= room {
            return vec![row(label, value)];
        }
        let mut out = vec![row(label, "")];
        out.extend(wrapped(value));
        out
    }

    /// Text on full-width lines, broken between words, and inside a word only when
    /// the word alone is wider than a line: a hash has no space to break at.
    fn wrapped(value: &str) -> Vec<DetailRow> {
        use flipper_ui::theme::metric::MARGIN_H;
        let room = i32::from(flipper_ui::PANEL_W) - 2 * MARGIN_H;
        word_lines(value, room).iter().map(|line| text(line)).collect()
    }

    /// One item of a list: a dash, then the text wrapped onto lines that all start
    /// where its first word does. The table's wrapping cell, with the dash for its
    /// label and no right column.
    fn list_item(value: &str) -> Vec<DetailRow> {
        use flipper_ui::font::ROW;
        use flipper_ui::theme::metric::{MARGIN_H, TABLE_GAP};
        const DASH: &str = "-";
        let room = i32::from(flipper_ui::PANEL_W)
            - 2 * MARGIN_H
            - i32::from(ROW.text_width(DASH))
            - TABLE_GAP;
        word_lines(value, room)
            .iter()
            .enumerate()
            .map(|(i, line)| DetailRow { kind: if i == 0 { 6 } else { 8 }, ..row(DASH, line) })
            .collect()
    }

    /// `value` in lines no wider than `room` pixels of the row face, broken between
    /// words, and inside a word only when the word alone is wider than a line.
    fn word_lines(value: &str, room: i32) -> Vec<String> {
        use flipper_ui::font::ROW;
        let width = |t: &str| i32::from(ROW.text_width(t));
        let mut out = Vec::new();
        let mut line = String::new();
        for word in value.split_whitespace() {
            let next = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if width(&next) <= room {
                line = next;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            for c in word.chars() {
                if width(&format!("{line}{c}")) > room && !line.is_empty() {
                    out.push(std::mem::take(&mut line));
                }
                line.push(c);
            }
        }
        if !line.is_empty() {
            out.push(line);
        }
        out
    }

    /// Where moving `forward` (the right key, to a newer build) along a newest-first
    /// list of `total` versions from `at` lands: towards its start. No wrapping: the
    /// ends of a list of versions are ends, and the chevrons go out at them to say so.
    fn step_index(at: usize, total: usize, forward: bool) -> usize {
        if total == 0 {
            return 0;
        }
        if forward {
            at.saturating_sub(1)
        } else {
            (at + 1).min(total - 1)
        }
    }

    /// A value the left and right keys change, between the chevrons the settings
    /// rows use. A detail screen has no cursor, so a screen may have one of these
    /// and the keys act on it wherever they are pressed.
    fn chevron(label: &str, value: &str) -> DetailRow {
        DetailRow { kind: 4, ..row(label, value) }
    }

    /// One row of a three-column table, as its lines and their right-column text:
    /// `left` in the left column, `middle` in the cell, `right` in the right column,
    /// each cut to its width in pixels from tokens.toml. A one-line cell is
    /// right-aligned against the right column. One too wide for that wraps, starting
    /// a gap after `left` rather than at the column's edge, so a short `left` leaves
    /// no hole, and its lines start together there.
    fn table_row(left: &str, middle: &str, right: &str) -> Vec<(DetailRow, String)> {
        use flipper_ui::font::ROW;
        use flipper_ui::theme::metric::{MARGIN_H, TABLE_GAP, TABLE_LEFT_W, TABLE_RIGHT_W};
        let width = |t: &str| i32::from(ROW.text_width(t));
        let cell = i32::from(flipper_ui::PANEL_W)
            - 2 * MARGIN_H
            - TABLE_LEFT_W
            - TABLE_RIGHT_W
            - 2 * TABLE_GAP;
        let left = cut(left, TABLE_LEFT_W, "..");
        let right = cut(right, TABLE_RIGHT_W, "");
        if width(middle) <= cell {
            return vec![(DetailRow { kind: 7, ..row(&left, middle) }, right)];
        }
        let wide = cell + TABLE_LEFT_W - width(&left);
        cell_lines(middle, wide, width)
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let (kind, aside) = if i == 0 { (6, right.clone()) } else { (8, String::new()) };
                (DetailRow { kind, ..row(&left, line) }, aside)
            })
            .collect()
    }

    /// `text` cut to `budget` pixels of the row face, ending in `tail` when it had to
    /// be: ".." for a name, nothing for a hash, whose prefix is how one is shortened.
    fn cut(text: &str, budget: i32, tail: &str) -> String {
        use flipper_ui::font::ROW;
        let width = |t: &str| i32::from(ROW.text_width(t));
        if width(text) <= budget {
            return text.to_string();
        }
        let mut out = String::new();
        for c in text.chars() {
            out.push(c);
            if width(&format!("{out}{tail}")) > budget {
                out.pop();
                break;
            }
        }
        out + tail
    }

    /// `text` cut into lines no wider than `budget`, after a `/`, `-`, `.` or `_`
    /// where one falls on the line, which is where a branch name reads as broken
    /// rather than cut, and anywhere otherwise.
    fn cell_lines(text: &str, budget: i32, width: impl Fn(&str) -> i32) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = text;
        while width(rest) > budget {
            let ends: Vec<usize> = rest
                .char_indices()
                .map(|(i, c)| i + c.len_utf8())
                .take_while(|&end| width(&rest[..end]) <= budget)
                .collect();
            let Some(&last) = ends.last() else { break };
            let cut = ends
                .iter()
                .rev()
                .find(|&&end| rest[..end].ends_with(['/', '-', '.', '_']))
                .copied()
                .unwrap_or(last);
            out.push(rest[..cut].to_string());
            rest = &rest[cut..];
        }
        out.push(rest.to_string());
        out
    }

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct SdPartition {
        pub label: String,
        pub size_gb: f32,
        pub dual_boot_stock: bool,
        pub usage: Disk,
    }

    /// The disks and partitions the Disk info screen shows.
    ///
    /// Boards with dedicated internal flash (`UFS` or `eMMC`) show internal storage plus
    /// the external SD card. SD-booted boards like CardputerZero enumerate the microSD
    /// card total and every partition on it (`Kali Root`, `Boot`, and Dual-Boot `Original OS`).
    #[derive(Clone, Default, PartialEq)]
    pub struct Disks {
        pub internal: Disk,
        pub internal_kind: &'static str,
        pub sd: Disk,
        pub sd_label: &'static str,
        pub sd_card_summary: Option<String>,
        pub sd_partitions: Vec<SdPartition>,
    }

    pub fn format_sd_partitions(
        total_gb: Option<f32>,
        model: Option<String>,
        parts: Vec<sysinfo::BlockPartition>,
        has_stock_cfg: bool,
    ) -> (Option<String>, Vec<SdPartition>) {
        let sum_gb: f32 =
            ((parts.iter().map(|p| p.size_gb as f64).sum::<f64>()) * 10.0).round() as f32 / 10.0;
        let card_gb = total_gb.filter(|&g| g > 0.0).or_else(|| (sum_gb > 0.0).then_some(sum_gb));
        let summary = match (model.filter(|m| !m.is_empty()), card_gb) {
            (Some(m), Some(gb)) => Some(format!("{m} ({gb:.1} GB)")),
            (None, Some(gb)) => Some(format!("{gb:.1} GB")),
            (Some(m), None) => Some(m),
            (None, None) => None,
        };

        let is_dual_boot = has_stock_cfg;

        let mut ordered: Vec<(u8, u32, SdPartition)> = parts
            .into_iter()
            .map(|p| {
                let (prio, label, dual_boot_stock) = match p.mount_point.as_deref() {
                    Some("/") => (0, format!("Kali Root (p{})", p.number), false),
                    Some("/boot/firmware" | "/boot") => (1, format!("Boot (p{})", p.number), false),
                    None if p.number == 1 => (1, format!("Boot (p{})", p.number), false),
                    None if p.number == 2 && is_dual_boot => {
                        (2, format!("Original OS (p{})", p.number), true)
                    }
                    Some(mp) => (3, format!("{mp} (p{})", p.number), false),
                    None => (3, format!("Partition (p{})", p.number), false),
                };
                (
                    prio,
                    p.number,
                    SdPartition { label, size_gb: p.size_gb, dual_boot_stock, usage: p.usage },
                )
            })
            .collect();
        ordered.sort_by_key(|(prio, num, _)| (*prio, *num));
        (summary, ordered.into_iter().map(|(_, _, p)| p).collect())
    }

    fn read_disks() -> Disks {
        if crate::cz::render_demo::on() {
            let parts = vec![
                sysinfo::BlockPartition {
                    name: "mmcblk0p1".into(),
                    number: 1,
                    size_gb: 0.5,
                    mount_point: Some("/boot/firmware".into()),
                    usage: Disk {
                        device: "/dev/mmcblk0p1".into(),
                        mounted: true,
                        used_gb: 0.1,
                        total_gb: 0.5,
                    },
                },
                sysinfo::BlockPartition {
                    name: "mmcblk0p2".into(),
                    number: 2,
                    size_gb: 9.9,
                    mount_point: None,
                    usage: Disk {
                        device: "/dev/mmcblk0p2".into(),
                        mounted: false,
                        used_gb: 0.0,
                        total_gb: 9.9,
                    },
                },
                sysinfo::BlockPartition {
                    name: "mmcblk0p3".into(),
                    number: 3,
                    size_gb: 20.9,
                    mount_point: Some("/".into()),
                    usage: Disk {
                        device: "/dev/mmcblk0p3".into(),
                        mounted: true,
                        used_gb: 5.2,
                        total_gb: 20.4,
                    },
                },
            ];
            let (sd_card_summary, sd_partitions) =
                format_sd_partitions(Some(31.3), None, parts, true);
            return Disks { sd_card_summary, sd_partitions, ..Default::default() };
        }
        let usage = |disk: Option<String>| {
            disk.and_then(|d| sysinfo::largest_partition(&d))
                .map(|part| sysinfo::disk(&part))
                .unwrap_or_default()
        };
        let sd_dev = sysinfo::sd_disk();
        match sysinfo::internal_disk() {
            Some((disk, kind)) => Disks {
                internal: usage(Some(disk)),
                internal_kind: kind,
                sd: usage(sd_dev),
                sd_label: "SD Card",
                ..Default::default()
            },
            None => {
                let root_dev = sysinfo::device_at("/");
                let root_on_sd =
                    root_dev.as_deref().zip(sd_dev.as_deref()).is_some_and(|(r, s)| {
                        r == s
                            || r.strip_prefix(s).is_some_and(|rest| {
                                rest.starts_with('p')
                                    && !rest[1..].is_empty()
                                    && rest[1..].chars().all(|c| c.is_ascii_digit())
                            })
                    });
                if let (true, Some(sd)) = (root_on_sd, sd_dev.as_deref()) {
                    let parts = sysinfo::disk_partitions(sd);
                    if !parts.is_empty() {
                        let has_stock_cfg = [
                            "/boot/firmware/config.stock.txt",
                            "/boot/firmware/config.kali.txt",
                            "/boot/firmware/kali-dualboot.state",
                        ]
                        .iter()
                        .any(|p| std::path::Path::new(p).exists());
                        let (sd_card_summary, sd_partitions) = format_sd_partitions(
                            sysinfo::block_size_gb(sd),
                            sysinfo::block_model(sd),
                            parts,
                            has_stock_cfg,
                        );
                        return Disks { sd_card_summary, sd_partitions, ..Default::default() };
                    }
                    return Disks {
                        internal: sysinfo::disk_at("/"),
                        internal_kind: "microSD (/)",
                        sd: sysinfo::disk_at("/boot/firmware"),
                        sd_label: "Boot (FAT32)",
                        ..Default::default()
                    };
                }
                Disks {
                    internal: sysinfo::disk_at("/"),
                    internal_kind: "Disk",
                    sd: usage(sd_dev),
                    sd_label: "SD Card",
                    ..Default::default()
                }
            }
        }
    }

    /// Whichever screen is open, with its poller.
    ///
    /// One variant per screen rather than one struct with five options: only one
    /// screen is ever open, and dropping this stops exactly one thread.
    pub enum Live {
        System(Watch<System>),
        Desktop(Watch<flipper_ui::desktop::DesktopSnap>),
        Ethernet(Watch<Vec<flipper_ui::sysinfo::Iface>>),
        Routing(flipper_ui::route_watch::RouteWatch, Watch<crate::cz::net_glance::Glance>),
        Disk(Watch<Disks>),
        Battery(Watch<Battery>),
        /// Not a poller: ModemManager says when something changes. See `mm`.
        Modem(Box<ModemScreen>),
        Update(Box<UpdateScreen>),
        Revisions(sysinfo::Install),
        About(AboutInfo),
        Sharing(Watch<crate::cz::net_share::Snap>),
        Session(Box<crate::cz::session::SessionScreen>),
        QrFerry(Box<crate::cz::qr_ferry::QrFerryScreen>),
    }

    /// The Update Kali CZ screen (`cz-ota`).
    pub struct UpdateScreen {
        pub channel: std::cell::Cell<Channel>,
        /// Which of `offers()` is chosen, an index into that filtered list.
        at: std::cell::Cell<usize>,
        listing: std::cell::RefCell<Option<Result<Listing, String>>>,
        loading: std::cell::RefCell<Option<std::sync::mpsc::Receiver<Result<Listing, String>>>>,
        /// The newest report of the run started here, if one was.
        step: std::cell::RefCell<Option<Step>>,
        /// The last progress the run reported, kept once it ends: the finished
        /// screen still lists its steps.
        last: std::cell::RefCell<Progress>,
        /// Where the run goes: "Updating to" and the build, or "Rolling back to".
        heading: std::cell::RefCell<(String, String)>,
        /// When the run ended, and whether RESTART_GRACE has run out since: a run
        /// that ended well is waiting for the shell to be restarted onto it.
        ended: std::cell::Cell<Option<std::time::Instant>>,
        grace_over: std::cell::Cell<bool>,
        running: std::cell::RefCell<Option<std::sync::mpsc::Receiver<Step>>>,
        /// Every build offered, whatever the channel, and installed whether or not it
        /// is newer: unlocked by five PTT taps.
        force: std::cell::Cell<bool>,
        /// PTT taps so far, and when the first of them was.
        taps: std::cell::Cell<(u8, Option<std::time::Instant>)>,
        dirty: std::cell::Cell<bool>,
    }

    /// How long a finished run waits for the shell to be restarted onto it with
    /// nothing to press. The restart comes seconds after; this is for one that never
    /// does, which would otherwise leave the screen with no way out.
    const RESTART_GRACE: Duration = Duration::from_secs(90);

    /// PTT taps that unlock a forced update, and the time they must fall within.
    const FORCE_TAPS: u8 = 5;
    const FORCE_WINDOW: Duration = Duration::from_secs(3);

    impl UpdateScreen {
        /// Read the listing on a thread: the newer builds, or with `all` every one.
        fn spawn_list(all: bool) -> Option<std::sync::mpsc::Receiver<Result<Listing, String>>> {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("ota-list".into())
                .spawn(move || {
                    let _ = tx.send(ota::list(all));
                })
                .ok()
                .map(|_| rx)
        }

        fn open() -> Self {
            if crate::cz::render_demo::on() {
                let sample = ota::parse_list(
                    "profile @Kali Kali 2026121001 booted v0.9.0 (c3f7729)\n\
                     booted @Kali\n\
                     kept 2026120101 v0.8.4 (893f535)\n\
                     build 2026121501 release 27906412 Kali v0.10.0 (a7f033f)\n\
                     note 2026121501 Categorized Settings hub, Help viewer & About\n\
                     note 2026121501 Password device lock, SSH keys-only & sudo hardening\n\
                     note 2026121501 Dual-Boot microSD partition telemetry\n",
                );
                return Self {
                    channel: std::cell::Cell::new(Channel::Release),
                    at: std::cell::Cell::new(0),
                    listing: std::cell::RefCell::new(Some(sample)),
                    loading: std::cell::RefCell::new(None),
                    step: std::cell::RefCell::new(None),
                    last: std::cell::RefCell::new(Progress::default()),
                    heading: std::cell::RefCell::new((String::new(), String::new())),
                    ended: std::cell::Cell::new(None),
                    grace_over: std::cell::Cell::new(false),
                    running: std::cell::RefCell::new(None),
                    force: std::cell::Cell::new(false),
                    taps: std::cell::Cell::new((0, None)),
                    dirty: std::cell::Cell::new(true),
                };
            }
            let listing = Self::spawn_list(false);
            let started = listing.is_some();
            let nightly = std::fs::read_to_string("/etc/cz-release")
                .ok()
                .and_then(|s| sysinfo::os_release_value(&s, "CZ_CHANNEL"))
                .is_some_and(|c| c == "nightly" || c == "dev");
            Self {
                channel: std::cell::Cell::new(if nightly {
                    Channel::Nightly
                } else {
                    Channel::Release
                }),
                at: std::cell::Cell::new(0),
                listing: std::cell::RefCell::new(
                    (!started).then(|| Err("cannot start cz-ota".to_string())),
                ),
                loading: std::cell::RefCell::new(listing),
                step: std::cell::RefCell::new(None),
                last: std::cell::RefCell::new(Progress::default()),
                heading: std::cell::RefCell::new((String::new(), String::new())),
                ended: std::cell::Cell::new(None),
                grace_over: std::cell::Cell::new(false),
                running: std::cell::RefCell::new(None),
                force: std::cell::Cell::new(false),
                taps: std::cell::Cell::new((0, None)),
                dirty: std::cell::Cell::new(true),
            }
        }

        /// Take the listing once it is read, and every report the run has made since
        /// the last frame, keeping the newest.
        fn collect(&self) {
            let mut switched_initial = false;
            {
                let mut loading = self.loading.borrow_mut();
                if let Some(rx) = loading.as_ref() {
                    match rx.try_recv() {
                        Ok(found) => {
                            *self.listing.borrow_mut() = Some(found);
                            *loading = None;
                            self.dirty.set(true);
                            switched_initial = true;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => {}
                        Err(_) => {
                            *self.listing.borrow_mut() = Some(Err("cz-ota did not answer".into()));
                            *loading = None;
                            self.dirty.set(true);
                        }
                    }
                }
            }
            // Nothing newer on the channel the device is on, but something on the
            // other: open on that one rather than on an empty offer.
            if switched_initial && !self.forced() && self.offers().is_empty() {
                let cur = self.channel.get();
                self.channel.set(cur.step(true));
                if self.offers().is_empty() {
                    self.channel.set(cur);
                }
            }
            if !self.grace_over.get()
                && self.ended.get().is_some_and(|t| t.elapsed() >= RESTART_GRACE)
            {
                self.grace_over.set(true);
                self.dirty.set(true);
            }
            let mut running = self.running.borrow_mut();
            let Some(rx) = running.as_ref() else { return };
            loop {
                match rx.try_recv() {
                    Ok(Step::Failed(e)) if e == flipper_ui::admin::CANCELLED => {
                        *self.step.borrow_mut() = None;
                        *running = None;
                        self.dirty.set(true);
                        return;
                    }
                    Ok(step) => {
                        if let Step::Working(now) = &step {
                            *self.last.borrow_mut() = now.clone();
                        }
                        let end = !matches!(step, Step::Working(..));
                        *self.step.borrow_mut() = Some(step);
                        self.dirty.set(true);
                        if end {
                            *running = None;
                            self.ended.set(Some(std::time::Instant::now()));
                            return;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => return,
                    Err(_) => {
                        *self.step.borrow_mut() =
                            Some(Step::Failed("cz-ota stopped without a word".into()));
                        *running = None;
                        self.dirty.set(true);
                        return;
                    }
                }
            }
        }

        pub fn loading(&self) -> bool {
            self.loading.borrow().is_some()
        }

        /// A sample run in place of a real one, for `--png --screen update-runN`
        /// (step N under way) and `update-done`: cz-ota's steps, made-up details.
        pub fn sample_run(&self, which: &str) {
            let steps = ["Download", "Verify", "Unpack", "Back up", "Install"].map(String::from);
            let to = self
                .offers()
                .first()
                .map(|o| o.build.shown())
                .unwrap_or_else(|| "v0.8.3 (0000000)".into());
            *self.heading.borrow_mut() = ("Updating to".into(), to);
            let n = which.strip_prefix("update-run").and_then(|n| n.parse().ok()).unwrap_or(5);
            let at = n.clamp(1, steps.len()) - 1;
            let (percent, detail) =
                [(38, "12 / 27 MB"), (68, ""), (80, "9 of 7431 files"), (86, ""), (95, "9 files")]
                    [at];
            let now = Progress { percent, steps: steps.to_vec(), at, detail: detail.into() };
            *self.last.borrow_mut() = now.clone();
            let done = which == "update-done";
            *self.step.borrow_mut() = Some(if done { Step::Done } else { Step::Working(now) });
            if done {
                self.ended.set(Some(std::time::Instant::now()));
            } else {
                // A run under way holds its channel, and that is what locks the screen.
                // Nothing will ever arrive on this one.
                let (tx, rx) = std::sync::mpsc::channel();
                std::mem::forget(tx);
                *self.running.borrow_mut() = Some(rx);
            }
            self.dirty.set(true);
        }

        /// A finished run, waiting for the shell to be restarted onto it.
        pub fn restarting(&self) -> bool {
            matches!(self.finished(), Some(Step::Done)) && !self.grace_over.get()
        }

        /// The screen may not be left: a run is under way, or the shell is about to
        /// be restarted under it.
        pub fn locked(&self) -> bool {
            self.busy() || self.restarting()
        }

        /// Something on the screen is turning: the check for updates, a run, or a
        /// finished run waiting for the shell to restart onto it.
        pub fn spinning(&self) -> bool {
            self.loading() || self.locked()
        }

        /// A run is under way, which the screen may not be left during.
        pub fn busy(&self) -> bool {
            self.running.borrow().is_some()
        }

        /// The run started here has finished, whichever way.
        pub fn finished(&self) -> Option<Step> {
            self.step.borrow().clone().filter(|s| !matches!(s, Step::Working(..)))
        }

        /// Neither under way nor finished: the screen is offering builds.
        pub fn idle(&self) -> bool {
            !self.busy() && self.finished().is_none()
        }

        fn listing(&self) -> Option<Listing> {
            self.listing.borrow().as_ref().and_then(|l| l.as_ref().ok()).cloned()
        }

        /// The builds on the channel showing, newest first; when forced, every one.
        fn offers(&self) -> Vec<Offer> {
            let branch = self.channel.get().branch();
            let forced = self.forced();
            self.listing().map_or_else(Vec::new, |l| {
                l.offers.into_iter().filter(|o| forced || o.branch == branch).collect()
            })
        }

        /// The build the screen is offering.
        fn chosen(&self) -> Option<Offer> {
            self.offers().get(self.at.get()).cloned()
        }

        /// Unlocked by PTT: any build may be chosen, and Update installs it whether or
        /// not it is newer.
        pub fn forced(&self) -> bool {
            self.force.get()
        }

        /// One PTT tap. The fifth within FORCE_WINDOW unlocks a forced update, and
        /// reads the listing again with every build in it; returns whether this tap
        /// did.
        pub fn ptt(&self, now: std::time::Instant) -> bool {
            if self.loading() || self.force.get() || !self.idle() {
                return false;
            }
            let (n, first) = match self.taps.get() {
                (n, Some(first)) if now.duration_since(first) <= FORCE_WINDOW => (n + 1, first),
                _ => (1, now),
            };
            if n < FORCE_TAPS {
                self.taps.set((n, Some(first)));
                return false;
            }
            self.taps.set((0, None));
            let Some(rx) = Self::spawn_list(true) else { return false };
            *self.loading.borrow_mut() = Some(rx);
            self.force.set(true);
            self.at.set(0);
            self.dirty.set(true);
            true
        }

        /// Any other key starts the count again.
        pub fn reset_taps(&self) {
            self.taps.set((0, None));
        }

        pub fn chosen_label(&self) -> Option<String> {
            self.chosen().map(|o| o.build.shown())
        }

        /// The build there is to go back to.
        pub fn kept(&self) -> Option<Build> {
            self.listing()?.kept
        }

        pub fn step_version(&mut self, forward: bool) -> bool {
            let next = step_index(self.at.get(), self.offers().len(), forward);
            let moved = next != self.at.get();
            self.at.set(next);
            self.dirty.set(true);
            moved
        }

        pub fn step_channel(&mut self) {
            self.channel.set(self.channel.get().step(true));
            self.at.set(0);
            self.dirty.set(true);
        }

        /// At the oldest build, where the left chevron goes out.
        pub fn at_start(&self) -> bool {
            self.at.get() + 1 >= self.offers().len()
        }

        /// At the newest build, where the right chevron goes out.
        pub fn at_end(&self) -> bool {
            self.at.get() == 0
        }

        /// Run `job` on a thread, its reports going to this screen.
        fn spawn(&self, job: impl FnOnce(&std::sync::mpsc::Sender<Step>) + Send + 'static) {
            let (tx, rx) = std::sync::mpsc::channel();
            if std::thread::Builder::new().name("ota-run".into()).spawn(move || job(&tx)).is_ok() {
                *self.step.borrow_mut() = Some(Step::Working(Progress::single("Starting")));
                *self.last.borrow_mut() = Progress::default();
                self.ended.set(None);
                self.grace_over.set(false);
                *self.running.borrow_mut() = Some(rx);
                self.dirty.set(true);
            }
        }

        /// Install the chosen build. Nothing happens while a run is under way.
        pub fn start_update(&self) -> bool {
            let Some(offer) = self.chosen().filter(|_| !self.busy()) else { return false };
            *self.heading.borrow_mut() = ("Updating to".into(), offer.build.shown());
            let force = self.forced();
            self.spawn(move |tx| ota::update(offer.build.number, force, tx));
            true
        }

        /// Put the kept build back. Asked for through a dialog first.
        pub fn start_rollback(&self) -> bool {
            let Some(kept) = self.kept().filter(|_| !self.busy()) else { return false };
            *self.heading.borrow_mut() = ("Rolling back to".into(), kept.shown());
            self.spawn(ota::rollback);
            true
        }
    }

    /// The 5G Modem app: which modem, by the port it is in, which of its pages is
    /// showing, where the cursor is on the main one, and the focus that has
    /// ModemManager read it closely while any of them is open.
    ///
    /// By port rather than by ModemManager's object: a modem that resets or switches
    /// SIM comes back as a new object in the same port, and the screen stays on it.
    ///
    /// The main page draws on its own screen, `ModemBody`; the pages it opens are
    /// lines on the detail screen, so they scroll and wrap like every other one.
    pub struct ModemScreen {
        /// The port name, or empty when there was no modem to open: then the screen
        /// shows the first modem that turns up.
        key: String,
        pub page: flipper_ui::modem::Page,
        /// The item the cursor is on, on the main page.
        pub selected: usize,
        /// Whether the modem has been on this screen, which makes its absence a
        /// restart rather than no modem at all.
        seen: std::cell::Cell<bool>,
        generation: std::cell::Cell<u64>,
        /// The SIM selector as last read, or `None` when it has to be read again: a
        /// GPIO request a time, and asked for by every part of a redraw.
        card: std::cell::Cell<Option<Option<flipper_ui::simsel::Card>>>,
        speed: std::cell::RefCell<Speed>,
        _focus: flipper_ui::mm::Focus,
        /// Held while the Signal page is open: the per-antenna readings.
        antennas: std::cell::RefCell<Option<flipper_ui::mm::AntennaFocus>>,
        /// A SIM switch whose restart has not run its course: when it was asked for,
        /// and whether the modem has left the bus since.
        switching: std::cell::Cell<Option<(std::time::Instant, bool)>>,
        /// The sysfs device of the modem last shown, for restarting one ModemManager
        /// has lost: switched to a card that is not there, it has no object.
        last_physdev: std::cell::RefCell<String>,
    }

    /// How long a SIM switch may hold the next one off, for a reset that never takes
    /// the modem off the bus. The RG255C-GL is back in about a minute.
    const SWITCH_HOLD: Duration = Duration::from_secs(120);

    /// The data connection's speed, from its interface's byte counters a second
    /// apart. sysfs rather than MM's bearer stats, which MM refreshes on a slower
    /// schedule of its own.
    #[derive(Default)]
    struct Speed {
        last: Option<(std::time::Instant, u64, u64)>,
        rates: flipper_ui::modem::Rates,
    }

    impl ModemScreen {
        /// This screen's modem, newest reading.
        fn modem(&self) -> Option<flipper_ui::modem::Modem> {
            let modems = flipper_ui::mm::modems();
            let found = flipper_ui::modem::ordered(&modems)
                .into_iter()
                .find(|(name, _)| self.key.is_empty() || *name == self.key)
                .map(|(_, m)| m.clone())
                .map(
                    |m| if std::env::var_os("FLIPCTL_MASK_IDS").is_some() { masked(m) } else { m },
                );
            self.seen.set(self.seen.get() || found.is_some());
            if let Some(m) = &found {
                self.last_physdev.replace(m.physdev.clone());
            }
            // A switch is over once the modem has gone and come back.
            if let Some((at, gone)) = self.switching.get() {
                if found.is_none() {
                    self.switching.set(Some((at, true)));
                } else if gone {
                    self.switching.set(None);
                }
            }
            found
        }

        /// A SIM switch has been made and the modem has not restarted yet: the
        /// modem stays on the bus for a while before its reset takes, and a second
        /// switch in that time only sends a reset into the first.
        pub fn switching(&self) -> bool {
            let held = self.switching.get().is_some_and(|(at, _)| at.elapsed() < SWITCH_HOLD);
            if !held {
                self.switching.set(None);
            }
            held
        }

        /// A switch has been made: hold the next one off until the modem is back.
        pub fn switched(&self) {
            self.switching.set(Some((std::time::Instant::now(), false)));
        }

        fn is_m2(m: Option<&flipper_ui::modem::Modem>, key: &str) -> bool {
            m.map_or(key == "M.2", |m| flipper_ui::modem::port(&m.physdev).name == "M.2")
        }

        /// The main page, laid out.
        pub fn view(&self) -> flipper_ui::modem::MainView {
            let m = self.modem();
            let m2 = Self::is_m2(m.as_ref(), &self.key);
            // From the switch on, not from when the modem's reset takes it off the
            // bus, some fifteen seconds later: the modem shown until then is the one
            // being restarted.
            let m = m.filter(|_| !self.switching());
            let blocked = m2 && flipper_ui::mm::m2_blocked();
            flipper_ui::modem::main_view(
                m.as_ref(),
                m2,
                blocked,
                self.seen.get(),
                self.card(),
                self.speed.borrow().rates,
            )
        }

        /// Whether this modem has a radio switch to throw: the M.2 slot's.
        pub fn has_switch(&self) -> bool {
            Self::is_m2(self.modem().as_ref(), &self.key)
        }

        /// Which card the board's SIM selector has the modem on. Only the M.2 slot
        /// is behind it; `None` for any other modem, and on a board without one.
        pub fn card(&self) -> Option<flipper_ui::simsel::Card> {
            if let Some(card) = self.card.get() {
                return card;
            }
            let card = self.has_switch().then(flipper_ui::simsel::read).flatten();
            self.card.set(Some(card));
            card
        }

        /// Read the selector again on the next `card()`: it has been switched, or the
        /// modem has changed.
        pub fn forget_card(&self) {
            self.card.set(None);
        }

        /// The row the cursor is on, on a page that has one: the SIM page's switch,
        /// its first line. -1 elsewhere.
        pub fn selected_row(&self) -> i32 {
            if self.page == flipper_ui::modem::Page::Sim
                && self.card().is_some()
                && !self.switching()
            {
                0
            } else {
                -1
            }
        }

        /// This modem's sysfs device, for asking ModemManager about it by port, or
        /// the last one shown when ModemManager has none: a restart is still owed.
        pub fn physdev(&self) -> Option<String> {
            self.modem()
                .map(|m| m.physdev)
                .or_else(|| Some(self.last_physdev.borrow().clone()).filter(|p| !p.is_empty()))
        }

        /// What each item on the main page is, in order.
        pub fn items(&self) -> Vec<flipper_ui::modem::What> {
            self.view().items.iter().map(|i| i.what).collect()
        }

        pub fn buttons(&self) -> [&'static str; 5] {
            use flipper_ui::modem::Page;
            if self.page != Page::Main {
                return ["Back", "", "", "", ""];
            }
            let items = self.items();
            let info = items.get(self.selected).is_some_and(|w| w.has_info());
            // Nothing to configure while there is no modem, or one restarting.
            let config = if items.is_empty() { "" } else { "Config" };
            ["Back", if info { "Info" } else { "" }, "", config, ""]
        }

        /// The open page's rows, for the detail screen.
        fn rows(&self) -> Vec<DetailRow> {
            use flipper_ui::modem::Line;
            let m = self.modem();
            let mut out = Vec::new();
            let lines = flipper_ui::modem::page(
                self.page,
                m.as_ref(),
                self.card(),
                self.speed.borrow().rates,
            );
            for line in lines {
                match line {
                    Line::Head(t) => out.push(DetailRow { kind: 5, ..row(&t, "") }),
                    Line::Pair { label, value } => out.extend(long(&label, &value)),
                    Line::Text(t) => out.extend(wrapped(&t)),
                    // Dimmed while a switch is still restarting the modem.
                    Line::Action(t) => {
                        out.push(DetailRow { kind: 11, dim: self.switching(), ..row(&t, "") })
                    }
                    // On the middle row of an otherwise empty screen.
                    Line::Centered(t) => {
                        let middle = (flipper_ui::theme::count::DETAIL_VISIBLE_ROWS - 1) / 2;
                        out.extend((0..middle).map(|_| text("")));
                        out.push(DetailRow { kind: 10, ..row("", &t) });
                    }
                }
            }
            out
        }

        /// Whether anything on the open page has moved: ModemManager's readings, or
        /// a second gone by for the speed while there is a connection to time.
        pub fn take_dirty(&self) -> bool {
            // The antennas are asked for only while the Signal page is the one open.
            {
                let mut held = self.antennas.borrow_mut();
                let wanted = self.page == flipper_ui::modem::Page::Signal;
                if wanted && held.is_none() {
                    *held = Some(flipper_ui::mm::antenna_focus());
                } else if !wanted {
                    *held = None;
                }
            }
            let now = flipper_ui::mm::generation();
            let mut dirty = self.generation.replace(now) != now;
            if dirty {
                self.forget_card();
            }
            let iface =
                self.modem().and_then(|m| m.bearer).filter(|b| b.connected).map(|b| b.iface);
            let mut speed = self.speed.borrow_mut();
            let due = speed.last.is_none_or(|(at, _, _)| at.elapsed() >= Duration::from_secs(1));
            if let (Some(iface), true) = (iface, due) {
                let read = |what: &str| {
                    std::fs::read_to_string(format!("/sys/class/net/{iface}/statistics/{what}"))
                        .ok()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                };
                if let (Some(rx), Some(tx)) = (read("rx_bytes"), read("tx_bytes")) {
                    let at = std::time::Instant::now();
                    if let Some((then, rx0, tx0)) = speed.last {
                        let secs = at.duration_since(then).as_secs_f64().max(0.001);
                        let fresh = flipper_ui::modem::Rates {
                            down: Some(rx.saturating_sub(rx0) as f64 / secs),
                            up: Some(tx.saturating_sub(tx0) as f64 / secs),
                        };
                        dirty |= fresh != speed.rates;
                        speed.rates = fresh;
                    }
                    speed.last = Some((at, rx, tx));
                }
            }
            dirty
        }
    }

    /// The modem with what identifies it, the SIM and the connection replaced by
    /// placeholders: for screenshots that go into public documentation. Set by
    /// `FLIPCTL_MASK_IDS`, and only ever by hand.
    fn masked(mut m: flipper_ui::modem::Modem) -> flipper_ui::modem::Modem {
        m.imei = "860000000000000".into();
        m.own_numbers = vec!["+447000000000".into()];
        if let Some(sim) = m.sim.as_mut() {
            sim.iccid = "89440000000000000000".into();
            sim.imsi = "234150000000000".into();
        }
        if let Some(b) = m.bearer.as_mut() {
            b.ipv4 = "10.0.0.2/30".into();
            b.ipv4_gateway = "10.0.0.1".into();
            b.ipv6 = "2001:db8:1a3:9f02::2/64".into();
            b.dns = vec!["10.0.0.53".into(), "2001:db8::53".into()];
        }
        m
    }

    /// Put the 5G Modem app's main page on its screen.
    pub fn apply_modem(screen: &flipper_ui::ui::Root, m: &ModemScreen) {
        use flipper_ui::modem::Tone;
        use flipper_ui::ui::{ModemItem, ModemRun};
        let v = m.view();
        let selected = m.selected.min(v.items.len().saturating_sub(1));
        let px = |v: i32| v as f32;
        let runs: Vec<ModemRun> = v
            .runs
            .iter()
            .map(|r| ModemRun {
                x: px(r.x),
                y: px(r.y),
                text: r.text.as_str().into(),
                item: r.item as i32,
                dim: r.tone == Tone::Dim,
                right: r.right,
            })
            .collect();
        let items: Vec<ModemItem> =
            v.items.iter().map(|i| ModemItem { y: px(i.y), h: px(i.h) }).collect();
        let dividers: Vec<f32> = v.dividers.iter().map(|&d| px(d)).collect();
        screen.set_modem_runs(slint::ModelRc::new(slint::VecModel::from(runs)));
        screen.set_modem_items(slint::ModelRc::new(slint::VecModel::from(items)));
        screen.set_modem_dividers(slint::ModelRc::new(slint::VecModel::from(dividers)));
        screen.set_modem_selected(selected as i32);
        screen.set_modem_bars_show(v.bars.is_some());
        if let Some(b) = v.bars {
            screen.set_modem_bars_x(px(b.x));
            screen.set_modem_bars_y(px(b.y));
            screen.set_modem_bars_lit(i32::from(b.lit));
            let signal = v.items.iter().position(|i| i.what == flipper_ui::modem::What::Signal);
            screen.set_modem_bars_item(signal.map_or(-1, |i| i as i32));
        }
        screen.set_modem_message(v.message.as_str().into());
        screen.set_modem_buttons(super::menus::labels(&m.buttons()));
    }

    impl Live {
        /// The 5G Modem app for the modem in port `key`, on its main page.
        pub fn modem(key: String) -> Self {
            Live::Modem(Box::new(ModemScreen {
                key,
                page: flipper_ui::modem::Page::Main,
                selected: 0,
                seen: Default::default(),
                generation: std::cell::Cell::new(flipper_ui::mm::generation()),
                card: Default::default(),
                speed: Default::default(),
                _focus: flipper_ui::mm::focus(),
                antennas: Default::default(),
                switching: Default::default(),
                last_physdev: Default::default(),
            }))
        }

        /// The row the cursor is on, for a page that has one, or -1.
        pub fn selected_row(&self) -> i32 {
            match self {
                Live::Modem(m) => m.selected_row(),
                Live::QrFerry(f) => f.selected_row(),
                _ => -1,
            }
        }

        /// The 5G Modem app when it is on its main page, which draws on a screen of
        /// its own rather than as rows.
        pub fn modem_main(&self) -> Option<&ModemScreen> {
            match self {
                Live::Modem(m) if m.page == flipper_ui::modem::Page::Main => Some(m),
                _ => None,
            }
        }

        /// Start the poller for `which` at its prototype's cadence.
        pub fn open(which: Detail) -> Self {
            match which {
                Detail::System => {
                    let install = std::sync::OnceLock::new();
                    let switch = std::sync::Mutex::new((String::new(), Default::default()));
                    Live::System(Watch::spawn(
                        "watch-system",
                        Duration::from_secs(2),
                        System::default(),
                        move || {
                            let mut s = System {
                                install: install.get_or_init(sysinfo::install).clone(),
                                ..sysinfo::system()
                            };
                            if let Some(card) = &mut s.sd {
                                let mut known = switch.lock().unwrap();
                                if known.0 != card.serial {
                                    *known = (card.serial.clone(), sysinfo::sd_switch());
                                }
                                card.switch = known.1.clone();
                            }
                            s
                        },
                    ))
                }
                Detail::Ethernet => Live::Ethernet(Watch::spawn(
                    "watch-ethernet",
                    Duration::from_secs(2),
                    Vec::new(),
                    flipper_ui::sysinfo::ethernet,
                )),
                Detail::Routing => Live::Routing(
                    flipper_ui::route_watch::RouteWatch::spawn(),
                    crate::cz::net_glance::watch(),
                ),
                Detail::Disk => Live::Disk(Watch::spawn(
                    "watch-disk",
                    Duration::from_secs(5),
                    Disks::default(),
                    read_disks,
                )),
                Detail::Battery => Live::Battery(Watch::spawn(
                    "watch-battery",
                    Duration::from_secs(2),
                    Battery::default(),
                    sysinfo::battery,
                )),
                Detail::Desktop => Live::Desktop(Watch::spawn(
                    "watch-desktop",
                    Duration::from_millis(1500),
                    flipper_ui::desktop::DesktopSnap::default(),
                    flipper_ui::desktop::probe_live,
                )),
                Detail::Modem => Live::modem(super::menus::modem_key(&[], 0)),
                Detail::Update => Live::Update(Box::new(UpdateScreen::open())),
                Detail::Revisions => Live::Revisions(sysinfo::install()),
                Detail::About => Live::About(AboutInfo::load()),
                Detail::Sharing => Live::Sharing(crate::cz::net_share::watch()),
                Detail::Session => {
                    Live::Session(Box::new(crate::cz::session::SessionScreen::open()))
                }
                Detail::QrFerry => {
                    Live::QrFerry(Box::new(crate::cz::qr_ferry::QrFerryScreen::open()))
                }
            }
        }

        pub fn take_dirty(&self) -> bool {
            match self {
                Live::System(w) => w.take_dirty(),
                Live::Desktop(w) => w.take_dirty(),
                Live::Ethernet(w) => w.take_dirty(),
                // Both, or a change in one hides a change in the other.
                Live::Routing(routes, glance) => routes.take_dirty() | glance.take_dirty(),
                Live::Disk(w) => w.take_dirty(),
                Live::Battery(w) => w.take_dirty(),
                Live::Modem(m) => m.take_dirty(),
                Live::Update(p) => {
                    p.collect();
                    p.dirty.replace(false)
                }
                Live::Revisions(_) | Live::About(_) => false,
                Live::Sharing(w) => w.take_dirty(),
                Live::Session(s) => s.take_dirty(),
                Live::QrFerry(f) => f.take_dirty(),
            }
        }

        /// The screen's rows, newest data.
        pub fn rows(&self) -> Vec<DetailRow> {
            match self {
                Live::Ethernet(_) => Vec::new(),
                Live::System(w) => system_rows(&w.get()),
                Live::Desktop(w) => crate::cz::desktop_hud::desktop_info_rows(&w.get()),
                Live::Routing(routes, glance) => {
                    crate::cz::net_glance::rows(&glance.get(), &routes.get())
                }
                Live::Disk(w) => disk_rows(&w.get()),
                Live::Battery(w) => battery_rows(&w.get()),
                Live::Modem(m) => m.rows(),
                Live::Update(p) => update_rows(p),
                Live::Revisions(i) => joined(revisions_sections(i)),
                Live::About(a) => joined(about_sections(a)),
                Live::Sharing(w) => crate::cz::net_share::rows(&w.get()),
                Live::Session(s) => s.rows(),
                Live::QrFerry(f) => f.rows(),
            }
        }

        /// The right column of the screen's table, by row, on the screen that has one.
        pub fn asides(&self) -> slint::ModelRc<slint::SharedString> {
            let asides: Vec<slint::SharedString> = match self {
                Live::Revisions(i) => revisions_asides(i).into_iter().map(Into::into).collect(),
                _ => Vec::new(),
            };
            slint::ModelRc::new(slint::VecModel::from(asides))
        }

        /// Soft-key labels, for the page scrolled to `offset`.
        pub fn buttons(&self, offset: i32) -> [&'static str; 5] {
            match self {
                Live::Update(p) if p.locked() => ["", "", "", "", ""],
                Live::Update(p) if p.finished().is_some() => ["Back", "", "", "", ""],
                Live::Update(p) if !p.loading() => {
                    // Forced, every build is offered whatever its channel.
                    let channel = if p.forced() { "" } else { "Channel" };
                    let rollback = if p.kept().is_some() { "Rollback" } else { "" };
                    let update = if p.chosen_label().is_some() { "Update" } else { "" };
                    ["Back", channel, "", rollback, update]
                }
                Live::System(w) => {
                    let revisions = if w.get().install.is_empty() { "" } else { "Revisions" };
                    ["Back", revisions, "", "", self.next_stop(offset).map_or("", |s| s.1)]
                }
                Live::Revisions(_) | Live::About(_) => {
                    ["Back", "", "", "", self.next_stop(offset).map_or("", |s| s.1)]
                }
                Live::Desktop(_) => ["Back", "", "", "", "Input"],
                Live::Modem(m) => m.buttons(),
                Live::Sharing(w) => crate::cz::net_share::buttons(&w.get()),
                Live::Session(s) => s.buttons(),
                Live::QrFerry(f) => f.buttons(),
                _ => ["Back", "", "", "", ""],
            }
        }

        /// The hotspot's join code or the QR Ferry view, on the pages that have one.
        pub fn qr(&self) -> Option<slint::Image> {
            match self {
                Live::Sharing(w) => {
                    let lines = crate::cz::net_share::qr_lines(&w.get())?;
                    crate::cz::net_share::join_qr_image(lines.first()?)
                }
                Live::QrFerry(f) => f.export_image(),
                _ => None,
            }
        }

        /// Where the next-section key goes from `offset`, on the page that has one.
        pub fn next_stop(&self, offset: i32) -> Option<(i32, &'static str)> {
            let sections = match self {
                Live::System(w) => system_sections(&w.get()),
                Live::Revisions(i) => revisions_sections(i),
                Live::About(a) => about_sections(a),
                _ => return None,
            };
            let sections: Vec<_> =
                sections.into_iter().map(|(name, rows)| (name, rows.len())).collect();
            Some(next_stop(&sections, offset))
        }

        /// Whether the chevron row, if this screen has one, is at either end.
        pub fn chevron_ends(&self) -> (bool, bool) {
            match self {
                Live::Update(p) => (p.at_start(), p.at_end()),
                Live::Session(s) => s.chevron_ends(),
                _ => (false, false),
            }
        }

        /// Move along the versions, if this is the screen that has any.
        pub fn step_version(&mut self, forward: bool) -> bool {
            match self {
                Live::Update(p) if p.idle() => p.step_version(forward),
                Live::Session(s) => s.step_target(forward),
                _ => false,
            }
        }

        /// Next channel, if this is the screen that has one.
        pub fn step_channel(&mut self) -> bool {
            match self {
                Live::Update(p) if p.idle() && !p.forced() => {
                    p.step_channel();
                    true
                }
                _ => false,
            }
        }
    }

    /// One disk: a used/total line, then its bar.
    ///
    /// Two divergences from diskspace.js, both because it runs `df -k <device>`
    /// and reads the second output line whatever it is. With no card mounted that
    /// line is the first filesystem df happens to list, so it reports udev as the
    /// SD card; and its hardcoded `/dev/mmcblk0p2` is the 4MB metadata partition
    /// on this board rather than the 29.7GB data one. Reading statvfs on the
    /// mount point, and picking the card's partition by size, fixes both.
    fn one_disk(label: &str, d: &Disk) -> Vec<DetailRow> {
        if !d.mounted {
            return vec![row(label, "Not mounted")];
        }
        let pct =
            if d.total_gb > 0.0 { (d.used_gb / d.total_gb * 100.0).round() as i32 } else { 0 };
        vec![
            row(label, &format!("{:.1}/{:.1} GB", d.used_gb, d.total_gb)),
            gauge(&format!("{pct}%"), pct),
        ]
    }

    /// The commit this flipctl was built from, which `build.rs` records.
    const COMMIT: &str = env!("FLIPCTL_COMMIT");

    /// What to call a component the installer wrote. Short, because it also names
    /// the next-section key on Software Revisions.
    fn part_label(name: &str) -> &'static str {
        match name {
            "u-boot" => "U-Boot",
            "rootfs" => "Root FS",
            "boot-menu" => "Boot menu",
            "recovery" => "Recovery",
            _ => "Install",
        }
    }

    /// A build's number and when, to the minute: `#23 2026-10-10 02:19`.
    fn build_text(build: &sysinfo::Installed) -> String {
        let when: String = build.built.replacen('T', " ", 1).chars().take(16).collect();
        let number = build.number.map(|n| format!("#{n}")).unwrap_or_default();
        format!("{number} {when}").trim().to_string()
    }

    /// What the machine was installed from, each build with its label and what to
    /// say about it: the bundle, by its channel, or each component of a custom install.
    fn builds(install: &sysinfo::Install) -> Vec<(&'static str, String, &sysinfo::Installed)> {
        match &install.bundle {
            Some(b) => {
                vec![("Bundle", format!("{} {}", b.name, build_text(b)).trim().to_string(), b)]
            }
            None => install.parts.iter().map(|p| (part_label(&p.name), build_text(p), p)).collect(),
        }
    }

    /// How the machine was installed, under Installed: a bundle by its number, or a
    /// custom install followed by the number of each build in it. `current`, the
    /// running profile and its build, goes after the install type, before the builds.
    /// The dates are on Software Revisions.
    fn install_rows(install: &sysinfo::Install, current: Vec<DetailRow>) -> Vec<DetailRow> {
        let number = |b: &sysinfo::Installed| b.number.map(|n| format!("#{n}")).unwrap_or_default();
        match &install.bundle {
            Some(b) => std::iter::once(row("Install Type", format!("Bundle {}", number(b)).trim()))
                .chain(current)
                .collect(),
            None if install.parts.is_empty() => current,
            None => std::iter::once(row("Install Type", "Custom"))
                .chain(current)
                .chain(install.parts.iter().map(|p| row(part_label(&p.name), &number(p))))
                .collect(),
        }
    }

    /// Software Revisions: what each installed build was made from, a section per
    /// build, its sources as a table. A hash is cut to the right column's width.
    fn revisions_table(
        install: &sysinfo::Install,
    ) -> Vec<(&'static str, Vec<(DetailRow, String)>)> {
        builds(install)
            .into_iter()
            .map(|(label, summary, build)| {
                let mut out: Vec<_> =
                    long(label, &summary).into_iter().map(|r| (r, String::new())).collect();
                for s in &build.sources {
                    out.extend(table_row(&s.codebase, &s.branch, &s.revision));
                }
                (label, out)
            })
            .collect()
    }

    /// Software Revisions' sections, rows alone.
    fn revisions_sections(install: &sysinfo::Install) -> Vec<(&'static str, Vec<DetailRow>)> {
        revisions_table(install)
            .into_iter()
            .map(|(label, rows)| (label, rows.into_iter().map(|(r, _)| r).collect()))
            .collect()
    }

    /// Software Revisions' right column, in step with `joined(revisions_sections(..))`:
    /// nothing for the divider between two sections.
    fn revisions_asides(install: &sysinfo::Install) -> Vec<String> {
        let mut out = Vec::new();
        for (i, (_, rows)) in revisions_table(install).into_iter().enumerate() {
            if i > 0 {
                out.push(String::new());
            }
            out.extend(rows.into_iter().map(|(_, aside)| aside));
        }
        out
    }

    /// What the machine is, what it runs, its storage, its radios and their
    /// addresses, and how long it has been up. Long, so it scrolls.
    fn system_sections(s: &System) -> Vec<(&'static str, Vec<DetailRow>)> {
        let mut sections = Vec::new();
        let mut out = Vec::new();
        for (label, value) in [
            ("Model", s.model.as_str()),
            ("Hostname", &s.hostname),
            ("SoC", &s.soc),
            ("CPU", &s.cpu),
            ("CPU Serial", &s.serial),
        ] {
            out.extend(long(label, value));
        }
        out.push(row("Memory", &sysinfo::memory_text(s.mem_used, s.mem_total)));
        sections.push(("Device", std::mem::take(&mut out)));
        if let Some(m) = &s.mcu {
            for (label, value) in [("MCU", &m.version), ("Slot", &m.slot), ("Boot", &m.boot)] {
                out.extend(long(label, value));
            }
            sections.push(("MCU", std::mem::take(&mut out)));
        }
        out.extend(long("OS", &s.os));
        if !s.cz_version.is_empty() {
            out.extend(long("Cyberdeck", &s.cz_version));
        }
        out.extend(long("Installed", &s.installed));
        out.extend(install_rows(&s.install, Vec::new()));
        out.extend(long("Kernel", &s.kernel));
        sections.push(("Software", std::mem::take(&mut out)));
        if let Some(u) = &s.ufs {
            for (label, value) in [
                ("UFS", u.name.as_str()),
                ("Size", &u.size),
                ("Version", &u.version),
                ("Link", &u.link),
                ("Life Used", &u.life),
                ("Health", &u.health),
            ] {
                out.extend(long(label, value));
            }
            sections.push(("UFS", std::mem::take(&mut out)));
        }
        match &s.sd {
            Some(c) => {
                for (label, value) in
                    [("SD Card", c.name.as_str()), ("SD Size", &c.size), ("SD Type", &c.kind)]
                {
                    out.extend(long(label, value));
                }
                let r = &c.ratings;
                for (label, value) in [
                    ("SD Speed Class", &r.speed),
                    ("SD UHS Grade", &r.uhs),
                    ("SD Video Class", &r.video),
                    ("SD App Class", &r.app),
                ] {
                    if !value.is_empty() {
                        out.extend(long(label, value));
                    }
                }
                // Only there when sudo answered: it asks the card, not sysfs.
                let w = &c.switch;
                if !w.speeds.is_empty() {
                    for (label, value) in [
                        ("SD Speeds", &w.speeds),
                        ("SD Power Limit", &w.power),
                        ("SD Current", &w.current),
                        ("SD Commands", &w.commands),
                    ] {
                        out.extend(long(label, value));
                    }
                }
                for (label, value) in [
                    ("SD Spec", &c.spec),
                    ("SD Allocation Unit", &c.au),
                    ("SD Perf", &c.perf),
                    ("SD Discard", &c.discard),
                    ("SD Made", &c.made),
                    ("SD Serial", &c.serial),
                    ("SD OEM", &c.oem),
                    ("SD Rev", &c.rev),
                ] {
                    out.extend(long(label, value));
                }
                if c.sduc {
                    out.push(row("SD Boot", "no (SDUC)"));
                }
                if c.locked {
                    out.push(row("SD Lock", "write-protected"));
                }
            }
            None => out.push(row("SD Card", "none")),
        }
        sections.push(("SD", std::mem::take(&mut out)));
        if let Some(p) = &s.pack {
            let b = battery(p);
            for (label, value) in [
                ("Battery", b.what),
                ("Capacity", b.capacity),
                ("Cycles", b.cycles),
                ("Batt Health", b.health),
            ] {
                out.extend(long(label, &value));
            }
            sections.push(("Battery", std::mem::take(&mut out)));
        }
        for (kind, what) in &s.radios {
            out.extend(long(kind, what));
        }
        sections.push(("Radios", std::mem::take(&mut out)));
        for (what, address) in &s.macs {
            out.extend(long(&format!("{what} MAC"), address));
        }
        sections.push(("MACs", std::mem::take(&mut out)));
        // Radios and addresses are pushed whether or not they found anything, and an
        // empty section is dropped below: a divider between nothing and nothing is a
        // line with no reason.
        out.extend(long("Uptime", &s.uptime));
        sections.push(("Uptime", out));
        sections.retain(|(_, rows)| !rows.is_empty());
        sections
    }

    struct BatteryText {
        what: String,
        capacity: String,
        cycles: String,
        health: String,
    }

    fn battery(p: &sysinfo::Pack) -> BatteryText {
        let mah = |ua: u64| ua / 1000;
        let capacity = match (p.full, p.design) {
            (Some(f), Some(d)) => format!("{}/{} mAh", mah(f), mah(d)),
            _ => String::new(),
        };
        // How much of its design capacity the pack still holds, which is its wear.
        let worn = match (p.full, p.design) {
            (Some(f), Some(d)) if d > 0 => format!(" ({}%)", f * 100 / d),
            _ => String::new(),
        };
        let charge = p.capacity.map(|c| format!("{c}%")).unwrap_or_default();
        let mut what = [p.technology.as_str(), &charge]
            .into_iter()
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        if !p.status.is_empty() {
            what = format!("{what} ({})", p.status.to_lowercase());
        }
        let cycles = match p.cycles {
            Some(0) if p.gauge_name.starts_with("bq27220") => "0 (RAM gauge)".into(),
            Some(c) => c.to_string(),
            None => String::new(),
        };
        BatteryText {
            what,
            capacity,
            cycles,
            health: format!("{}{worn}", p.health).trim().to_string(),
        }
    }

    /// The page: its sections, a divider between each.
    fn system_rows(s: &System) -> Vec<DetailRow> {
        joined(system_sections(s))
    }

    /// Sections as one page, a divider between each.
    fn joined(sections: Vec<(&'static str, Vec<DetailRow>)>) -> Vec<DetailRow> {
        let mut out = Vec::new();
        for (i, (_, mut rows)) in sections.into_iter().enumerate() {
            if i > 0 {
                out.push(divider());
            }
            if let Some(first) = rows.first_mut() {
                headed(first);
            }
            out.extend(rows);
        }
        out
    }

    /// The first row of a section, its label in the bold face so the section reads
    /// by its name. Left plain when the bold label would run into the value.
    fn headed(first: &mut DetailRow) {
        use flipper_ui::font::{ROW, ROW_ACTIVE};
        use flipper_ui::theme::metric::MARGIN_H;
        let room = i32::from(flipper_ui::PANEL_W) - 2 * MARGIN_H;
        let label = i32::from(ROW_ACTIVE.text_width(&first.label));
        let value = i32::from(ROW.text_width(&first.value));
        if first.kind == 0 && label + MARGIN_H + value <= room {
            first.kind = 5;
        }
    }

    /// Where the next-section key goes and what it says: the first row of the next
    /// section below the top of the screen, by name, or the top from the last one.
    /// Clamped to the last full screen, so a short last section is reached and not
    /// passed, and the sections sharing that screen are skipped together.
    pub fn next_stop(sections: &[(&'static str, usize)], offset: i32) -> (i32, &'static str) {
        let total =
            sections.iter().map(|(_, n)| n).sum::<usize>() + sections.len().saturating_sub(1);
        let last = (total as i32 - flipper_ui::theme::count::DETAIL_VISIBLE_ROWS).max(0);
        let mut start = 0i32;
        for (i, (name, rows)) in sections.iter().enumerate() {
            if i > 0 && start.min(last) > offset {
                return (start.min(last), name);
            }
            start += *rows as i32 + 1;
        }
        (0, "Top")
    }

    /// Disks & SD partitions: on SD-booted boards, the whole card summary followed by
    /// every partition (`Kali Root`, `Boot`, Dual-Boot `Original OS`, etc.); on internal-flash
    /// boards, internal storage then the external SD card.
    fn disk_rows(d: &Disks) -> Vec<DetailRow> {
        if !d.sd_partitions.is_empty() {
            let mut out = Vec::new();
            if let Some(summary) = &d.sd_card_summary {
                out.push(DetailRow { kind: 5, ..row("microSD", summary) });
            }
            for part in &d.sd_partitions {
                if !out.is_empty() {
                    out.push(divider());
                }
                if part.usage.mounted {
                    out.extend(one_disk(&part.label, &part.usage));
                } else if part.dual_boot_stock {
                    out.push(row(&part.label, &format!("{:.1} GB (Dual-Boot)", part.size_gb)));
                } else {
                    out.push(row(&part.label, &format!("{:.1} GB (unmounted)", part.size_gb)));
                }
            }
            return out;
        }
        let mut out = one_disk(d.internal_kind, &d.internal);
        let second_label = if d.sd_label.is_empty() { "SD Card" } else { d.sd_label };
        if d.sd.mounted || second_label == "SD Card" {
            out.push(divider());
            out.extend(one_disk(second_label, &d.sd));
        }
        out
    }

    /// power.js: status and time left, the capacity bar, then the electricals.
    fn battery_rows(b: &Battery) -> Vec<DetailRow> {
        if !b.available {
            return vec![row("Battery", "Not found")];
        }
        let charging = b.status == "Charging";
        let full = b.status == "Full";
        let left = if charging {
            b.time_to_full
        } else if full {
            None
        } else {
            b.time_to_empty
        };
        let time = match left {
            Some(_) => format!("{} left", sysinfo::fmt_time(left)),
            None => String::new(),
        };
        let cap = b.capacity.unwrap_or(0);

        let mut out = vec![row(&b.status, &time), gauge(&format!("{cap}%"), cap), divider()];
        out.push(row(
            "Charge",
            &match (b.charge_now, b.charge_full) {
                (Some(n), Some(f)) => format!("{n:.3}/{f:.3} Ah"),
                _ => "--".into(),
            },
        ));
        out.push(row("Voltage", &b.voltage.map_or("--".into(), |v| format!("{v:.3} V"))));
        out.push(row("Current", &b.current.map_or("--".into(), |v| format!("{v:.3} A"))));
        out.push(row("Power", &b.power.map_or("-- W".into(), |v| format!("{v:.3} W"))));
        if let Some(t) = b.temp {
            let unit = if super::cz::render_demo::on() {
                flipper_ui::status::TempUnit::Celsius
            } else {
                flipper_ui::status::temp_unit()
            };
            out.push(row("Temp", &unit.format_tenths(t as i32)));
        }
        if !b.health.is_empty() {
            let worn = match (b.charge_full, b.charge_design) {
                (Some(f), Some(d)) if d > 0.0 => format!(" ({:.0}%)", (f / d * 100.0)),
                _ => String::new(),
            };
            out.push(row("Health", &format!("{}{worn}", b.health)));
        }
        if let Some(c) = b.cycles {
            let cyc = if c == 0 && b.gauge_name.starts_with("bq27220") {
                "0 (RAM gauge)".into()
            } else {
                c.to_string()
            };
            out.push(row("Cycles", &cyc));
        }
        out
    }

    /// The Ethernet page's cards, formatted the way the prototype's tab expects
    /// them: already-rendered strings, so the component does no arithmetic.
    pub fn eth_links(ifaces: &[flipper_ui::sysinfo::Iface]) -> Vec<flipper_ui::ui::EthLink> {
        ifaces
            .iter()
            .map(|i| flipper_ui::ui::EthLink {
                name: sysinfo::iface_display_name(&i.name).as_str().into(),
                connected: i.connected,
                ipv4: i.ipv4.first().map_or("", |s| s.as_str()).into(),
                ipv6: i.ipv6.first().map_or("", |s| s.as_str()).into(),
                speed: sysinfo::format_speed(i.speed).as_str().into(),
                rx: if i.connected { sysinfo::format_bytes(i.rx_bytes) } else { String::new() }
                    .as_str()
                    .into(),
                tx: if i.connected { sysinfo::format_bytes(i.tx_bytes) } else { String::new() }
                    .as_str()
                    .into(),
                method: sysinfo::format_method(&i.method).as_str().into(),
            })
            .collect()
    }

    /// A run: where it goes, then each of its steps marked, then the bar under
    /// them. Finished, the bar gives way to the shell restarting onto the new build.
    fn run_rows(heading: &(String, String), now: &Progress, end: RunEnd) -> Vec<DetailRow> {
        let mut out = long(&heading.0, &heading.1);
        out.push(divider());
        for (i, name) in now.steps.iter().enumerate() {
            let mark = match end {
                RunEnd::Done => Mark::Done,
                _ if i < now.at => Mark::Done,
                RunEnd::Running if i == now.at => Mark::Now,
                _ => Mark::ToCome,
            };
            let value = if mark == Mark::Now { now.detail.as_str() } else { "" };
            out.push(step_row(name, value, mark));
        }
        match end {
            RunEnd::Running => {
                out.push(gauge(&format!("{}%", now.percent), i32::from(now.percent)));
                out.push(text("Do not power off"));
            }
            RunEnd::Done => out.push(step_row("Restarting the shell", "", Mark::Now)),
            RunEnd::Failed => {}
        }
        out
    }

    #[derive(Copy, Clone, PartialEq, Eq)]
    enum RunEnd {
        Running,
        Done,
        Failed,
    }

    fn update_rows(p: &UpdateScreen) -> Vec<DetailRow> {
        if p.loading() {
            return vec![step_row("Checking for updates", "", Mark::Now)];
        }
        let heading = p.heading.borrow();
        match p.step.borrow().clone() {
            Some(Step::Working(now)) => return run_rows(&heading, &now, RunEnd::Running),
            Some(Step::Done) => return run_rows(&heading, &p.last.borrow(), RunEnd::Done),
            Some(Step::Failed(e)) => {
                // Steps when cz-ota got as far as naming them; a run that could not
                // start has none, and is the failure alone.
                let last = p.last.borrow();
                let mut out = if last.steps.is_empty() {
                    Vec::new()
                } else {
                    run_rows(&heading, &last, RunEnd::Failed)
                };
                out.push(row("Update failed", ""));
                out.extend(wrapped(&e));
                return out;
            }
            None => {}
        }
        let listing = match p.listing.borrow().clone() {
            Some(Ok(l)) => l,
            Some(Err(why)) => {
                let mut out = vec![row("Cannot check for updates", "")];
                out.extend(wrapped(&why));
                return out;
            }
            None => return Vec::new(),
        };
        let mut out = vec![row("Installed", &listing.installed.shown())];
        if let Some(kept) = &listing.kept {
            out.push(row("Previous", &kept.shown()));
        }
        out.push(divider());
        let Some(offer) = p.chosen() else {
            if p.forced() {
                out.push(text("no build to install"));
            } else {
                out.push(row("Channel", p.channel.get().name()));
                out.push(text(&format!("no newer {} build", p.channel.get().name())));
            }
            return out;
        };
        out.push(chevron("Version", &offer.build.shown()));
        // Forced, the builds of both channels are offered together, so the row
        // names the one this build is on.
        let channel = if p.forced() { offer.branch.as_str() } else { p.channel.get().name() };
        out.push(row("Channel", channel));
        out.push(row("Download", &ota::megabytes(offer.bytes)));
        if !offer.notes.is_empty() {
            out.push(divider());
            out.push(DetailRow { kind: 5, ..row("What's new", "") });
            for note in &offer.notes {
                out.extend(list_item(note));
            }
        }
        out
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct AboutInfo {
        pub version: String,
        pub commit: String,
        pub channel: String,
        pub built: String,
    }

    impl AboutInfo {
        pub fn load() -> Self {
            if crate::cz::render_demo::on() {
                return Self::from_cz_release(&format!(
                    "CZ_VERSION=\"v0.10.0\"\nCZ_COMMIT=\"{COMMIT}\"\nCZ_CHANNEL=\"release\"\nCZ_BUILD_DATE=\"2026-12-15T00:00:00Z\"\n"
                ));
            }
            let text = std::fs::read_to_string("/etc/cz-release").unwrap_or_default();
            Self::from_cz_release(&text)
        }

        pub fn from_cz_release(text: &str) -> Self {
            let field = |key: &str| -> Option<String> {
                text.lines().find_map(|line| {
                    let rest = line.trim().strip_prefix(key)?.strip_prefix('=')?;
                    let val = rest.trim().trim_matches(['"', '\'']).trim();
                    (!val.is_empty()).then(|| val.to_string())
                })
            };
            let version = field("CZ_VERSION").unwrap_or_default();
            let commit =
                field("CZ_COMMIT").filter(|c| c != "unknown").unwrap_or_else(|| COMMIT.to_string());
            let channel = field("CZ_CHANNEL").unwrap_or_default();
            let built = field("CZ_BUILD_DATE")
                .map(|d| {
                    let short: String = d.replacen('T', " ", 1).chars().take(16).collect();
                    if d.ends_with('Z') && short.len() == 16 {
                        format!("{short} UTC")
                    } else {
                        short
                    }
                })
                .unwrap_or_default();
            Self { version, commit, channel, built }
        }

        pub fn docs_url(&self) -> String {
            let clean = self.commit.trim().trim_end_matches("-dirty");
            if !clean.is_empty()
                && clean != "unknown"
                && clean != "main"
                && clean.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            {
                format!("cgi-bin:cz-help?ref={clean}")
            } else {
                "cgi-bin:cz-help".into()
            }
        }
    }

    pub fn docs_url() -> String {
        AboutInfo::load().docs_url()
    }

    fn about_sections(a: &AboutInfo) -> Vec<(&'static str, Vec<DetailRow>)> {
        let mut sections = Vec::new();

        let mut edition = Vec::new();
        let ver = if a.version.is_empty() { "CardputerZero" } else { a.version.as_str() };
        edition.push(row("Kali Cyberdeck", ver));
        let rev = if a.channel.is_empty() {
            a.commit.clone()
        } else {
            format!("{} ({})", a.commit, a.channel)
        };
        edition.extend(long("Commit", &rev));
        if !a.built.is_empty() {
            edition.extend(long("Built", &a.built));
        }
        sections.push(("Edition", edition));

        let mut source = vec![row("Source", "GitHub")];
        source.extend(wrapped("github.com/on-my-machine-works/kali-on-cardputerzero"));
        source.extend(long("Binaries", "GPL-3.0-only (Slint UI)"));
        source.extend(long("Host Code", "MIT License"));
        source.extend(wrapped("Full notices: /usr/share/doc/czctl/copyright"));
        sections.push(("Source", source));

        let mut credits = vec![row("Credits", "Upstream")];
        credits.extend(list_item(
            "Flipper One flipctl & MCU UI assets (Flipper Devices, MIT & CC-BY-SA-4.0)",
        ));
        credits.extend(list_item(
            "FlipperZeroEmu STM32WB55 VM (Kara Zajac, BSD-3-Clause) & QEMU (GPL-2.0)",
        ));
        credits.extend(list_item(
            "HaxrCorp 4090 (CC-BY-SA-3.0), Busy9px, ProFont & Born2bSportyV2 pixel fonts",
        ));
        sections.push(("Credits", credits));

        let mut notice = vec![row("Notice", "Community")];
        notice.extend(wrapped(
            "Independent open-source community project; not affiliated with or endorsed by OffSec (Kali Linux), Flipper Devices, M5Stack, Raspberry Pi, or Bluetooth SIG.",
        ));
        sections.push(("Notice", notice));

        sections
    }

    #[cfg(test)]
    mod about_tests {
        use super::*;

        #[test]
        fn parses_cz_release_and_builds_about_sections() {
            let sample = "\
CZ_VERSION=\"v2026.12.14\"
CZ_COMMIT=\"3d11f20\"
CZ_CHANNEL=\"release\"
CZ_BUILD_DATE=\"2026-12-14T13:00:00Z\"
";
            let info = AboutInfo::from_cz_release(sample);
            assert_eq!(info.version, "v2026.12.14");
            assert_eq!(info.commit, "3d11f20");
            assert_eq!(info.channel, "release");
            assert_eq!(info.built, "2026-12-14 13:00 UTC");

            let sections = about_sections(&info);
            assert_eq!(
                sections.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
                ["Edition", "Source", "Credits", "Notice"]
            );
            let rows = joined(sections);
            assert!(rows.iter().any(|r| r.label == "Kali Cyberdeck" && r.value == "v2026.12.14"));
            assert!(!rows.iter().any(|r| r.label.contains("Handheld Kali Linux shell")));
            assert_eq!(info.docs_url(), "cgi-bin:cz-help?ref=3d11f20");
        }

        #[test]
        fn falls_back_to_compiled_commit_when_cz_release_is_missing() {
            let info = AboutInfo::from_cz_release("");
            assert_eq!(info.version, "");
            assert_eq!(info.commit, COMMIT);
            assert_eq!(info.built, "");
            let fallback = AboutInfo { commit: "unknown".into(), ..Default::default() };
            assert_eq!(fallback.docs_url(), "cgi-bin:cz-help");
            let dirty = AboutInfo { commit: "abc1234-dirty".into(), ..Default::default() };
            assert_eq!(dirty.docs_url(), "cgi-bin:cz-help?ref=abc1234");
        }
    }

    #[cfg(test)]
    mod disk_tests {
        use super::*;

        #[test]
        fn sd_boot_disk_rows_show_kali_root_boot_and_dual_boot_stock_os() {
            let parts = vec![
                sysinfo::BlockPartition {
                    name: "mmcblk0p1".into(),
                    number: 1,
                    size_gb: 0.5,
                    mount_point: Some("/boot/firmware".into()),
                    usage: Disk {
                        device: "/dev/mmcblk0p1".into(),
                        mounted: true,
                        used_gb: 0.1,
                        total_gb: 0.5,
                    },
                },
                sysinfo::BlockPartition {
                    name: "mmcblk0p2".into(),
                    number: 2,
                    size_gb: 9.9,
                    mount_point: None,
                    usage: Disk {
                        device: "/dev/mmcblk0p2".into(),
                        mounted: false,
                        used_gb: 0.0,
                        total_gb: 9.9,
                    },
                },
                sysinfo::BlockPartition {
                    name: "mmcblk0p3".into(),
                    number: 3,
                    size_gb: 20.9,
                    mount_point: Some("/".into()),
                    usage: Disk {
                        device: "/dev/mmcblk0p3".into(),
                        mounted: true,
                        used_gb: 5.6,
                        total_gb: 20.4,
                    },
                },
            ];
            let (sd_card_summary, sd_partitions) =
                format_sd_partitions(Some(31.3), None, parts, true);
            assert_eq!(sd_card_summary.as_deref(), Some("31.3 GB"));
            assert_eq!(
                sd_partitions.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(),
                ["Kali Root (p3)", "Boot (p1)", "Original OS (p2)"]
            );
            let rows = disk_rows(&Disks { sd_card_summary, sd_partitions, ..Default::default() });
            assert_eq!(rows.len(), 9, "fits on 9-row detail viewport without scrolling");
            assert!(rows.iter().any(|r| r.label == "microSD" && r.value == "31.3 GB"));
            assert!(rows.iter().any(|r| r.label == "Kali Root (p3)" && r.value == "5.6/20.4 GB"));
            assert!(rows.iter().any(|r| r.label == "Boot (p1)" && r.value == "0.1/0.5 GB"));
            assert!(rows
                .iter()
                .any(|r| r.label == "Original OS (p2)" && r.value == "9.9 GB (Dual-Boot)"));
        }

        #[test]
        fn custom_three_partition_sd_card_does_not_mislabel_p2_as_stock_os() {
            let parts = vec![
                sysinfo::BlockPartition {
                    name: "mmcblk0p1".into(),
                    number: 1,
                    size_gb: 0.5,
                    mount_point: Some("/boot/firmware".into()),
                    usage: Disk {
                        device: "/dev/mmcblk0p1".into(),
                        mounted: true,
                        used_gb: 0.1,
                        total_gb: 0.5,
                    },
                },
                sysinfo::BlockPartition {
                    name: "mmcblk0p2".into(),
                    number: 2,
                    size_gb: 10.0,
                    mount_point: Some("/home".into()),
                    usage: Disk {
                        device: "/dev/mmcblk0p2".into(),
                        mounted: true,
                        used_gb: 1.2,
                        total_gb: 10.0,
                    },
                },
                sysinfo::BlockPartition {
                    name: "mmcblk0p3".into(),
                    number: 3,
                    size_gb: 20.8,
                    mount_point: Some("/".into()),
                    usage: Disk {
                        device: "/dev/mmcblk0p3".into(),
                        mounted: true,
                        used_gb: 4.0,
                        total_gb: 20.4,
                    },
                },
            ];
            let (_, mounted_p2) = format_sd_partitions(Some(31.3), None, parts.clone(), true);
            assert_eq!(
                mounted_p2.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(),
                ["Kali Root (p3)", "Boot (p1)", "/home (p2)"]
            );

            let mut unmounted = parts;
            unmounted[1].mount_point = None;
            unmounted[1].usage.mounted = false;
            let (_, single_boot) = format_sd_partitions(Some(31.3), None, unmounted, false);
            assert_eq!(
                single_boot.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(),
                ["Kali Root (p3)", "Boot (p1)", "Partition (p2)"]
            );
            assert!(!single_boot[2].dual_boot_stock);
        }
    }
}

#[cfg(feature = "slint")]
fn on_settings(screen: flipper_ui::ui::Screen, modal: &wifi::Modal) -> bool {
    use flipper_ui::ui::Screen;
    screen == Screen::Wifi || (screen == Screen::Ethernet && !matches!(modal, wifi::Modal::None))
}

/// The Wi-Fi screen's state machine, and the mapping onto Slint's own structs.
///
/// The rows and every measurement they need live in `flipper_ui::wifi`, where a
/// test can build them without a window. What is here is what only this binary
/// has: the pollers a page owns while it is open, which modal is over it, the
/// nmcli write that is out, and the four `From` impls that hand the rows over.
#[cfg(feature = "slint")]
mod wifi {
    use flipper_ui::sysinfo::Iface;
    use flipper_ui::watch::Watch;
    pub use flipper_ui::wifi::form;
    #[cfg(test)]
    use flipper_ui::wifi::ip;
    pub use flipper_ui::wifi::{
        connect_qr, detail_layout, detail_rows, ensure_visible, fit_password, format_wifi_qr,
        jump_selectable, keep_row_visible, list_layout, next_selectable, one_line, page_rows,
        qr_layout, reason, saved_match, saved_names, saved_rows, selectable, visible_rows, Act,
        DetailAct, DetailView, Layout, PASSIVE_TAB, SAVED_TAB, SCAN_QR_TAB, SHARE_QR_TAB,
        STEALTH_TAB, VISIBLE_TAB,
    };
    use flipper_ui::wifi::{DetailRow, Details, NetRow, Row, Saved};
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Not part of the page, because a join can end after its page was closed.
    static SAVED_CHANGED: AtomicBool = AtomicBool::new(false);

    /// The page's pollers, running only while the page is open.
    ///
    /// Dropping this is the prototype's `exit()`: both threads stop, and with them
    /// every `nmcli` this screen was costing.
    pub struct Live {
        pub scan: flipper_ui::wifi::ScanSource,
        pub saved: flipper_ui::watch::Watch<Option<Vec<Saved>>>,
    }

    impl Live {
        pub fn open() -> Self {
            Self {
                scan: flipper_ui::wifi::ScanSource::spawn(),
                saved: flipper_ui::wifi::saved_watch(),
            }
        }

        /// Whether either poller has something new. Both are asked, so neither
        /// keeps a change back until the other moves.
        pub fn take_dirty(&self) -> bool {
            if SAVED_CHANGED.swap(false, Ordering::Relaxed) {
                self.saved.refresh_now();
            }
            let scan = self.scan.take_dirty();
            let saved = self.saved.take_dirty();
            scan || saved
        }
    }

    /// One of the two list modals: where the cursor is and what is scrolled away.
    #[derive(Default)]
    pub struct List {
        pub selected: i32,
        /// Rows for the visible list, pixels for the saved one. The visible list
        /// sizes its frame to a whole number of rows and so can index by them; the
        /// saved list cannot.
        pub scroll: i32,
    }

    /// The settings modal for one profile.
    pub struct Detail {
        /// The connection's name, which is what every nmcli call takes.
        pub name: String,
        /// The tab's label, which is the SSID where the two differ.
        pub title: String,
        pub selected: i32,
        /// Pixels scrolled off the top.
        pub scroll: i32,
        pub details: Option<Details>,
        pub editor: Option<Box<dyn form::Form>>,
        /// The read, while it is out.
        pub rx: Option<std::sync::mpsc::Receiver<Details>>,
        /// Whether this profile is the live connection, which is what puts
        /// Disconnect at the top of it.
        pub active: bool,
        /// OK is being held on the passphrase row.
        pub reveal: bool,
        pub port: Option<Port>,
    }

    pub struct Port {
        link: Iface,
        profile: Watch<Option<Details>>,
    }

    impl Port {
        pub fn news(&self) -> Option<Details> {
            self.profile.take_dirty().then(|| self.profile.get()).flatten()
        }
    }

    impl Detail {
        pub fn open_port(link: &Iface) -> Self {
            let name = link.name.clone();
            let profile =
                Watch::spawn("watch-port", std::time::Duration::from_secs(3), None, move || {
                    Some(flipper_ui::wifi::wired::details(&name))
                });
            let mut port = Self {
                name: link.name.clone(),
                title: flipper_ui::sysinfo::iface_display_name(&link.name),
                selected: 0,
                scroll: 0,
                details: None,
                editor: None,
                rx: None,
                active: false,
                reveal: false,
                port: Some(Port { link: link.clone(), profile }),
            };
            port.selected =
                selectable(&port.view().rows).iter().position(|s| *s).unwrap_or(0) as i32;
            port
        }

        pub fn follow(&mut self, link: &Iface) {
            if let Some(port) = &mut self.port {
                port.link = link.clone();
            }
        }

        pub fn reload(&mut self) {
            match &self.port {
                Some(port) => {
                    flipper_ui::sysinfo::forget_methods();
                    port.profile.refresh_now();
                }
                None => self.rx = Some(read_details(&self.name)),
            }
        }

        pub fn show(&mut self, details: Details) {
            let act = self.view().rows.get(self.selected as usize).map(|r| r.act);
            self.details = Some(details);
            let view = self.view();
            if let Some(at) = view.rows.iter().position(|r| r.selectable && Some(r.act) == act) {
                self.select(at as i32, &view);
            }
        }

        pub fn select(&mut self, at: i32, view: &DetailView) {
            let row = &view.rows[at as usize];
            let first = !view.rows[..at as usize].iter().any(|r| r.selectable);
            let from = if first { 0 } else { self.scroll };
            let inner_h = detail_layout(view.content_h).inner_h;
            self.selected = at;
            self.scroll = ensure_visible(row.y, row.h, inner_h, view.content_h, from);
        }

        /// Open it, and start the read.
        pub fn open(name: &str, title: &str, active: bool) -> Self {
            Self {
                name: name.to_string(),
                title: title.to_string(),
                selected: 0,
                scroll: 0,
                details: None,
                editor: None,
                rx: Some(read_details(name)),
                active,
                reveal: false,
                port: None,
            }
        }

        pub fn loading(&self) -> bool {
            self.details.is_none()
        }

        /// Update the row immediately. A failed write reloads the saved profile.
        pub fn toggle(&mut self, act: DetailAct) -> Option<PendingOp> {
            let details = self.details.as_mut().filter(|d| d.known && !d.uuid.is_empty())?;
            let value = match act {
                DetailAct::AutoJoin => &mut details.autoconnect,
                DetailAct::PowerSaving => &mut details.power_saving,
                DetailAct::UnlimitedRetries => &mut details.unlimited_retries,
                _ => return None,
            };
            *value = !*value;
            let on = *value;
            let uuid = details.uuid.clone();
            Some((Op::Setting, spawn_op(move || flipper_ui::wifi::set_toggle(&uuid, act, on))))
        }

        /// The rows as they stand, for both the key handler and the frame.
        pub fn view(&self) -> DetailView {
            match &self.port {
                Some(port) => flipper_ui::wifi::wired::rows(&port.link, self.details.as_ref()),
                None => {
                    detail_rows(self.details.as_ref(), self.loading(), self.active, self.reveal)
                }
            }
        }
    }

    #[allow(clippy::large_enum_variant)]
    pub enum Modal {
        None,
        Visible(List),
        Saved(List),
        Details(Detail),
        ScanQr(QrScan),
        ShareQr(Box<ShareQr>),
    }

    impl Modal {
        pub fn network(&mut self) -> Option<&mut Detail> {
            match self {
                Self::Details(d) if d.port.is_none() => Some(d),
                _ => None,
            }
        }
    }

    pub use crate::cz::wifi_qr_ui::{share_qr_image, QrScan, ShareQr};

    /// A write that is out, and what its failure means.
    ///
    /// nmcli takes long enough over all of these that the render loop cannot wait
    /// on any of them: a join is ten to twenty-five seconds on a slow AP.
    pub enum Op {
        /// Joining a network whose profile already exists. A failure means the
        /// saved passphrase is no longer the right one, so it asks for a new one.
        JoinSaved(String),
        /// Joining an open network. There is no passphrase to ask for, so a
        /// failure is only worth saying.
        JoinOpen,
        /// Joining with a passphrase that was just typed. A failure goes back to
        /// the keyboard with the reason on it.
        JoinKeyed { ssid: String, hidden: bool, draft: String },
        /// Leaving or deleting. Either way the modal closes when it lands.
        Profile,
        /// A per-network toggle leaves the settings page open.
        Setting,
    }

    impl Op {
        /// Switches already show the new value. Only connection changes need
        /// the dimmed page and spinner while NetworkManager responds.
        pub fn shows_busy(&self) -> bool {
            !matches!(self, Self::Setting)
        }
    }

    #[test]
    fn wifi_soft_keys_follow_selection_and_yield_to_overlays() {
        use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
        use slint::ComponentHandle;

        let window = FlipperSlintPlatform::install();
        let screen = super::menus::build();
        screen.show().unwrap();
        screen.set_screen(flipper_ui::ui::Screen::Wifi);
        let net = flipper_ui::net::Net {
            wifi_enabled: true,
            wifi_connected: true,
            ssid: "Home".into(),
            ..Default::default()
        };
        let draw = |selected, modal: &Modal, busy| {
            super::apply_wifi(
                &screen,
                &net,
                selected,
                modal,
                None,
                super::WifiModalState { spin: 0, toast: "", busy, pressed: -1 },
            );
            super::cz::soft_keys::shown(&screen)
        };
        let show = |selected, modal: &Modal| draw(selected, modal, false);
        for (i, right) in
            [(0, "Toggle"), (2, "Open"), (3, "Open"), (4, "Scan"), (6, "Open"), (7, "Join")]
        {
            assert_eq!(show(i, &Modal::None).unwrap(), ["Back", "", "", "", right]);
        }
        slint::platform::update_timers_and_animations();
        let hidden = render_frame(&window).unwrap();
        show(0, &Modal::None);
        slint::platform::update_timers_and_animations();
        let toggle = render_frame(&window).unwrap();
        let bar = usize::from(flipper_ui::PANEL_W) * flipper_ui::theme::metric::BUTTON_H as usize;
        assert_ne!(hidden[hidden.len() - bar..], toggle[toggle.len() - bar..]);

        assert_eq!(draw(7, &Modal::None, true).unwrap(), ["Back", "", "", "", ""]);
        slint::platform::update_timers_and_animations();
        let joining = render_frame(&window).unwrap();
        let rows =
            usize::from(flipper_ui::PANEL_W) * flipper_ui::theme::metric::WIFI_CONTAINER_Y as usize;
        assert_eq!(joining[..rows], hidden[..rows], "the status bar stays clear");
        assert_ne!(joining[rows..joining.len() - bar], hidden[rows..hidden.len() - bar]);
        assert!(show(3, &Modal::Visible(List::default())).is_none());
        let share = Modal::ShareQr(Box::new(ShareQr::demo()));
        assert_eq!(show(2, &share).unwrap(), ["Back", "", "", "", ""]);
        assert_eq!(slint::Model::row_count(&screen.get_wifi_qr_lines()), 3);
        assert_eq!(show(2, &Modal::None).unwrap()[4], "Open");
    }

    #[test]
    fn a_short_message_is_readable_in_every_theme() {
        use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
        use slint::ComponentHandle;

        let window = FlipperSlintPlatform::install();
        let screen = super::menus::build();
        screen.show().unwrap();
        screen.set_screen(flipper_ui::ui::Screen::Wifi);
        for theme in flipper_ui::theme_choice::ThemeChoice::ALL {
            flipper_ui::apply_slint_palette!(
                screen.global::<flipper_ui::ui::FlipperTheme>(),
                theme.palette()
            );
            let draw = |toast| {
                let modal = Modal::Visible(List::default());
                let state = super::WifiModalState { spin: 0, toast, busy: false, pressed: -1 };
                super::apply_wifi(&screen, &Default::default(), 0, &modal, None, state);
                window.request_redraw();
                slint::platform::update_timers_and_animations();
                render_frame(&window).unwrap()
            };
            let (before, after) = (draw(""), draw("Already connected"));
            let w = usize::from(flipper_ui::PANEL_W);
            let changed: Vec<_> = (0..after.len())
                .filter(|&i| before[i] != after[i])
                .map(|i| (i % w, i / w))
                .collect();
            let columns = changed.iter().map(|p| p.0);
            let rows = changed.iter().map(|p| p.1);
            let (left, right) = (columns.clone().min().unwrap(), columns.max().unwrap());
            let (top, bottom) = (rows.clone().min().unwrap(), rows.max().unwrap());
            let pill_h = flipper_ui::theme::metric::WIFI_TOAST_H as usize;
            assert_eq!(bottom - top + 1, pill_h, "{theme:?}: its edge shows");
            let light = |(x, y): (usize, usize)| {
                let (r, g, b) = after[y * w + x].to_rgb8();
                u32::from(r) + u32::from(g) + u32::from(b)
            };
            let inside =
                (top + 2..bottom - 1).flat_map(|y| (left + 2..right - 1).map(move |x| (x, y)));
            let (dark, bright) = (inside.clone().map(light).min(), inside.map(light).max());
            assert!(bright.unwrap() - dark.unwrap() > 250, "{theme:?}: {dark:?} {bright:?}");
        }
    }

    #[test]
    fn ipv6_chevron_spans_the_whole_card() {
        use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
        use flipper_ui::theme::metric;
        use flipper_ui::ui::Screen;
        use slint::ComponentHandle;

        let window = FlipperSlintPlatform::install();
        let screen = super::menus::build();
        screen.show().unwrap();
        screen.set_screen(Screen::Wifi);
        let mut details = Details { known: true, ..Default::default() };
        details.ipv4.method = "auto".into();
        details.ipv4.addresses = vec!["192.0.2.26/24".into()];
        details.ipv6.method = "auto".into();
        details.ipv6.addresses = vec!["2001:db8::1234/64".into(), "fe80::1234/64".into()];
        let view = detail_rows(Some(&details), false, true, false);
        let i = view.rows.iter().position(|r| r.act == DetailAct::Card(ip::Version::V6)).unwrap();
        let row = &view.rows[i];
        let layout = detail_layout(view.content_h);
        let scroll = ensure_visible(row.y, row.h, layout.inner_h, view.content_h, 0);
        let form = Detail {
            name: "Home".into(),
            title: "Home".into(),
            selected: i as i32,
            scroll,
            details: Some(details),
            editor: None,
            rx: None,
            active: true,
            reveal: false,
            port: None,
        };
        super::apply_wifi(
            &screen,
            &Default::default(),
            0,
            &Modal::Details(form),
            None,
            super::WifiModalState { spin: 0, toast: "", busy: false, pressed: -1 },
        );
        slint::platform::update_timers_and_animations();
        let frame = render_frame(&window).unwrap();
        let x =
            layout.frame_x + metric::WIFI_INNER_PAD + layout.row_w(view.content_h > layout.inner_h)
                - 2;
        let y = layout.inner_top + row.y - scroll;
        let pixel = |dy: i32| frame[((y + dy) * i32::from(flipper_ui::PANEL_W) + x) as usize];
        // A multi-address card exceeds the old 34-pixel bar. Compare its
        // stripe away from the arrow and the stepped corners at both ends.
        assert!(row.h > 34);
        assert_ne!(pixel(4), pixel(-3));
        assert_eq!(pixel(4), pixel(row.h - 5));
    }

    #[test]
    fn a_ports_settings_open_over_the_ethernet_page() {
        use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
        use flipper_ui::ui::Screen;
        use slint::ComponentHandle;

        let profile = Watch::spawn("test", std::time::Duration::from_secs(3600), None, || None);
        let link = Iface { name: "lan0".into(), connected: true, ..Default::default() };
        let mut port = Detail {
            name: "lan0".into(),
            title: "LAN0".into(),
            selected: 0,
            scroll: 0,
            details: None,
            editor: None,
            rx: None,
            active: false,
            reveal: false,
            port: Some(Port { link, profile }),
        };
        let mut details = Details { known: true, ..Default::default() };
        port.show(details.clone());
        let card = |port: &Detail, v| {
            port.view().rows.iter().position(|r| r.act == DetailAct::Card(v)).unwrap() as i32
        };
        port.select(card(&port, ip::Version::V6), &port.view());
        details.ipv4.addresses = (1..9).map(|i| format!("192.0.2.{i}/24")).collect();
        port.show(details.clone());
        assert_eq!(port.selected, card(&port, ip::Version::V6), "the IPv4 card grew above it");
        assert!(port.scroll > 0);
        std::mem::swap(&mut details.ipv4, &mut details.ipv6);
        port.show(details);
        port.scroll = 20;
        port.select(card(&port, ip::Version::V4), &port.view());
        assert_eq!(port.scroll, 0, "the lines above the first card are back");

        let window = FlipperSlintPlatform::install();
        let screen = super::menus::build();
        screen.show().unwrap();
        screen.set_screen(Screen::Ethernet);
        let draw = |modal: &Modal| {
            let state = super::WifiModalState { spin: 0, toast: "", busy: false, pressed: -1 };
            super::apply_wifi(&screen, &Default::default(), 0, modal, None, state);
            slint::platform::update_timers_and_animations();
            render_frame(&window).unwrap()
        };
        let page = draw(&Modal::None);
        let modal = Modal::Details(port);
        assert!(super::on_settings(Screen::Ethernet, &modal));
        assert!(!super::on_settings(Screen::Ethernet, &Modal::None));
        assert_ne!(draw(&modal), page);
        assert_eq!(draw(&Modal::None), page);
    }

    #[test]
    fn settings_save_without_covering_the_page() {
        assert!(!Op::Setting.shows_busy());
        assert!(Op::Profile.shows_busy());
        assert!(Op::JoinSaved("Home".into()).shows_busy());
        assert!(Op::JoinOpen.shows_busy());
        assert!(
            Op::JoinKeyed { ssid: "Home".into(), hidden: false, draft: String::new() }.shows_busy()
        );
    }

    pub type PendingOp = (Op, std::sync::mpsc::Receiver<Result<(), String>>);

    /// Read one profile's settings off the render loop.
    pub fn read_details(name: &str) -> std::sync::mpsc::Receiver<Details> {
        let (tx, rx) = std::sync::mpsc::channel();
        let name = name.to_string();
        std::thread::Builder::new()
            .name("wifi-details".into())
            .spawn(move || {
                let _ = tx.send(flipper_ui::wifi::details(&name));
            })
            .ok();
        rx
    }

    /// Run one nmcli write off the render loop.
    pub fn spawn_op(
        work: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) -> std::sync::mpsc::Receiver<Result<(), String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("wifi-op".into())
            .spawn(move || {
                let result = work();
                SAVED_CHANGED.store(true, Ordering::Relaxed);
                let _ = tx.send(result);
            })
            .ok();
        rx
    }

    #[test]
    fn a_failed_join_refreshes_the_saved_networks_after_the_page_closed() {
        let (started, running) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        drop(spawn_op(move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
            Err("No network".into())
        }));
        running.recv().unwrap();
        assert!(!SAVED_CHANGED.load(Ordering::Relaxed), "the join is still running");
        go.send(()).unwrap();
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !SAVED_CHANGED.load(Ordering::Relaxed) {
            assert!(std::time::Instant::now() < limit);
            std::thread::yield_now();
        }
    }

    /// The page's rows, as Slint's own struct.
    pub fn row_model(rows: &[Row]) -> slint::ModelRc<flipper_ui::ui::WifiRow> {
        slint::ModelRc::new(slint::VecModel::from(
            rows.iter()
                .map(|r| flipper_ui::ui::WifiRow {
                    kind: r.kind,
                    y: r.y as f32,
                    text: r.text.as_str().into(),
                    value: r.value.as_str().into(),
                    text_x: r.text_x as f32,
                    chevron: r.chevron,
                })
                .collect::<Vec<_>>(),
        ))
    }

    /// A list modal's rows.
    pub fn net_model(rows: &[NetRow]) -> slint::ModelRc<flipper_ui::ui::WifiNetRow> {
        slint::ModelRc::new(slint::VecModel::from(
            rows.iter()
                .map(|r| flipper_ui::ui::WifiNetRow {
                    text: r.text.as_str().into(),
                    security: r.security.as_str().into(),
                    quality: r.quality,
                    divider: r.divider,
                })
                .collect::<Vec<_>>(),
        ))
    }

    /// Keep the row model in place when a switch or password changes.
    pub fn update_detail_rows(screen: &flipper_ui::ui::Root, rows: &[DetailRow]) {
        use slint::Model;
        let model = screen.get_wifi_detail_rows();
        let values = rows.iter().map(|r| flipper_ui::ui::WifiDetailRow {
            kind: r.kind,
            y: r.y as f32,
            h: r.h as f32,
            label: r.label.as_str().into(),
            value: r.value.as_str().into(),
            selectable: r.selectable,
            in_card: r.in_card,
            toggle: r.toggle,
            dim: r.dim,
            nudge: r.nudge,
        });
        if model.row_count() != rows.len() {
            screen.set_wifi_detail_rows(slint::ModelRc::new(slint::VecModel::from(
                values.collect::<Vec<_>>(),
            )));
        } else {
            for (i, row) in values.enumerate() {
                if model.row_data(i).as_ref() != Some(&row) {
                    model.set_row_data(i, row);
                }
            }
        }
    }
}

/// Break one line of output into lines that fit the log body.
///
/// `[rule] overflow = "wrap"` says long text wraps wherever there is vertical
/// room, and a scrolling log has plenty. Clipping instead loses the end of exactly
/// the lines that matter: apt reports its real problem in one long sentence, and
/// "E: Unable to locate package definitely-not-a-real-packa" is not an error
/// message.
///
/// Breaks at spaces, and splits a single token that cannot fit on its own, because
/// a package name or a path is often longer than the screen and dropping the tail
/// of it would be the same bug again.
#[cfg(feature = "slint")]
fn wrap_log(line: &str) -> Vec<String> {
    use flipper_ui::font::TITLE;
    use flipper_ui::theme::metric::MARGIN_H;

    let budget = flipper_ui::theme::PANEL_W - 2 * MARGIN_H as u16;
    let fits = |s: &str| TITLE.text_width(s) <= budget;

    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in line.split_whitespace() {
        let candidate = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
        if fits(&candidate) {
            cur = candidate;
            continue;
        }
        if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        // A word too long for a line of its own is cut at the last character that
        // fits, and continues on the next.
        let mut rest = word;
        while !fits(rest) {
            let mut take = rest.len();
            while take > 1 && !fits(&rest[..take]) {
                take -= 1;
                while take > 1 && !rest.is_char_boundary(take) {
                    take -= 1;
                }
            }
            out.push(rest[..take].to_string());
            rest = &rest[take..];
        }
        cur = rest.to_string();
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

#[cfg(feature = "slint")]
fn clamp_menu_scroll(scroll: i32, selected: i32, row_count: usize, visible: i32) -> i32 {
    let max_scroll = (row_count as i32 - visible).max(0);
    let lo = (selected - visible + 1).clamp(0, max_scroll);
    let hi = selected.clamp(lo, max_scroll);
    scroll.clamp(lo, hi)
}

// An idle shortcut can be the root of a menu session. Once it closes,
// the Menu key should open Main again.
#[cfg(feature = "slint")]
fn reset_menu_root(stack: &mut Vec<(&'static menus::Menu, i32, i32)>) {
    stack.truncate(1);
    if !std::ptr::eq(stack[0].0, &menus::MAIN) {
        stack[0] = (&menus::MAIN, 0, 0);
    }
}

#[cfg(feature = "slint")]
fn menu_child_index(parent: &'static menus::Menu, child: &'static menus::Menu) -> i32 {
    menus::rows(parent)
        .iter()
        .position(|r| matches!(r.act, menus::Act::Sub(m) if std::ptr::eq(m, child)))
        .unwrap_or(0) as i32
}

/// Go back to a card: an app takes the keys, one of our screens is navigated to.
///
/// Both live in the same stack, so the switcher does not have to know the
/// difference; this is the one place that does.
#[cfg(feature = "slint")]
#[allow(clippy::too_many_arguments)]
fn launch_card(
    screen: &flipper_ui::ui::Root,
    recents: &mut flipper_ui::switcher::Recents,
    stack: &mut Vec<(&'static menus::Menu, i32, i32)>,
    selected: &mut i32,
    scroll: &mut i32,
    name: &str,
    kind: flipper_ui::switcher::Kind,
    net: &flipper_ui::net::Net,
) {
    use flipper_ui::ui::Screen;
    let visible = flipper_ui::theme::count::LIST_VISIBLE_ROWS;
    if kind == flipper_ui::switcher::Kind::App {
        // An app's card is answered where its session is, by the compositor host or
        // by the console. Reaching here means the process is gone: the app was
        // started and is still waiting on a question, so going back to it means
        // going back to where the question is, which is the list.
        let title = recents.title(name).unwrap_or(name).to_string();
        recents.open_titled(name, &title, flipper_ui::switcher::Kind::App);
        screen.set_screen(Screen::Apps);
        return;
    }
    if name == MANAGER_TITLE {
        // The list itself is redrawn by the housekeeping pass, which is where every
        // other route back into the manager leaves it too. Settings -> Apps & Updates
        // goes under it, so Close lands where walking in would have.
        recents.open(name, kind);
        let settings_sel = menu_child_index(&menus::MAIN, &menus::SETTINGS);
        let settings_scr =
            clamp_menu_scroll(0, settings_sel, menus::rows(&menus::MAIN).len(), visible);
        let apps_sel = menu_child_index(&menus::SETTINGS, &menus::SETTINGS_APPS);
        stack.clear();
        stack.push((&menus::MAIN, settings_sel, settings_scr));
        stack.push((&menus::SETTINGS, apps_sel, 0));
        stack.push((&menus::SETTINGS_APPS, 0, 0));
        *selected = 0;
        *scroll = 0;
        screen.set_screen(Screen::Manager);
        return;
    }
    let Some(menu) = menus::card_menu(name) else {
        eprintln!("switcher       no screen called {name}");
        recents.close(name);
        return;
    };
    recents.open(name, kind);
    if stack
        .iter()
        .find(|(m, _, _)| menus::is_card_menu(m))
        .is_some_and(|(m, _, _)| std::ptr::eq(*m, menu))
    {
        if let Some(&(top_menu, top_sel, top_scr)) = stack.last() {
            let count = menus::rows(top_menu).len();
            let max_sel = (count as i32 - 1).max(0);
            *selected = top_sel.clamp(0, max_sel);
            *scroll = clamp_menu_scroll(top_scr, *selected, count, visible);
        }
        menus::apply_stack(screen, stack, net);
        screen.set_screen(Screen::Menu);
        return;
    }
    let main_sel = menu_child_index(&menus::MAIN, menu);
    let main_scr = clamp_menu_scroll(0, main_sel, menus::rows(&menus::MAIN).len(), visible);
    stack.clear();
    stack.push((&menus::MAIN, main_sel, main_scr));
    stack.push((menu, 0, 0));
    *selected = 0;
    *scroll = 0;
    menus::apply_stack(screen, stack, net);
    screen.set_screen(Screen::Menu);
}

/// The card name for one of our own screens, when that is where the user is.
#[cfg(feature = "slint")]
fn open_screen(
    screen: flipper_ui::ui::Screen,
    stack: &[(&'static menus::Menu, i32, i32)],
) -> Option<&'static str> {
    // The manager is a card of its own rather than a menu, so it is named here
    // rather than found in the stack. Its info page counts as being on it: the
    // card leads back to the app you were reading about.
    if matches!(screen, flipper_ui::ui::Screen::Manager | flipper_ui::ui::Screen::ManagerInfo) {
        return Some(MANAGER_TITLE);
    }
    if screen != flipper_ui::ui::Screen::Menu {
        return None;
    }
    stack
        .iter()
        .rev()
        .map(|(menu, _, _)| *menu)
        .find(|menu| menus::is_card_menu(menu))
        .map(|menu| menu.title)
}

/// Which card the panel is showing, if any.
///
/// An app whose question is on screen first, then one of our tracked screens. The
/// apps themselves are hosted, and the one in front is known where the sessions
/// are.
///
/// This decides both what gets photographed and where the switcher's focus starts,
/// and those two have to agree or the stack lies about what you were doing.
#[cfg(feature = "slint")]
fn front_card(pending: Option<&str>, screen_card: Option<&'static str>) -> Option<String> {
    if let Some(name) = pending {
        return Some(name.to_string());
    }
    screen_card.map(str::to_string)
}

/// Keep the panel as the thumbnail of whatever card is in front.
///
/// Called wherever the front changes, and once a second while it does not: a
/// card's picture is what the user last saw of it, and a card with no picture is a
/// white rectangle with a name on it.
#[cfg(feature = "slint")]
fn stash_front(
    recents: &mut flipper_ui::switcher::Recents,
    front: Option<String>,
    frame: &[flipper_ui::pixel::Gray8],
) {
    if let Some(name) = front {
        recents.snapshot(&name, snapshot_of(frame));
    }
}

/// The panel as it stands, kept as a card's 16-bit RGB565 thumbnail.
#[cfg(feature = "slint")]
fn snapshot_of(frame: &[flipper_ui::pixel::Gray8]) -> flipper_ui::switcher::Snapshot {
    std::sync::Arc::new(flipper_ui::pixel::as_bytes(frame).to_vec())
}

#[cfg(feature = "slint")]
use cz::desktop_hud::desktop_input_hud_rows;
#[cfg(all(feature = "device", feature = "slint"))]
use cz::desktop_hud::run_desktop_input;
#[cfg(all(feature = "device", feature = "slint"))]
use cz::fb_handoff::{run_fb_app, PanelOut};
#[cfg(all(feature = "device", feature = "slint"))]
use cz::lock::{LockKey, TAB_LOCK_HOLD};

/// An app running as a client of the host compositor.
///
/// One headless output and workspace of its own in the shared sway, sized to whatever
/// the app draws at. flipctl reads that output with screencopy, fits the frames to the
/// panel and commits them itself, so the panel never changes hands and there is no
/// handover to get wrong. The app gets no DRM device, no framebuffer, no VT and no
/// input device, which is stronger isolation than the console kind could offer, and is
/// why it has no way to reach HDMI.
#[cfg(feature = "wayland")]
struct WlApp {
    /// Unique `AppId` (`cz:<slug>`, `fap:<slug>`, `m5:<slug>`).
    name: String,
    /// Human display title (`entry.name`), shown in dialogs.
    title: String,
    session: flipper_ui::wl::Session,
    /// Which output shows it and which workspace holds it.
    place: flipper_ui::sway::Placement,
    /// Whether the compositor has been told which window is this app's.
    ///
    /// Not true at launch: the window does not exist yet. Asked for until it takes,
    /// which is how an app ends up on its own output rather than wherever focus
    /// happened to be when it finished starting.
    placed: bool,
    /// What it draws at, so its output can be re-moded without asking it again.
    size: (u32, u32),
    /// Whether flipctl paints its status bar over this app's frames.
    status: bool,
    /// Whether the app uses audio (and therefore stays unpaused in the background).
    audio: bool,
    /// True when backed by a FUSE `.AppImage` bundle (never `SIGSTOP`-frozen in background
    /// so its `squashfuse` daemon stays responsive; throttled to 1 Hz via `sway` instead).
    is_bundle: bool,
    /// Whether `Ctrl+K` Direct Keyboard mode is active for full 46-key QWERTY typing.
    direct_kbd: bool,
    /// Whether the app reads physical `EvdevSource` directly (reserving only `Esc` & `Tab`).
    raw_keyboard: bool,
    /// Whether the app gets letters, digits and Esc as typed, with no `Ctrl+K`.
    typed_keys: bool,
    fn_softkeys: bool,
    /// What the app was last told about being hidden (`cz::app_notes`).
    told_hidden: Option<bool>,
    /// The same about another screen having the keys, for a `raw_keyboard` app.
    told_behind: Option<bool>,
    /// The time it gets between being told that and being frozen.
    drain: cz::app_notes::Drain,
    /// Which edge is the app's own top, so the bar goes there rather than on ours.
    rotate: flipper_ui::Rotate,
    /// Whether the app's `256x144` surface was showing upstream's virtual keyboard last turn.
    vkb_prev: bool,
    /// Shadow state machine translating physical 46-key typing into upstream virtual-keyboard steps.
    vkb_state: cz::vkb::UpstreamVkb,
    /// Whether Back goes to the app, which asks for the background itself.
    takes_back: bool,
    /// Below `session`: the app is stopped before its notes go.
    _notes: cz::app_notes::Notes,
}

#[cfg(all(feature = "device", feature = "slint", feature = "wayland"))]
use cz::direct_kbd::paint_direct_kbd_badge;

/// Where flipctl goes when the app in front goes to the background.
#[cfg(feature = "wayland")]
#[derive(Clone, Copy)]
enum Away {
    /// Back on the app's first step: the screen it was started from.
    Back,
    /// AppSwitch: the deck, over the screen it was started from.
    Deck,
    /// An Esc the app left: the home screen.
    Home,
}

#[cfg(feature = "wayland")]
impl WlApp {
    fn key_code(&self, key: flipper_ui::FlipperKey) -> u32 {
        if self.typed_keys || self.fn_softkeys {
            if let Some(slot) = flipper_ui::FlipperKey::SOFT_ROW.iter().position(|k| *k == key) {
                let first = if self.typed_keys {
                    flipper_ui::key::code::KEY_F4
                } else {
                    flipper_ui::key::code::KEY_F1
                };
                return u32::from(first) + slot as u32;
            }
        }
        u32::from(key.to_evdev())
    }

    /// Whether `pid` is this app: the process started for it, or one under it, since
    /// the program is a grandchild of that one in a bundle.
    fn owns(&self, pid: u32) -> bool {
        let started = self.session.pid();
        pid == started || flipper_ui::app::ancestors(pid).contains(&started)
    }
}

/// The arguments saved for `name`'s next start, taken so they go to that start only.
#[cfg(all(feature = "device", feature = "slint", feature = "wayland"))]
fn take_args(saved: &mut Option<(String, Vec<String>)>, name: &str) -> Vec<String> {
    match saved.take() {
        Some((for_name, args)) if for_name == name => args,
        other => {
            *saved = other;
            Vec::new()
        }
    }
}

/// The Browser app's bundle, by its file name, which is what the catalogue names it.
#[cfg(all(feature = "device", feature = "slint", feature = "wayland"))]
const BROWSER_BUNDLE: &str = "browser-aarch64.fap.AppImage";

/// What asking for an app from outside its list came to.
#[cfg(all(feature = "device", feature = "slint"))]
enum Opened {
    /// It was running, and is in front now.
    #[cfg(feature = "wayland")]
    Front,
    /// Its install is under way, and the question is already on the panel.
    Queued,
    /// It is being started.
    Starting,
    /// It cannot start, and the panel says why.
    Refused,
}

/// Launch a Wayland app in its own compositor, or name the one already running.
/// `args` go to the app itself, after the bundle.
#[cfg(all(feature = "device", feature = "slint", feature = "wayland"))]
fn start_hosted(
    entry: &flipper_ui::app::AppEntry,
    apps: &[flipper_ui::app::AppEntry],
    host: &mut Option<flipper_ui::sway::Host>,
    running: &mut Vec<WlApp>,
    recents: &mut flipper_ui::switcher::Recents,
    args: &[String],
) -> Option<String> {
    let app_id = entry.app_id();
    // Only ever one copy. A second instance would draw on a second output that nothing
    // reads, so the app would look started and stay invisible.
    if running.iter().any(|a| a.name == app_id) {
        eprintln!("app            front is {} ({app_id}, already running)", entry.name);
        return Some(app_id);
    }
    // The runtime's bundle, which begin_app! has already insisted on: this is the
    // launch, so a list that changed since then is the only way it can be missing.
    let via = match flipper_ui::app::launcher_for(apps, entry) {
        Ok(via) => via,
        Err(e) => {
            eprintln!("app            {} {e}", entry.name);
            return None;
        }
    };
    // Somewhere writable to run in: the bundle itself is a read-only image.
    let work = entry.work_dir();
    if let Err(e) = std::fs::create_dir_all(&work) {
        eprintln!("app            {}: cannot make {}: {e}", entry.name, work.display());
        return None;
    }

    // The compositor starts with the first app rather than with flipctl: a device that
    // never hosts anything should not be paying for one.
    if host.is_none() {
        match flipper_ui::sway::Host::start() {
            Ok(started) => {
                eprintln!("host           compositor up for hosted apps");
                *host = Some(started);
            }
            Err(e) => {
                eprintln!("host           no compositor ({e}); {} cannot run", entry.name);
                return None;
            }
        }
    }
    let host = host.as_mut()?;

    // Room first, on 512 MB: see cz::mem_guard for which apps a launch closes.
    let needs_heavy_ram = cz::mem_guard::heavy(&entry.apt);
    loop {
        let avail = cz::mem_guard::read().0;
        let host_dir = host.display().0;
        let audio: Vec<bool> = running
            .iter()
            .map(|a| a.audio || cz::app_notes::wants_active(host_dir, a.session.pid()))
            .collect();
        let non_audio_cnt = audio.iter().filter(|a| !**a).count();
        let Some(pos) = cz::mem_guard::launch_evicts(avail, &audio, needs_heavy_ram) else {
            break;
        };
        let evicted = running.remove(pos);
        let (evicted_name, evicted_place, evicted_size) =
            (evicted.name.clone(), evicted.place.clone(), evicted.size);
        eprintln!(
            "app            evicted background {} (MemAvailable={} MiB, resident={})",
            evicted_name, avail, non_audio_cnt
        );
        recents.close(&evicted_name);
        drop(evicted);
        host.release(evicted_place, evicted_size.0, evicted_size.1);
    }

    // Its own size if it insists on one; otherwise upstream Flipper `.AppImage`
    // bundles (and scripts run through a Flipper `.AppImage` runtime) draw at
    // Flipper One's native `256x144` so `wl.rs` scales them cleanly onto `320x170`,
    // while native CardputerZero apps default to the full `320x170` panel.
    const FLIPPER_BUNDLE_SIZE: (u32, u32) = (256, 144); // not-a-panel-dimension: upstream Flipper bundle surface
    let is_flipper_bundle = flipper_ui::bundle::is_bundle(&entry.bundle)
        || via.is_some_and(|v| flipper_ui::bundle::is_bundle(&v.bundle));
    let base_size = if is_flipper_bundle {
        FLIPPER_BUNDLE_SIZE
    } else {
        (u32::from(flipper_ui::PANEL_W), u32::from(flipper_ui::PANEL_H))
    };
    let (w, h) = entry.size.unwrap_or(match entry.rotate {
        flipper_ui::Rotate::None => base_size,
        _ => (base_size.1, base_size.0),
    });
    let place = match host.place(w, h) {
        Ok(place) => place,
        Err(e) => {
            eprintln!("app            no output for {}: {e}", entry.name);
            return None;
        }
    };
    let (dir, display) = host.display();
    let (dir, display) = (dir.to_path_buf(), display.to_string());

    // The manifest's own environment last, so it can override what the launch adds.
    let mut env = flipper_ui::bundle::launch_env();
    if entry.fn_softkeys {
        env.push("FLIPCTL_FN_SOFTKEYS=1".into());
    }
    env.extend(entry.env.iter().cloned());
    match flipper_ui::wl::Session::attach(
        &dir,
        &display,
        &place.output,
        &entry.launch_line(via, args),
        &work,
        w,
        h,
        &env,
        entry.audio,
        entry.rotate,
    ) {
        Ok(session) => {
            eprintln!(
                "app            {} ({app_id}) started on {} at {w}x{h}{}",
                entry.name,
                place.output,
                if entry.audio { ", with sound" } else { "" }
            );
            running.push(WlApp {
                _notes: cz::app_notes::Notes::of(host.display().0, session.pid()),
                name: app_id.clone(),
                title: entry.name.clone(),
                session,
                place,
                placed: false,
                size: (w, h),
                status: entry.status,
                audio: entry.audio,
                is_bundle: is_flipper_bundle,
                direct_kbd: false,
                raw_keyboard: entry.raw_keyboard,
                typed_keys: entry.typed_keys,
                fn_softkeys: entry.fn_softkeys,
                told_hidden: None,
                told_behind: None,
                drain: Default::default(),
                rotate: entry.rotate,
                vkb_prev: false,
                vkb_state: cz::vkb::UpstreamVkb::new(),
                takes_back: entry.takes_back(via),
            });
            Some(app_id)
        }
        Err(e) => {
            eprintln!("app            {} did not start: {e}", entry.name);
            host.release(place, w, h);
            None
        }
    }
}

/// Where the portrait bar sits in flipctl's own scene, in panel coordinates.
///
/// `Root` parks a `PortraitBar` in its bottom-left corner when `portrait_strip` is set, and
/// this is that corner. The two numbers are a contract with `root.slint`: the bar is
/// `status_bar_h` tall and sits against the bottom edge, so its top is the panel's height
/// less that. A landscape `Root` is 256 wide, so the strip is read from `x` 0..143 - the
/// turned page's width - rather than to the scene's edge.
#[cfg(all(feature = "device", feature = "slint", feature = "wayland"))]
fn portrait_strip_at() -> (usize, usize) {
    (0, usize::from(flipper_ui::PANEL_H) - flipper_ui::theme::metric::STATUS_BAR_H as usize)
}

/// The status bar a turned app wears, at the width a portrait page has.
///
/// Drawn by the framework's own `PortraitBar` - which is the same `StatusBar` the landscape
/// screen draws, at 144 columns instead of 256 - and lifted out of flipctl's scene. The
/// platform here hands out one window and `set_platform` may only be called once, so the
/// component cannot be rendered by itself; drawing it into the scene at a known corner and
/// cutting it out is the same route the landscape bar takes, where the scene is rendered and
/// its top rows are kept.
///
/// `None` when the scene would not render. A black strip is a bar nobody can read, and
/// handing one back would leave the caller thinking it had a bar to show until the status
/// next moved.
///
/// This used to be drawn by hand in Rust, in the built-in `TITLE` face on a strip of its own,
/// which made two bars that disagreed about their ground, their ink, their icons and their
/// typeface. There is one bar now, and a change to `statusbar.slint` reaches both.
#[cfg(all(feature = "device", feature = "slint", feature = "wayland"))]
fn portrait_status(
    window: &slint::platform::software_renderer::MinimalSoftwareWindow,
    screen: &flipper_ui::ui::Root,
    long: u16,
) -> Option<Vec<flipper_ui::Gray8>> {
    use flipper_ui::theme::metric::STATUS_BAR_H;

    let (px, py) = portrait_strip_at();
    let (pw, tall) = (usize::from(long), STATUS_BAR_H as usize);

    // Ask for the bar, render the scene, and put the flag back: the scene is flipctl's own
    // screen and must not keep a bar parked in its corner.
    screen.set_portrait_strip(true);
    window.request_redraw();
    let mut frame = Vec::new();
    let drawn = flipper_ui::slint_render::render_into(window, &mut frame).is_some();
    screen.set_portrait_strip(false);
    window.request_redraw();

    if !drawn {
        return None;
    }
    let mut strip = vec![flipper_ui::Gray8::ground(); pw * tall];
    // The render is the panel's shape, so a row of the strip is `PANEL_W` into the frame.
    let stride = usize::from(flipper_ui::PANEL_W);
    for y in 0..tall {
        for x in 0..pw {
            if let Some(px_v) = frame.get((py + y) * stride + px + x) {
                strip[y * pw + x] = *px_v;
            }
        }
    }
    Some(strip)
}

/// Paint a status strip along the edge that is the app's top.
///
/// The frame is the panel's, landscape; the strip is the app's, so for a turned app
/// every pixel moves. Written as one loop over the strip rather than three cases over
/// the frame: the strip is 13 by 144 and the arithmetic is the only difference.
#[cfg(all(feature = "device", feature = "slint", feature = "wayland"))]
fn paint_status(
    frame: &mut [flipper_ui::Gray8],
    strip: &[flipper_ui::Gray8],
    long: u16,
    turn: flipper_ui::Rotate,
) {
    use flipper_ui::theme::metric::STATUS_BAR_H;
    let (pw, ph) = (usize::from(flipper_ui::PANEL_W), usize::from(flipper_ui::PANEL_H));
    let tall = STATUS_BAR_H as usize;
    for y in 0..tall {
        for x in 0..usize::from(long) {
            let Some(&ink) = strip.get(y * usize::from(long) + x) else {
                continue;
            };
            let (fx, fy) = match turn {
                // Landscape: the strip is the top rows as it stands.
                flipper_ui::Rotate::None => (x, y),
                // The panel's left edge is the app's top, so the strip runs down it,
                // turned the way the device is held: its start is at the bottom of the
                // panel and its rows run outward. The obvious mapping puts it upside
                // down, which is how this was found.
                flipper_ui::Rotate::Left => (y, ph - 1 - x),
                // The other edge, mirrored: `turn_from_xrgb`'s right case puts the page's
                // top on the panel's right-hand column, so the strip runs down that column
                // and its rows go across. `pw - 1 - y` is the column and `x` the row, which
                // is the same piece of frame `Left` covers, reflected. The mapping this
                // replaces turned the strip a further 180 degrees.
                flipper_ui::Rotate::Right => (pw - 1 - y, x),
            };
            if fx < pw && fy < ph {
                frame[fy * pw + fx] = ink;
            }
        }
    }
}

/// An RGB565 frame (`w * h * 2` little-endian bytes) as an image Slint can draw.
#[cfg(feature = "slint")]
fn grey_image(bytes: &[u8], w: u16, h: u16) -> slint::Image {
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(u32::from(w), u32::from(h));
    for (px, &chunk) in buffer.make_mut_slice().iter_mut().zip(bytes.as_chunks::<2>().0) {
        let (r, g, b) = flipper_ui::Gray8(u16::from_le_bytes(chunk)).to_rgb8();
        *px = slint::Rgb8Pixel { r, g, b };
    }
    slint::Image::from_rgb8(buffer)
}

/// One card, with its picture converted once and kept.
#[cfg(feature = "slint")]
fn card_of(
    p: &flipper_ui::switcher::Placed,
    cache: &mut Vec<(flipper_ui::switcher::Snapshot, slint::Image)>,
) -> flipper_ui::ui::SwitchCard {
    use flipper_ui::theme::{PANEL_H, PANEL_W};

    let image = match p.snapshot.as_ref() {
        Some(grey) => {
            if let Some((_, image)) =
                cache.iter().find(|(held, _)| std::sync::Arc::ptr_eq(held, grey))
            {
                image.clone()
            } else {
                let image = grey_image(grey, PANEL_W, PANEL_H);
                if cache.len() >= 8 {
                    cache.remove(0);
                }
                cache.push((grey.clone(), image.clone()));
                image
            }
        }
        None => slint::Image::default(),
    };

    flipper_ui::ui::SwitchCard {
        name: p.name.as_str().into(),
        x: p.state.x as f32,
        y: p.state.y as f32,
        w: p.state.w as f32,
        h: p.state.h as f32,
        r_tl: p.state.r_tl as f32,
        r_tr: p.state.r_tr as f32,
        r_bl: p.state.r_bl as f32,
        r_br: p.state.r_br as f32,
        alpha: p.alpha,
        pos_clamped: p.pos_clamped,
        image,
        image_alpha: p.image_alpha,
        img_x: p.img_x as f32,
        img_y: p.img_y as f32,
        deep: p.deep,
        killing: p.killing,
    }
}

/// The width of a dialog's text.
#[cfg(feature = "slint")]
const DIALOG_TEXT_W: i32 =
    flipper_ui::theme::metric::MODAL_W - 2 * flipper_ui::theme::metric::PAD_LEFT;

/// The package names, wrapped to lines that fit the dialog.
///
/// Measured against the frame's inner width with the real advance table, because a
/// character count either overflows or wastes room: HaxrCorp is not fixed pitch.
/// At most three lines, so the dialog cannot grow past its frame; anything beyond
/// that is summarised.
#[cfg(feature = "slint")]
fn dialog_wrap(apt: &[String]) -> Vec<String> {
    use flipper_ui::font::TITLE;

    const MAX_LINES: usize = 3;
    let budget = DIALOG_TEXT_W as u16;
    let names: Vec<String> = apt.to_vec();

    let mut lines: Vec<String> = Vec::new();
    for name in &names {
        match lines.last_mut() {
            Some(last) if TITLE.text_width(&format!("{last} {name}")) <= budget => {
                last.push(' ');
                last.push_str(name);
            }
            _ => {
                if lines.len() == MAX_LINES {
                    let shown: usize = lines.iter().map(|l| l.split(' ').count()).sum();
                    let rest = names.len() - shown;
                    let last = lines.last_mut().expect("MAX_LINES > 0");
                    *last = format!("{} and {rest} more", last);
                    break;
                }
                lines.push(name.clone());
            }
        }
    }
    lines
}

/// One row of the app list.
///
/// Apps are grouped by the folders they sit in under `apps/`, so the list is a
/// browse rather than one long roll: a folder row is entered, an app row is started.
/// An app row carries its index into the full list, not into the visible rows, so a
/// question asked about it survives walking into another folder.
#[cfg(feature = "slint")]
enum AppRow {
    Folder(String, usize),
    App(usize),
}

/// The rows for one folder: the folders inside it first, then its own apps.
#[cfg(feature = "slint")]
fn app_rows(apps: &[flipper_ui::AppEntry], path: &[String]) -> Vec<AppRow> {
    let mut folders: Vec<(String, usize)> = Vec::new();
    let mut here = Vec::new();
    for (at, app) in apps.iter().enumerate() {
        if !app.provides.is_empty() || !app.group.starts_with(path) {
            continue;
        }
        match app.group.get(path.len()) {
            // Deeper: it belongs to a folder shown here, which is counted rather
            // than listed.
            Some(folder) => match folders.iter_mut().find(|(name, _)| name == folder) {
                Some((_, count)) => *count += 1,
                None => folders.push((folder.clone(), 1)),
            },
            None => here.push(AppRow::App(at)),
        }
    }
    folders.sort_by(|a, b| a.0.cmp(&b.0));
    let mut rows: Vec<AppRow> =
        folders.into_iter().map(|(name, count)| AppRow::Folder(name, count)).collect();
    rows.extend(here);
    rows
}

/// What each row reads as: a folder says how many apps are inside it.
#[cfg(feature = "slint")]
#[derive(Clone)]
struct AppLabel {
    label: String,
    /// The short word drawn right after the label, in the status tone: the runtime a
    /// script is run through. Empty for a bundle, which is run by nothing.
    tag: String,
    status: String,
    /// Subtle origin/package hint, shown in the list header only when another row in
    /// the same list shares `label`.
    origin: String,
    /// The app's own icon, a PNG kept beside its manifest, or a folder's. None for
    /// one without.
    icon: Option<std::path::PathBuf>,
    /// A folder, which without an icon of its own draws the list's folder icon.
    folder: bool,
}

/// A folder's own icon, which is a PNG called `icon.png` inside it.
///
/// The same shape a bundle's icon has, animated strip and all, so a folder says what
/// it is the way an app does rather than by a rule written in here about its name.
#[cfg(feature = "slint")]
fn folder_icon(path: &[String], name: &str) -> Option<std::path::PathBuf> {
    // A folder can be in either root, and so can its icon: the shipped Test Tools
    // carries one, and a folder of the user's own beside it carries its own. Asked
    // in the same order a duplicate app is resolved, so the later root answers first.
    flipper_ui::bundle::roots().iter().rev().find_map(|root| {
        let mut dir = root.clone();
        for step in path {
            dir.push(step);
        }
        let icon = dir.join(name).join("icon.png");
        icon.is_file().then_some(icon)
    })
}

#[cfg(feature = "slint")]
fn app_labels(apps: &[flipper_ui::AppEntry], rows: &[AppRow], path: &[String]) -> Vec<AppLabel> {
    rows.iter()
        .map(|row| match row {
            AppRow::Folder(name, count) => AppLabel {
                label: name.clone(),
                tag: String::new(),
                status: count.to_string(),
                origin: String::new(),
                icon: folder_icon(path, name),
                folder: true,
            },
            // An app that is run through something says so, in the dim tone the
            // status column already uses: a script is not the same kind of thing as a
            // program, and the row is where that belongs.
            AppRow::App(at) => AppLabel {
                label: apps.get(*at).map_or_else(String::new, |a| a.name.clone()),
                tag: String::new(),
                status: apps.get(*at).map_or_else(String::new, |a| a.tag().to_string()),
                origin: apps.get(*at).map_or_else(String::new, |a| a.origin_hint()),
                icon: apps.get(*at).and_then(|a| a.icon_path()),
                folder: false,
            },
        })
        .collect()
}

/// The decoded icons, by the file they came from and when it was written.
///
/// A list is applied again on every key, and decoding six PNGs each time is work that
/// answers the same question every time. The mtime is in the key so a redeployed
/// bundle brings its new icon rather than the one already held.
#[cfg(feature = "slint")]
fn icon_cached(path: &std::path::Path) -> Option<(slint::Image, i32)> {
    use std::cell::RefCell;
    use std::collections::HashMap;

    // Thread local rather than static: a Slint image is neither Send nor Sync, and
    // the list is only ever applied from the thread that draws it.
    thread_local! {
        static ICONS: RefCell<HashMap<(std::path::PathBuf, u128), (slint::Image, i32)>> =
            RefCell::new(HashMap::new());
    }
    let stamp = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key = (path.to_path_buf(), stamp);
    ICONS.with(|icons| {
        if let Some(found) = icons.borrow().get(&key) {
            return Some(found.clone());
        }
        let decoded = load_icon(path)?;
        icons.borrow_mut().insert(key, decoded.clone());
        Some(decoded)
    })
}

/// A row's icon from an app's PNG, the shape the menu's own icons have: 14px wide,
/// the alpha is the shape, and a strip of 14px frames animates while the row is
/// selected. Decoded here rather than by Slint, whose image decoders this build
/// leaves out; a 14px icon is nothing to decode on every visit to the list.
#[cfg(feature = "slint")]
fn load_icon(path: &std::path::Path) -> Option<(slint::Image, i32)> {
    let file = std::fs::File::open(path).ok()?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let pixels = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => pixels.to_vec(),
        png::ColorType::GrayscaleAlpha => {
            pixels.as_chunks::<2>().0.iter().flat_map(|&[g, a]| [g, g, g, a]).collect()
        }
        _ => return None,
    };
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        &rgba,
        info.width,
        info.height,
    );
    let frames = info.height.checked_div(info.width).map_or(1, |n| n.max(1));
    Some((slint::Image::from_rgba8(buffer), frames as i32))
}

/// Where the Apps list says you are: the folders walked into, and nothing at the top.
///
/// The same rule the menus follow. The main menu draws no trail because arriving
/// somewhere you chose from the only screen above it needs no explaining, and the
/// Apps list is that screen for its folders: empty at the top, a trail inside one.
#[cfg(feature = "slint")]
fn app_trail(path: &[String]) -> String {
    let parts: Vec<&str> = path.iter().map(String::as_str).collect();
    menus::fit_trail(&parts)
}

/// The manager's own name, which is also the trail over both of its screens.
#[cfg(feature = "slint")]
const MANAGER_TITLE: &str = "App Manager";

/// The trail over the manager's info page, under Settings -> Apps & Updates.
#[cfg(feature = "slint")]
fn manager_info_trail(app: &flipper_ui::AppEntry) -> String {
    menus::fit_trail(&[menus::SETTINGS.title, menus::SETTINGS_APPS.title, MANAGER_TITLE, &app.name])
}

/// The manager's list: every installed app, flat, whatever folder it sits in, with
/// the runtime tag beside it as the Apps list shows it so the two read alike.
#[cfg(feature = "slint")]
fn manager_labels(apps: &[flipper_ui::AppEntry]) -> Vec<AppLabel> {
    apps.iter()
        .map(|app| AppLabel {
            label: app.name.clone(),
            tag: String::new(),
            status: app.tag().to_string(),
            origin: app.origin_hint(),
            icon: app.icon_path(),
            folder: false,
        })
        .collect()
}

/// The Install tab's list: what the catalogue offers, with the size to be fetched
/// beside each, or the word for one that is already here.
///
/// The size is what the entry published rather than anything measured, since nothing
/// has been downloaded yet, and it is the number the confirmation will repeat.
#[cfg(feature = "slint")]
fn offer_labels(
    offers: &[flipper_ui::catalogue::Listing],
    roots: &[std::path::PathBuf],
) -> Vec<AppLabel> {
    offers
        .iter()
        .map(|offer| {
            let what = if offer.present(roots) {
                "installed".to_string()
            } else {
                flipper_ui::app::human_size(offer.size)
            };
            AppLabel {
                label: offer.name.clone(),
                // The runtime sits with the name, which is what it is about, rather
                // than with the size, which it is not. A bundle names none and gets
                // none, so only a script carries one.
                tag: offer.runtime.clone(),
                status: what,
                origin: String::new(),
                icon: offer.icon_file.clone(),
                folder: false,
            }
        })
        .collect()
}

/// One unselectable row standing in for a list: the catalogue being fetched, or the
/// reason there is nothing to show. A row rather than a caption because the list body
/// draws rows, and a person looking at the tab needs the sentence where the apps
/// would have been.
#[cfg(feature = "slint")]
fn offer_notice(say: &str) -> Vec<AppLabel> {
    vec![AppLabel {
        label: say.to_string(),
        tag: String::new(),
        status: String::new(),
        origin: String::new(),
        icon: None,
        folder: false,
    }]
}

/// Draw the manager's list body: the Install tab with what the catalogue offers, or
/// the View tab with every app. Run is offered only where there is something to run.
#[cfg(feature = "slint")]
fn apply_manager(
    screen: &flipper_ui::ui::Root,
    apps: &[flipper_ui::AppEntry],
    offers: &[AppLabel],
    // Whether the Install rows are apps or a notice standing in for them. A notice
    // occupies a row but is not a choice, and drawing the selection frame around it
    // would say it was one.
    pickable: bool,
    install: bool,
    selected: i32,
    scroll: i32,
) {
    let selected = if install && !pickable { -1 } else { selected };
    let rows = if install { offers.to_vec() } else { manager_labels(apps) };
    // The bar says what this list can do, which is not the same on both tabs.
    //
    // On View the right-hand pair are the two lists, Install being the one you are
    // not on. On Install there is nothing left to switch to, so the word changes
    // job: it moves to the last slot and becomes the action, the same one Ok does
    // on the selected row. Which list you are on is the trail's business, above.
    // The last slot only when there is a row to act on: a notice on Install is not
    // one, and neither is an empty list.
    let m5_store = if flipper_ui::m5::appstore_available() { "M5 Store" } else { "" };
    let any = if install { pickable && !offers.is_empty() } else { !apps.is_empty() };
    let buttons: Vec<String> = if install {
        ["Close", "", "", "Installed", if any { "Install" } else { "" }]
    } else {
        ["Close", "", m5_store, "Catalog", if any { "View" } else { "" }]
    }
    .iter()
    .map(|s| s.to_string())
    .collect();
    let tab = if install { "Catalog" } else { "Installed" };
    apply_app_list(
        screen,
        &rows,
        selected,
        &buttons,
        scroll,
        &[
            menus::SETTINGS.title.into(),
            menus::SETTINGS_APPS.title.into(),
            MANAGER_TITLE.into(),
            tab.into(),
        ],
    );
}

/// Where an app is, as the info page says it: the user's folder it sits in, or the
/// fact that the image put it there, which is the fact that decides whether it can go.
#[cfg(feature = "slint")]
fn manager_location(app: &flipper_ui::AppEntry) -> String {
    if app.shipped() {
        return "Part of the image".into();
    }
    if let Some(deb) = &app.deb_pkg {
        return if deb.name.is_empty() {
            "M5 Store".into()
        } else {
            format!("M5 Store ({})", deb.name)
        };
    }
    let mut at = String::from("Apps");
    for folder in &app.group {
        at.push('/');
        at.push_str(folder);
    }
    at
}

/// The info page: what the app is, where it is, and what it occupies, the total first
/// and the parts under it in the dim tone. Parts that are zero are not rows.
#[cfg(feature = "slint")]
fn manager_info_rows(app: &flipper_ui::AppEntry) -> Vec<flipper_ui::ui::DetailRow> {
    use flipper_ui::app::human_size;
    let fp = app.footprint();
    let pair = |label: &str, value: String, dim: bool| flipper_ui::ui::DetailRow {
        kind: 0,
        label: label.into(),
        value: value.as_str().into(),
        percent: 0,
        dim,
    };
    let kind = if app.fbdev.is_some() && !flipper_ui::bundle::shipped(&app.bundle) {
        "M5 App".to_string()
    } else if app.runtime.is_empty() {
        "AppImage".to_string()
    } else {
        format!("{} script", app.runtime)
    };
    let mut rows = vec![
        pair("Type", kind, false),
        pair("Location", manager_location(app), false),
        flipper_ui::ui::DetailRow {
            kind: 1,
            label: "".into(),
            value: "".into(),
            percent: 0,
            dim: false,
        },
        pair("Size", human_size(fp.total()), false),
        pair("App", human_size(fp.file), true),
    ];
    if fp.data > 0 {
        rows.push(pair("Data", human_size(fp.data), true));
    }
    if fp.cache > 0 {
        rows.push(pair("Cache", human_size(fp.cache), true));
    }
    rows
}

/// Subtle origin/package hint for `selected`, returned ONLY when two or more app rows
/// in `rows` share the exact same display `label`.
#[cfg(feature = "slint")]
fn duplicate_title_subtitle(rows: &[AppLabel], selected: i32, trail: &str) -> String {
    let Some(focused) = usize::try_from(selected).ok().and_then(|i| rows.get(i)) else {
        return String::new();
    };
    if focused.folder || focused.origin.is_empty() {
        return String::new();
    }
    let dup = rows.iter().filter(|r| !r.folder && r.label == focused.label).count() > 1;
    if !dup {
        return String::new();
    }
    let room = i32::from(flipper_ui::PANEL_W)
        - 2 * flipper_ui::theme::metric::MARGIN_H
        - if trail.is_empty() { 0 } else { flipper_ui::font::tw(trail) + 8 };
    if room <= 24 {
        return String::new();
    }
    if flipper_ui::font::tw(&focused.origin) <= room {
        return focused.origin.clone();
    }
    let mut chars: Vec<char> = focused.origin.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let cand = format!("{}..", chars.iter().collect::<String>());
        if flipper_ui::font::tw(&cand) <= room {
            return cand;
        }
    }
    String::new()
}

/// Show the list of apps on the shared list body.
#[cfg(feature = "slint")]
fn apply_app_list(
    screen: &flipper_ui::ui::Root,
    rows: &[AppLabel],
    selected: i32,
    buttons: &[String],
    // First visible row: the list owns every row, so it scrolls here.
    scroll: i32,
    // The folders walked into, for the trail above the list.
    path: &[String],
) {
    let scrolls = rows.len() > flipper_ui::theme::count::LIST_VISIBLE_ROWS as usize;
    let items: Vec<flipper_ui::ui::ListItem> = rows
        .iter()
        .map(|row| {
            let (picture, frames) =
                row.icon.as_deref().and_then(icon_cached).unwrap_or((Default::default(), 1));
            let icon = row.folder || picture.size().width > 0;
            let label =
                flipper_ui::layout::menu_label(&row.label, &row.tag, &row.status, icon, scrolls);
            flipper_ui::ui::ListItem {
                label: label.as_str().into(),
                tag: row.tag.as_str().into(),
                status: row.status.as_str().into(),
                // The category's own icon, which an icon.png of the folder's replaces
                icon: if row.folder { menus::folder_glyph(&row.label) } else { 0 },
                picture,
                frames,
                chevrons: 0,
                value: Default::default(),
                at_start: false,
                at_end: false,
                // The runtime is a label about the app, not a value of it.
                dim: true,
                off: false,
                bar: false,
                bar_fill: 0.0,
                bar_text_x: 0.0,
                drill: false,
            }
        })
        .collect();
    let trail = app_trail(path);
    let subtitle = duplicate_title_subtitle(rows, selected, &trail);
    screen.set_app_breadcrumb(trail.as_str().into());
    screen.set_app_subtitle(subtitle.as_str().into());
    screen.set_app_total(items.len() as i32);
    screen.set_app_bar_total(items.len() as i32);
    screen.set_app_bar_offset(scroll);
    screen.set_app_scroll(scroll);
    screen.set_app_selected(selected);
    screen.set_app_items(slint::ModelRc::new(slint::VecModel::from(items)));
    screen.set_app_buttons(slint::ModelRc::new(slint::VecModel::from(
        buttons.iter().map(|h| slint::SharedString::from(h.as_str())).collect::<Vec<_>>(),
    )));
}

#[cfg(feature = "slint")]
fn idle_address_lines(
    screen: &flipper_ui::ui::Root,
    idle: &flipper_ui::status::Idle,
) -> Vec<flipper_ui::status::IdleLine> {
    let primary_v4 = idle.links.iter().find_map(|l| l.v4.first().map(String::as_str));
    let mut links = idle.links.clone();
    links.extend(flipper_ui::desktop::idle_extra_links(primary_v4));
    // The HDMI companion already shows the desktop's output.
    if screen.get_hdmi().shown {
        links.retain(|l| l.name != "DESKTOP");
    }
    flipper_ui::status::idle_lines(&links)
}

/// Copy the idle screen's own fields across, with the address list scrolled to
/// `scroll` lines, and return where it ended up once clamped.
#[cfg(feature = "slint")]
fn apply_idle(
    screen: &flipper_ui::ui::Root,
    idle: &flipper_ui::status::Idle,
    scroll: usize,
) -> usize {
    let (power_unit, temp_unit) = if cz::render_demo::on() {
        (flipper_ui::status::PowerUnit::Watts, flipper_ui::status::TempUnit::Celsius)
    } else {
        (flipper_ui::status::power_unit(), flipper_ui::status::temp_unit())
    };
    apply_idle_with_units(screen, idle, scroll, power_unit, temp_unit)
}

#[cfg(feature = "slint")]
fn apply_idle_with_units(
    screen: &flipper_ui::ui::Root,
    idle: &flipper_ui::status::Idle,
    scroll: usize,
    power_unit: flipper_ui::status::PowerUnit,
    temp_unit: flipper_ui::status::TempUnit,
) -> usize {
    const UNKNOWN: i32 = -32768;
    screen.set_battery_temp(idle.battery_temp.map_or(UNKNOWN, |t| temp_unit.tenths(t)));
    screen.set_cpu_temp(idle.cpu_temp.map_or(UNKNOWN, |t| temp_unit.tenths(t)));
    screen.set_temp_unit(temp_unit.label().into());
    screen.set_power_text(idle.power_text(power_unit).as_str().into());
    let posture = flipper_ui::leds::cz::posture();
    let host_label = if posture == flipper_ui::leds::cz::Posture::Off {
        idle.hostname.clone()
    } else {
        format!("{} [{}]", idle.hostname, posture.label().to_uppercase())
    };
    screen.set_hostname(host_label.as_str().into());
    screen.set_profile(idle.profile.as_str().into());
    screen.set_has_profile(false);
    // Clamped here as well as on a key: a cable coming out shortens the list, and a
    // window left past the end drew every line invisible and an empty screen.
    let lines = idle_address_lines(screen, idle);
    let scroll =
        scroll.min(flipper_ui::status::idle_scroll_max(&lines, screen.get_links_h() as i32));
    screen.set_link_offset(lines.get(scroll).map_or(0.0, |l| l.y as f32));
    screen.set_links(slint::ModelRc::new(slint::VecModel::from(
        lines
            .iter()
            .map(|l| flipper_ui::ui::IdleLine {
                name: l.name.as_str().into(),
                label: l.label.into(),
                value: l.value.as_str().into(),
                y: l.y as f32,
            })
            .collect::<Vec<_>>(),
    )));
    scroll
}

/// What the Wi-Fi modal shows this frame besides its rows.
#[cfg(feature = "slint")]
struct WifiModalState<'a> {
    /// The spinner's frame.
    spin: i32,
    /// A message over the modal, or empty.
    toast: &'a str,
    /// A connection change needs the modal spinner.
    busy: bool,
    /// The row flashing under a press, or -1.
    pressed: i32,
}

/// Hand the Wi-Fi page, and whichever modal is over it, to the window.
///
/// Every modal is sized around its own content, so this is where the measuring
/// happens: how many rows fit, how wide the longest name is, how tall the settings
/// came out. The Slint side is given coordinates.
#[cfg(feature = "slint")]
fn apply_wifi(
    screen: &flipper_ui::ui::Root,
    net: &flipper_ui::net::Net,
    selected: i32,
    modal: &wifi::Modal,
    live: Option<&wifi::Live>,
    state: WifiModalState<'_>,
) {
    use flipper_ui::theme::metric as m;
    let WifiModalState { spin, toast, busy, pressed } = state;

    let page = wifi::page_rows(net);
    screen.set_wifi_rows(wifi::row_model(&page));
    let selected = selected.clamp(0, page.len() as i32 - 1);
    screen.set_wifi_selected(selected);
    // The radio row is always present, even with Wi-Fi off.
    let action = match page[selected as usize].act {
        _ if busy && matches!(modal, wifi::Modal::None) => "",
        wifi::Act::Radio => "Toggle",
        wifi::Act::Connected | wifi::Act::Visible | wifi::Act::Saved => "Open",
        wifi::Act::ScanQr => "Scan",
        wifi::Act::Hidden => "Join",
        wifi::Act::Divider => "",
    };
    screen.set_wifi_buttons(match modal {
        wifi::Modal::ScanQr(scan) => cz::qr_scanner::scan_buttons(
            scan.scanner.as_ref(),
            scan.timed_out || scan.error.is_some(),
        ),
        wifi::Modal::ShareQr(_) => menus::labels(&cz::soft_keys::QR_BACK),
        _ => menus::labels(&["Back", "", "", "", action]),
    });
    screen.set_wifi_modal_spin_frame(spin);
    screen.set_wifi_modal_toast(toast.into());
    screen.set_wifi_modal_busy(busy);
    let editor = match modal {
        wifi::Modal::Details(d) => d.editor.as_deref(),
        _ => None,
    };
    let (remaining, keep) = editor.and_then(|e| e.trial().confirmation()).unwrap_or_default();
    screen.set_wifi_ip_editing(editor.is_some());
    screen.set_wifi_ip_remaining(remaining);
    screen.set_wifi_ip_keep(keep);
    screen.set_wifi_modal_pressed(pressed);
    // Only the visible list carries a signal column and only the saved list drills
    // in, so both are off unless the modal that wants them is the one open.
    screen.set_wifi_modal_signal(false);
    screen.set_wifi_modal_chevron(false);
    screen.set_wifi_modal_loading(false);
    screen.set_wifi_modal_placeholder(Default::default());
    screen.set_wifi_modal_placeholder_centred(false);

    let place = |l: &wifi::Layout| {
        screen.set_wifi_modal_x(l.frame_x as f32);
        screen.set_wifi_modal_w(l.frame_w as f32);
        screen.set_wifi_modal_y(l.frame_y as f32);
        screen.set_wifi_modal_h(l.frame_h as f32);
        screen.set_wifi_modal_inner_top(l.inner_top as f32);
        screen.set_wifi_modal_inner_h(l.inner_h as f32);
    };

    match modal {
        wifi::Modal::None => screen.set_wifi_overlay(0),

        wifi::Modal::Visible(list) => {
            let scan = live.map(|l| l.scan.get()).unwrap_or_default();
            let count = scan.networks.len() as i32;
            let layout = wifi::list_layout(scan.ready, count);
            let needs_scroll = count > layout.visible;
            // The last row of the viewport, which is the one that gets no rule
            // under it.
            let last = list.scroll + layout.visible - 1;
            screen.set_wifi_net_rows(wifi::net_model(&wifi::visible_rows(
                &scan.networks,
                layout.row_w(needs_scroll),
                last,
            )));
            let tab = match (scan.cached, flipper_ui::leds::cz::passive_enabled()) {
                (false, _) => wifi::VISIBLE_TAB,
                (true, false) => wifi::STEALTH_TAB,
                (true, true) => wifi::PASSIVE_TAB,
            };
            screen.set_wifi_modal_tab(tab.into());
            screen.set_wifi_modal_signal(true);
            // Waiting for the sweep, which is not the same as its having come back
            // with nothing: the spinner says one and the placeholder the other.
            screen.set_wifi_modal_loading(!scan.ready);
            if scan.ready && count == 0 {
                screen.set_wifi_modal_placeholder("No networks".into());
                screen.set_wifi_modal_placeholder_centred(true);
            }
            screen.set_wifi_modal_selected(list.selected.clamp(0, (count - 1).max(0)));
            screen.set_wifi_modal_offset((list.scroll * m::WIFI_ROW_PITCH) as f32);
            screen.set_wifi_modal_bar_total(count);
            screen.set_wifi_modal_bar_visible(layout.visible);
            screen.set_wifi_modal_bar_offset(list.scroll);
            place(&layout);
            screen.set_wifi_overlay(1);
        }

        wifi::Modal::Saved(list) => {
            let saved = live.and_then(|l| l.saved.get());
            let names = wifi::saved_names(saved.as_deref().unwrap_or_default());
            let count = names.len() as i32;
            let layout = wifi::list_layout(true, count);
            screen.set_wifi_net_rows(wifi::net_model(&wifi::saved_rows(
                &names,
                layout.row_w(count > layout.visible),
                list.scroll + layout.visible - 1,
            )));
            screen.set_wifi_modal_tab(wifi::SAVED_TAB.into());
            screen.set_wifi_modal_chevron(true);
            screen.set_wifi_modal_placeholder(match &saved {
                // Nobody has looked yet, which reads differently from having looked
                // and found none.
                None => "Loading..".into(),
                Some(_) if count == 0 => "No saved networks".into(),
                Some(_) => Default::default(),
            });
            screen.set_wifi_modal_placeholder_centred(saved.is_some());
            screen.set_wifi_modal_selected(list.selected.clamp(0, (count - 1).max(0)));
            screen.set_wifi_modal_offset((list.scroll * m::WIFI_ROW_PITCH) as f32);
            screen.set_wifi_modal_bar_total(count);
            screen.set_wifi_modal_bar_visible(layout.visible);
            screen.set_wifi_modal_bar_offset(list.scroll);
            place(&layout);
            screen.set_wifi_overlay(1);
        }

        wifi::Modal::Details(d) => {
            let (mut view, title, selected, scroll) = match &d.editor {
                Some(ed) => (ed.view(), ed.title(), ed.selected(), 0),
                None => (d.view(), d.title.as_str(), d.selected, d.scroll),
            };
            let layout = wifi::detail_layout(view.content_h);
            let needs_scroll = view.content_h > layout.inner_h;
            wifi::fit_password(&mut view.rows, layout.row_w(needs_scroll));
            wifi::update_detail_rows(screen, &view.rows);
            screen.set_wifi_modal_tab(title.into());
            screen.set_wifi_modal_selected(selected.clamp(0, view.rows.len() as i32 - 1));
            let scroll = scroll.min((view.content_h - layout.inner_h).max(0));
            screen.set_wifi_modal_offset(scroll as f32);
            screen.set_wifi_modal_bar_total(view.content_h);
            screen.set_wifi_modal_bar_visible(layout.inner_h);
            screen.set_wifi_modal_bar_offset(scroll);
            place(&layout);
            screen.set_wifi_overlay(2);
        }

        wifi::Modal::ScanQr(scan) => {
            let layout = flipper_ui::wifi::qr_layout();
            let col_w = layout.frame_w - m::WIFI_QR_TEXT_X - 8;
            screen.set_wifi_modal_tab(wifi::SCAN_QR_TAB.into());
            screen.set_wifi_qr_image(scan.frame.clone().unwrap_or_default());
            screen.set_wifi_qr_reticle(scan.scanner.is_some());
            screen.set_wifi_qr_countdown(cz::qr_scanner::countdown(scan.scanner.as_ref()));
            let (title, lines): (String, Vec<slint::SharedString>) =
                if let Some(ssid) = &scan.joining_ssid {
                    (flipper_ui::font::fit(ssid, col_w), vec!["Joining network...".into()])
                } else if scan.timed_out {
                    ("No QR code found".into(), vec!["Hold steady and retry.".into()])
                } else if let Some(err) = &scan.error {
                    (
                        "Scanner unavailable".into(),
                        vec![wifi::one_line(err, col_w).into(), "Close Camera and retry.".into()],
                    )
                } else {
                    ("Scan to join".into(), vec!["Fit the whole code in view.".into()])
                };
            screen.set_wifi_qr_title(title.into());
            screen.set_wifi_qr_lines(slint::ModelRc::new(slint::VecModel::from(lines)));
            place(&layout);
            screen.set_wifi_overlay(3);
        }

        wifi::Modal::ShareQr(share) => {
            let layout = wifi::qr_layout();
            let col_w = layout.frame_w - m::WIFI_QR_SHARE_X - 8;
            screen.set_wifi_modal_tab(wifi::SHARE_QR_TAB.into());
            screen.set_wifi_qr_image(share.image.clone());
            screen.set_wifi_qr_reticle(false);
            screen.set_wifi_qr_countdown(Default::default());
            screen.set_wifi_qr_title(flipper_ui::font::fit(&share.ssid, col_w).into());
            let sec = if share.open_net { "Security: Open" } else { "Security: WPA/2/3" };
            let vis = if share.hidden { "Hidden SSID: Yes" } else { "Scan with phone" };
            let hint = if share.hidden { "Scan to auto-join" } else { "or CardputerZero" };
            screen.set_wifi_qr_lines(menus::labels(&[sec, vis, hint]));
            place(&layout);
            screen.set_wifi_overlay(3);
        }
    }
}

#[cfg(feature = "slint")]
fn apply_status(screen: &flipper_ui::ui::Root, s: flipper_ui::Status) {
    use flipper_ui::Ethernet;
    use slint::ComponentHandle;
    let _ = screen.as_weak();
    screen.set_battery(s.battery);
    screen.set_charging(s.charging);
    screen.set_wifi_connected(s.wifi_connected);
    screen.set_wifi_quality(s.wifi_quality);
    screen.set_ethernet(match s.ethernet {
        Ethernet::Down => 0,
        Ethernet::Real => 1,
        Ethernet::Usb => 2,
    });
    screen.set_modem_available(s.modem_available);
    screen.set_access_tech(s.access_tech.into());
    screen.set_modem_quality(s.modem_quality);
    let bar = screen.global::<flipper_ui::ui::PanelStatus>();
    bar.set_tunnel_badge(s.tunnel_badge.into());
    bar.set_tunnel_tone(i32::from(s.tunnel_tone));
    bar.set_clock(s.clock_text().into());
}

#[cfg(feature = "slint")]
fn png(
    path: &str,
    press: Option<i32>,
    which: Option<String>,
    select: Option<i32>,
    modal: bool,
) -> std::io::Result<()> {
    use std::time::Duration;

    use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
    use flipper_ui::ui::Screen;
    use flipper_ui::{PANEL_H, PANEL_W};
    use slint::ComponentHandle;

    let window = FlipperSlintPlatform::install();
    // Root defaults to the idle screen, which is what a headless render shows.
    let screen = menus::build();
    screen.show().expect("show");
    // `--demo`: made-up values in place of this device's, for screenshots.
    let made_up = std::env::args().any(|a| a == "--demo");
    if made_up {
        cz::render_demo::enable();
        apply_status(&screen, cz::render_demo::status());
        apply_idle(&screen, &cz::render_demo::idle(), 0);
    } else {
        let mut status = flipper_ui::StatusSource::new(Duration::from_millis(0));
        if let Some(now) = status.poll() {
            apply_status(&screen, now);
        }
        apply_idle(&screen, &flipper_ui::status::Idle::read_all(), 0);
    }
    if let Some(slot) = press {
        screen.set_idle_pressed_slot(slot);
    }

    // Any menu level can be rendered on its own, which is the only way to check a
    // submenu's geometry without a device in front of you.
    if let Some(name) = which.as_deref() {
        let net = if made_up {
            cz::render_demo::net()
        } else {
            flipper_ui::net::NetSource::spawn().get()
        };
        // The Network menu's 5G Modem entries come from ModemManager, which the
        // watcher reads on a thread of its own: give it its first reading.
        if matches!(name, "network" | "network-drop" | "network-links") {
            let until = std::time::Instant::now() + Duration::from_secs(3);
            let _ = flipper_ui::mm::modems();
            while flipper_ui::mm::generation() == 0 && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let menu = match name {
            "kali" => &menus::KALI,
            "kali-recon" => &menus::KALI_RECON,
            "kali-packets" => &menus::KALI_PACKETS,
            "kali-wireless" => &menus::KALI_WIRELESS,
            "kali-usb" => &menus::KALI_USB_HW,
            "kali-cli" => &menus::KALI_CLI,
            "kali-caps" => &menus::KALI_CAPS,
            "desktop" => &menus::DESKTOP,
            "vnc-password" => &menus::VNC_PASSWORD,
            "hardware" | "hw" => &menus::HARDWARE,
            "network" | "network-drop" => &menus::NETWORK,
            "network-links" => &menus::NETWORK_LINKS,
            "net-sharing" => &menus::NET_SHARING,
            "browser" => &menus::BROWSER,
            "editors" => &menus::EDITORS,
            "web-kvm" | "kvm-pin" | "kvm-pin-edit" | "kvm-https" => &menus::WEB_KVM,
            "tunnel" | "tunnel-vpn" | "tunnel-qr" | "tunnel-drop" => &menus::TUNNEL_VPN,
            "packages" => &menus::PACKAGES,
            "settings" => &menus::SETTINGS,
            "settings-display" => &menus::SETTINGS_DISPLAY,
            "date-time" | "time-zone" | "time-city" | "time-edit" => &menus::DATE_TIME,
            "settings-input" => &menus::SETTINGS_INPUT,
            "settings-apps" => &menus::SETTINGS_APPS,
            "settings-info" => &menus::SETTINGS_INFO,
            "settings-power" | "power-drop" => &menus::SETTINGS_POWER,
            "security" => &menus::SECURITY,
            "security-lock" | "security-drop" => &menus::SECURITY_LOCK,
            "security-access" | "security-access-drop" => &menus::SECURITY_ACCESS,
            "security-ports" => &menus::SECURITY_PORTS,
            "security-vault" => &menus::SECURITY_VAULT,
            "security-harden" => &menus::SECURITY_HARDEN,
            "idle" => {
                cz::idle_badges::refresh(&screen);
                screen.set_screen(Screen::Idle);
                &menus::MAIN
            }
            "idle-hdmi" => {
                cz::idle_badges::refresh(&screen);
                if made_up {
                    screen.set_hdmi(cz::render_demo::hdmi());
                    apply_idle(&screen, &cz::render_demo::idle(), 0);
                } else {
                    screen.set_hdmi(cz::desktop_hud::hdmi_info(
                        &flipper_ui::desktop::probe_live(),
                        flipper_ui::leds::cz::posture(),
                    ));
                    apply_idle(&screen, &flipper_ui::status::Idle::read_all(), 0);
                }
                screen.set_screen(Screen::Idle);
                &menus::MAIN
            }
            _ => &menus::MAIN,
        };
        if !matches!(name, "idle" | "idle-hdmi") {
            menus::apply_menu(&screen, menu, &net);
            let at = select.unwrap_or(0);
            // Scrolled as the run loop scrolls, so a row below the fold is in view, with
            // that row's soft keys.
            let visible = flipper_ui::theme::count::LIST_VISIBLE_ROWS;
            screen.set_selected(at);
            screen.set_scroll((at - visible + 1).max(0));
            screen.set_menu_buttons(menus::labels(&menus::menu_buttons(menu, at)));
            screen.set_screen(Screen::Menu);
            // The selected row's dropdown, open.
            if matches!(
                name,
                "security-drop"
                    | "security-access-drop"
                    | "tunnel-drop"
                    | "power-drop"
                    | "network-drop"
                    | "time-zone"
                    | "time-city"
            ) {
                let row = &menus::rows(menu)[at.max(0) as usize];
                if let Some(choice) = menus::dropdown_of(&row.act) {
                    let mut open = cz::dropdown::Open::new(choice, at as usize);
                    if name == "time-city" {
                        open = cz::dropdown::Open::new(cz::dropdown::Choice::City(2), at as usize);
                    }
                    cz::dropdown::show(&screen, open.as_ref());
                }
            }
            if name == "tunnel-qr" {
                let demo_qr = cz::tunnel::demo_qr_session();
                cz::qr_scanner::QrScanSession::apply(&screen, Some(&demo_qr));
            }
        }
    }
    // The app manager, over whatever the Apps folders hold: `manager` is the View
    // tab with `--select` on a row, `manager-info` that row's info page, and
    // `manager-install` the Install tab against whatever `FLIPCTL_APPS_URL` names.
    //
    // The catalogue is fetched here and waited for, which the render loop may never
    // do: this render is one frame and then the process ends, so there is nothing to
    // keep responsive and no thread worth starting.
    if let Some(name) =
        which.as_deref().filter(|n| matches!(*n, "manager" | "manager-info" | "manager-install"))
    {
        let apps = flipper_ui::bundle::discover_all(&flipper_ui::bundle::roots());
        let at = select.unwrap_or(0).max(0) as usize;
        if name == "manager-install" {
            let (offers, pickable) = match flipper_ui::catalogue::fetch_index() {
                Ok(offers) => (offer_labels(&offers, &flipper_ui::bundle::roots()), true),
                Err(e) => (offer_notice(&e.short()), false),
            };
            // Scrolled far enough to show the selected row, so a list longer than the
            // screen can be checked past its first page.
            let visible = flipper_ui::theme::count::LIST_VISIBLE_ROWS as usize;
            let scroll = (at + 1).saturating_sub(visible);
            apply_manager(&screen, &apps, &offers, pickable, true, at as i32, scroll as i32);
            screen.set_screen(Screen::Manager);
        } else if name == "manager-info" {
            if let Some(app) = apps.get(at) {
                let rows = manager_info_rows(app);
                screen.set_detail_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
                let remove = if app.shipped() { "" } else { "Uninstall" };
                screen.set_detail_buttons(menus::labels(&["Back", "", "", "Run", remove]));
                screen.set_breadcrumb(manager_info_trail(app).as_str().into());
                screen.set_screen(Screen::ManagerInfo);
            }
        } else {
            apply_manager(&screen, &apps, &[], false, false, at as i32, 0);
            screen.set_screen(Screen::Manager);
        }
    }
    if let Some(name) = which.as_deref().filter(|n| n.starts_with("desktop-input")) {
        let mut snap = flipper_ui::desktop::probe_live();
        snap.active = true;
        snap.cpu_pct = 28;
        if made_up {
            snap.workspace = 1;
            snap.cpu_temp_c = Some(41);
            snap.ram_used_mb = 191;
            snap.ram_total_mb = 414;
            snap.ram_pct = 46;
            snap.primary_ip = "192.168.42.13".into();
        }
        if name == "desktop-input-wins" || name == "desktop-input-pad" {
            snap.window_count = 2;
            snap.occupied_mask = 0b00011;
            snap.focused_title = "kali@cardputerzero: ~".into();
        }
        let pad = name == "desktop-input-pad";
        let mods =
            if name == "desktop-input-wins" { (true, false, false) } else { (false, false, false) };
        let rows = desktop_input_hud_rows(&snap, pad, false, mods);
        screen.set_breadcrumb("".into());
        screen.set_detail_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
        screen.set_detail_buttons(menus::labels(&["", "", "", "", ""]));
        screen.set_detail_offset(0);
        screen.set_screen(Screen::Detail);
    }

    // Any detail screen can be rendered on its own, with whatever the host it
    // runs on actually reports.
    if let Some(name) = which.as_deref() {
        let want = match name {
            "system" => Some(menus::Detail::System),
            "about" => Some(menus::Detail::About),
            "desktop-info" => Some(menus::Detail::Desktop),
            "revisions" => Some(menus::Detail::Revisions),
            "ethernet" => Some(menus::Detail::Ethernet),
            "routing" => Some(menus::Detail::Routing),
            "sharing" | "sharing-qr" => Some(menus::Detail::Sharing),
            "session" => Some(menus::Detail::Session),
            "qr-ferry" | "qr-ferry-export" => Some(menus::Detail::QrFerry),
            "disk" => Some(menus::Detail::Disk),
            "battery" => Some(menus::Detail::Battery),
            "modem" | "modem-device" | "modem-sim" | "modem-signal" | "modem-network"
            | "modem-config" => Some(menus::Detail::Modem),
            "update" | "update-run1" | "update-run2" | "update-run3" | "update-run4"
            | "update-run5" | "update-done" => Some(menus::Detail::Update),
            _ => None,
        };
        if let Some(want) = want {
            let mut open = if name == "qr-ferry-export" {
                detail::Live::QrFerry(Box::new(cz::qr_ferry::QrFerryScreen::open_demo_export()))
            } else {
                detail::Live::open(want)
            };
            // The 5G Modem app's pages by name, and its main page's cursor by --select.
            if let detail::Live::Modem(m) = &mut open {
                use flipper_ui::modem::Page;
                m.page = match name {
                    "modem-device" => Page::Device,
                    "modem-sim" => Page::Sim,
                    "modem-signal" => Page::Signal,
                    "modem-network" => Page::Network,
                    "modem-config" => Page::Config,
                    _ => Page::Main,
                };
                if m.page == Page::Main {
                    m.selected = select.unwrap_or(0).max(0) as usize;
                }
            }
            // The pollers are threads; give the first fetch a moment to land. The
            // modem's: its focus asks ModemManager for the SIM, the bearer and the
            // cells, and the speed needs two readings a second apart.
            std::thread::sleep(Duration::from_millis(1200));
            if let detail::Live::Modem(m) = &open {
                m.take_dirty();
                std::thread::sleep(Duration::from_millis(1100));
                m.take_dirty();
            }
            // Ethernet draws cards on its own screen rather than rows.
            if let detail::Live::Ethernet(w) = &open {
                screen.set_eth_links(slint::ModelRc::new(slint::VecModel::from(
                    detail::eth_links(&w.get()),
                )));
                screen.set_eth_selected(select.unwrap_or(0));
                screen.set_breadcrumb("> Network > Ethernet".into());
                screen.set_screen(Screen::Ethernet);
            }
            let loading = |open: &detail::Live| match open {
                detail::Live::Update(p) => p.loading(),
                _ => false,
            };
            let until = std::time::Instant::now() + Duration::from_secs(30);
            while loading(&open) && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
                open.take_dirty();
            }
            if let detail::Live::Update(p) = &open {
                if name != "update" {
                    p.sample_run(name);
                    screen.set_detail_spin(2);
                }
            }
            let rows = open.rows();
            if name == "qr-ferry-export" {
                screen.set_detail_qr(open.qr().unwrap_or_default());
                screen.set_detail_buttons(menus::labels(&["", "", "", "", ""]));
            } else if name.ends_with("-qr") {
                screen.set_detail_qr(open.qr().unwrap_or_default());
                screen.set_detail_buttons(menus::labels(&cz::soft_keys::QR_BACK));
            } else {
                screen.set_detail_buttons(menus::labels(&open.buttons(select.unwrap_or(0))));
            }
            screen.set_detail_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
            screen.set_detail_selected(open.selected_row());
            screen.set_detail_asides(open.asides());
            screen.set_detail_offset(select.unwrap_or(0));
            let (at_start, at_end) = open.chevron_ends();
            screen.set_detail_at_start(at_start);
            screen.set_detail_at_end(at_end);
            let parent = match want {
                menus::Detail::Routing | menus::Detail::Ethernet | menus::Detail::Modem => {
                    "Network > Links & Radios"
                }
                menus::Detail::Sharing => "Network > Net Sharing",
                menus::Detail::Session | menus::Detail::QrFerry => "Kali Arsenal > CLI Toolsets",
                menus::Detail::Desktop => "Kali Desktop",
                menus::Detail::Update => "Settings > Apps & Updates",
                menus::Detail::System
                | menus::Detail::Revisions
                | menus::Detail::Battery
                | menus::Detail::Disk
                | menus::Detail::About => "Settings > System",
            };
            let leaf = match want {
                menus::Detail::Revisions => {
                    format!("{} > {}", menus::Detail::System.title(), want.title())
                }
                _ => want.title().to_string(),
            };
            let leaf = match &open {
                detail::Live::Modem(m) if m.page != flipper_ui::modem::Page::Main => {
                    format!("{leaf} > {}", m.page.title())
                }
                _ => leaf,
            };
            let trail = menus::fit_trail(&[parent, &leaf]);
            if let Some(m) = open.modem_main() {
                detail::apply_modem(&screen, m);
                screen.set_breadcrumb(trail.as_str().into());
                screen.set_screen(Screen::Modem);
            } else if !matches!(open, detail::Live::Ethernet(_)) {
                screen.set_breadcrumb(trail.as_str().into());
                screen.set_screen(Screen::Detail);
            }
        }
    }
    // Sample states use the same validation, masking and fitting as the panel.
    if let Some(name) = which
        .as_deref()
        .filter(|n| n.starts_with("passphrase") || matches!(*n, "kvm-pin-edit" | "time-edit"))
    {
        use cz::prompt::{Kind, Reveal};
        let (kind, title, value) = match name {
            "kvm-pin-edit" => (Kind::Pin, cz::kvm_pin::TITLE, "004219".to_string()),
            "time-edit" => {
                (Kind::DateTime(cz::datetime::Edit::demo()), cz::datetime::TITLE, String::new())
            }
            "passphrase-new" => (
                Kind::Password { hidden: false, retry: None },
                "Password for Studio",
                String::new(),
            ),
            "passphrase-long" => (
                Kind::Password { hidden: false, retry: None },
                "Password for Studio",
                "x".repeat(63),
            ),
            _ => (
                Kind::Password {
                    hidden: false,
                    retry: Some("Wrong password. Check it and try again."),
                },
                "Password for Studio",
                "Sample-key14".into(),
            ),
        };
        let input = flipper_ui::keyboard::TextInput::draft(title, &value);
        kind.apply(&screen, &input, Reveal::Masked, true);
        screen.set_screen(Screen::TextInput);
    }
    // The password prompt of a sealed lock: `unlock`, `unlock-wrong`, `unlock-wait`,
    // `lock-confirm` for turning the password lock on, and `password-current`,
    // `password-new`, `password-short` and `password-again` for changing it.
    if let Some(name) = which.as_deref().filter(|n| n.starts_with("unlock") || *n == "lock-confirm")
    {
        use cz::prompt::{Kind, Purpose, Reveal};
        let confirm = name == "lock-confirm";
        let kind = Kind::Unlock {
            purpose: if confirm { Purpose::Confirm } else { Purpose::Unlock },
            retry: name == "unlock-wrong",
            wait: if name == "unlock-wait" { 60 } else { 0 },
            checking: name == "unlock-checking",
        };
        let title = if confirm { "Password lock" } else { "Device locked" };
        // A wrong answer stays in the field, so every state but the first has text.
        let value = "kalikali";
        let input = flipper_ui::keyboard::TextInput::draft(title, value);
        kind.apply(&screen, &input, Reveal::Masked, true);
        screen.set_screen(Screen::TextInput);
    }
    if which.as_deref() == Some("wifi-share") {
        screen.set_screen(Screen::Wifi);
        apply_wifi(
            &screen,
            &flipper_ui::net::Net { wifi_enabled: true, ..Default::default() },
            0,
            &wifi::Modal::ShareQr(Box::new(wifi::ShareQr::demo())),
            None,
            WifiModalState { spin: 0, toast: "", busy: false, pressed: -1 },
        );
    }
    #[cfg(feature = "device")]
    if let Some(name @ ("generated-password" | "generated-password-qr")) = which.as_deref() {
        // Always render a sample, never a live login password.
        cz::unlock::password_preview(
            &screen,
            "demo38sample",
            name == "generated-password-qr",
            cz::unlock::Preview::Login,
        );
    }
    if let Some(name) = which.as_deref().filter(|n| n.starts_with("password-")) {
        use cz::prompt::{Kind, Purpose, Reveal};
        let (kind, title, value) = match name {
            "password-current" => (
                Kind::Unlock { purpose: Purpose::Change, retry: false, wait: 0, checking: false },
                "Login password",
                "kali",
            ),
            "password-short" => (
                Kind::NewPassword { purpose: Purpose::Change, again: false, note: None },
                "New password",
                "kal",
            ),
            "password-again" => (
                Kind::NewPassword { purpose: Purpose::Change, again: true, note: None },
                "New password again",
                "new-pass1",
            ),
            "password-vault" => (
                Kind::Unlock {
                    purpose: Purpose::OpenVault,
                    retry: false,
                    wait: 0,
                    checking: false,
                },
                "Storage vault",
                "kalikali",
            ),
            "password-vault-again" => (
                Kind::NewPassword { purpose: Purpose::NewVault, again: true, note: None },
                "New passphrase again",
                "kalikali",
            ),
            "password-mismatch" => (
                Kind::NewPassword {
                    purpose: Purpose::Change,
                    again: false,
                    note: Some("They did not match. Try again."),
                },
                "New password",
                "",
            ),
            _ => (
                Kind::NewPassword { purpose: Purpose::Change, again: false, note: None },
                "New password",
                "new-pass1",
            ),
        };
        let input = flipper_ui::keyboard::TextInput::draft(title, value);
        kind.apply(&screen, &input, Reveal::Masked, true);
        screen.set_screen(Screen::TextInput);
    }
    // A sealed lock's lock screen: the plain lock's banner with nothing behind it.
    #[cfg(feature = "device")]
    if which.as_deref() == Some("lock-sealed") {
        let lines: Vec<slint::SharedString> =
            cz::lock::BANNER.iter().map(|l| (*l).into()).collect();
        screen.set_curtain(true);
        screen.set_modal_lines(slint::ModelRc::new(slint::VecModel::from(lines)));
        screen.set_modal_right("Unlock".into());
    }
    if matches!(which.as_deref(), Some("low-battery" | "critical-battery")) {
        let crit = which.as_deref() == Some("critical-battery");
        let (lvl, pct) = if crit {
            (cz::low_battery::Level::Critical, cz::low_battery::CRITICAL_PERCENT)
        } else {
            (cz::low_battery::Level::Low, cz::low_battery::LOW_PERCENT)
        };
        screen.set_battery(pct);
        screen.set_charging(false);
        let lines: Vec<slint::SharedString> =
            cz::low_battery::dialog_lines(lvl, pct).into_iter().map(Into::into).collect();
        screen.set_modal_lines(slint::ModelRc::new(slint::VecModel::from(lines)));
        screen.set_modal_left(cz::low_battery::DISMISS_LABEL.into());
        screen.set_modal_right("".into());
    }
    if which.as_deref() == Some("restart-notice") {
        let lines: Vec<slint::SharedString> =
            cz::restart_notice::dialog_lines("v0.13.0").into_iter().map(Into::into).collect();
        screen.set_modal_lines(slint::ModelRc::new(slint::VecModel::from(lines)));
        screen.set_modal_left(cz::restart_notice::LATER.into());
        screen.set_modal_right(cz::restart_notice::REBOOT.into());
    }
    if modal {
        screen.set_modal_lines(slint::ModelRc::new(slint::VecModel::from(vec![
            slint::SharedString::from("To use 5G Modem you need"),
            slint::SharedString::from("to turn off Airplane Mode"),
        ])));
        screen.set_modal_left("Cancel".into());
        screen.set_modal_right("Turn Off".into());
    }
    slint::platform::update_timers_and_animations();

    let frame = render_frame(&window).expect("the first frame always paints");
    let mut bytes = Vec::with_capacity(frame.len() * 3);
    for p in &frame {
        let (r, g, b) = p.to_rgb8();
        bytes.extend_from_slice(&[r, g, b]);
    }

    let file = std::fs::File::create(path)?;
    let mut encoder =
        png::Encoder::new(std::io::BufWriter::new(file), u32::from(PANEL_W), u32::from(PANEL_H));
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .map_err(std::io::Error::other)?
        .write_image_data(&bytes)
        .map_err(std::io::Error::other)?;

    eprintln!("wrote {path}");
    Ok(())
}

#[cfg(not(feature = "slint"))]
fn png(
    _path: &str,
    _press: Option<i32>,
    _which: Option<String>,
    _select: Option<i32>,
    _modal: bool,
) -> std::io::Result<()> {
    Err(std::io::Error::other("rebuild with --features slint"))
}

/// A dialog as it was last handed to the screen: its lines and its two buttons.
#[cfg(all(feature = "device", feature = "slint"))]
type DialogShown = (Vec<String>, &'static str, &'static str);

/// Background first-boot bundle scanner so Frame 1 never blocks the panel UI loop
/// while SquashFS `.fap.AppImage` manifests/icons populate `~/.cache/flipctl/bundles`.
#[cfg(all(feature = "device", feature = "slint"))]
struct BootAppsScan {
    ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<Vec<flipper_ui::app::AppEntry>>>,
}

#[cfg(all(feature = "device", feature = "slint"))]
impl BootAppsScan {
    fn none() -> Self {
        Self { ready: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), handle: None }
    }

    fn in_flight(&self) -> bool {
        self.handle.is_some()
    }

    fn spawn(&mut self) {
        self.ready.store(false, std::sync::atomic::Ordering::Release);
        let ready = std::sync::Arc::clone(&self.ready);
        if let Ok(h) = std::thread::Builder::new().name("boot-apps".into()).spawn(move || {
            let list = flipper_ui::bundle::discover_all(&flipper_ui::bundle::roots());
            ready.store(true, std::sync::atomic::Ordering::Release);
            list
        }) {
            self.handle = Some(h);
        }
    }

    fn poll(&mut self) -> Option<Vec<flipper_ui::app::AppEntry>> {
        if self.ready.load(std::sync::atomic::Ordering::Acquire) {
            self.ready.store(false, std::sync::atomic::Ordering::Release);
            if let Some(h) = self.handle.take() {
                return h.join().ok();
            }
        }
        None
    }

    fn discover_now(&mut self) -> Vec<flipper_ui::app::AppEntry> {
        self.ready.store(false, std::sync::atomic::Ordering::Release);
        if let Some(h) = self.handle.take() {
            if let Ok(list) = h.join() {
                eprintln!(
                    "apps           {} found: {:?}",
                    list.len(),
                    list.iter().map(|a| &a.name).collect::<Vec<_>>()
                );
                return list;
            }
        }
        flipper_ui::bundle::discover_all(&flipper_ui::bundle::roots())
    }
}

#[cfg(all(feature = "device", feature = "slint"))]
fn panel(args: PanelArgs) -> std::io::Result<()> {
    #[cfg_attr(not(feature = "remote"), allow(unused_variables))]
    let PanelArgs { kms_device, max_frames, auto, bench, remote, assets, headless, wayland } = args;
    let kms_device = kms_device.as_deref();
    use std::time::{Duration, Instant};

    use flipper_ui::evdev::EvdevSource;
    use flipper_ui::kms::KmsSink;
    use flipper_ui::slint_render::{render_into, FlipperSlintPlatform};
    use flipper_ui::theme::timing;
    use flipper_ui::ui::Screen;
    #[cfg(feature = "remote")]
    use flipper_ui::FrameSink;
    use flipper_ui::{FlipperKey, Frame, InputSource, PANEL_H, PANEL_W};
    use slint::ComponentHandle;

    if headless && remote.is_none() {
        return Err(std::io::Error::other("--headless needs --remote ADDR"));
    }

    let mut sink = if headless {
        None
    } else if wayland {
        #[cfg(feature = "wayland")]
        {
            let sink = flipper_ui::wl_sink::WlSink::new(PANEL_W, PANEL_H)?;
            eprintln!("surface        {PANEL_W}x{PANEL_H} on the compositor");
            Some(PanelOut::Wl(Box::new(sink)))
        }
        #[cfg(not(feature = "wayland"))]
        return Err(std::io::Error::other("rebuild with --features wayland"));
    } else {
        // A board without the panel still gets the browser view: it runs as headless
        // does, except that the buttons are still read. Only a panel that is absent;
        // one that is there and fails to open is a fault and stays fatal.
        match KmsSink::open(kms_device.map(std::path::Path::new)) {
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && kms_device.is_none()
                    && remote.is_some() =>
            {
                eprintln!("panel          none: {e}");
                None
            }
            sink => {
                let sink = sink?;
                let (w, h) = sink.size();
                if (w, h) != (PANEL_W, PANEL_H) {
                    return Err(std::io::Error::other(format!(
                        "panel reports {w}x{h}, this build is compiled for {PANEL_W}x{PANEL_H}"
                    )));
                }
                Some(PanelOut::Kms(Box::new(sink)))
            }
        }
    };
    // Buttons are left alone in headless mode: whoever owns the panel owns them
    // too, and two readers both reacting would be confusing.
    // Under a compositor the keys come with the frames: it holds the input devices
    // and hands us key events on the same connection, so reading evdev as well would
    // be two readers of one press.
    //
    // The buttons are on i2c and their probe can fail or land after we start, so a
    // missing one is not fatal: draw regardless and keep looking, as the boot menu does.
    let look_for_input = !headless && !wayland;
    let mut input = if look_for_input {
        EvdevSource::open().map_err(|e| eprintln!("buttons        none yet: {e}")).ok()
    } else {
        None
    };
    let mut looked_for_input = Instant::now();
    // The pad and the motor, on the same terms as the buttons: not in headless or
    // under a compositor, and never fatal. Neither exists on every board, and the
    // pad reaches only the text-input screen, so a missing one costs that screen
    // a way in rather than costing anything else.
    let mut pad =
        if headless || wayland { None } else { flipper_ui::evdev::TouchpadSource::open().ok() };
    let mut cz = cz::CzState::new(headless, wayland);
    // An older version saved timeouts that the M5 Launcher does not know.
    flipper_ui::leds::cz::reload_lcd_timeout();
    if !headless && !wayland {
        std::thread::spawn(cz_hub::speaker::follow);
    }

    // The browser view is a second sink over the same frames and a second source
    // of the same key events, so nothing downstream can tell a remote click from
    // a finger.
    #[cfg(feature = "remote")]
    let assets_dir: std::path::PathBuf = assets
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/usr/share/czctl/assets/remote".into());
    #[cfg(feature = "remote")]
    let mut web = match remote.clone() {
        Some(addr) => {
            let dir = assets_dir.clone();
            match flipper_ui::remote::RemoteView::bind(&addr, dir) {
                Ok(view) => {
                    eprintln!("remote view    http://{}/", view.addr());
                    Some(view)
                }
                Err(e) => {
                    eprintln!("remote view    not serving on {addr} yet: {e}");
                    None
                }
            }
        }
        None => {
            let mut managed = None;
            sync_managed_web_kvm(&mut managed, &mut cz.active_kvm_cfg, &assets_dir);
            managed
        }
    };
    #[cfg(not(feature = "remote"))]
    if remote.is_some() {
        return Err(std::io::Error::other("rebuild with --features remote"));
    }

    let window = FlipperSlintPlatform::install_reused();
    let screen = menus::build();
    screen.show().expect("show");
    // The bench makes frames by walking the menu selection, so it has to be on the
    // menu: on the idle dashboard the selection is not drawn, nothing is damaged, and
    // the run committed two frames and then waited out its timeout.
    if bench {
        screen.set_screen(Screen::Menu);
    }
    // Three cadences, by what actually moves: sensors every 5s as desktop.js
    // does, addresses every 30s because a cable or a lease can change them, and
    // hostname and profile once because the booted subvol cannot change without a
    // reboot.
    let mut idle = flipper_ui::status::Idle::read_all();
    // The idle screen's address list, scrolled this many lines down.
    let mut link_scroll = apply_idle(&screen, &idle, 0);
    let mut sensor_poll = Instant::now();
    let mut link_poll = Instant::now();
    let mut hdmi_poll = Instant::now();
    let mut hdmi = flipper_ui::ui::HdmiInfo::default();
    // The charger's power reading, polled only while the idle screen is up: every
    // read is I2C on the bus the Type-C controller shares.
    let mut power_live: Option<flipper_ui::watch::Watch<flipper_ui::status::PowerFlow>> = None;

    // The socket a desktop hands a bundle to. Not fatal without it: the panel is the
    // product and the hand-off a convenience.
    let mut ipc = match flipper_ui::ipc::Listener::bind() {
        Ok(listener) => {
            flipper_ui::claim::recover();
            Some(listener)
        }
        Err(e) => {
            eprintln!("ipc            not listening: {e}");
            None
        }
    };

    // The bundles in the user's Apps folder. Re-read whenever the Apps screen opens,
    // so a file copied onto the device shows up without restarting this. Discovery
    // is a directory listing and a stat per bundle, which is nothing next to opening
    // a menu: a bundle is opened only the first time it is seen.
    let defer_boot_apps = !bench && max_frames.is_none();
    let mut apps = if defer_boot_apps {
        Vec::new()
    } else {
        let list = flipper_ui::bundle::discover_all(&flipper_ui::bundle::roots());
        eprintln!(
            "apps           {} found: {:?}",
            list.len(),
            list.iter().map(|a| &a.name).collect::<Vec<_>>()
        );
        list
    };
    let mut boot_apps_pending = defer_boot_apps;
    let mut boot_apps = BootAppsScan::none();
    let mut app_selected = 0i32;
    // The folder the app list is showing, empty at the top. Apps live in folders
    // under apps/ and the list browses them, so this is where Back goes to.
    let mut app_path: Vec<String> = Vec::new();
    // First visible row of the app list. More apps than the viewport holds means
    // the list scrolls and shows a bar, exactly as the menu does.
    let mut app_scroll = 0i32;
    // The switcher's own stack, which outlives any one switcher session, and the
    // session itself while it is open.
    let mut recents = flipper_ui::switcher::Recents::default();
    let mut switcher: Option<flipper_ui::switcher::Switcher> = None;
    // A terminal just hidden with Alt+Tab: the card in front when the switcher opens,
    // with the picture it was given then rather than the panel's.
    let mut fb_front: Option<String> = None;

    // Snapshots turned into images, keyed by the buffer they came from: an
    // animation asks for the same four images thirty times a second, and building
    // them each time would allocate a megabyte a frame for nothing.
    let mut card_images: Vec<(flipper_ui::switcher::Snapshot, slint::Image)> = Vec::new();
    // The screen the deck was opened over, to go back to when it is dismissed.
    // Leaving always landed on the menu, which is a level above the Apps list and so
    // not where the user was: dismissing a deck should undo opening it and nothing
    // else.
    // The screen an app was started from, which is where Back goes: from an app, or
    // from the deck opened over it. Never the deck itself, which is not a place the
    // user was.
    let mut before_switcher = Screen::Menu;
    let mut launched_from = Screen::Apps;
    // The app manager: which tab, which row, and which app the info page is about.
    // `mgr_dirty` asks for its list to be drawn again on the next turn it is on
    // screen, which is how it comes back right after an app started from it has run:
    // the list body is shared with the Apps screen, and whatever was drawn into it
    // in between is not the manager's.
    let mut mgr_install = false;
    let mut mgr_selected = 0i32;
    let mut mgr_scroll = 0i32;
    let mut mgr_info: Option<usize> = None;
    let mut mgr_dirty = false;
    // The same for the Apps list, and true to start with because that body holds
    // nothing until somebody walks into it.
    //
    // Its rows are only built on the way in, which was fine while the only way to
    // reach it was to walk there. An app started from the browser has no list
    // behind it, so closing one handed the screen back to an Apps list that had
    // never been drawn, and it came back empty.
    let mut apps_dirty = true;

    // What the catalogue offers, and how far along asking is.
    //
    // Asked in a thread every time the Install tab is opened, because it is a network
    // round trip and the render loop cannot wait on one. Not asked at startup: most
    // of the time nobody opens the tab, and a device with no network should not spend
    // twenty seconds of every boot finding that out.
    //
    // Every time rather than once, because the catalogue is somebody else's file and
    // it changes. An index held for the life of the process goes on naming a download
    // that has been renamed or withdrawn, and what the person sees for that is the
    // server refusing a URL they cannot see and no way to ask again.
    enum Shop {
        /// Nobody has opened the tab yet.
        Closed,
        /// A thread is fetching the index.
        Opening(
            std::sync::mpsc::Receiver<
                Result<Vec<flipper_ui::catalogue::Listing>, flipper_ui::catalogue::Unavailable>,
            >,
        ),
        /// What is on offer.
        Open(Vec<flipper_ui::catalogue::Listing>),
        /// Asked, and the answer was no. Why is on the notice row that replaced the
        /// list, so it is not held twice.
        Shut,
    }
    let mut shop = Shop::Closed;
    // The Install tab's rows, rebuilt when the catalogue arrives or an install
    // finishes rather than on every draw: building them stats every file, and
    // whether they can be chosen at all.
    let mut mgr_offers: Vec<AppLabel> = Vec::new();
    let mut mgr_pickable = false;

    // What an install sends back as it runs. One thread takes the whole queue, so a
    // script and the runtime it needs are one operation that either finishes or does
    // not, rather than two a person has to sequence.
    enum Step {
        /// Starting on this one, of a queue this long.
        Begin(String, usize, usize),
        /// Bytes so far and bytes expected, for the file in hand.
        Fetching(u64, u64),
        Failed(String),
        /// Every file in the queue arrived and passed its checksum.
        Done,
    }
    /// An install under way: what it is fetching and how far it has got.
    struct Installing {
        /// The name on the dialog, which is the file being fetched right now.
        name: String,
        /// Which of how many, so a two-file install says so.
        at: usize,
        of: usize,
        so_far: u64,
        total: u64,
        rx: std::sync::mpsc::Receiver<Step>,
    }
    let mut installing: Option<Installing> = None;
    if matches!(sink, Some(PanelOut::Kms(_))) {
        if let Err(e) = flipper_ui::admin::listen() {
            eprintln!("sudo           local prompts unavailable: {e}");
        }
    }
    let mut modem_change: Option<(bool, std::sync::mpsc::Receiver<std::io::Result<()>>)> = None;
    let mut power: Option<std::sync::mpsc::Receiver<String>> = None;
    let mut uninstalling: Option<(String, std::sync::mpsc::Receiver<std::io::Result<()>>)> = None;
    // A key whose release belongs to nobody: the one that opened the deck.
    //
    // The deck acts on releases, so the release of the very press that opened it
    // was arriving as "choose the focused card", and one Tab both opened the deck
    // and relaunched what was already in front. Every complaint today about the
    // switcher hanging or landing in the wrong place came from that.
    let mut swallow_release: Option<FlipperKey> = None;

    // Whether the switcher's cards need handing over again. Slint compares a
    // scalar but not a model, so a fresh model every pass marks the whole window
    // dirty every pass: opening the switcher pinned the panel at its frame cap
    // and 18% of a core while nothing moved.
    let mut switch_dirty = false;

    // The last frame a hosted app put on the glass, kept only while one owns the
    // panel.
    //
    // A browser that connects is primed with the frame flipctl last drew for
    // itself, which is right on any of our own screens and wrong under an app: our
    // buffer still holds whatever was up before the app took over, so a viewer
    // arriving after an app had gone quiet was shown the starting spinner and
    // nothing after it. The app's own frames are not in that buffer, so they are
    // kept here.
    #[cfg(feature = "remote")]
    let mut app_frame_seen: Vec<flipper_ui::pixel::Gray8> = Vec::new();

    // Frame buffer is allocated once and reused, so the steady state does not
    // allocate. flipctl inherits this requirement; the boot menu and the
    // installer benefit from it.
    let mut frame = Vec::new();

    // The menu navigation stack: one entry per level, holding that level's
    // selection and scroll. Pushing a submenu starts it at the top, which is what
    // the prototype does by constructing a fresh SubMenuScene; popping restores
    // the parent's position, which it gets for free by keeping the scene object.
    let mut stack: Vec<(&'static menus::Menu, i32, i32)> = vec![(&menus::MAIN, 0, 0)];
    // The top level's position, kept out of the stack while it is being edited so
    // the hot path is not a Vec index. Written back on push, read back on pop.
    let mut selected = 0i32;
    let mut scroll = 0i32;

    // Radio state for the Network rows. Polled off-thread: `nmcli` takes tens of
    // milliseconds at best and the render loop cannot wait on it.
    let net = flipper_ui::net::NetSource::spawn();
    let mut net_now = net.get();
    // The Network menu's `5G Modem` entries as last drawn, so a change in what
    // ModemManager says redraws the menu only when an entry reads differently: the
    // signal moving every few seconds is not one.
    let mut modem_entries = menus::modem_entries();
    // The Net Sharing row as last drawn, and when it was last read: `cz-share` starts,
    // refuses and stops sharing on its own, with no key pressed.
    let mut share_shown = (
        (
            flipper_ui::leds::cz::share_status(),
            cz::tunnel::share_uplink_status(),
            cz::tunnel::summary_status(),
            flipper_ui::leds::cz::usb_gadget_mode(),
        ),
        Instant::now(),
    );
    let mut tunnel_live_shown = (
        (cz::tunnel::scene_status(), cz::tunnel::row_status(cz::tunnel::TunnelRow::PortalGrace)),
        Instant::now(),
    );

    // The blocking dialog, when one is open. `right` is what the run key does; the
    // left key always just closes.
    struct Dialog {
        lines: Vec<String>,
        left: &'static str,
        right: &'static str,
        act: DialogAct,
    }
    #[derive(PartialEq)]
    enum DialogAct {
        AuthorizeKey(String),
        None,
        #[cfg(feature = "remote")]
        Https(menus::HttpsAction),
        InstallDeps,
        Uninstall(usize),
        Install(usize),
        Rollback,
        ForceUpdate,
        RebootNow,
        RebootToStock,
        EnableCapUartAndReboot,
        AutoTimeOff,
        EnableUsbGadget,
        VncLan,
        EnterDesktopInput,
        /// Move the M.2 modem to the other SIM card and restart it.
        SimSwitch,
        ClearAirplane,
        /// Install `text_editor::EDITORS[i]` in a terminal, then select it.
        InstallEditor(usize),
        /// Install `packages::PACKAGES[i]` in a terminal.
        InstallPackage(usize),
        /// Install Chawan (`packages::BROWSER`) and then open the online Help docs.
        InstallBrowserForDocs,
        /// Settings > Security > SSH: keys only, once the keys are seen.
        SshKeysOnly,
        RotateHostKeys,
        /// Settings > Security > sudo: asks for the password, once that is confirmed.
        SudoAsk,
        /// Settings > Security > Harden: the preset; a new password first when true.
        Harden(bool),
        /// Settings > Security > Undo Harden.
        UndoHarden,
        LowBattery,
        CreateVault,
        RemoveVault,
        SetWipePin,
        ClearWipePin,
    }
    /// A change that rests on the login password: it waits for the password to be
    /// confirmed on the panel.
    enum Confirmed {
        AuthorizeKey(String),
        RotateHostKeys,
        Preview(cz::unlock::Preview),
        SudoAsk,
        Harden,
        UndoHarden,
        CreateVault,
        LinkVault,
    }
    /// Cut to the dialog's width, in its own font.
    fn dialog_fit(text: String) -> String {
        use flipper_ui::font::TITLE;
        let budget = DIALOG_TEXT_W as u16;
        if TITLE.text_width(&text) <= budget {
            return text;
        }
        let mut out = String::new();
        for c in text.chars() {
            if TITLE.text_width(&format!("{out}{c}..")) > budget {
                break;
            }
            out.push(c);
        }
        out + ".."
    }
    /// Before the Harden preset: what it will do here, or that nothing is left.
    fn harden_dialog(plan: &cz::security::Plan) -> Dialog {
        if plan.done() {
            let lines = vec!["Nothing left to harden.".to_string()];
            return Dialog { lines, left: "Back", right: "", act: DialogAct::None };
        }
        // A heading and three lines fit on the panel.
        let heading =
            if plan.new_password { "New password, then harden?" } else { "Harden this device?" };
        let mut lines = vec![heading.to_string()];
        if plan.vnc {
            let vnc = if plan.vnc_password {
                "VNC off, new random password."
            } else {
                "VNC off, encryption required."
            };
            lines.push(vnc.into());
        }
        let mut changes = Vec::new();
        if plan.lock {
            changes.push("Password lock");
        }
        if plan.auto_lock {
            changes.push("5 min");
        }
        if plan.sudo {
            changes.push("sudo asks");
        }
        if !changes.is_empty() {
            lines.push(changes.join(", "));
        }
        if plan.ssh {
            lines.push(match plan.keys.as_slice() {
                [] => "SSH: no key, so it stays as it is.".into(),
                [key] => dialog_fit(format!("SSH: keys only ({key})")),
                keys => format!("SSH: keys only ({} keys)", keys.len()),
            });
        }
        lines.retain(|l| !l.is_empty());
        let right = if plan.new_password { "Next" } else { "Apply" };
        Dialog { lines, left: "Cancel", right, act: DialogAct::Harden(plan.new_password) }
    }
    /// Before Undo Harden: what goes back to the image defaults, or that all is.
    fn undo_dialog(undo: &cz::security::Undo) -> Dialog {
        if undo.done() {
            let lines = vec!["All settings are the defaults.".to_string()];
            return Dialog { lines, left: "Back", right: "", act: DialogAct::None };
        }
        let mut lines = vec!["Back to the defaults?".to_string()];
        lines.push(
            match (undo.password, undo.vnc) {
                (true, true) => "VNC off, both passwords kali.",
                (true, false) => "Login password back to kali.",
                (false, true) => "VNC off, VNC password kali.",
                (false, false) => "",
            }
            .into(),
        );
        lines.push(
            match (undo.lock, undo.sudo) {
                (true, true) => "Lock and sudo stop asking.",
                (true, false) => "The lock stops asking.",
                (false, true) => "sudo stops asking.",
                (false, false) => "",
            }
            .into(),
        );
        if undo.ssh {
            lines.push("SSH on, with password login.".into());
        }
        lines.retain(|l| !l.is_empty());
        Dialog { lines, left: "Cancel", right: "Apply", act: DialogAct::UndoHarden }
    }
    /// Before Remote VNC opens to the network with the password everyone knows.
    fn lan_vnc_dialog() -> Dialog {
        let lines = vec![
            "VNC password is still kali.".to_string(),
            "Anyone on this network".to_string(),
            "can control the desktop.".to_string(),
        ];
        Dialog { lines, left: "Not now", right: "Turn On", act: DialogAct::VncLan }
    }
    /// A security change asked for while another one still runs: one at a time, so
    /// none is lost, and nothing is typed for nothing.
    fn busy_dialog() -> Dialog {
        let lines = vec![
            "A security change is running.".to_string(),
            "Try again when it is done.".to_string(),
        ];
        Dialog { lines, left: "Back", right: "", act: DialogAct::None }
    }
    fn vault_dialog(row: cz::vault::Row) -> Dialog {
        use cz::vault::{size_at, size_label, Row};
        let (lines, left, right, act) = match row {
            Row::Create if size_at().is_none() => (
                ["Not enough free space.", "768 MiB is the least.", ""],
                "Back",
                "",
                DialogAct::None,
            ),
            Row::Create => (
                [
                    "Encrypt ~/captures?",
                    "Its files move into the vault.",
                    "If you forget the passphrase, the files are lost.",
                ],
                "Cancel",
                "Next",
                DialogAct::CreateVault,
            ),
            Row::WipePin if cz::vault::wipe_pin_set() => {
                (["Turn off the wipe PIN?", "", ""], "Cancel", "Turn Off", DialogAct::ClearWipePin)
            }
            Row::WipePin => (
                [
                    "Set a wipe PIN?",
                    "Unlock the vault with it, and",
                    "all its files are lost for good.",
                ],
                "Cancel",
                "Next",
                DialogAct::SetWipePin,
            ),
            _ => (
                ["Delete the vault?", "Every file in ~/captures", "is lost for good."],
                "Cancel",
                "Delete",
                DialogAct::RemoveVault,
            ),
        };
        let mut lines: Vec<String> =
            lines.into_iter().filter(|l| !l.is_empty()).map(str::to_string).collect();
        if act == DialogAct::CreateVault {
            lines[0] = format!("Encrypt ~/captures? ({})", size_label());
        }
        Dialog { lines, left, right, act }
    }
    /// Up while the SSH host keys are made. No button: it is still running.
    fn rotating_dialog() -> Dialog {
        let lines = vec!["Making new SSH keys...".to_string()];
        Dialog { lines, left: "", right: "", act: DialogAct::None }
    }
    fn is_rotating(d: &Dialog) -> bool {
        d.lines == rotating_dialog().lines
    }
    /// Before sudo asks for the password: what that changes, or why not yet.
    fn sudo_ask_dialog(default_password: bool) -> Dialog {
        if default_password {
            let lines = vec![
                "Change the login password first.".to_string(),
                "Everyone knows the default one.".to_string(),
            ];
            return Dialog { lines, left: "Back", right: "", act: DialogAct::None };
        }
        let lines = vec![
            "Make sudo ask for the password?".to_string(),
            "Terminals and SSH ask for it too.".to_string(),
            "Menus ask on this screen.".to_string(),
        ];
        Dialog { lines, left: "Cancel", right: "Apply", act: DialogAct::SudoAsk }
    }
    /// Before SSH takes keys only: the keys that will still log in, or why there
    /// are none, and how to add one from the computer that holds it.
    fn ssh_keys_dialog(keys: Result<Vec<String>, String>) -> Dialog {
        let fit = dialog_fit;
        match keys {
            Ok(keys) if !keys.is_empty() => {
                let n = keys.len();
                let mut lines = vec![
                    "SSH with keys only?".to_string(),
                    "Passwords stop working.".to_string(),
                    fit(format!("{n} key{}: {}", if n == 1 { "" } else { "s" }, keys[0])),
                ];
                if n > 1 {
                    lines.push(format!("and {} more", n - 1));
                }
                Dialog { lines, left: "Cancel", right: "Apply", act: DialogAct::SshKeysOnly }
            }
            // Nothing would log in: how to add a key, from the computer that holds it.
            Ok(_) => {
                let user = cz::security::user_name().unwrap_or_else(|| "kali".into());
                let lines = vec![
                    "No SSH key on the device.".to_string(),
                    "Add one from your computer:".to_string(),
                    fit(format!("ssh-copy-id {user}@<address>")),
                ];
                Dialog { lines, left: "Back", right: "", act: DialogAct::None }
            }
            Err(why) => {
                let words: Vec<String> = why.split(' ').map(str::to_string).collect();
                let mut lines = vec!["SSH stays as it is.".to_string()];
                lines.extend(dialog_wrap(&words));
                Dialog { lines, left: "Back", right: "", act: DialogAct::None }
            }
        }
    }
    #[cfg(feature = "remote")]
    fn certificate_prompt(action: menus::HttpsAction) -> Dialog {
        use flipper_ui::remote::Certificate;
        use menus::HttpsAction::*;
        let cert = Certificate::current();
        let (right, lines) = match action {
            Fingerprint => return certificate_info(cert.fingerprint()),
            Disable => (
                "Disable",
                [
                    "Disable HTTPS for Web KVM?",
                    "HTTP exposes the PIN and screen.",
                    "Remote sudo will be unavailable.",
                    "Your certificate will be kept.",
                ],
            ),
            Enable if cert == Certificate::Saved => (
                "Enable",
                [
                    "Use HTTPS for Web KVM?",
                    "Reuse the saved certificate.",
                    "The fingerprint stays the same.",
                    "Reconnect using https://",
                ],
            ),
            Enable => (
                "Enable",
                [
                    "Use HTTPS for Web KVM?",
                    "Create a self-signed certificate.",
                    "Open tabs must reconnect.",
                    "Check the new fingerprint.",
                ],
            ),
            Regenerate => (
                "Replace",
                [
                    "Replace the certificate?",
                    "The CZ will generate a new key.",
                    "The fingerprint will change.",
                    "HTTPS settings stay the same.",
                ],
            ),
        };
        Dialog {
            lines: lines.into_iter().map(String::from).collect(),
            left: "Cancel",
            right,
            act: DialogAct::Https(action),
        }
    }

    #[cfg(feature = "remote")]
    fn certificate_info(hash: std::io::Result<String>) -> Dialog {
        let lines = match hash {
            Ok(hash) => {
                let mut lines = vec!["HTTPS  /  SHA256 fingerprint".into()];
                for start in [0, 24, 48, 72] {
                    lines.push(hash[start..start + 23].to_owned());
                }
                lines
            }
            Err(e) => {
                eprintln!("web kvm        certificate: {e}");
                vec!["Cannot read the certificate.".into(), "Check the certificate files.".into()]
            }
        };
        Dialog { lines, left: "Back", right: "", act: DialogAct::None }
    }

    let mut dialog: Option<Dialog> = None;
    // A dialog that only reports, and when it closes by itself: the lines it was
    // opened with, so a different dialog shown since is never the one closed.
    let mut notice: Option<(Vec<String>, Instant)> = None;
    // What was last pushed to the window, so an unchanged dialog is not pushed
    // again. See the note at the push site.
    // The dialog as it was last handed over, plus whether the switcher was up:
    // the cards hide it, and closing them has to put it back.
    // The dialog as it was last handed over, plus whether anything is covering
    // it: the switcher's cards, or an app in front. Both hide the question
    // without answering it, and uncovering has to bring it back.
    let mut last_dialog: (bool, Option<DialogShown>) = (false, None);
    let mut last_menu_buttons: [&'static str; 5] = menus::SOFT_LABELS;

    // Which chevron of a selected toggle row is flashing, and until when.
    let mut arrow: Option<(i32, Instant)> = None;

    // The open detail screen and its poller, or None on a menu. Dropping this is
    // the equivalent of the prototype's `exit()`: the polling thread stops.
    let mut live: Option<detail::Live> = None;
    let mut detail_offset = 0i32;
    // Whether the detail page is showing as its QR code.
    let mut detail_qr = false;
    // System info while Software Revisions is open over it, with where it was
    // scrolled to. Kept rather than reopened, so its poller stays warm and Back
    // lands on the same line.
    let mut parked: Option<(detail::Live, i32)> = None;
    // Installing an app's dependencies.
    //
    // Three stages, each off the render loop because dpkg-query, apt and pip all
    // block for a long time: a check when the app is opened, a dialog asking the
    // user, then the install itself with its output on a log screen.
    enum Deps {
        /// A check is running for the app at this index.
        Checking(i32, std::sync::mpsc::Receiver<flipper_ui::app::Missing>),
        /// The dialog is up, waiting for an answer.
        Asking(i32, flipper_ui::app::Missing),
        /// Installing, with output arriving and a result at the end.
        Installing(
            i32,
            std::sync::mpsc::Receiver<String>,
            std::sync::mpsc::Receiver<Result<(), String>>,
        ),
        /// Finished, with the log left on screen.
        Done(i32, Result<(), String>),
    }
    let mut deps: Option<Deps> = None;
    let mut deps_log: Vec<String> = Vec::new();
    let mut deps_offset = 0i32;
    // Stick to the tail while output arrives, until the user scrolls back. Same
    // behaviour as an app's own log: watch it live, or read what went past.
    let mut deps_follow = true;
    // Whether the user has walked away from the install's log. apt keeps running and
    // its lines keep arriving; this only says the panel is showing something else, which
    // is what makes a long install survivable. The app's card in the deck brings it back,
    // and so does its row.
    let mut deps_detached = false;
    // What the install was asked to do, kept so it can be asked again. An install that
    // failed is the case: the answer has not changed, and making the user walk back out
    // to the list and in again to say the same thing is a worse answer than a key on the
    // screen they are already looking at.
    let mut deps_missing: Option<flipper_ui::app::Missing> = None;

    let mut kb: Option<flipper_ui::keyboard::TextInput> = None;
    enum KbFor {
        Setting(wifi::form::Input, Screen),
        HiddenName {
            retry: bool,
        },
        Passphrase {
            ssid: String,
            hidden: bool,
            retry: Option<&'static str>,
        },
        #[cfg(feature = "wayland")]
        App {
            name: String,
            asked: flipper_ui::ipc::Pending,
            over: Screen,
        },
        /// `Web KVM -> PIN`: a PIN of your own.
        KvmPin,
        /// `Engagement Session -> Name`: a name of your own.
        SessionName,
        DateTime(cz::datetime::Edit),
    }
    impl KbFor {
        fn kind(&self) -> cz::prompt::Kind {
            use cz::prompt::Kind;
            match self {
                Self::Setting(input, over) => Kind::Setting(*input, *over),
                Self::HiddenName { retry } => Kind::NetworkName { retry: *retry },
                Self::Passphrase { hidden, retry, .. } => {
                    Kind::Password { hidden: *hidden, retry: *retry }
                }
                Self::KvmPin => Kind::Pin,
                Self::SessionName => Kind::SessionName,
                Self::DateTime(edit) => Kind::DateTime(*edit),
                #[cfg(feature = "wayland")]
                Self::App { .. } => Kind::Text,
            }
        }

        /// The second that the clock form shows.
        fn second(&self) -> Option<u32> {
            match self {
                Self::DateTime(edit) => Some(edit.second()),
                _ => None,
            }
        }
    }
    let mut reveal = cz::prompt::Reveal::default();
    #[cfg(feature = "remote")]
    let mut remote_keys = flipper_ui::evdev::KeyState::default();
    #[cfg(feature = "remote")]
    let mut remote_repeat = flipper_ui::evdev::KeyRepeat::default();
    let mut kb_for = KbFor::Passphrase { ssid: String::new(), hidden: false, retry: None };
    let mut kb_dirty = false;
    let mut kb_cursor_shown = false;
    let mut kb_second_shown = None;
    macro_rules! ask_hidden_name {
        ($draft:expr, $retry:expr) => {{
            kb = Some(flipper_ui::keyboard::TextInput::draft("Hidden network", $draft));
            kb_for = KbFor::HiddenName { retry: $retry };
            kb_dirty = true;
            screen.set_screen(Screen::TextInput);
        }};
    }
    // When the card in front was last photographed. Cards are refreshed as the
    // user works, not only when they switch away, so opening the switcher shows
    // what each app is doing now rather than what it was doing when it lost focus.
    let mut card_stash = Instant::now();
    // The app a pending question belongs to, by name. Its card is what the user is
    // looking at while the question is up.
    // Start the install for one app, from the answer already given. Both the dialog's
    // Install and the log's Retry come through here, so a retry cannot drift from a
    // first attempt.
    macro_rules! start_install {
        ($idx:expr, $missing:expr) => {{
            let (log_tx, log_rx) = std::sync::mpsc::channel();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let m = $missing;
            let mine = m.clone();
            std::thread::Builder::new()
                .name("dep-install".into())
                .spawn(move || {
                    let r = flipper_ui::app::install(&m, |line| {
                        let _ = log_tx.send(line);
                    });
                    let _ = done_tx.send(r);
                })
                .ok();
            deps_log.clear();
            deps_offset = 0;
            deps_follow = true;
            deps_detached = false;
            deps_missing = Some(mine);
            deps = Some(Deps::Installing($idx, log_rx, done_rx));
        }};
    }

    // The pending install, but only while its log is what the panel is showing. An
    // install whose log has been put aside is not in front of anything, and treating it
    // as the front card is how its tile ended up holding a picture of the menu: the
    // frame is stashed under the front card's name, here and once a second after.
    macro_rules! pending_front {
        () => {
            if deps_detached {
                None
            } else {
                pending_app!()
            }
        };
    }

    macro_rules! pending_app {
        () => {
            match deps.as_ref() {
                Some(
                    Deps::Checking(i, _)
                    | Deps::Asking(i, _)
                    | Deps::Installing(i, ..)
                    | Deps::Done(i, _),
                ) => apps.get(*i as usize).map(flipper_ui::app::AppEntry::app_id),
                None => None,
            }
        };
    }

    // The Wi-Fi page: where the cursor is, what is polling for it, and whichever
    // modal is over it. The pollers live in `wifi_live` so that leaving the page
    // drops them, which is what the prototype's exit() does.
    let mut wifi_selected = 0i32;
    let mut wifi_live: Option<wifi::Live> = None;
    let mut wifi_modal = wifi::Modal::None;
    let mut wifi_dirty = true;
    // The nmcli write that is out, and what its failure means.
    let mut wifi_op: Option<wifi::PendingOp> = None;
    // A pill at the foot of the open modal, and when it goes.
    let mut wifi_toast: Option<(String, Instant)> = None;
    let mut wifi_spin = 0i32;

    let mut wifi_parent = Screen::Menu;
    macro_rules! open_wifi {
        () => {{
            wifi_parent = screen.get_screen();
            wifi_live = Some(wifi::Live::open());
            wifi_selected = 0;
            wifi_modal = wifi::Modal::None;
            wifi_toast = None;
            wifi_dirty = true;
        }};
    }

    // Back to the menu a screen was opened from, with that level's own crumb.
    //
    // Every screen that is not the menu leaves it the same way, and the trail has
    // to come back with it: the main menu draws none and a submenu draws its own.
    macro_rules! menu_again {
        () => {{
            menus::apply_stack(&screen, &stack, &net_now);
            screen.set_screen(Screen::Menu);
        }};
    }

    // The last switch of Remote VNC, and why it failed until a menu can say so.
    let mut vnc_change: Option<std::sync::mpsc::Receiver<String>> = None;
    let mut vnc_failed: Option<String> = None;
    macro_rules! switch_vnc {
        ($mode:expr) => {{
            let mode: &'static str = $mode;
            match flipper_ui::desktop::set_vnc(mode) {
                Err(why) => {
                    vnc_failed = Some(why.into());
                    false
                }
                Ok(rx) => {
                    vnc_change = Some(rx);
                    vnc_failed = None;
                    cz::security::audit_again();
                    cz.last_vnc_shown = mode;
                    link_scroll = apply_idle(&screen, &idle, link_scroll);
                    if mode == "usb" && !flipper_ui::leds::cz::usb_gadget_has_net() {
                        dialog = Some(Dialog {
                            lines: vec![
                                "USB VNC needs USB Gadget.".into(),
                                "Turn on USB Gadget (10.55.0.1)?".into(),
                                "Set left USB switch to SLAVE.".into(),
                            ],
                            left: "Not now",
                            right: "Turn On",
                            act: DialogAct::EnableUsbGadget,
                        });
                    }
                    true
                }
            }
        }};
    }

    let mut eth_selected = 0i32;
    let mut detail_dirty = true;
    // The frame the Update screen's step spinner is on.
    let mut detail_spin = 0i32;
    // Animated icons advance while a row is selected. Driven here rather than by
    // Slint's animation-tick so the loop knows a repaint is due.
    let mut tick = 0i32;
    let mut icon_tick = Instant::now();
    let mut last_selected = -1i32;
    // Set when a key is handled, cleared by the next commit, so the log shows the
    // real key-to-frame delay rather than a guess.
    let mut key_at: Option<Instant> = None;
    /// A press that is shown before it is acted on.
    ///
    /// The prototype does this with `btn.press()` and a 30ms timer that calls
    /// `release()` and only then the handler, so the inverted state is always drawn
    /// at least once. Two halves have to agree: what renders as pressed, and when
    /// the action fires.
    ///
    /// Owned here rather than by the components, which stay pure functions of a
    /// `pressed` flag, because the action is on this side: opening a submenu,
    /// spawning an app, starting a dependency check. Slint could own the animation
    /// but not the deferral, and the loop repaints only when something changed, so
    /// it would have to know about the flash anyway.
    ///
    /// Owned in one place rather than per screen because the wiring was four
    /// copies of the same three assignments, and the app list shipped without one:
    /// its rows never inverted, and what looked like a flash was the menu's own,
    /// still running as the screen changed.
    #[derive(Default)]
    struct Flash {
        until: Option<Instant>,
        key: Option<FlipperKey>,
        /// Which soft slot inverts, when the press was a soft key rather than a
        /// row. `None` means the selected row inverts instead.
        slot: Option<usize>,
        /// True when the flash belongs to a dialog's buttons, which are drawn by
        /// the dialog rather than the screen underneath.
        dialog: bool,
    }

    impl Flash {
        /// Flash the selected row, then act.
        fn row(&mut self, key: FlipperKey, now: Instant) {
            *self = Flash { until: Some(now), key: Some(key), slot: None, dialog: false };
        }
        /// Flash one soft-key slot, then act.
        fn soft(&mut self, key: FlipperKey, slot: usize, now: Instant) {
            *self = Flash { until: Some(now), key: Some(key), slot: Some(slot), dialog: false };
        }
        /// Flash one slot and act on nothing: the key has already been handled
        /// elsewhere, which is the case for a key an app owns.
        fn only(&mut self, slot: usize, now: Instant) {
            *self = Flash { until: Some(now), key: None, slot: Some(slot), dialog: false };
        }
        /// Flash one of a dialog's buttons, then act.
        fn button(&mut self, key: FlipperKey, slot: usize, now: Instant) {
            *self = Flash { until: Some(now), key: Some(key), slot: Some(slot), dialog: true };
        }
        /// Drop a flash without acting on it, for a screen change that has already
        /// happened.
        fn cancel(&mut self) {
            *self = Flash::default();
        }
        fn showing(&self) -> bool {
            self.until.is_some()
        }
        /// The selected row inverts only for a row press.
        fn row_pressed(&self) -> bool {
            self.showing() && self.slot.is_none()
        }
        /// The slot to invert on a screen's own soft bar, or -1.
        fn soft_slot(&self) -> i32 {
            match self.slot {
                Some(i) if !self.dialog => i as i32,
                _ => -1,
            }
        }
        /// The slot to invert on a dialog's buttons, or -1.
        fn dialog_slot(&self) -> i32 {
            match self.slot {
                Some(i) if self.dialog => i as i32,
                _ => -1,
            }
        }
        /// Force an in-flight flash to complete immediately when the user has
        /// already pressed a subsequent key, preventing rapid taps from being dropped.
        fn flush_now(&mut self) {
            if self.until.is_some() {
                self.until = Some(Instant::now());
            }
        }
        /// Once the flash has been seen, the key to act on and the slot it was.
        fn expired(&mut self, now: Instant) -> Option<(FlipperKey, Option<usize>)> {
            if self.until.is_some_and(|until| now >= until) {
                let taken = std::mem::take(self);
                return taken.key.map(|k| (k, taken.slot));
            }
            None
        }
    }

    let flash = Duration::from_millis(timing::PRESS_FLASH_MS as u64);
    let mut press = Flash::default();

    // Physical and remote input share the same short keycap feedback. Keep the
    // prompt on screen for the flash, then return to the selected form field.
    let field_flash = Duration::from_millis(timing::KB_KEY_FLASH_MS as u64);
    let finish_input = |press: &mut Flash, exit: flipper_ui::keyboard::Exit| {
        let save = matches!(exit, flipper_ui::keyboard::Exit::Save(_));
        let (key, slot) = if save { (FlipperKey::Ok, 4) } else { (FlipperKey::Back, 0) };
        press.soft(key, slot, Instant::now() + field_flash);
    };

    // Which soft slot is showing its pressed state, and what to do when the flash
    // ends. The prototype flashes first and acts after: `btn.press()`, then a 30ms
    // timer calls `release()` and the handler. Acting immediately would switch the
    // screen before the inverted button was ever drawn.
    let mut frames = 0u64;
    // Commit latency is the number that matters: the SPI transfer alone is
    // 37152 bytes at 20MHz, about 14.9ms, and the driver re-sends the whole
    // frame on every atomic update.
    let mut render_total = Duration::ZERO;
    let mut commit_total = Duration::ZERO;
    let mut commit_worst = Duration::ZERO;
    let started = Instant::now();
    let mut last_auto = Instant::now();
    // The bar polls sysfs on its own cadence and only reports a change, so an
    // unchanged battery reading never dirties the screen.
    let mut status = flipper_ui::StatusSource::new(Duration::from_secs(5));
    let mut last_logged_status: Option<(i32, bool, flipper_ui::Ethernet, bool, bool)> = None;
    let mut last_stashed_frame = 0u64;
    // Merged queue so panel buttons and browser clicks take the same path.
    let mut pending_input: Vec<flipper_ui::KeyEvent> = Vec::new();
    // The browser view's presses, kept apart only so a console app in front can tell
    // them from the buttons: those it has to be handed, these the kernel has already
    // delivered. Everywhere else the two are the same thing and are read together.
    let mut pending_remote: Vec<flipper_ui::KeyEvent> = Vec::new();
    #[cfg(feature = "remote")]
    let mut pending_remote_raw: Vec<flipper_ui::remote::RawKeyEvent> = Vec::new();
    if !bench && flipper_ui::leds::cz::restore_saved_backlight() {
        eprintln!("display        restored the saved LCD brightness");
    }
    if !bench && flipper_ui::leds::cz::wake_backlight() {
        eprintln!("display        restored LCD backlight on startup");
    }
    let mut lock = cz::lock::Lock::default();
    if cz::security::lock_at_boot() {
        lock.want_now = true;
        eprintln!("lock           at boot");
    }
    let physical_panel = look_for_input && !bench;
    if physical_panel
        && !(lock.want_now && cz::security::unlock() == cz::security::Unlock::Password)
    {
        lock.sync_mtp(true);
    }
    // Turning the password lock on waits for the password, asked at the top of the
    // loop where nothing else holds the keyboard.
    let mut confirm_lock = false;
    // Settings > Security > Login Password: the prompt that changes it, next turn.
    let mut change_password = None;
    // The password change is the first step of the Harden preset.
    let mut harden_change = false;
    let mut confirm_for: Option<Confirmed> = None;
    // A dialog whose lines are found on a thread: what Harden would do, or the SSH
    // keys. Shown when they are.
    let mut dialog_soon: Option<std::sync::mpsc::Receiver<Dialog>> = None;
    let mut dialog_soon_since: Option<Instant> = None;
    macro_rules! run_job {
        ($job:expr) => {{
            if dialog_soon.is_some() {
                dialog = Some(Dialog {
                    lines: vec![
                        "The last change is running.".into(),
                        "Try again when it is done.".into(),
                    ],
                    left: "Back",
                    right: "",
                    act: DialogAct::None,
                });
            } else {
                let job = $job;
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    if let Some(lines) = job() {
                        let _ =
                            tx.send(Dialog { lines, left: "OK", right: "", act: DialogAct::None });
                    }
                });
                dialog_soon = Some(rx);
                dialog_soon_since = Some(Instant::now());
            }
            menus::apply_stack(&screen, &stack, &net_now);
        }};
    }

    macro_rules! step_tunnel_storage {
        () => {{
            if dialog_soon.is_some() {
                dialog = Some(busy_dialog());
                false
            } else {
                if let Some(job) = cz::tunnel::step_storage() {
                    run_job!(job);
                }
                true
            }
        }};
    }

    // A Security change running as root: what came of it.
    let mut harden: Option<cz::security::Job> = None;
    // Show the dialog that $found makes, once it has: it may take seconds.
    macro_rules! dialog_when_found {
        ($found:expr) => {{
            if dialog_soon.is_some() || harden.is_some() {
                dialog = Some(busy_dialog());
            } else {
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let _ = tx.send($found);
                });
                dialog_soon = Some(rx);
                dialog_soon_since = Some(Instant::now());
            }
        }};
    }

    macro_rules! edit_time {
        () => {{
            kb = Some(flipper_ui::keyboard::TextInput::draft(cz::datetime::TITLE, ""));
            kb_for = KbFor::DateTime(cz::datetime::Edit::new(flipper_ui::clock::twelve_hour()));
            kb_dirty = true;
            screen.set_screen(Screen::TextInput);
            press.cancel();
        }};
    }
    // Shared live 30 FPS IMX219 camera QR viewfinder session over menu screens.
    let mut qr_session: Option<cz::qr_scanner::QrScanSession> = None;
    // A dropdown open over a menu row, and the one last put on the screen.
    let mut dropdown: Option<cz::dropdown::Open> = None;
    let mut last_drop: Option<cz::dropdown::Open> = None;
    // The Security and Tunnel menus' status lines, drawn again when an async look comes in.
    let mut security_seen = cz::security::audit_generation();
    let mut tunnel_seen = cz::tunnel::generation();
    let mut rails_seen = flipper_ui::leds::cz::rails_generation();
    // What the lock banner covers, put back by the unlock: the app in front and the
    // dialog.
    #[cfg(feature = "wayland")]
    let mut lock_prev_wl: Option<String> = None;
    let mut lock_prev_dialog: Option<Dialog> = None;
    #[cfg(feature = "wayland")]
    let mut tab_with_alt = false;
    let mut low_battery = cz::low_battery::LowBattery::new();
    let mut tunnel_battery = cz::tunnel::BatteryHook::default();
    cz::restart_notice::watch();
    let mut sleeping_bat_touch = Instant::now();
    #[cfg(feature = "wayland")]
    let mut low_bat_prev_wl: Option<String> = None;
    let keylog = std::env::var_os("FLIPCTL_KEYLOG").is_some();
    // The per-second cost probes. Off by default: they are how hosting was measured
    // and they are worth having, but a line a second for as long as an app is in
    // front is 86400 a day into a journal on flash, to say a number nobody is reading.
    // FLIPCTL_PERFLOG=1 turns them back on.
    #[cfg(feature = "wayland")]
    let perflog = std::env::var_os("FLIPCTL_PERFLOG").is_some();
    /// Adaptive event-loop pacer: blocks in `poll(2)` on the keypad evdev fds so
    /// physical button presses always wake in `<1 ms`, while letting the CPU sleep
    /// deeply (250 ms on static screens, 500 ms with backlight off) instead of waking
    /// 71 times per second to inspect unchanged state.
    fn pace(
        bench: bool,
        input: Option<&flipper_ui::evdev::EvdevSource>,
        wait_for: Duration,
        has_queued_keys: bool,
    ) {
        if bench || has_queued_keys {
            return;
        }
        match input {
            Some(ev) => ev.wait(wait_for),
            None => std::thread::sleep(wait_for),
        }
    }
    // Set when an app is launched, so the keys pressed before it existed are dropped
    // rather than acted on as if they were aimed at it.
    let mut drop_pending = false;
    #[cfg(feature = "wayland")]
    let mut last_mem_guard = Instant::now();
    // Which workspace the compositor's keyboard is on, so it is asked to move only
    // when the front app changes rather than every turn.
    #[cfg(feature = "wayland")]
    let mut focused_place: Option<u32> = None;
    // Apps hosted by the compositor, and which of them is in front. The IPC
    // connection is opened once and kept: a switch should cost one write.
    #[cfg(feature = "wayland")]
    let mut wl_apps: Vec<WlApp> = Vec::new();
    // Arguments for the next start of the app with this name, and only that start:
    // what a network behind a captive portal hands the Browser, the page to open.
    #[cfg(feature = "wayland")]
    let mut launch_args: Option<(String, Vec<String>)> = None;
    #[cfg(feature = "wayland")]
    let mut wl_front: Option<String> = None;
    // When the front app was launched, so an app that never manages to put a window
    // on its workspace gives the panel back rather than holding it dark.
    #[cfg(feature = "wayland")]
    let mut wl_since = Instant::now();
    // The panel as the compositor sees it, which is our own surface when nothing is
    // in front and the app's when one is. Attached lazily, because reading the output
    // is only worth doing while a browser view or the deck is watching.
    // When the front app's card was last refreshed. Once a second while it is in
    // front, so the deck shows what it looked like a moment ago rather than
    // whenever it was last left.
    #[cfg(feature = "wayland")]
    let mut carded = Instant::now();
    // How often every running app's card is photographed while the deck is open, which
    // is the only time it happens. Measured, with three apps running: a refresh costs
    // about 10ms per app, so 10Hz is 30% of a core and, because the captures are
    // serial in this loop, it took Doom from 21.9 fps to 14.8. Nothing is in front
    // while the deck is open, so that cost falls on nothing at all.
    #[cfg(feature = "wayland")]
    let card_watched = std::env::var("FLIPCTL_CARD_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_millis(100));

    // What the cards have cost since the last report: how many, and how long in
    // capture and in fitting.
    #[cfg(feature = "wayland")]
    let mut card_count: u32 = 0;
    #[cfg(feature = "wayland")]
    let mut card_time = Duration::ZERO;
    #[cfg(feature = "wayland")]
    let mut card_reported = Instant::now();
    // When the front app's own frame was last kept as its card.
    #[cfg(feature = "wayland")]
    let mut front_carded = Instant::now();
    #[cfg(feature = "remote")]
    let mut rebind = Instant::now();
    // One compositor for every hosted app, started with the first of them. flipctl owns
    // the panel throughout: sway runs headless and its frames reach the panel only
    // because they are captured.
    #[cfg(feature = "wayland")]
    let mut host: Option<flipper_ui::sway::Host> = None;
    // What each app's output was last set to, so an unchanged one is not re-moded on
    // every turn of the loop.
    #[cfg(feature = "wayland")]
    let mut attention: std::collections::HashMap<String, flipper_ui::sway::Attention> =
        std::collections::HashMap::new();

    // What it costs to put a hosted app's frame on the panel. A buffer of our own only
    // when the app asked for the status bar, since painting it means owning the copy.
    #[cfg(feature = "wayland")]
    let mut app_view =
        vec![flipper_ui::pixel::Gray8::ground(); usize::from(PANEL_W) * usize::from(PANEL_H)];
    // The status bar as an app borrows it, and how long it is: the panel's width for a
    // landscape app, the panel's height for one that is turned. Refreshed on a clock
    // rather than per frame, since the battery and the radios do not change at 60Hz.
    #[cfg(feature = "wayland")]
    let mut status_strip = vec![
        flipper_ui::pixel::Gray8::ground();
        usize::from(PANEL_W)
            * flipper_ui::theme::metric::STATUS_BAR_H as usize
    ];
    #[cfg(feature = "wayland")]
    let mut status_long = PANEL_W;
    #[cfg(feature = "wayland")]
    // Which app's top edge the status strip was drawn for, or None when there is no
    // strip yet. A landscape bar is 256 long and a turned one 144, so wearing one on
    // the wrong app is a garbled bar at best; the name is here too because two apps
    // can be turned the same way and still want their own.
    #[cfg(feature = "wayland")]
    let mut strip_for: Option<(String, flipper_ui::Rotate)> = None;
    // The app recording the panel, while one is: every frame committed goes to it too.
    #[cfg(feature = "wayland")]
    let mut rec_tap: Option<flipper_ui::screen_rec::Tap> = None;
    // What a canvas app costs, per second while one is sending. The pixels arrive in
    // the panel's own format, are expanded to RGB for Slint and reduced again on the
    // way out, and the question is what that is worth.
    #[cfg(feature = "wayland")]
    let mut app_frames: u32 = 0;
    #[cfg(feature = "wayland")]
    let mut app_capture = Duration::ZERO;
    #[cfg(feature = "wayland")]
    let mut app_commit = Duration::ZERO;
    #[cfg(feature = "wayland")]
    let mut app_counted = Instant::now();
    // Whether the app in front has ever drawn. An app that starts and shows nothing
    // must not keep the panel, and "nothing yet" is not the same as "never".
    #[cfg(feature = "wayland")]
    let mut wl_drawn = false;
    // The spinner shown while an app or background action starts, and which frame of it is up.
    let mut app_starting = false;
    let mut app_spin = 0i32;
    // Whether an app had the panel on the previous turn, so the turn it stops having
    // it can be committed in full.
    let mut was_app_panel = false;
    // The main loop saw the idle screen last time.
    let mut was_idle = false;
    // Set when an app comes to the front, cleared by its first frame. A static app
    // produces no damage, so waiting for some leaves whatever was on the panel: the
    // deck, complete with its Kill button, until the app was touched.
    #[cfg(feature = "wayland")]
    let mut wl_fresh = false;
    // The keys the front app has been sent a press for and not yet the release. A
    // release that arrives while flipctl has the keys still goes to the app: one it
    // never got leaves the key held there, and its client repeats it.
    #[cfg(feature = "wayland")]
    let mut wl_held: Vec<FlipperKey> = Vec::new();
    // Whether the app on the panel was taking external keyboards as they are on the
    // last turn: set before this turn's keys are read, so they are read that way.
    #[cfg(feature = "wayland")]
    let mut ext_to_app = None;

    let report = |frames: u64,
                  started: &Instant,
                  render_total: Duration,
                  commit_total: Duration,
                  commit_worst: Duration| {
        let elapsed = started.elapsed();
        eprintln!("frames        {frames}");
        eprintln!("elapsed       {:.2}s", elapsed.as_secs_f32());
        if frames > 0 {
            eprintln!("render mean   {:.2}ms", render_total.as_secs_f32() * 1000.0 / frames as f32);
            eprintln!("commit mean   {:.2}ms", commit_total.as_secs_f32() * 1000.0 / frames as f32);
            eprintln!("commit worst  {:.2}ms", commit_worst.as_secs_f32() * 1000.0);
            eprintln!("throughput    {:.1} fps sustained", frames as f32 / elapsed.as_secs_f32());
        }
    };

    const NOTICE_FOR: Duration = Duration::from_millis(timing::NOTICE_MS as u64);
    // Say something for a moment, with nothing to answer: it closes by itself.
    macro_rules! say {
        ($lines:expr, $time:expr) => {{
            let lines: Vec<String> = $lines;
            notice = Some((lines.clone(), Instant::now() + $time));
            dialog = Some(Dialog { lines, left: "Back", right: "", act: DialogAct::None });
        }};
    }

    // Say which app has the Cap.
    macro_rules! cap_busy {
        ($title:expr, $owner:expr) => {{
            let why = cz::fb_handoff::cap_busy($owner);
            let mut lines: Vec<String> = vec![$title];
            lines.extend(dialog_wrap(&why.split(' ').map(str::to_string).collect::<Vec<_>>()));
            say!(lines, cz::fb_handoff::CAP_BUSY_FOR);
        }};
    }

    // Set the app at this index going: check what it needs, on a thread, and put its
    // card in the deck. Ok on its row and a desktop handing its bundle over both come
    // through here, so the two cannot drift.
    macro_rules! begin_app {
        ($at:expr) => {{
            let at: i32 = $at;
            let refused = apps.get(at as usize).and_then(|entry| {
                flipper_ui::app::launcher_for(&apps, entry)
                    .err()
                    .or_else(|| flipper_ui::app::unsupported_hardware(entry))
                    .map(|why| (entry.name.clone(), why))
            });
            let mut started_now = false;
            if let Some((name, why)) = refused {
                eprintln!("app            {name} {why}");
                let mut lines = vec![name];
                lines.extend(dialog_wrap(&why.split(' ').map(str::to_string).collect::<Vec<_>>()));
                dialog = Some(Dialog { lines, left: "Back", right: "", act: DialogAct::None });
            } else if let Some(entry) = apps.get(at as usize).cloned() {
                if let Some(fb) = entry.fbdev.clone() {
                    let uses_cap = cz::fb_handoff::uses_cap(&fb);
                    if let Some(owner) = uses_cap.then(flipper_ui::cap_lock::owner).flatten() {
                        eprintln!(
                            "app            {} not started: {} (pid {:?}) has the Cap",
                            entry.name,
                            owner.name(),
                            owner.pid
                        );
                        cap_busy!(entry.name.clone(), &owner);
                    } else if cz::fb_handoff::needs_cap_uart(&fb)
                        && !flipper_ui::leds::cz::cap_uart_live()
                    {
                        dialog = Some(Dialog {
                            lines: cz::fb_handoff::cap_uart_lines(
                                flipper_ui::leds::cz::cap_uart_configured(),
                            ),
                            left: "Back",
                            right: "Reboot",
                            act: DialogAct::EnableCapUartAndReboot,
                        });
                    } else {
                        let (run_prog, full_args) = cz::fb_handoff::command(
                            &fb,
                            std::path::Path::new(cz::fb_handoff::TERMINAL).exists(),
                        );
                        let arg_refs: Vec<&str> = full_args.iter().map(String::as_str).collect();
                        let fb_id = entry.app_id();
                        if uses_cap {
                            cz::fb_handoff::stop_gpsd();
                        }
                        let res = run_fb_app(
                            &fb_id,
                            &run_prog,
                            &arg_refs,
                            fb.work_dir.as_deref(),
                            &screen,
                            &window,
                            &mut frame,
                            &mut sink,
                            &mut input,
                            &mut cz.uinput,
                            #[cfg(feature = "remote")]
                            &mut web,
                        );
                        if !matches!(res, Ok(cz::fb_handoff::Ran::Hidden)) {
                            recents.close(&fb_id);
                        }
                        if let Err(why) = res {
                            let words: Vec<String> = why.split(' ').map(str::to_string).collect();
                            let mut lines = vec![entry.name.clone()];
                            lines.extend(dialog_wrap(&words));
                            dialog = Some(Dialog {
                                lines,
                                left: "Back",
                                right: "",
                                act: DialogAct::None,
                            });
                        } else {
                            started_now = true;
                        }
                        was_app_panel = true;
                        drop_pending = true;
                        cz.backlight.wake(Instant::now());
                        apps_dirty = true;
                        if matches!(screen.get_screen(), Screen::Manager | Screen::ManagerInfo) {
                            mgr_dirty = true;
                        }
                        window.request_redraw();
                    }
                } else {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let for_check = entry.clone();
                    std::thread::Builder::new()
                        .name("dep-check".into())
                        .spawn(move || {
                            let _ = tx.send(flipper_ui::app::missing(&for_check));
                        })
                        .ok();
                    let pending_id = pending_front!();
                    let front =
                        front_card(pending_id.as_deref(), open_screen(screen.get_screen(), &stack));
                    stash_front(&mut recents, front, &frame);
                    recents.open_titled(
                        &entry.app_id(),
                        &entry.name,
                        flipper_ui::switcher::Kind::App,
                    );
                    launched_from = match screen.get_screen() {
                        from @ (Screen::Manager | Screen::ManagerInfo) => from,
                        _ => Screen::Apps,
                    };
                    deps = Some(Deps::Checking(at, rx));
                    deps_log.clear();
                    deps_offset = 0;
                    started_now = true;
                }
            }
            started_now
        }};
    }

    // An app asked for from outside the list, by a desktop handing its bundle over or
    // by a network that wants signing in: to the front if it is already on the panel,
    // left alone if its install is under way, and otherwise started from the list open
    // on its own folder with it selected, so an install question lands where a press
    // on its row would have put it.
    macro_rules! open_app {
        ($at:expr, $why:expr) => {'open: {
            let at: usize = $at;
            let app_id = apps[at].app_id();
            let title = apps[at].name.clone();
            #[cfg(feature = "wayland")]
            if wl_apps.iter().any(|a| a.name == app_id) {
                switcher = None;
                wl_front = Some(app_id.clone());
                wl_since = Instant::now();
                wl_drawn = false;
                wl_fresh = true;
                screen.set_screen(Screen::Apps);
                launched_from = Screen::Apps;
                recents.open_titled(&app_id, &title, flipper_ui::switcher::Kind::App);
                eprintln!("app            front is {title} ({app_id}, opened {})", $why);
                break 'open Opened::Front;
            }
            if deps.is_some() && pending_app!().as_deref() == Some(app_id.as_str()) {
                deps_detached = false;
                break 'open Opened::Queued;
            }
            switcher = None;
            app_path = apps[at].group.clone();
            let rows = app_rows(&apps, &app_path);
            app_selected =
                rows.iter().position(|r| matches!(r, AppRow::App(i) if *i == at)).unwrap_or(0)
                    as i32;
            app_scroll = 0;
            apply_app_list(
                &screen,
                &app_labels(&apps, &rows, &app_path),
                app_selected,
                &app_list_buttons(rows.len()),
                app_scroll,
                &app_path,
            );
            screen.set_screen(Screen::Apps);
            eprintln!("app            {title} ({app_id}) opened {}", $why);
            if begin_app!(at as i32) {
                Opened::Starting
            } else {
                Opened::Refused
            }
        }};
    }

    // The keyboard an app asked for, put away: the app gets what was typed, or None
    // for a cancel, and the panel back with its current frame. Our own screen goes
    // back to the one it was over, unless something else has changed it since.
    #[cfg(feature = "wayland")]
    macro_rules! app_kb_done {
        ($typed:expr) => {
            if let KbFor::App { name, asked, over } = std::mem::replace(
                &mut kb_for,
                KbFor::Passphrase { ssid: String::new(), hidden: false, retry: None },
            ) {
                let typed: Option<String> = $typed;
                eprintln!(
                    "app            {name} text {}",
                    if typed.is_some() { "typed" } else { "cancelled" }
                );
                asked.typed(typed.as_deref());
                kb = None;
                press.cancel();
                if screen.get_screen() == Screen::TextInput {
                    screen.set_screen(over);
                }
                wl_fresh = true;
                window.request_redraw();
            }
        };
    }

    // Open one of the detail screens from the menu row under the cursor.
    macro_rules! open_detail {
        ($which:expr) => {{
            let which: menus::Detail = $which;
            // A `5G Modem` entry opens its own modem.
            live = Some(if which == menus::Detail::Modem {
                detail::Live::modem(menus::modem_key(
                    &menus::rows(stack.last().unwrap().0),
                    selected,
                ))
            } else {
                detail::Live::open(which)
            });
            parked = None;
            detail_offset = 0;
            detail_qr = false;
            // Build the rows now rather than waiting for the poller: its first fetch
            // can equal the value the watch started with, in which case it never
            // reports dirty and the previous screen's rows would stay.
            detail_dirty = true;
            // The Ethernet page can show the overlay of the Wi-Fi page.
            wifi_dirty = true;
            // Push the crumb so the trail reads "> Settings > System > Battery info",
            // which is what the prototype's stack-derived breadcrumb gives.
            stack.last_mut().unwrap().1 = selected;
            stack.last_mut().unwrap().2 = scroll;
            let trail = menus::crumb(&stack, which.title());
            screen.set_breadcrumb(trail.as_str().into());
            screen.set_screen(match which {
                menus::Detail::Ethernet => Screen::Ethernet,
                menus::Detail::Modem => Screen::Modem,
                _ => Screen::Detail,
            });
            eprintln!("detail         {}", which.title());
        }};
    }

    macro_rules! toggle_airplane {
        () => {{
            net.set_airplane(!net_now.airplane);
            // Back on, every modem starts its search afresh.
            if net_now.airplane {
                flipper_ui::mm::reset_all_after(flipper_ui::mm::RADIO_SETTLE);
            }
        }};
    }

    macro_rules! redraw_rows {
        () => {{
            let menu = stack.last().unwrap().0;
            let items = screen.get_items();
            let held = slint::Model::row_data(&items, selected as usize).map(|item| item.label);
            menus::apply_stack(&screen, &stack, &net_now);
            let at = menus::rows(menu).iter().position(|r| held.as_deref() == Some(r.label));
            selected = at.unwrap_or(0) as i32;
            window.request_redraw();
        }};
    }

    // The home screen, from wherever we are: what Back would drop on the way out of
    // each screen, dropped at once, and the menu back to its top. Esc does this from
    // our own screens, and an app does it with `POST /home` for an Esc it leaves.
    macro_rules! go_home {
        () => {{
            live = None;
            parked = None;
            detail_qr = false;
            wifi_live = None;
            wifi_op = None;
            wifi_toast = None;
            wifi_modal = wifi::Modal::None;
            app_path.clear();
            app_selected = 0;
            app_scroll = 0;
            mgr_info = None;
            // An install keeps going and its card leads back to the log, as when Back
            // leaves it; a finished one goes, with the card of a failure.
            match deps.take() {
                Some(stage @ Deps::Installing(..)) if !deps_detached => {
                    deps = Some(stage);
                    stash_front(&mut recents, pending_app!(), &frame);
                    deps_detached = true;
                }
                Some(Deps::Done(idx, Err(_))) if !deps_detached => {
                    if let Some(entry) = apps.get(idx as usize) {
                        recents.close(&entry.app_id());
                    }
                }
                Some(Deps::Done(..)) if !deps_detached => {}
                other => deps = other,
            }
            reset_menu_root(&mut stack);
            (_, selected, scroll) = stack[0];
            menus::apply_menu(&screen, stack[0].0, &net_now);
            screen.set_breadcrumb("".into());
            screen.set_screen(Screen::Idle);
            window.request_redraw();
        }};
    }

    loop {
        // A password belongs to a foreground panel action. A lost keyboard,
        // screen lock or switch to another app cancels a pending request.
        if let Some(request) = flipper_ui::admin::poll() {
            #[cfg(feature = "remote")]
            let browser = web.as_ref().is_some_and(|w| w.has_approver());
            #[cfg(not(feature = "remote"))]
            let browser = false;
            let blocked = lock.locked
                || lock.want_now
                || (cz.backlight.asleep() && !browser)
                || switcher.is_some()
                || kb.is_some()
                || (request.action == flipper_ui::admin::Action::Install && deps_detached);
            // A hosted app in front may only be asked about the hardware it asked
            // for itself; any other question belongs to a panel action left behind.
            // Hardware is asked about only for the app in front: a process behind it
            // must not borrow that app's place to put the question.
            #[cfg(feature = "wayland")]
            let over_app = wl_front.is_some();
            #[cfg(feature = "wayland")]
            let from_front = match request.action {
                flipper_ui::admin::Action::Hardware { asker, .. } => wl_front
                    .as_ref()
                    .and_then(|front| wl_apps.iter().find(|a| &a.name == front))
                    .map(|app| app.session.pid())
                    .is_some_and(|front| {
                        asker == front || flipper_ui::app::ancestors(asker).contains(&front)
                    }),
                _ => false,
            };
            #[cfg(not(feature = "wayland"))]
            let from_front = false;
            let hardware = matches!(request.action, flipper_ui::admin::Action::Hardware { .. });
            let blocked = blocked || (hardware && !from_front);
            #[cfg(feature = "wayland")]
            let blocked = blocked || (over_app && !hardware);
            if let (false, Some(input), Some(sink)) = (blocked, input.as_mut(), sink.as_mut()) {
                pending_input.clear();
                pending_remote.clear();
                #[cfg(feature = "remote")]
                pending_remote_raw.clear();
                press.cancel();
                let Ok(keys) = input.exclusive() else {
                    request.unavailable();
                    continue;
                };
                // An app that asks before its first frame has the starting spinner up,
                // which is drawn over everything: the prompt goes over the app instead.
                // The spinner comes back on the next turn if the app has still not drawn.
                if app_starting {
                    app_starting = false;
                    screen.set_app_starting(false);
                }
                cz::auth::Panel {
                    screen: &screen,
                    window: &window,
                    input: keys.0,
                    sink,
                    backlight: &mut cz.backlight,
                    lock: &mut lock,
                    #[cfg(feature = "remote")]
                    web: web.as_mut(),
                    #[cfg(feature = "wayland")]
                    backdrop: over_app,
                    #[cfg(not(feature = "wayland"))]
                    backdrop: false,
                }
                .show(request, &mut frame)?;
                // The prompt had the panel: the app's last frame is put back in full.
                // `wl_drawn` stays: the app has drawn, and clearing it would have the
                // ten-second check give its panel away before that frame is taken.
                #[cfg(feature = "wayland")]
                if over_app {
                    wl_fresh = true;
                    was_app_panel = true;
                    // The time on the prompt is not the app's: it gets its ten seconds
                    // to draw from now.
                    if !wl_drawn {
                        wl_since = Instant::now();
                    }
                }
            } else {
                request.cancel();
            }
        }

        if !lock.sealed {
            // Nothing to open: an old request must not open a later lock.
            flipper_ui::ipc::take_unseal();
        }
        // The password: to open a sealed lock, or before one may be sealed at all. An
        // unseal goes the same way, and the prompt returns before it draws.
        if (lock.sealed && (lock.prompt_wanted || flipper_ui::ipc::unseal_asked()))
            || confirm_lock
            || change_password.is_some()
            || confirm_for.is_some()
        {
            use cz::unlock::Purpose;
            let purpose = if lock.sealed {
                Purpose::Unlock
            } else if confirm_lock {
                Purpose::Confirm
            } else {
                change_password.unwrap_or(Purpose::Apply)
            };
            let hardening = std::mem::take(&mut harden_change);
            let confirmed = confirm_for.take();
            lock.prompt_wanted = false;
            confirm_lock = false;
            change_password = None;
            // A dropdown left up for the prompt to replace goes now, before the prompt
            // draws: the window draws it over any screen.
            dropdown = None;
            last_drop = None;
            cz::dropdown::show(&screen, None);
            if let (Some(input), Some(sink)) = (input.as_mut(), sink.as_mut()) {
                pending_input.clear();
                press.cancel();
                let accepted = match input.exclusive() {
                    Ok(keys) => {
                        let mut panel = cz::unlock::Panel {
                            screen: &screen,
                            window: &window,
                            input: keys.0,
                            sink,
                            backlight: &mut cz.backlight,
                        };
                        if purpose == Purpose::OpenVault {
                            match panel.open_vault(&mut frame)? {
                                Some(Ok(())) => {
                                    say!(vec!["Vault unlocked.".into()], Duration::from_secs(2));
                                }
                                Some(Err(why)) => {
                                    let words: Vec<String> =
                                        why.split(' ').map(str::to_string).collect();
                                    let mut lines = vec!["The vault did not open.".to_string()];
                                    lines.extend(dialog_wrap(&words));
                                    dialog = Some(Dialog {
                                        lines,
                                        left: "Back",
                                        right: "",
                                        act: DialogAct::None,
                                    });
                                }
                                None => {}
                            }
                            menus::apply_stack(&screen, &stack, &net_now);
                            false
                        } else if purpose == Purpose::NewVault {
                            if let Some(passphrase) = panel.new_passphrase(&mut frame)? {
                                eprintln!("vault          creating");
                                harden = cz::vault::create(passphrase, false);
                                menus::apply_stack(&screen, &stack, &net_now);
                            }
                            false
                        } else if matches!(
                            purpose,
                            Purpose::Change
                                | Purpose::ChangeVnc
                                | Purpose::ChangeVault
                                | Purpose::WipePin
                        ) {
                            let change = panel.change(purpose, &mut frame)?;
                            if change.is_some() && harden.is_some() {
                                dialog = Some(busy_dialog());
                            } else if let Some(change) = change {
                                harden = Some(if purpose == Purpose::ChangeVnc {
                                    cz::vnc_password::change(change.new)
                                } else if purpose == Purpose::ChangeVault {
                                    cz::vault::change_passphrase(change, false)
                                } else if purpose == Purpose::WipePin {
                                    eprintln!("vault          setting the wipe PIN");
                                    cz::vault::set_wipe_pin(change)
                                } else if hardening {
                                    eprintln!("security       hardening, with a new password");
                                    cz::security::harden(Some(change), None)
                                } else {
                                    eprintln!("security       changing the login password");
                                    cz::security::change_password(change.current, change.new)
                                });
                            }
                            false
                        } else if purpose == Purpose::Apply {
                            let password = panel.confirm(&mut frame)?;
                            if password.is_some() && harden.is_some() {
                                dialog = Some(busy_dialog());
                            } else if let Some(password) = password {
                                harden = match confirmed {
                                    Some(Confirmed::AuthorizeKey(key)) => {
                                        let home = flipper_ui::xdg::user_home();
                                        let message = cz::qr_clipboard::authorize(&home, &key)
                                            .unwrap_or("Could not save SSH key.");
                                        dialog = Some(Dialog {
                                            lines: vec![message.into()],
                                            left: "OK",
                                            right: "",
                                            act: DialogAct::None,
                                        });
                                        None
                                    }
                                    Some(Confirmed::RotateHostKeys) => {
                                        dialog = Some(rotating_dialog());
                                        Some(cz::security::rotate_host_keys(password))
                                    }
                                    Some(Confirmed::Preview(kind)) => {
                                        use cz::unlock::Preview;
                                        match panel.preview(kind, &mut frame) {
                                            Ok(None) => None,
                                            Ok(Some(value)) => match kind {
                                                Preview::Login => Some(
                                                    cz::security::change_password(password, value),
                                                ),
                                                Preview::NewVnc => {
                                                    Some(cz::vnc_password::change(value))
                                                }
                                                Preview::CurrentVnc => None,
                                            },
                                            Err(_) => {
                                                dialog = Some(Dialog {
                                                    lines: vec![if kind == Preview::CurrentVnc {
                                                        "Cannot read VNC password."
                                                    } else {
                                                        "Password generation failed."
                                                    }
                                                    .into()],
                                                    left: "Back",
                                                    right: "",
                                                    act: DialogAct::None,
                                                });
                                                None
                                            }
                                        }
                                    }
                                    Some(Confirmed::SudoAsk) => {
                                        eprintln!("security       sudo to ask");
                                        Some(cz::security::set_sudo(true, Some(password)))
                                    }
                                    Some(Confirmed::Harden) => {
                                        eprintln!("security       hardening");
                                        Some(cz::security::harden(None, Some(password)))
                                    }
                                    Some(Confirmed::UndoHarden) => {
                                        eprintln!("security       back to the defaults");
                                        Some(cz::security::undo(Some(password)))
                                    }
                                    Some(Confirmed::CreateVault | Confirmed::LinkVault)
                                        if !cz::vault::login_fits(&password) =>
                                    {
                                        dialog = Some(Dialog {
                                            lines: vec![
                                                "Change your login password".into(),
                                                "to 8 or more characters".into(),
                                                "or use a separate passphrase.".into(),
                                            ],
                                            left: "Back",
                                            right: "",
                                            act: DialogAct::None,
                                        });
                                        None
                                    }
                                    Some(Confirmed::LinkVault) => {
                                        panel.old_passphrase(&mut frame)?.map(|current| {
                                            eprintln!("vault          to the login password");
                                            let new = password;
                                            let change = cz::security::Change { current, new };
                                            cz::vault::change_passphrase(change, true)
                                        })
                                    }
                                    Some(Confirmed::CreateVault) => {
                                        eprintln!(
                                            "vault          creating, with the login password"
                                        );
                                        let job = cz::vault::create(password, true);
                                        menus::apply_stack(&screen, &stack, &net_now);
                                        job
                                    }
                                    None => None,
                                };
                            }
                            false
                        } else {
                            panel.ask(purpose, &mut frame)?
                        }
                    }
                    Err(e) => {
                        eprintln!("lock           no keyboard for the password: {e}");
                        false
                    }
                };
                kb_dirty = true;
                match (purpose, accepted) {
                    (Purpose::Unlock, true) => {
                        lock.unseal(Instant::now());
                        if physical_panel {
                            lock.sync_mtp(true);
                        }
                        cz.backlight.hold_dark(false);
                        cz.backlight.wake(Instant::now());
                        // The app's last frame goes back up; `wl_drawn` stays, as after a
                        // sudo prompt over it.
                        #[cfg(feature = "wayland")]
                        if wl_front.is_some() {
                            wl_fresh = true;
                        }
                        // The panel had the prompt: all of it is drawn again.
                        was_app_panel = true;
                        window.request_redraw();
                    }
                    (Purpose::Confirm, true) => {
                        cz::security::set_unlock(cz::security::Unlock::Password);
                        if screen.get_screen() == Screen::Menu {
                            menus::apply_stack(&screen, &stack, &net_now);
                        }
                        window.request_redraw();
                    }
                    _ => window.request_redraw(),
                }
            }
        }

        // The app in front asked for the background: for Back on its first step, or,
        // when true, for an Esc it left, which lands on the home screen.
        #[cfg(feature = "wayland")]
        let mut asked_leave: Option<bool> = None;
        #[cfg(feature = "wayland")]
        let mut alt_tab = false;
        // A desktop handing a bundle over: list it, start it or front it, and answer.
        // The reply says what was accepted, not what came of it: the outcome shows on
        // the panel as it does for a launch from the list.
        while let Some(req) = ipc.as_mut().and_then(|l| l.poll()) {
            let req_target = match req.request.clone() {
                flipper_ui::ipc::Request::Ping => {
                    req.ok("flipctl");
                    continue;
                }
                flipper_ui::ipc::Request::Reload => {
                    #[cfg(feature = "remote")]
                    {
                        cz.kvm_sync_now = true;
                    }
                    cz.cfg_dirty = true;
                    req.ok("reloaded");
                    continue;
                }
                flipper_ui::ipc::Request::Repaint => {
                    // As when the panel comes back from an app.
                    #[cfg(feature = "wayland")]
                    {
                        wl_fresh = true;
                    }
                    was_app_panel = true;
                    window.request_redraw();
                    req.ok("repainted");
                    continue;
                }
                // Answered on the socket's own thread.
                flipper_ui::ipc::Request::Unseal => continue,
                flipper_ui::ipc::Request::Open(path) => (Some(path), None),
                flipper_ui::ipc::Request::OpenTarget(target) => (None, Some(target)),
                flipper_ui::ipc::Request::Keyboard { title, text, pid } => {
                    // Over the app that asked, and only while it is the one in front:
                    // the keys are going to it, so it is the only one that can expect
                    // them to come back as text.
                    #[cfg(feature = "wayland")]
                    {
                        let asker = wl_front
                            .as_deref()
                            .filter(|_| wl_drawn && kb.is_none())
                            .and_then(|name| wl_apps.iter().find(|a| a.name == name))
                            .filter(|a| a.owns(pid));
                        if let Some(app) = asker {
                            eprintln!("app            {} asks for text", app.name);
                            kb = Some(flipper_ui::keyboard::TextInput::new(&title, &text));
                            kb_for = KbFor::App {
                                name: app.name.clone(),
                                asked: req,
                                over: screen.get_screen(),
                            };
                            kb_dirty = true;
                            press.cancel();
                            screen.set_screen(Screen::TextInput);
                            window.request_redraw();
                        } else {
                            req.refused("only the app in front can ask, one at a time");
                        }
                    }
                    #[cfg(not(feature = "wayland"))]
                    {
                        let _ = (title, text, pid);
                        req.refused("no app is in front");
                    }
                    continue;
                }
                flipper_ui::ipc::Request::Leave { pid, home } => {
                    // Only from the app in front, the one the Back it answers went to.
                    #[cfg(feature = "wayland")]
                    {
                        let asker = wl_front
                            .as_deref()
                            .and_then(|name| wl_apps.iter().find(|a| a.name == name))
                            .filter(|a| a.owns(pid));
                        if asker.is_some() {
                            asked_leave = Some(home);
                            req.done();
                        } else {
                            req.refused("only the app in front can leave");
                        }
                    }
                    #[cfg(not(feature = "wayland"))]
                    {
                        let _ = (pid, home);
                        req.refused("no app is in front");
                    }
                    continue;
                }
                flipper_ui::ipc::Request::ScreenRecord { pid } => {
                    #[cfg(feature = "wayland")]
                    {
                        let asker = wl_front
                            .as_deref()
                            .filter(|_| rec_tap.is_none())
                            .and_then(|name| wl_apps.iter().find(|a| a.name == name))
                            .filter(|a| a.owns(pid))
                            .map(|a| a.name.clone());
                        match asker {
                            Some(name) => match req
                                .stream()
                                .and_then(|s| flipper_ui::screen_rec::Tap::new(s, name.clone()))
                            {
                                Ok(tap) => {
                                    eprintln!("app            {name} records the panel");
                                    rec_tap = Some(tap);
                                    asked_leave = Some(false);
                                    screen.set_recording(true);
                                    strip_for = None;
                                }
                                Err(e) => eprintln!("app            {name} cannot record: {e}"),
                            },
                            None => req.refused("only the app in front can record, one at a time"),
                        }
                    }
                    #[cfg(not(feature = "wayland"))]
                    {
                        let _ = pid;
                        req.refused("no app is in front");
                    }
                    continue;
                }
            };
            if cz::update_lock::is_locked(live.as_ref()) {
                req.err("an update is running");
                continue;
            }
            let (open_path, open_query) = req_target;
            // A file copied a second ago is listed too.
            let _ = boot_apps.discover_now();
            apps = flipper_ui::bundle::discover_all(&flipper_ui::bundle::roots());
            apps_dirty = true;
            let at = if let Some(query) = open_query {
                match flipper_ui::app::resolve_target(&apps, &query) {
                    Some(at) => at,
                    None => {
                        req.err(&format!("no app matching '{query}'"));
                        continue;
                    }
                }
            } else {
                let path = open_path.expect("open path");
                if !menus::can_host_apps() {
                    req.err("cannot host apps");
                    continue;
                }
                let canon = std::fs::canonicalize(&path).ok();
                match apps.iter().position(|a| {
                    a.bundle == path
                        || canon.as_ref().is_some_and(|c| {
                            a.bundle == *c
                                || std::fs::canonicalize(&a.bundle).ok().as_ref() == Some(c)
                        })
                }) {
                    Some(at) => at,
                    None if !flipper_ui::bundle::is_bundle(&path) => {
                        let key = flipper_ui::bundle::key(&flipper_ui::bundle::root(), &path);
                        let markers = flipper_ui::script::markers(&apps);
                        match flipper_ui::script::read(&path, &key, &[], &markers) {
                            Ok(entry) => {
                                apps.push(entry);
                                flipper_ui::app::assign_app_ids(&mut apps);
                                apps.len() - 1
                            }
                            Err(flipper_ui::bundle::Skip::NotOurs) => {
                                req.err("not a czctl app");
                                continue;
                            }
                            Err(flipper_ui::bundle::Skip::NotAppImage) => {
                                req.err("not an AppImage");
                                continue;
                            }
                            Err(flipper_ui::bundle::Skip::Unreadable(_)) => {
                                req.err("not found");
                                continue;
                            }
                        }
                    }
                    None => match flipper_ui::bundle::read(&path, &[]) {
                        Ok(entry) => {
                            apps.push(entry);
                            flipper_ui::app::assign_app_ids(&mut apps);
                            apps.len() - 1
                        }
                        Err(flipper_ui::bundle::Skip::NotOurs) => {
                            req.err("not a czctl app");
                            continue;
                        }
                        Err(flipper_ui::bundle::Skip::NotAppImage) => {
                            req.err("not an AppImage");
                            continue;
                        }
                        Err(flipper_ui::bundle::Skip::Unreadable(_)) => {
                            req.err("not found");
                            continue;
                        }
                    },
                }
            };
            if apps[at].fbdev.is_none() && !menus::can_host_apps() {
                req.err("cannot host apps");
                continue;
            }
            let app_id = apps[at].app_id();
            let name = format!("{} ({app_id})", apps[at].name);
            if cz.backlight.wake_if_asleep(Instant::now()) {
                window.request_redraw();
            }
            match open_app!(at, "from a desktop") {
                #[cfg(feature = "wayland")]
                Opened::Front => req.ok(&format!("front {name}")),
                Opened::Queued => req.ok(&format!("queued {name}")),
                Opened::Starting => req.ok(&format!("starting {name}")),
                Opened::Refused => req.err(&format!("{name} cannot start; the panel says why")),
            }
        }

        // A recording ends when its app hangs up or quits. Its app coming back to the
        // front holds it, before that app's first frame is committed, so the recorder
        // never films itself.
        #[cfg(feature = "wayland")]
        if let Some(tap) = rec_tap.as_mut() {
            let quit = !wl_apps.iter().any(|a| a.name == tap.owner());
            if quit || tap.over() {
                eprintln!("app            {} stops recording the panel", tap.owner());
                rec_tap = None;
                screen.set_recording(false);
                strip_for = None;
            } else {
                tap.front(wl_front.as_deref());
            }
        }

        // An app's keyboard outlives nothing: the app that asked has gone, or is no
        // longer the one in front, so nobody is waiting for the text.
        #[cfg(feature = "wayland")]
        if matches!(&kb_for, KbFor::App { name, .. } if wl_front.as_deref() != Some(name.as_str()))
        {
            app_kb_done!(None);
        }

        #[cfg(feature = "remote")]
        if let Some(view) = web.as_mut() {
            // A browser opening mid-idle needs the screen as it stands; nothing
            // has changed, so nothing would otherwise be sent.
            if view.take_new_viewer() {
                // Whichever of the two is actually on the glass. Under an app that
                // is the app's last frame; our own buffer holds the screen it
                // covered, and sending that is how a viewer ended up watching a
                // spinner over an app that had already started.
                let showing: &[flipper_ui::pixel::Gray8] =
                    if app_frame_seen.is_empty() { &frame } else { &app_frame_seen };
                if !showing.is_empty() {
                    eprintln!(
                        "remote viewer  connected, sending the current {} frame",
                        if app_frame_seen.is_empty() { "panel" } else { "app" }
                    );
                    view.commit(
                        Frame::new(showing, PANEL_W, PANEL_H),
                        flipper_ui::Rect::new(0, 0, PANEL_W, PANEL_H),
                    )?;
                }
            }
            while let Some(event) = view.poll() {
                // Kept apart from the buttons until the console block has had them:
                // a simulated press has reached nothing yet, where a real one has
                // already been delivered to the VT by the kernel.
                pending_remote.push(event);
            }
            while let Some(raw) = view.poll_raw() {
                pending_remote_raw.push(raw);
            }
            #[cfg(feature = "wayland")]
            let in_app = wl_front.is_some() && !matches!(kb_for, KbFor::App { .. });
            #[cfg(not(feature = "wayland"))]
            let in_app = false;
            if in_app || view.viewers() == 0 {
                remote_repeat.stop();
            } else {
                let typing = screen.get_screen() == Screen::TextInput
                    && dialog.is_none()
                    && switcher.is_none();
                let again =
                    cz::direct_kbd::repeat_remote(&mut remote_repeat, &pending_remote_raw, typing);
                pending_remote_raw.extend(again);
            }
        }
        // What is queued already was left by an earlier turn, Web KVM keys among it
        // (they join this queue at the end of a turn). Only what is read from here on
        // came from the device itself.
        let carried = pending_input.len();
        if let Some(sink) = sink.as_mut() {
            while let Some(event) = sink.poll_key() {
                pending_input.push(event);
            }
        }
        // Not every turn: opening them walks /dev/input.
        if look_for_input && input.is_none() && looked_for_input.elapsed() >= Duration::from_secs(1)
        {
            looked_for_input = Instant::now();
            if let Ok(source) = EvdevSource::open() {
                eprintln!("buttons        appeared");
                input = Some(source);
            }
        }
        if let Some(input) = input.as_mut() {
            #[cfg(feature = "wayland")]
            input.set_ext_passthrough(std::mem::take(&mut ext_to_app));
            while let Some(event) = input.poll() {
                pending_input.push(event);
            }
        }

        // ── Screen Lock (Hold TAB >= 1.2s) & Idle LCD Timeout (`dark_time`) ──────
        let phys_key_down = input.as_mut().is_some_and(|ev| ev.take_key_activity());
        #[cfg(feature = "remote")]
        let has_raw = !pending_remote_raw.is_empty();
        #[cfg(not(feature = "remote"))]
        let has_raw = false;
        #[cfg(feature = "remote")]
        let remote_key_down =
            pending_remote.iter().any(|e| e.down) || pending_remote_raw.iter().any(|e| e.down);
        #[cfg(not(feature = "remote"))]
        let remote_key_down = pending_remote.iter().any(|e| e.down);
        let any_key_down = phys_key_down || pending_input.iter().any(|e| e.down) || remote_key_down;
        let any_input =
            phys_key_down || !pending_input.is_empty() || !pending_remote.is_empty() || has_raw;

        if lock.in_wake_grace(Instant::now()) && any_input {
            cz.backlight.touch(Instant::now());
            lock.spend_on_wake(&mut pending_input, &mut pending_remote);
            #[cfg(feature = "remote")]
            pending_remote_raw.clear();
            if let Some(ev_src) = input.as_mut() {
                ev_src.swallow_wake_and_clear();
            }
        } else if any_key_down && cz.backlight.wake_for_key(Instant::now(), bench) {
            lock.woke(Instant::now());
            #[cfg(feature = "wayland")]
            if wl_front.is_some() {
                wl_fresh = true;
            }
            lock.spend_on_wake(&mut pending_input, &mut pending_remote);
            #[cfg(feature = "remote")]
            pending_remote_raw.clear();
            if let Some(ev_src) = input.as_mut() {
                ev_src.swallow_wake_and_clear();
            }
            press.cancel();
            window.request_redraw();
            eprintln!("display        woke LCD backlight (wake key swallowed)");
        }

        lock.drop_spent(&mut pending_remote);

        // Observe both edges before Tab is routed to the switcher. Modifier
        // gestures never enter the navigation or character queues.
        let now = Instant::now();
        let focused = screen.get_screen() == Screen::TextInput
            && kb_for.kind().secret()
            && !lock.locked
            && dialog.is_none()
            && switcher.is_none()
            && !press.showing();
        #[cfg(feature = "wayland")]
        let focused = focused && wl_front.is_none();
        let alt = input.as_mut().map(|ev| ev.take_alt(focused, now)).unwrap_or_default();
        #[cfg(feature = "remote")]
        let alt = {
            if !focused || web.as_ref().is_none_or(|view| view.viewers() == 0) {
                remote_keys = Default::default();
            } else {
                for raw in &pending_remote_raw {
                    if raw.cancelled {
                        remote_keys = Default::default();
                    } else {
                        remote_keys.edge(raw.evdev, raw.down, raw.received_at, raw.source_time);
                    }
                }
            }
            let remote = remote_keys.take_alt(focused, now);
            flipper_ui::evdev::AltGesture {
                tapped: alt.tapped ^ remote.tapped,
                held: alt.held || remote.held,
                waiting: alt.waiting || remote.waiting,
            }
        };
        kb_dirty |= reveal.update(focused, alt.tapped, alt.held);

        // A key on the device holds off the auto-lock; Web KVM keys do not.
        let local_key = phys_key_down
            || pending_input.get(carried..).is_some_and(|new| new.iter().any(|e| e.down));
        if local_key {
            cz::lock::note_local_input(Instant::now());
        }
        if lock.sealed {
            // Sealed: a key on the device wakes the lock screen, as it lights a plain
            // lock's, and reaches nothing else; `cz::unlock` takes it from there. Web
            // KVM keys go on to the shell below.
            pending_input.truncate(carried);
            if let Some(ev_src) = input.as_mut() {
                ev_src.clear_queues();
            }
            if local_key && !lock.prompt_wanted {
                lock.prompt_wanted = true;
                eprintln!("lock           device key: showing the lock screen");
            }
            lock.want_now = false;
        }
        if lock.locked && !lock.sealed {
            if let Some(ev_src) = input.as_mut() {
                while ev_src.poll_typed().is_some() {}
            }
            let mut lock_events: Vec<LockKey> = Vec::new();
            for ev in pending_input.drain(..) {
                lock_events.push(LockKey { key: Some(ev.key), down: ev.down, remote: false });
            }
            for ev in pending_remote.drain(..) {
                lock_events.push(LockKey { key: Some(ev.key), down: ev.down, remote: true });
            }
            #[cfg(feature = "remote")]
            for raw in pending_remote_raw.drain(..) {
                let mapped = match raw.evdev {
                    flipper_ui::key::code::KEY_TAB => Some(FlipperKey::AppSwitch),
                    flipper_ui::key::code::KEY_ENTER | flipper_ui::key::code::KEY_KPENTER => {
                        Some(FlipperKey::Ok)
                    }
                    _ => FlipperKey::from_evdev(raw.evdev),
                };
                lock_events.push(LockKey { key: mapped, down: raw.down, remote: true });
            }

            if lock.feed(lock_events, Instant::now()) {
                cz::vault::screen_unlocked(None);
                cz.backlight.wake(Instant::now());
                dialog = lock_prev_dialog.take();
                #[cfg(feature = "wayland")]
                {
                    wl_front = lock_prev_wl.take();
                    if wl_front.is_some() {
                        wl_fresh = true;
                        wl_drawn = false;
                    }
                }
                if let Some(ev_src) = input.as_mut() {
                    ev_src.swallow_wake_and_clear();
                }
                press.cancel();
                window.request_redraw();
                eprintln!("lock           screen unlocked");
            } else if !cz.backlight.asleep() && lock.dark_due(Instant::now()) {
                cz.backlight.sleep();
                eprintln!("lock           backlight off");
            }
        } else {
            if any_input {
                cz.backlight.touch(Instant::now());
            }

            // Distinguish a short `TAB` tap (opens App Switcher on release) from a
            // >= 1.2s `TAB` hold (locks screen + turns off backlight).
            let mut tap_switch_released = false;
            let sw_open = switcher.is_some();
            let tab_down_since = &mut lock.tab_down_since;
            let mut tab_edge = |down: bool| -> bool {
                if down {
                    if tab_down_since.is_none() {
                        *tab_down_since = Some(Instant::now());
                    }
                } else if let Some(since) = tab_down_since.take() {
                    if !sw_open && since.elapsed() < TAB_LOCK_HOLD {
                        tap_switch_released = true;
                    }
                }
                sw_open
            };
            // `Alt` may be up again by the time `Tab` is, which is when a tap counts.
            #[cfg(feature = "wayland")]
            {
                tab_with_alt |= input.as_mut().is_some_and(EvdevSource::take_alt_tab);
                let up = |e: &flipper_ui::KeyEvent| e.key == FlipperKey::AppSwitch && !e.down;
                alt_tab = tab_with_alt && pending_input.iter().any(up);
                tab_with_alt &= !alt_tab;
            }
            pending_input.retain(|ev| ev.key != FlipperKey::AppSwitch || tab_edge(ev.down));
            pending_remote.retain(|ev| ev.key != FlipperKey::AppSwitch || tab_edge(ev.down));
            #[cfg(feature = "remote")]
            pending_remote_raw
                .retain(|raw| raw.evdev != flipper_ui::key::code::KEY_TAB || tab_edge(raw.down));
            if tap_switch_released {
                pending_input.push(flipper_ui::KeyEvent { key: FlipperKey::AppSwitch, down: true });
            }

            if cz::lock::take_asked() || (!lock.locked && cz::lock::auto_lock_due(Instant::now())) {
                lock.want_now = true;
            }
            if !lock.locked
                && (lock.want_now || lock.tab_held(Instant::now()))
                && dialog.as_ref().is_some_and(|d| d.act == DialogAct::LowBattery)
            {
                dialog = None;
                low_battery.notify_preempted();
                if press.dialog_slot() >= 0 {
                    press.cancel();
                }
                if screen.get_backdrop() {
                    screen.set_backdrop(false);
                }
                #[cfg(feature = "wayland")]
                if let Some(prev) = low_bat_prev_wl.take() {
                    if wl_front.is_none() && wl_apps.iter().any(|a| a.name == prev) {
                        wl_front = Some(prev);
                    }
                }
            }
            if lock.locked {
                // Sealed, and worked from Web KVM: already as locked as it gets.
                lock.want_now = false;
            } else if (lock.want_now || lock.tab_held(Instant::now()))
                && cz::security::refresh_settings() == cz::security::Unlock::Password
            {
                // Dark at once, with nothing shown. An app in front stays in front for
                // Web KVM; it gets no keys from the device and no light.
                lock.seal();
                cz::vault::screen_locked();
                if physical_panel {
                    lock.sync_mtp(false);
                }
                cz.backlight.hold_dark(true);
                // Blank as well as dark: a light turned on from elsewhere, such as the
                // brightness row from Web KVM, shows nothing.
                if let Some(sink) = sink.as_mut() {
                    // The panel's size, not `frame`'s: sealed at boot, nothing has been
                    // drawn into that yet.
                    let black = vec![
                        flipper_ui::pixel::Gray8::default();
                        usize::from(PANEL_W) * usize::from(PANEL_H)
                    ];
                    sink.commit(
                        Frame::new(&black, PANEL_W, PANEL_H),
                        flipper_ui::Rect::new(0, 0, PANEL_W, PANEL_H),
                    )?;
                }
                if switcher.is_some() {
                    switcher = None;
                    screen.set_screen(before_switcher);
                }
                pending_input.clear();
                if let Some(ev_src) = input.as_mut() {
                    ev_src.clear_queues();
                }
                press.cancel();
                dropdown = None;
                // The lock screen, as a plain lock shows its banner when it locks.
                lock.prompt_wanted = true;
                window.request_redraw();
                eprintln!("lock           sealed until the password");
            } else if lock.want_now || lock.tab_held(Instant::now()) {
                let from_tab = lock.tab_down_since.is_some();
                lock.lock(from_tab, Instant::now());
                cz::vault::screen_locked();
                if switcher.is_some() {
                    switcher = None;
                    screen.set_screen(before_switcher);
                }
                #[cfg(feature = "wayland")]
                {
                    lock_prev_wl = wl_front.take();
                }
                lock_prev_dialog = dialog.take();
                dialog = Some(Dialog {
                    lines: cz::lock::BANNER.iter().map(|l| l.to_string()).collect(),
                    left: "",
                    right: "Unlock",
                    act: DialogAct::None,
                });
                pending_input.clear();
                pending_remote.clear();
                #[cfg(feature = "remote")]
                pending_remote_raw.clear();
                if let Some(ev_src) = input.as_mut() {
                    while ev_src.poll_typed().is_some() {}
                }
                press.cancel();
                window.request_redraw();
                eprintln!("lock           screen locked");
            } else {
                let update_in_progress = cz::update_lock::is_locked(live.as_ref());
                if update_in_progress && cz.backlight.wake_if_asleep(Instant::now()) {
                    window.request_redraw();
                }
                #[cfg(feature = "wayland")]
                let front_awake = {
                    let pid = wl_apps
                        .iter_mut()
                        .find(|a| wl_front.as_ref() == Some(&a.name))
                        .and_then(|a| a.session.alive().then(|| a.session.pid()));
                    cz::app_notes::front_awake(
                        lock.locked || switcher.is_some() || dialog.is_some(),
                        host.as_ref().map(|h| h.display().0).zip(pid),
                    )
                };
                #[cfg(not(feature = "wayland"))]
                let front_awake = false;
                cz.backlight.keep_awake(front_awake, Instant::now());
                if let Some(timeout_s) =
                    cz.backlight.idle_due(Instant::now(), bench, update_in_progress || front_awake)
                {
                    cz.backlight.sleep();
                    eprintln!("display        LCD idle timeout ({timeout_s}s) -> backlight off");
                }
            }
        }

        let current = stack.last().unwrap().0;
        let seen = cz::security::audit_generation();
        if seen != security_seen {
            security_seen = seen;
            if screen.get_screen() == Screen::Menu && menus::is_security_menu(current) {
                redraw_rows!();
            }
        }

        // A rail was read or switched later than its row was drawn.
        let seen = flipper_ui::leds::cz::rails_generation();
        if seen != rails_seen {
            rails_seen = seen;
            if screen.get_screen() == Screen::Menu && menus::is_hardware_menu(current) {
                redraw_rows!();
            }
        }

        // Async tunnel profile discovery or background transition finished.
        let tun_gen = cz::tunnel::generation();
        if tun_gen != tunnel_seen {
            tunnel_seen = tun_gen;
            let current = stack.last().unwrap().0;
            if screen.get_screen() == Screen::Menu
                && (menus::is_network_menu(current) || menus::is_kali_menu(current))
            {
                menus::apply_stack(&screen, &stack, &net_now);
                screen.set_menu_buttons(menus::labels(&menus::menu_buttons(current, selected)));
                window.request_redraw();
            }
        }

        // An app that has just started has no window yet, so the compositor cannot be
        // told which one is the app's until it draws. Asked every turn until it takes,
        // which is a single IPC call and stops as soon as it lands.
        #[cfg(feature = "wayland")]
        if let Some(host) = host.as_mut() {
            for app in wl_apps.iter_mut().filter(|a| !a.placed) {
                let pid = app.session.pid();
                match host.claim(&app.place, pid) {
                    Ok(true) => {
                        app.placed = true;
                        // Moving a container focuses it, and an app that takes seconds
                        // to draw is placed long after the user has moved on: Doom
                        // finishing its startup took the keyboard off whatever was in
                        // front. Forgetting where the focus was sends it back there on
                        // this same turn.
                        focused_place = None;
                        eprintln!(
                            "app            {} placed on {} (pid {pid})",
                            app.name, app.place.output
                        );
                    }
                    Ok(false) => {}
                    Err(e) => eprintln!("app            {} cannot be placed: {e}", app.name),
                }
            }
        }

        // An app that has ended, whether it was asked to or crashed on its own: its
        // card goes, its output goes back, and the panel returns to whatever the app
        // was opened from. A card that leads to a dead process is worse than no card.
        #[cfg(feature = "wayland")]
        {
            let mut at = 0;
            while at < wl_apps.len() {
                if wl_apps[at].session.alive() {
                    at += 1;
                    continue;
                }
                let mut gone = wl_apps.remove(at);
                let sig = gone.session.exit_signal();
                eprintln!("app            {} ended (sig={sig:?})", gone.name);
                if sig == Some(libc::SIGILL) {
                    dialog = Some(Dialog {
                        lines: vec![
                            gone.title.clone(),
                            "ARMv8.1+ binary (SIGILL)".into(),
                            "Incompatible with CM0".into(),
                        ],
                        left: "Back",
                        right: "",
                        act: DialogAct::None,
                    });
                }
                let (gone_name, gone_place, gone_size) =
                    (gone.name.clone(), gone.place.clone(), gone.size);
                drop(gone);
                if let Some(host) = host.as_mut() {
                    host.release(gone_place, gone_size.0, gone_size.1);
                }
                attention.remove(&gone_name);
                recents.close(&gone_name);
                if let Some(sw) = switcher.as_mut() {
                    if sw.drop_card(&gone_name) {
                        switch_dirty = true;
                        if sw.is_empty() {
                            switcher = None;
                            screen.set_screen(launched_from);
                        }
                    }
                }
                if low_bat_prev_wl.as_deref() == Some(gone_name.as_str()) {
                    low_bat_prev_wl = None;
                }
                if wl_front.as_deref() == Some(gone_name.as_str()) {
                    wl_front = None;
                    was_app_panel = true;
                    screen.set_screen(launched_from);
                    window.request_redraw();
                }
            }
        }

        // The keyboard goes to the workspace that is focused, and placing a window
        // does not focus it: an app moved onto its own output stayed unfocused, so
        // every key went to whichever app had the focus before. Checked here rather
        // than at each launch, because a card coming forward and a window being placed
        // are two ways into the same state, and one IPC call per change is the cost.
        #[cfg(feature = "wayland")]
        if let Some(host) = host.as_mut() {
            let want = wl_front
                .as_deref()
                .and_then(|name| wl_apps.iter().find(|a| a.name == name))
                .filter(|a| a.placed)
                .map(|a| a.place.clone());
            if let Some(place) = want {
                if focused_place.as_ref() != Some(&place.workspace) {
                    match host.focus(&place) {
                        Ok(()) => {
                            focused_place = Some(place.workspace);
                            eprintln!("app            keys go to {}", place.output);
                        }
                        Err(e) => eprintln!("app            cannot focus {}: {e}", place.output),
                    }
                }
            } else {
                focused_place = None;
            }
        }

        // How fast each app's output runs, by what is looking at it: the panel, the
        // deck, or nothing. One IPC call per change, and none when nothing changed.
        #[cfg(feature = "wayland")]
        let mut wl_draining = false;
        #[cfg(feature = "wayland")]
        if let Some(host) = host.as_mut() {
            // Every app the deck is showing, since every one of them is on screen.
            let watched: Vec<String> = switcher
                .as_ref()
                .map(|sw| sw.shown().into_iter().map(str::to_string).collect())
                .unwrap_or_default();
            for app in wl_apps.iter_mut() {
                let typing = matches!(kb_for, KbFor::App { .. });
                let in_front = wl_front.as_deref() == Some(app.name.as_str())
                    || low_bat_prev_wl.as_deref() == Some(app.name.as_str());
                let in_deck = watched.iter().any(|name| name == &app.name);
                let visible = !cz.backlight.asleep() && (in_front || in_deck);
                // Freeze placed non-audio background apps via SIGSTOP so idle monitors
                // and terminals burn 0.0% CPU while hidden or while the LCD is asleep,
                // resuming immediately via SIGCONT when focused or shown in the deck.
                let (dir, pid) = (host.display().0, app.session.pid());
                let bg_active = app.audio || app.is_bundle || cz::app_notes::wants_active(dir, pid);
                if app.placed && !bg_active {
                    cz::app_notes::tell_hidden(dir, pid, !visible, &mut app.told_hidden);
                    let now = Instant::now();
                    let holds_cap = app.drain.past_initial(!visible, now)
                        && flipper_ui::cap_lock::owner().and_then(|o| o.pid) == Some(pid);
                    let freeze = app.drain.freeze_with_cap(!visible, holds_cap, now);
                    app.session.set_paused(freeze);
                    wl_draining |= !visible && !freeze;
                } else if app.placed {
                    app.drain.freeze(false, Instant::now());
                    app.session.set_paused(false);
                }

                let want = if in_front && !typing && !cz.backlight.asleep() {
                    // An app in front that has drawn the same picture for a while is
                    // not worth sixty repaints a second. Half a second of stillness at
                    // the front rate, so a pause between frames is not mistaken for an
                    // app that has settled.
                    if app.session.still() > 30 {
                        flipper_ui::sway::Attention::Calm
                    } else {
                        flipper_ui::sway::Attention::Front
                    }
                } else if in_deck && !cz.backlight.asleep() {
                    flipper_ui::sway::Attention::Card
                } else {
                    flipper_ui::sway::Attention::Idle
                };
                if attention.get(&app.name) != Some(&want)
                    && host.attend(&app.place, want, app.size.0, app.size.1).is_ok()
                {
                    attention.insert(app.name.clone(), want);
                }
            }
        }
        // The 512 MB watchdog, before zram thrashing stops everything: see
        // cz::mem_guard for which app it closes.
        #[cfg(feature = "wayland")]
        if !wl_apps.is_empty() && last_mem_guard.elapsed() >= Duration::from_secs(1) {
            last_mem_guard = Instant::now();
            let (avail, swap_free) = cz::mem_guard::read();
            let active_dir = host.as_ref().map(|h| h.display().0);
            let seen: Vec<cz::mem_guard::Running> = wl_apps
                .iter()
                .map(|a| cz::mem_guard::Running {
                    front: wl_front.as_deref() == Some(a.name.as_str())
                        || low_bat_prev_wl.as_deref() == Some(a.name.as_str()),
                    audio: a.audio
                        || active_dir
                            .is_some_and(|d| cz::app_notes::wants_active(d, a.session.pid())),
                })
                .collect();
            match cz::mem_guard::watchdog(avail, swap_free, &seen) {
                Some(cz::mem_guard::Close::Background(pos)) => {
                    let evicted = wl_apps.remove(pos);
                    let (evicted_name, evicted_place, evicted_size) =
                        (evicted.name.clone(), evicted.place.clone(), evicted.size);
                    eprintln!(
                        "app            mem-guard evicted background {} (MemAvailable={} MiB, SwapFree={} MiB)",
                        evicted_name, avail, swap_free
                    );
                    attention.remove(&evicted_name);
                    recents.close(&evicted_name);
                    drop(evicted);
                    if let Some(h) = host.as_mut() {
                        h.release(evicted_place, evicted_size.0, evicted_size.1);
                    }
                }
                Some(cz::mem_guard::Close::Front(pos)) => {
                    let gone = wl_apps.remove(pos);
                    let (gone_name, gone_title, gone_place, gone_size) =
                        (gone.name.clone(), gone.title.clone(), gone.place.clone(), gone.size);
                    eprintln!(
                            "app            mem-guard closed runaway {} (MemAvailable={} MiB, SwapFree={} MiB)",
                            gone_name, avail, swap_free
                        );
                    attention.remove(&gone_name);
                    recents.close(&gone_name);
                    drop(gone);
                    if let Some(h) = host.as_mut() {
                        h.release(gone_place, gone_size.0, gone_size.1);
                    }
                    wl_front = None;
                    was_app_panel = true;
                    dialog = Some(Dialog {
                        lines: vec![
                            gone_title,
                            "Closed (low memory)".into(),
                            "512 MB RAM guard".into(),
                        ],
                        left: "Back",
                        right: "",
                        act: DialogAct::None,
                    });
                    screen.set_screen(launched_from);
                    window.request_redraw();
                }
                None => {}
            }
        }
        #[cfg(feature = "wayland")]
        if wl_apps.is_empty() && deps.is_none() && host.is_some() {
            eprintln!("host           no hosted apps running, stopping compositor");
            attention.clear();
            focused_place = None;
            host = None;
        }

        #[cfg(feature = "remote")]
        let active_viewers = web.as_ref().map_or(0, |v| v.viewers());
        #[cfg(not(feature = "remote"))]
        let active_viewers = 0usize;
        let just_woke_lcd = cz.backlight.take_just_woke();
        #[cfg(feature = "remote")]
        if let Some(view) = web.as_ref() {
            view.set_dark(cz.backlight.key_only_wakes());
        }

        if screen.get_screen() == Screen::Menu
            && menus::lists_tunnel_profiles(stack.last().unwrap().0)
            && (!cz.backlight.asleep() || active_viewers > 0)
        {
            cz::tunnel::watch_profiles();
        }

        // Apps that are never frozen are told here when nobody sees them, and the one in
        // front may ask for a dim panel.
        #[cfg(feature = "wayland")]
        {
            let lit = !cz.backlight.asleep();
            let mut dim = false;
            if let Some((dir, _)) = host.as_ref().map(flipper_ui::sway::Host::display) {
                for app in wl_apps.iter_mut() {
                    let front = wl_front.as_deref() == Some(app.name.as_str());
                    let card =
                        switcher.as_ref().is_some_and(|sw| sw.shown().contains(&app.name.as_str()));
                    let pid = app.session.pid();
                    if app.audio || app.is_bundle || cz::app_notes::wants_active(dir, pid) {
                        let seen = !lock.locked && (lit || active_viewers > 0) && (front || card);
                        cz::app_notes::tell_hidden(dir, pid, !seen, &mut app.told_hidden);
                    }
                    if app.raw_keyboard {
                        let behind = !front || lock.locked;
                        cz::app_notes::tell_behind(dir, pid, behind, &mut app.told_behind);
                    }
                    dim |= !lock.locked && front && lit && cz::app_notes::wants_dim(dir, pid);
                }
            }
            if !bench {
                flipper_ui::leds::cz::dim_backlight(dim);
            }
        }

        // A launch on the last turn means everything still queued predates the app that
        // now has the panel: dropped rather than delivered, because Back and AppSwitch
        // put the front app away and would have retired this one before it ever drew.
        // Emptied here, above the block that consumes the queue: below it, which is
        // where this started, the keys had already been delivered.
        if drop_pending {
            drop_pending = false;
            pending_input.clear();
            pending_remote.clear();
            #[cfg(feature = "remote")]
            pending_remote_raw.clear();
        }

        // A terminal hidden with Alt+Tab: the switcher opens over it at once, as a Tab
        // tapped over an app would. Below the clearing just above, which a launch asks
        // for and which would drop it.
        if let Some((name, last)) = cz::fb_handoff::take_switch_ask() {
            let title = apps
                .iter()
                .find(|a| a.app_id() == name)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| name.clone());
            recents.open_titled(&name, &title, flipper_ui::switcher::Kind::App);
            if !last.is_empty() {
                recents.snapshot(&name, std::sync::Arc::new(last));
            }
            fb_front = Some(name);
            pending_input.push(flipper_ui::KeyEvent { key: FlipperKey::AppSwitch, down: true });
        }

        // The battery, the radios and the modem. Above the front-app block, because
        // an app that borrows the status bar wears what this reads: polled below it,
        // the borrowed bar was lifted once at launch and then said the same thing for
        // as long as the app was in front. Skipped while the LCD is asleep with nobody
        // watching remotely so `nl80211` and sysfs sleep undisturbed.
        if !cz.backlight.asleep() || active_viewers > 0 || just_woke_lcd {
            if let Some(now) = status.poll() {
                #[cfg(feature = "wayland")]
                {
                    // The bar an app wears over its own frame is drawn from this, so it is
                    // worth lifting again now and not before.
                    strip_for = None;
                }
                apply_status(&screen, now);
                if menus::is_network_menu(stack.last().unwrap().0)
                    && screen.get_screen() == Screen::Menu
                {
                    menus::apply_stack(&screen, &stack, &net_now);
                }
                let log_key = (
                    now.battery,
                    now.charging,
                    now.ethernet,
                    now.wifi_connected,
                    now.modem_available,
                );
                if last_logged_status != Some(log_key) {
                    last_logged_status = Some(log_key);
                    eprintln!(
                        "status         battery {}% charging={} eth={:?} wifi={} modem={}",
                        now.battery,
                        now.charging,
                        now.ethernet,
                        now.wifi_connected,
                        now.modem_available
                    );
                }
            }
        }
        if sleeping_bat_touch.elapsed() >= Duration::from_secs(30) {
            sleeping_bat_touch = Instant::now();
            flipper_ui::battery::touch_cache();
        }
        tunnel_battery.poll();
        {
            let (bat_pct, bat_charging) = flipper_ui::status::battery();
            if low_battery.observe_at(bat_pct, bat_charging, cz::low_battery::threshold())
                == cz::low_battery::Update::Close
                && dialog.as_ref().is_some_and(|d| d.act == DialogAct::LowBattery)
            {
                dialog = None;
                if press.dialog_slot() >= 0 {
                    press.cancel();
                }
                if screen.get_backdrop() {
                    screen.set_backdrop(false);
                }
                #[cfg(feature = "wayland")]
                if let Some(prev) = low_bat_prev_wl.take() {
                    if wl_front.is_none() && wl_apps.iter().any(|a| a.name == prev) {
                        wl_front = Some(prev);
                        wl_fresh = true;
                        was_app_panel = true;
                    }
                }
                window.request_redraw();
                eprintln!("battery        charger connected -> closed low-battery popup");
            }
        }
        if just_woke_lcd && screen.get_screen() == Screen::Idle {
            cz::idle_badges::refresh(&screen);
            idle.refresh_sensors();
            idle.set_power(flipper_ui::status::power_flow_soon());
            idle.refresh_links();
            link_scroll = apply_idle(&screen, &idle, link_scroll);
            sensor_poll = Instant::now();
            link_poll = Instant::now();
        }

        // The browser view's retry is machine work too: a port busy at startup frees
        // up on its own, and waiting for the panel to come back before noticing meant
        // a long app session ran deaf to the end of it.
        // A port that was taken at startup will not stay taken: the usual cause is
        // an older instance still shutting down, and the endpoint carries the two
        // keys the compositor reserves for us, so keep trying rather than running on
        // half deaf.
        let fs_changed = cz.cfg_watch.poll_changed();
        if fs_changed {
            if menus::is_security_menu(stack.last().unwrap().0) {
                cz::security::redraw_status();
            }
            cz::security::refresh_settings();
            cz.cfg_dirty = true;
            if let Some(now) = status.refresh_now() {
                #[cfg(feature = "wayland")]
                {
                    strip_for = None;
                }
                apply_status(&screen, now);
                if screen.get_screen() == Screen::Menu {
                    menus::apply_stack(&screen, &stack, &net_now);
                }
            }
        }
        if cz.cfg_dirty {
            let previous = flipper_ui::theme_choice::current();
            let choice = flipper_ui::theme_choice::load();
            if choice != previous {
                flipper_ui::apply_slint_palette!(
                    screen.global::<flipper_ui::ui::FlipperTheme>(),
                    choice.palette()
                );
                if screen.get_screen() == Screen::Menu {
                    menus::apply_stack(&screen, &stack, &net_now);
                }
                window.request_redraw();
            }
            flipper_ui::scale::load_mode();
            flipper_ui::leds::cz::reload_lcd_timeout();
            let prev_power = flipper_ui::status::power_unit();
            let prev_temp = flipper_ui::status::temp_unit();
            if flipper_ui::status::load_power_unit() != prev_power
                || flipper_ui::status::load_temp_unit() != prev_temp
            {
                link_scroll = apply_idle(&screen, &idle, link_scroll);
                detail_dirty = true;
                if screen.get_screen() == Screen::Menu {
                    menus::apply_stack(&screen, &stack, &net_now);
                }
                window.request_redraw();
            }
        }
        #[cfg(feature = "remote")]
        if remote.is_some() {
            if web.is_none() && rebind.elapsed() >= Duration::from_secs(5) {
                rebind = Instant::now();
                let addr = remote.clone().unwrap_or_default();
                let dir = assets_dir.clone();
                if let Ok(view) = flipper_ui::remote::RemoteView::bind(&addr, dir) {
                    eprintln!("remote view    http://{}/ (bound on retry)", view.addr());
                    web = Some(view);
                }
            }
        } else {
            let follows_interfaces = cz
                .active_kvm_cfg
                .as_ref()
                .is_some_and(|(m, _)| *m == flipper_ui::leds::cz::WebKvmMode::Usb)
                && rebind.elapsed() >= Duration::from_secs(5);
            if cz.kvm_sync_now || fs_changed || follows_interfaces {
                cz.kvm_sync_now = false;
                rebind = Instant::now();
                sync_managed_web_kvm(&mut web, &mut cz.active_kvm_cfg, &assets_dir);
                if web.is_none() {
                    app_frame_seen.clear();
                }
            }
        }
        if cz.cfg_dirty {
            let posture = flipper_ui::leds::cz::posture();
            if posture != cz.last_posture_shown {
                cz.last_posture_shown = posture;
                link_scroll = apply_idle(&screen, &idle, link_scroll);
                if screen.get_screen() == Screen::Menu {
                    menus::apply_stack(&screen, &stack, &net_now);
                }
            }
        }

        // Housekeeping that belongs to the machine rather than to the screen, and so
        // runs whoever owns the panel. It sits above the front-app section because that
        // section ends in a `continue` once an app is drawing: anything below it is
        // skipped for as long as an app is in front. A launch waiting on its dependency
        // check was skipped exactly that way, so `flipctl open` on a second app answered
        // "starting" and then never started it until a key press took the loop down the
        // other path.
        // Every app is a client of one compositor, so a compositor fault is not one
        // app's problem but all of them at once. Said plainly rather than left as a
        // panel of dead cards, and the next launch starts a new one.
        #[cfg(feature = "wayland")]
        if host.as_mut().is_some_and(|h| !h.alive()) {
            let lost: Vec<String> = wl_apps.iter().map(|a| a.name.clone()).collect();
            eprintln!(
                "host           the compositor died, taking {} with it",
                if lost.is_empty() { "no apps".into() } else { lost.join(", ") }
            );
            for name in &lost {
                recents.close(name);
            }
            wl_apps.clear();
            low_bat_prev_wl = None;
            host = None;
            if wl_front.is_some() {
                wl_front = None;
                screen.set_screen(launched_from);
                window.request_redraw();
            }
        }

        match deps.take() {
            Some(Deps::Checking(idx, rx)) => match rx.try_recv() {
                Ok(m) if m.is_empty() => {
                    // Nothing missing: start it, no questions.
                    if let Some(entry) = apps.get(idx as usize) {
                        {
                            let _ = entry;
                            // Back comes back to where begin_app! said it was started.
                            if matches!(launched_from, Screen::Manager | Screen::ManagerInfo) {
                                mgr_dirty = true;
                            } else {
                                launched_from = screen.get_screen();
                            }
                            #[cfg(feature = "wayland")]
                            {
                                let app_id = entry.app_id();
                                let args = take_args(&mut launch_args, &app_id);
                                wl_front = start_hosted(
                                    entry,
                                    &apps,
                                    &mut host,
                                    &mut wl_apps,
                                    &mut recents,
                                    &args,
                                );
                                wl_since = Instant::now();
                                wl_drawn = false;
                                wl_fresh = true;
                                // As above: a press that predates the app is not a
                                // request to leave it.
                                drop_pending = true;
                                if wl_front.is_some() {
                                    recents.open_titled(
                                        &app_id,
                                        &entry.name,
                                        flipper_ui::switcher::Kind::App,
                                    );
                                    continue;
                                }
                            }
                            continue;
                        }
                    }
                }
                Ok(m) => {
                    eprintln!(
                        "app            {} needs {}",
                        apps.get(idx as usize).map_or("?", |a| a.name.as_str()),
                        m.summary()
                    );
                    // Name what is being agreed to: consenting to an install
                    // without being told what is not consent.
                    let count = m.apt.len();
                    let mut lines = vec![format!(
                        "Install {count} package{}?",
                        if count == 1 { "" } else { "s" }
                    )];
                    lines.extend(dialog_wrap(&m.apt));
                    dialog = Some(Dialog {
                        lines,
                        left: "Cancel",
                        right: "Install",
                        act: DialogAct::InstallDeps,
                    });
                    deps = Some(Deps::Asking(idx, m));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    deps = Some(Deps::Checking(idx, rx));
                }
                Err(_) => {}
            },
            Some(Deps::Installing(idx, log_rx, done_rx)) => {
                while let Ok(line) = log_rx.try_recv() {
                    deps_log.extend(wrap_log(&line));
                }
                match done_rx.try_recv() {
                    Ok(Err(why)) if why == flipper_ui::admin::CANCELLED => {
                        if let Some(entry) = apps.get(idx as usize) {
                            recents.close(&entry.name);
                        }
                        if !deps_detached {
                            screen.set_screen(launched_from);
                        }
                        deps_missing = None;
                        deps_log.clear();
                    }
                    Ok(result) => {
                        if let Err(e) = &result {
                            eprintln!("app            install failed: {e}");
                            // Only when it is not already there: stderr is
                            // streamed into the log, so the reason for a failed
                            // apt run has usually been shown once already and the
                            // title says it failed.
                            if !deps_log.iter().any(|l| e.contains(l.trim())) {
                                deps_log.extend(wrap_log(e));
                            }
                        }
                        if deps_detached {
                            // Done, so the log is worth seeing again: this is where Ready or
                            // Failed is said, and where the Run key sits. Not over a hosted
                            // app, though -- taking the panel from something the user is
                            // using, to announce a build, is worse than letting them come
                            // back to it through the card.
                            #[cfg(feature = "wayland")]
                            let busy = wl_front.is_some();
                            #[cfg(not(feature = "wayland"))]
                            let busy = false;
                            eprintln!(
                                "app            {} finished while its log was hidden: {}{}",
                                apps.get(idx as usize).map_or("?", |a| a.name.as_str()),
                                if result.is_ok() { "ok" } else { "failed" },
                                if busy { ", staying hidden" } else { ", showing it" }
                            );
                            deps_detached = busy;
                        }
                        deps = Some(Deps::Done(idx, result));
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        deps = Some(Deps::Installing(idx, log_rx, done_rx));
                    }
                    Err(_) => deps = Some(Deps::Done(idx, Err("install thread died".into()))),
                }
            }
            other => deps = other,
        }

        if let Some(list) = boot_apps.poll() {
            eprintln!(
                "apps           {} found: {:?}",
                list.len(),
                list.iter().map(|a| &a.name).collect::<Vec<_>>()
            );
            apps = list;
            apps_dirty = true;
            mgr_dirty = true;
        }

        // The browser page can install and remove too, and it is a different thread
        // with no idea what is on the panel. It is told what is running, so it
        // refuses to delete one of those, and it says when it has changed the
        // folder, so the list here is looked at again rather than going stale.
        #[cfg(feature = "remote")]
        if let Some(view) = web.as_ref() {
            #[cfg(feature = "wayland")]
            view.set_running(wl_apps.iter().map(|a| a.name.clone()).collect());
            #[cfg(not(feature = "wayland"))]
            view.set_running(Vec::new());
            if view.take_apps_changed() {
                let _ = boot_apps.discover_now();
                apps = flipper_ui::bundle::discover_all(&flipper_ui::bundle::roots());
                apps_dirty = true;
                if let Shop::Open(offers) = &shop {
                    mgr_offers = offer_labels(offers, &flipper_ui::bundle::roots());
                }
                mgr_dirty = true;
                eprintln!("apps           {} found after a change from the page", apps.len());
            }
        }

        // An app the page asked to start. Taken out of the borrow first, because
        // starting one touches half the loop's state, and then run through exactly
        // the path a key press takes: the runtime check and the question about
        // missing packages are the same whoever pressed it.
        #[cfg(feature = "remote")]
        {
            let from_page = web.as_ref().and_then(|view| view.take_launch());
            if let Some(key) = from_page {
                if boot_apps.in_flight() {
                    apps = boot_apps.discover_now();
                    apps_dirty = true;
                    mgr_dirty = true;
                }
                match apps.iter().position(|a| a.key == key) {
                    Some(at) => {
                        eprintln!("apps           starting {key} from the page");
                        let _ = begin_app!(at as i32);
                    }
                    None => {
                        eprintln!("apps           the page asked for {key}, which is not here")
                    }
                }
            }
        }

        // The catalogue, whenever the thread that asked for it has an answer. Here
        // rather than in the key handler because it arrives on its own schedule and
        // the tab is showing a notice until it does.
        if let Shop::Opening(rx) = &shop {
            use std::sync::mpsc::TryRecvError;
            match rx.try_recv() {
                Ok(Ok(offers)) => {
                    eprintln!("apps           catalogue: {} on offer", offers.len());
                    mgr_offers = offer_labels(&offers, &flipper_ui::bundle::roots());
                    mgr_pickable = true;
                    shop = Shop::Open(offers);
                    mgr_dirty = true;
                }
                Ok(Err(e)) => {
                    eprintln!("apps           catalogue: {e:?}");
                    mgr_offers = offer_notice(&e.short());
                    mgr_pickable = false;
                    shop = Shop::Shut;
                    mgr_dirty = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    mgr_offers = offer_notice("the app catalogue did not answer");
                    mgr_pickable = false;
                    shop = Shop::Shut;
                    mgr_dirty = true;
                }
            }
        }

        // An install under way. The dialog it was confirmed in is also where it
        // reports, so the question turns into progress in place.
        if let Some(inst) = &mut installing {
            use flipper_ui::app::human_size;
            use std::sync::mpsc::TryRecvError;
            let mut ended = None;
            loop {
                match inst.rx.try_recv() {
                    Ok(Step::Begin(name, at, of)) => {
                        inst.name = name;
                        inst.at = at;
                        inst.of = of;
                        inst.so_far = 0;
                    }
                    Ok(Step::Fetching(so_far, total)) => {
                        inst.so_far = so_far;
                        inst.total = total;
                    }
                    Ok(Step::Failed(e)) => {
                        ended = Some(Err(e));
                        break;
                    }
                    Ok(Step::Done) => {
                        ended = Some(Ok(()));
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        ended = Some(Err("the install stopped".into()));
                        break;
                    }
                }
            }
            match ended {
                None => {
                    let which = if inst.of > 1 {
                        format!("{} ({} of {})", inst.name, inst.at + 1, inst.of)
                    } else {
                        inst.name.clone()
                    };
                    dialog = Some(Dialog {
                        lines: vec![
                            which,
                            format!(
                                "{} of {}",
                                human_size(inst.so_far),
                                human_size(inst.total.max(inst.so_far))
                            ),
                        ],
                        left: "",
                        right: "",
                        act: DialogAct::None,
                    });
                }
                Some(outcome) => {
                    let name = inst.name.clone();
                    installing = None;
                    // Whatever happened, something may now be on disk that was not
                    // before: a queue can fail on its second file with its first one
                    // installed, so the lists are rebuilt either way.
                    let _ = boot_apps.discover_now();
                    apps = flipper_ui::bundle::discover_all(&flipper_ui::bundle::roots());
                    apps_dirty = true;
                    if let Shop::Open(offers) = &shop {
                        mgr_offers = offer_labels(offers, &flipper_ui::bundle::roots());
                    }
                    mgr_dirty = true;
                    if screen.get_screen() == Screen::Menu {
                        menus::apply_stack(&screen, &stack, &net_now);
                    }
                    match outcome {
                        Ok(()) => {
                            eprintln!("apps           {name} installed");
                            // Said rather than implied. The row behind this changes
                            // to "installed" either way, but a download that ends in
                            // the dialog simply vanishing reads as one that gave up.
                            // It closes by itself once read, since nothing is asked.
                            say!(vec![name, "installed".into()], NOTICE_FOR);
                        }
                        Err(e) => {
                            eprintln!("apps           {name} not installed: {e}");
                            let words: Vec<String> =
                                e.split(' ').map(str::to_string).collect::<Vec<_>>();
                            let mut lines = vec![name];
                            lines.extend(dialog_wrap(&words));
                            dialog = Some(Dialog {
                                lines,
                                left: "Back",
                                right: "",
                                act: DialogAct::None,
                            });
                        }
                    }
                }
            }
        }

        if let Some(rx) = &vnc_change {
            let result = rx.try_recv();
            if result != Err(std::sync::mpsc::TryRecvError::Empty) {
                vnc_change = None;
                if let Ok(why) = result {
                    eprintln!("desktop        {why}");
                    vnc_failed = Some(why);
                }
                cz::security::audit_again();
                if screen.get_screen() == Screen::Menu {
                    menus::apply_stack(&screen, &stack, &net_now);
                    window.request_redraw();
                }
            }
        }
        if dialog.is_none() && screen.get_screen() == Screen::Menu {
            if let Some(why) = vnc_failed.take() {
                let words: Vec<String> = why.split(' ').map(str::to_string).collect();
                dialog = Some(Dialog {
                    lines: dialog_wrap(&words),
                    left: "Back",
                    right: "",
                    act: DialogAct::None,
                });
                window.request_redraw();
            }
        }

        if let Some(rx) = &dialog_soon {
            match rx.try_recv() {
                Ok(found) => {
                    dialog_soon = None;
                    dialog_soon_since = None;
                    if let Some(now) = status.refresh_now() {
                        apply_status(&screen, now);
                    }
                    // Only where it was asked for: a menu with no other dialog up.
                    let dialog_free =
                        dialog.as_ref().is_none_or(|d| d.act == DialogAct::LowBattery);
                    if dialog_free && screen.get_screen() == Screen::Menu {
                        menus::apply_stack(&screen, &stack, &net_now);
                        screen.set_menu_buttons(menus::labels(&menus::menu_buttons(
                            stack.last().unwrap().0,
                            selected,
                        )));
                        dialog = Some(found);
                        window.request_redraw();
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    dialog_soon = None;
                    dialog_soon_since = None;
                    if let Some(now) = status.refresh_now() {
                        apply_status(&screen, now);
                    }
                    if screen.get_screen() == Screen::Menu {
                        menus::apply_stack(&screen, &stack, &net_now);
                        screen.set_menu_buttons(menus::labels(&menus::menu_buttons(
                            stack.last().unwrap().0,
                            selected,
                        )));
                        window.request_redraw();
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        if qr_session.is_some() && screen.get_screen() != Screen::Menu {
            qr_session = None;
            cz::qr_scanner::QrScanSession::apply(&screen, None);
            window.request_redraw();
        }
        if let Some(session) = qr_session.as_mut() {
            match session.poll(timing::SPIN_FRAME_MS) {
                cz::qr_scanner::SessionPoll::Unchanged => {}
                cz::qr_scanner::SessionPoll::Redraw => {
                    cz::qr_scanner::QrScanSession::apply(&screen, qr_session.as_ref());
                    window.request_redraw();
                }
                cz::qr_scanner::SessionPoll::Closed(result) => {
                    qr_session = None;
                    cz::qr_scanner::QrScanSession::apply(&screen, None);
                    if let Some(import) = result {
                        menus::apply_stack(&screen, &stack, &net_now);
                        screen.set_menu_buttons(menus::labels(&menus::menu_buttons(
                            stack.last().unwrap().0,
                            selected,
                        )));
                        dialog = Some(match import {
                            cz::qr_scanner::Import::Message(lines) => {
                                Dialog { lines, left: "OK", right: "", act: DialogAct::None }
                            }
                            cz::qr_scanner::Import::PublicKey { key, fingerprint } => Dialog {
                                lines: vec![
                                    "Allow SSH login? SHA256".into(),
                                    fingerprint[..22].into(),
                                    fingerprint[22..].into(),
                                ],
                                left: "Cancel",
                                right: "Allow",
                                act: DialogAct::AuthorizeKey(key),
                            },
                        });
                    }
                    window.request_redraw();
                }
            }
        }

        if let Some(rx) = &harden {
            match rx.try_recv() {
                Ok(result) => {
                    harden = None;
                    match result {
                        Ok(lines) => {
                            eprintln!("security       {}", lines.join(" "));
                            let brief = lines.len() == 1;
                            if brief {
                                notice =
                                    Some((lines.clone(), Instant::now() + Duration::from_secs(2)));
                            }
                            // A brief one leaves a dialog opened since alone.
                            if !brief || dialog.as_ref().is_none_or(is_rotating) {
                                dialog = Some(Dialog {
                                    lines,
                                    left: "OK",
                                    right: "",
                                    act: DialogAct::None,
                                });
                            }
                        }
                        Err(cz::security::Refused { heading, why }) => {
                            eprintln!("security       change refused: {why}");
                            let words: Vec<String> = why.split(' ').map(str::to_string).collect();
                            let mut lines = vec![heading.to_string()];
                            lines.extend(dialog_wrap(&words));
                            dialog = Some(Dialog {
                                lines,
                                left: "Back",
                                right: "",
                                act: DialogAct::None,
                            });
                        }
                    }
                    if screen.get_screen() == Screen::Menu {
                        redraw_rows!();
                    }
                    window.request_redraw();
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    harden = None;
                    dialog = dialog.take().filter(|d| !is_rotating(d));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        if !lock.locked {
            let mut failure = None;
            if let Some(rx) = &power {
                match rx.try_recv() {
                    Ok(why) => {
                        failure = Some(why);
                        power = None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => power = None,
                    Err(_) => {}
                }
            }
            if let Some((sim, rx)) = &modem_change {
                if let Ok(result) = rx.try_recv() {
                    let sim = *sim;
                    modem_change = None;
                    match result {
                        Err(e) => failure = Some(e.to_string()),
                        Ok(()) => {
                            if let Some(detail::Live::Modem(m)) = live.as_mut() {
                                if sim {
                                    m.forget_card();
                                    m.page = flipper_ui::modem::Page::Main;
                                    screen.set_breadcrumb(
                                        menus::crumb(&stack, menus::Detail::Modem.title())
                                            .as_str()
                                            .into(),
                                    );
                                }
                                if sim || !flipper_ui::mm::m2_blocked() {
                                    m.switched();
                                }
                                detail_dirty = true;
                            }
                        }
                    }
                }
            }
            if let Some(why) = failure.filter(|s| s != flipper_ui::admin::CANCELLED) {
                dialog = Some(Dialog {
                    lines: dialog_wrap(
                        &why.split_whitespace().map(str::to_string).collect::<Vec<_>>(),
                    ),
                    left: "Back",
                    right: "",
                    act: DialogAct::None,
                });
            }
        }

        if let Some((name, rx)) = uninstalling.as_ref().filter(|_| !lock.locked) {
            use std::sync::mpsc::TryRecvError;
            let ended = match rx.try_recv() {
                Ok(res) => Some(res),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    Some(Err(std::io::Error::other("uninstall stopped")))
                }
            };
            if let Some(res) = ended {
                let name = name.clone();
                uninstalling = None;
                match res {
                    Ok(()) => {
                        eprintln!("apps           {name} uninstalled");
                        recents.close(&name);
                        let _ = boot_apps.discover_now();
                        apps = flipper_ui::bundle::discover_all(&flipper_ui::bundle::roots());
                        apps_dirty = true;
                        if let Shop::Open(offers) = &shop {
                            mgr_offers = offer_labels(offers, &flipper_ui::bundle::roots());
                        }
                        mgr_info = None;
                        mgr_selected = mgr_selected.min((apps.len() as i32 - 1).max(0));
                        mgr_scroll = 0;
                        apply_manager(
                            &screen,
                            &apps,
                            &mgr_offers,
                            mgr_pickable,
                            mgr_install,
                            mgr_selected,
                            mgr_scroll,
                        );
                        screen.set_screen(Screen::Manager);
                        say!(vec![name, "uninstalled".into()], NOTICE_FOR);
                    }
                    Err(e) if e.to_string() == flipper_ui::admin::CANCELLED => dialog = None,
                    Err(e) => {
                        eprintln!("apps           {name} kept: {e}");
                        let words: Vec<String> =
                            e.to_string().split(' ').map(str::to_string).collect();
                        let mut lines = vec![name];
                        lines.extend(dialog_wrap(&words));
                        dialog =
                            Some(Dialog { lines, left: "Back", right: "", act: DialogAct::None });
                    }
                }
            }
        }

        if low_battery.is_showing()
            && !dialog.as_ref().is_some_and(|d| d.act == DialogAct::LowBattery)
        {
            low_battery.notify_preempted();
            if screen.get_backdrop() {
                screen.set_backdrop(false);
            }
            #[cfg(feature = "wayland")]
            if let Some(prev) = low_bat_prev_wl.take() {
                if wl_front.is_none() && wl_apps.iter().any(|a| a.name == prev) {
                    wl_front = Some(prev);
                    wl_fresh = true;
                    was_app_panel = true;
                }
            }
        }
        {
            #[cfg(feature = "wayland")]
            let wl_ready = match wl_front.as_deref() {
                Some(front) => {
                    wl_drawn
                        && !matches!(kb_for, KbFor::App { .. })
                        && wl_apps
                            .iter()
                            .find(|a| a.name == front)
                            .is_some_and(|a| !a.session.vkb_active())
                }
                None => true,
            };
            #[cfg(not(feature = "wayland"))]
            let wl_ready = true;
            let cur_screen = screen.get_screen();
            let can_show_low_bat = !bench
                && !auto
                && !lock.locked
                && !lock.sealed
                && !lock.want_now
                && lock.tab_down_since.is_none()
                && !confirm_lock
                && change_password.is_none()
                && confirm_for.is_none()
                && dialog.as_ref().is_none_or(|d| d.act == DialogAct::LowBattery)
                && dialog_soon.is_none()
                && dropdown.is_none()
                && qr_session.is_none()
                && screen.get_text_page_title().is_empty()
                && switcher.is_none()
                && cur_screen != Screen::Switcher
                && kb.is_none()
                && cur_screen != Screen::TextInput
                && matches!(wifi_modal, wifi::Modal::None)
                && (cur_screen != Screen::Detail || !detail_qr)
                && installing.is_none()
                && uninstalling.is_none()
                && (deps.is_none() || deps_detached)
                && harden.is_none()
                && power.is_none()
                && modem_change.is_none()
                && !cz::update_lock::is_locked(live.as_ref())
                && !press.showing()
                && arrow.is_none()
                && wl_ready;
            if let Some((lvl, pct)) = low_battery.poll_show(can_show_low_bat) {
                let was_asleep = cz.backlight.asleep();
                cz.backlight.wake(Instant::now());
                if let Some(now) = status.refresh_now() {
                    #[cfg(feature = "wayland")]
                    {
                        strip_for = None;
                    }
                    apply_status(&screen, now);
                }
                if was_asleep && cur_screen == Screen::Idle {
                    cz::idle_badges::refresh(&screen);
                    idle.refresh_sensors();
                    idle.set_power(flipper_ui::status::power_flow_soon());
                    idle.refresh_links();
                    link_scroll = apply_idle(&screen, &idle, link_scroll);
                    sensor_poll = Instant::now();
                    link_poll = Instant::now();
                }
                #[cfg(feature = "wayland")]
                if let Some(front) = wl_front.take() {
                    if let Some(app) = wl_apps.iter_mut().find(|a| a.name == front) {
                        for key in wl_held.drain(..) {
                            app.session.key(app.key_code(key), false);
                        }
                        app.session.release_ext();
                    }
                    low_bat_prev_wl = Some(front);
                    screen.set_backdrop(true);
                    was_app_panel = true;
                }
                dialog = Some(Dialog {
                    lines: cz::low_battery::dialog_lines(lvl, pct),
                    left: cz::low_battery::DISMISS_LABEL,
                    right: "",
                    act: DialogAct::LowBattery,
                });
                press.cancel();
                window.request_redraw();
                eprintln!("battery        showing {lvl:?} battery popup ({pct}%)");
            }
            #[cfg(feature = "wayland")]
            let in_app = wl_front.is_some();
            #[cfg(not(feature = "wayland"))]
            let in_app = false;
            if can_show_low_bat && !in_app && dialog.is_none() && cz::restart_notice::take_ask() {
                dialog = Some(Dialog {
                    lines: cz::restart_notice::dialog_lines(&detail::AboutInfo::load().version),
                    left: cz::restart_notice::LATER,
                    right: cz::restart_notice::REBOOT,
                    act: DialogAct::RebootNow,
                });
                press.cancel();
                window.request_redraw();
                eprintln!("update         asking to restart the device");
            }
            if !in_app && dialog.is_none() {
                if let Some(detail::Live::QrFerry(ferry)) = live.as_mut() {
                    if let Some(why) = ferry.take_notice() {
                        let lines = why
                            .lines()
                            .flat_map(|l| {
                                dialog_wrap(&l.split(' ').map(str::to_string).collect::<Vec<_>>())
                            })
                            .map(|l| flipper_ui::font::fit(&l, DIALOG_TEXT_W))
                            .collect();
                        dialog =
                            Some(Dialog { lines, left: "Back", right: "", act: DialogAct::None });
                        window.request_redraw();
                    }
                }
            }
            if can_show_low_bat && !in_app && dialog.is_none() {
                if let Some(lines) = cz::vault::take_notice() {
                    dialog = Some(Dialog { lines, left: "Back", right: "", act: DialogAct::None });
                    press.cancel();
                    window.request_redraw();
                }
            }
        }

        // The Apps list, drawn again once it is the screen: after a rediscovery, or
        // the first time it is shown at all. Flag-driven rather than every pass,
        // because handing Slint a fresh model is a change even when the rows are
        // identical, and doing that on a still screen repaints the panel forever.
        if apps_dirty && screen.get_screen() == Screen::Apps {
            apps_dirty = false;
            let rows = app_rows(&apps, &app_path);
            app_selected = app_selected.min((rows.len() as i32 - 1).max(0));
            app_scroll = app_scroll.min(app_selected);
            apply_app_list(
                &screen,
                &app_labels(&apps, &rows, &app_path),
                app_selected,
                &app_list_buttons(rows.len()),
                app_scroll,
                &app_path,
            );
        }

        // The manager's list, drawn again when it comes back from behind an app it
        // started: the body it draws into is the Apps screen's too.
        if mgr_dirty && screen.get_screen() == Screen::Manager {
            mgr_dirty = false;
            apply_manager(
                &screen,
                &apps,
                &mgr_offers,
                mgr_pickable,
                mgr_install,
                mgr_selected,
                mgr_scroll,
            );
        }

        // The host compositor runs with no input devices at all: flipctl holds the
        // buttons, so every press is forwarded, physical and simulated alike, but for
        // AppSwitch, and Back to an app that does not take it. Those two are what
        // sends an app to the background, and an app that takes Back asks for that
        // itself when it has no step left to go back.
        // Not while the USB-C question is up: it has the panel and the keys.
        #[cfg(feature = "wayland")]
        if let Some(front) = wl_front.clone().filter(|_| !matches!(kb_for, KbFor::App { .. })) {
            let (front_raw_kbd, mut front_direct_kbd, front_vkb) = wl_apps
                .iter_mut()
                .find(|a| a.name == front)
                .map(|a| {
                    let vkb = a.session.vkb_active();
                    if vkb != a.vkb_prev {
                        a.vkb_prev = vkb;
                        if vkb {
                            a.vkb_state.reset();
                            eprintln!("app            {front} upstream virtual keyboard detected -> physical 46-key bridge ON");
                        }
                    }
                    (a.raw_keyboard, a.direct_kbd, vkb)
                })
                .unwrap_or((false, false, false));
            let front_typed = wl_apps.iter().any(|a| a.name == front && a.typed_keys);
            front_direct_kbd |= front_typed;
            let mut leave = asked_leave.map(|home| if home { Away::Home } else { Away::Back });
            let takes_back = wl_apps.iter().any(|a| a.name == front && a.takes_back);
            // An external keyboard is a keyboard: an app that is not reading the keypad
            // itself, and not showing its own on-screen keyboard, gets its keys as they
            // were typed, in the system layout.
            ext_to_app =
                cz::direct_kbd::ext_nav(front_raw_kbd, front_vkb, front_typed, front_direct_kbd);
            if ext_to_app.is_some() {
                if let Some(ev_src) = input.as_mut() {
                    let mut raws = Vec::new();
                    while let Some(raw) = ev_src.poll_ext_key() {
                        raws.push(raw);
                    }
                    if let Some(app) =
                        wl_apps.iter_mut().find(|a| a.name == front).filter(|_| !raws.is_empty())
                    {
                        for raw in raws {
                            app.session.ext_key(u32::from(raw.code), raw.value != 0);
                        }
                        app.session.stir();
                    }
                }
            }
            let keeps_keys = front_raw_kbd
                && host.as_ref().zip(wl_apps.iter().find(|a| a.name == front)).is_some_and(
                    |(host, app)| cz::app_notes::wants_keys(host.display().0, app.session.pid()),
                );
            if front_raw_kbd {
                if let Some(ev_src) = input.as_mut() {
                    while let Some(tev) = ev_src.poll_typed() {
                        if tev == flipper_ui::evdev::TypedEvent::Esc
                            && cz::direct_kbd::leaves_raw(FlipperKey::Back, keeps_keys, false)
                        {
                            leave.get_or_insert(Away::Back);
                        }
                    }
                }
                for event in pending_input.drain(..) {
                    if event.down
                        && event.key == FlipperKey::AppSwitch
                        && cz::direct_kbd::leaves_raw(event.key, keeps_keys, alt_tab)
                    {
                        leave = Some(Away::Deck);
                    }
                }
            } else if front_vkb {
                let mut typed_events = Vec::new();
                if let Some(ev_src) = input.as_mut() {
                    while let Some(tev) = ev_src.poll_typed() {
                        typed_events.push(tev);
                    }
                }
                #[cfg(feature = "remote")]
                for raw in pending_remote_raw.drain(..).filter(|r| r.down) {
                    match cz::vkb::from_remote(raw.evdev, raw.ch) {
                        Some(Ok(tev)) => typed_events.push(tev),
                        Some(Err(cz::vkb::Leave)) => leave = Some(Away::Deck),
                        None => {}
                    }
                }
                if let Some(app) = wl_apps.iter_mut().find(|a| a.name == front) {
                    for tev in typed_events {
                        app.vkb_state.type_event(tev);
                    }
                    // A Shift too soon after the last one is held for a later turn, so
                    // the app does not read the two as a double tap.
                    let keys = app.vkb_state.ready(Instant::now());
                    if !keys.is_empty() {
                        app.session.tap_flipper_keys(&keys);
                        app.session.stir();
                    }
                }
                for event in pending_input.drain(..).chain(pending_remote.drain(..)) {
                    if event.down && event.key == FlipperKey::AppSwitch {
                        leave = Some(Away::Deck);
                    }
                }
            } else if let Some(ev_src) = input.as_mut() {
                let mut typed_events = Vec::new();
                while let Some(tev) = ev_src.poll_typed() {
                    typed_events.push(tev);
                }
                for tev in typed_events {
                    use flipper_ui::evdev::TypedEvent;
                    if !front_typed
                        && matches!(tev, TypedEvent::F4 | TypedEvent::F5 | TypedEvent::F7)
                    {
                        continue;
                    }
                    // Fn+V starts typing too: the app opens its field to paste in.
                    let paste = tev == flipper_ui::evdev::TypedEvent::CtrlChar('V');
                    if !front_typed
                        && (tev == flipper_ui::evdev::TypedEvent::CtrlChar('k')
                            || (paste && !front_direct_kbd))
                    {
                        front_direct_kbd = !front_direct_kbd;
                        if let Some(app) = wl_apps.iter_mut().find(|a| a.name == front) {
                            app.direct_kbd = front_direct_kbd;
                            app.session.stir();
                        }
                        wl_fresh = true;
                        eprintln!(
                            "app            {front} direct keyboard {}",
                            if front_direct_kbd { "ON" } else { "OFF" }
                        );
                        if !paste {
                            continue;
                        }
                    }
                    // The same press comes as Back, which ends the typing below.
                    if tev == flipper_ui::evdev::TypedEvent::Esc && !front_typed {
                        continue;
                    }
                    if front_direct_kbd {
                        if let Some(app) = wl_apps.iter_mut().find(|a| a.name == front) {
                            app.session.send_typed(tev);
                            app.session.stir();
                        }
                    }
                }
                if !front_direct_kbd {
                    ev_src.discard_typed();
                } else {
                    use cz::direct_kbd::WhileTyping;
                    for event in pending_input.drain(..) {
                        match cz::direct_kbd::while_typing(event.key, event.down, front_typed) {
                            Some(WhileTyping::Switch) => leave = Some(Away::Deck),
                            Some(WhileTyping::EndTyping) => {
                                if let Some(app) = wl_apps.iter_mut().find(|a| a.name == front) {
                                    app.direct_kbd = false;
                                    app.session.stir();
                                }
                                wl_fresh = true;
                                eprintln!("app            {front} direct keyboard OFF");
                            }
                            None => {}
                        }
                    }
                }
            }
            for event in pending_input.drain(..).chain(pending_remote.drain(..)) {
                if keylog {
                    eprintln!("key            {:?} down={} to {front}", event.key, event.down);
                }
                match event.key {
                    FlipperKey::AppSwitch => {
                        if event.down {
                            leave = Some(Away::Deck);
                        }
                    }
                    FlipperKey::Back if !takes_back => {
                        if event.down {
                            leave.get_or_insert(Away::Back);
                        }
                    }
                    key => {
                        if let Some(app) = wl_apps.iter_mut().find(|a| a.name == front) {
                            // A portrait app's directions are its own: the compositor turns
                            // its frame onto the glass, so the panel's up is the page's
                            // right and the d-pad has to turn with it. `Ok` and the soft
                            // row are named buttons and pass through untouched.
                            let sent = app.rotate.turn_key(key);
                            app.session.key(app.key_code(sent), event.down);
                            // What the app was given is what has to come back up: a held
                            // direction is tracked turned, or the release lands on a key
                            // the app never saw held.
                            wl_held.retain(|k| *k != sent);
                            if event.down {
                                wl_held.push(sent);
                            }
                            // The frame this press causes is the one being waited for,
                            // so the app is quick again before it draws rather than a
                            // tenth of a second afterwards.
                            app.session.stir();
                        }
                    }
                }
            }
            #[cfg(feature = "remote")]
            for raw in pending_remote_raw.drain(..) {
                if (!front_typed && !keeps_keys && raw.evdev == flipper_ui::key::code::KEY_ESC)
                    || raw.evdev == flipper_ui::key::code::KEY_TAB
                {
                    if raw.down {
                        leave = Some(if raw.evdev == flipper_ui::key::code::KEY_TAB {
                            Away::Deck
                        } else {
                            Away::Back
                        });
                    }
                } else if let Some(app) = wl_apps.iter_mut().find(|a| a.name == front) {
                    app.session.key(u32::from(raw.evdev), raw.down);
                    app.session.stir();
                }
            }

            // An app that has gone, or one that has shown nothing at all since it
            // started, must relinquish the panel BEFORE we pull or commit another
            // frame from its session, so a dying app never flashes a final black
            // unmap frame onto the physical LCD.
            let alive =
                wl_apps.iter_mut().find(|a| a.name == front).is_some_and(|a| a.session.alive());
            let silent = !wl_drawn && wl_since.elapsed() > Duration::from_secs(10);
            if !alive || silent {
                if alive {
                    eprintln!("app            {front} drew nothing in 10s, giving the panel back");
                } else {
                    eprintln!("app            {front} exited, giving the panel back");
                    if let Some(at) = wl_apps.iter().position(|a| a.name == front) {
                        let mut gone = wl_apps.remove(at);
                        if gone.session.exit_signal() == Some(libc::SIGILL) {
                            dialog = Some(Dialog {
                                lines: vec![
                                    gone.title.clone(),
                                    "ARMv8.1+ binary (SIGILL)".into(),
                                    "Incompatible with CM0".into(),
                                ],
                                left: "Back",
                                right: "",
                                act: DialogAct::None,
                            });
                        }
                        let (gone_name, gone_place, gone_size) =
                            (gone.name.clone(), gone.place.clone(), gone.size);
                        drop(gone);
                        if let Some(host) = host.as_mut() {
                            host.release(gone_place, gone_size.0, gone_size.1);
                        }
                        attention.remove(&gone_name);
                        recents.close(&gone_name);
                    }
                }
                wl_front = None;
                was_app_panel = true;
                screen.set_screen(launched_from);
                window.request_redraw();
            } else {
                // Read, fit, commit. The app draws into its own compositor, we take the
                // frame, scale it to the panel and put it there ourselves, which is what
                // makes chrome over an app, a transition between two of them and a live
                // card for one in the background all possible at all.
                for app in wl_apps.iter_mut() {
                    let on = app.name == front && (!cz.backlight.asleep() || active_viewers > 0);
                    app.session.stream(on);
                }

                if let Some(app) = wl_apps.iter_mut().find(|a| a.name == front) {
                    let read = Instant::now();
                    // Read on the app's own thread, so the next frame is being fetched
                    // while this one goes out over SPI. The first frame after coming to
                    // the front is taken as it is: an app that is not changing is still
                    // what should be on the panel.
                    let taken = if wl_fresh { app.session.latest() } else { app.session.fresh() };
                    if let Some(bytes) = taken {
                        let captured = read.elapsed();
                        wl_fresh = false;
                        // Nothing to convert and nothing to scale: the reader hands over a
                        // panel-sized greyscale frame, which is exactly what the sink takes.
                        // An app that asked for the status bar gets a copy with our own top
                        // rows painted in, which is the one case worth 36KB.
                        let (wants_status, turn, show_kbd_badge) =
                            (app.status, app.rotate, app.direct_kbd);
                        let ready: &[flipper_ui::pixel::Gray8] = if wants_status || show_kbd_badge {
                            app_view.copy_from_slice(flipper_ui::pixel::from_bytes(&bytes));
                            if wants_status {
                                paint_status(&mut app_view, &status_strip, status_long, turn);
                            }
                            if show_kbd_badge {
                                paint_direct_kbd_badge(&mut app_view);
                            }
                            &app_view
                        } else {
                            flipper_ui::pixel::from_bytes(&bytes)
                        };
                        let put = Instant::now();
                        let all = flipper_ui::pixel::Rect::new(0, 0, PANEL_W, PANEL_H);
                        if let Some(sink) = sink.as_mut().filter(|_| !lock.sealed) {
                            if let Err(e) =
                                sink.commit(flipper_ui::Frame::new(ready, PANEL_W, PANEL_H), all)
                            {
                                eprintln!("app            frame not shown: {e}");
                            }
                        }
                        if let Some(tap) = rec_tap.as_mut() {
                            tap.frame(Some(&front), ready, PANEL_W, PANEL_H);
                        }
                        // The browser view shows the panel, so it gets the same frame, and
                        // only while somebody is looking.
                        #[cfg(feature = "remote")]
                        if let Some(view) = web.as_mut() {
                            if view.viewers() > 0 {
                                let _ = view
                                    .commit(flipper_ui::Frame::new(ready, PANEL_W, PANEL_H), all);
                            }
                        }
                        // Kept for a viewer who has not connected yet. Only while the
                        // browser view is up at all, since it is a panel-sized copy.
                        #[cfg(feature = "remote")]
                        if web.is_some() {
                            app_frame_seen.clear();
                            app_frame_seen.extend_from_slice(ready);
                        }
                        app_frames += 1;
                        app_capture += captured;
                        app_commit += put.elapsed();
                        wl_drawn = true;
                        was_app_panel = true;
                        // Its card is the frame itself, shared rather than copied.
                        if front_carded.elapsed() >= Duration::from_secs(1) {
                            front_carded = Instant::now();
                            recents.snapshot(&front, bytes.clone());
                            switch_dirty = true;
                        }
                    }
                }

                // The status bar the app is borrowing, refreshed when status changes.
                if let Some(turn) = wl_apps
                    .iter()
                    .find(|a| a.name == front && a.status)
                    .map(|a| a.rotate)
                    .filter(|turn| strip_for.as_ref() != Some(&(front.clone(), *turn)))
                {
                    let lifted = if turn == flipper_ui::Rotate::None {
                        window.request_redraw();
                        render_into(&window, &mut frame).is_some() && {
                            let rows = usize::from(PANEL_W)
                                * flipper_ui::theme::metric::STATUS_BAR_H as usize;
                            status_long = PANEL_W;
                            status_strip.clear();
                            status_strip.extend_from_slice(&frame[..rows]);
                            true
                        }
                    } else {
                        match portrait_status(&window, &screen, PANEL_H) {
                            Some(strip) => {
                                status_long = PANEL_H;
                                status_strip = strip;
                                true
                            }
                            None => false,
                        }
                    };
                    if lifted {
                        strip_for = Some((front.clone(), turn));
                    }
                }

                if app_frames > 0 && app_counted.elapsed() >= Duration::from_secs(1) {
                    let secs = app_counted.elapsed().as_secs_f32();
                    if perflog {
                        eprintln!(
                            "app            {front} {:.1} fps, capture {:.1} ms, fit and commit {:.1} ms",
                            app_frames as f32 / secs,
                            app_capture.as_secs_f32() * 1000.0 / app_frames as f32,
                            app_commit.as_secs_f32() * 1000.0 / app_frames as f32,
                        );
                    }
                    app_frames = 0;
                    app_capture = Duration::ZERO;
                    app_commit = Duration::ZERO;
                    app_counted = Instant::now();
                }
            }

            if let Some(away) = leave {
                // Left running, not stopped: an app in the background is the point of
                // a switcher, and its output keeps drawing for its card.
                eprintln!("app            {front} to the background");
                was_app_panel = true;
                // Released before it goes: the Back it asked to leave on is usually
                // still down, and a release that came to us instead would leave the
                // key held in the app, which its client repeats.
                if let Some(app) = wl_apps.iter_mut().find(|a| a.name == front) {
                    for key in wl_held.drain(..) {
                        app.session.key(app.key_code(key), false);
                    }
                    app.session.release_ext();
                }
                wl_front = None;
                window.request_redraw();
                match away {
                    // The deck opens over the screen the app was started from, not
                    // over the app: Back from the deck is the way out, and it must
                    // not land back inside what it was opened over.
                    Away::Deck => {
                        before_switcher = launched_from;
                        swallow_release = Some(FlipperKey::AppSwitch);
                        switcher = Some(flipper_ui::switcher::Switcher::open(&recents, true));
                        switch_dirty = true;
                        screen.set_screen(Screen::Switcher);
                    }
                    Away::Back => screen.set_screen(launched_from),
                    Away::Home => go_home!(),
                }
            }

            // Anything that exited in the background, so its card stops claiming it
            // is running and its output goes back to the host rather than being
            // leaked, since sway can create an output and cannot destroy one.
            let mut ended: Vec<(flipper_ui::sway::Placement, (u32, u32), String)> = Vec::new();
            wl_apps.retain_mut(|a| {
                if a.session.alive() {
                    true
                } else {
                    eprintln!("app            {} exited", a.name);
                    ended.push((a.place.clone(), a.size, a.name.clone()));
                    false
                }
            });
            for (place, size, name) in ended {
                if let Some(host) = host.as_mut() {
                    host.release(place, size.0, size.1);
                }
                attention.remove(&name);
            }

            // With an app on the panel, none of flipctl's own screens are visible: not
            // on the panel, which has the app's frame, and not in the browser view,
            // which gets the same. So the rest of the loop, some two thousand lines of
            // deck rebuilds, dialog models, screen pollers and timers, is work nobody
            // can see, and it measured at about 9ms of every 29ms frame.
            //
            // Keys are collected further up, and everything else waits until the panel
            // is ours again, where taking it back forces a full repaint anyway.
            //
            // Paced before leaving, because the sleep that paces a turn is at the far
            // end of the loop and this skips it. On the panel the SPI transfer hides
            // that; headless there is nothing to wait on, and the loop spun a whole
            // core for as long as an app was in front.
            //
            // Waiting on the app's next frame rather than on the clock: a frame reaches
            // the panel as soon as it exists instead of up to a pace late, and an app
            // that has settled wakes the loop thirty times a second instead of a
            // hundred and twenty. The wait is short while frames are flowing, because
            // this is also the loop that serves the buttons, and a key cannot wait
            // longer than the frame it is meant to cause.
            // Nothing below this may be work the loop owes every turn: this `continue`
            // skips the whole rest of the body, and what has to happen whoever owns the
            // panel goes in the housekeeping section above instead.
            if leave.is_none() && wl_front.is_some() && wl_drawn {
                if bench {
                    continue;
                }
                if cz.backlight.asleep() && active_viewers == 0 {
                    pace(
                        bench,
                        input.as_ref(),
                        Duration::from_millis(500),
                        !pending_input.is_empty(),
                    );
                } else if let Some(app) =
                    wl_apps.iter().find(|a| Some(a.name.as_str()) == wl_front.as_deref())
                {
                    let cap = if app.session.still() > 30 { 33 } else { 8 };
                    app.session.wait_ready(Duration::from_millis(cap));
                } else {
                    pace(
                        bench,
                        input.as_ref(),
                        if press.showing() {
                            Duration::from_millis(2)
                        } else {
                            Duration::from_millis(16)
                        },
                        !pending_input.is_empty(),
                    );
                }
                continue;
            }
        }

        // On `Screen::TextInput`, drain physical 46-key typing (`a-z`, `0-9` including
        // `4`..`8`, `Shift`, `Sym`, `Backspace`, `Enter`, `Esc`) directly so typing a
        // Wi-Fi passphrase with digits `4`..`8` never collides with softkey slots,
        // while keeping `Fn+Arrows` and `:8899` Web Remote softkeys active!
        if screen.get_screen() == Screen::TextInput && dialog.is_none() && switcher.is_none() {
            let (typed_batch, had_phys_typed) = cz::direct_kbd::collect_typed_batch(
                &mut input,
                #[cfg(feature = "remote")]
                &mut pending_remote_raw,
            );
            for tev in typed_batch {
                if press.showing() {
                    break;
                }
                let Some(input) = kb.as_mut() else { break };
                let valid = kb_for.kind().warning(&input.text).is_empty();
                kb_dirty = true;
                let exit = match &mut kb_for {
                    KbFor::DateTime(edit) => edit.typed(tev),
                    _ => cz::direct_kbd::apply_typed_to_text_input(input, tev, valid),
                };
                if let Some(exit) = exit {
                    finish_input(&mut press, exit);
                    break;
                }
            }
            if had_phys_typed {
                pending_input.clear();
            }
        } else {
            if let Some(ev_src) = input.as_mut() {
                ev_src.discard_typed();
            }
            #[cfg(feature = "remote")]
            for raw in pending_remote_raw.drain(..) {
                if let Some(key) = FlipperKey::from_evdev(raw.evdev) {
                    pending_remote.push(flipper_ui::KeyEvent { key, down: raw.down });
                }
            }
        }

        // Nothing of ours can tell a simulated press from a real one, and nothing of
        // ours should: only the console block cares, because only it has to decide
        // whether the kernel has already delivered the key.
        pending_input.append(&mut pending_remote);

        let mut consumed = 0usize;
        while consumed < pending_input.len() {
            if pending_input[consumed].down && press.showing() {
                // Another key-down arrived while a button flash was still pending:
                // finish the pending flash immediately on this turn and keep the new
                // key queued for the next turn (0ms wait) so zero presses are dropped!
                press.flush_now();
                break;
            }
            let event = pending_input[consumed];
            consumed += 1;
            // Every key, with the state that decides what happens to it. Behind an
            // environment variable because it is one line per press and the useful
            // question is always "did this reach us at all, and what were we
            // showing": FLIPCTL_KEYLOG=1.
            if keylog {
                eprintln!(
                    "key            {:?} down={} screen={:?} switcher={} front={:?}",
                    event.key,
                    event.down,
                    screen.get_screen(),
                    switcher.is_some(),
                    {
                        #[cfg(feature = "wayland")]
                        {
                            wl_front.as_deref()
                        }
                        #[cfg(not(feature = "wayland"))]
                        {
                            Option::<&str>::None
                        }
                    }
                );
            }
            // The keyboard an app asked for owns every key: AppSwitch would leave it up
            // with nobody looking, and Back is the keyboard's own.
            #[cfg(feature = "wayland")]
            if matches!(kb_for, KbFor::App { .. }) {
                if !event.down {
                    let front = wl_front.as_deref();
                    if let Some(app) = wl_apps.iter_mut().find(|a| Some(a.name.as_str()) == front) {
                        let sent = app.rotate.turn_key(event.key);
                        if wl_held.contains(&sent) {
                            wl_held.retain(|k| *k != sent);
                            app.session.key(app.key_code(sent), false);
                            continue;
                        }
                    }
                }
                let Some(input) = kb.as_mut() else { continue };
                if !event.down {
                    if input.release(event.key) {
                        kb_dirty = true;
                    }
                    continue;
                }
                if let Some(exit) = input.key(event.key, true) {
                    finish_input(&mut press, exit);
                }
                kb_dirty = true;
                continue;
            }

            // Release events also end a held password reveal on the Wi-Fi page.
            if !event.down {
                if swallow_release == Some(event.key) {
                    swallow_release = None;
                    continue;
                }
                if let Some(sw) = switcher.as_mut() {
                    switch_dirty = true;
                    match sw.key(event.key) {
                        Some(flipper_ui::switcher::Action::Close) => {
                            eprintln!("switcher       closing back to {:?}", before_switcher);
                            switcher = None;
                            // Back to the screen the deck was opened over. Nothing is
                            // focused and the recents order is untouched, so every app
                            // that was running still is, one Tab away. A question that
                            // was waiting when the deck opened is still waiting, so that
                            // comes back instead, wherever it was asked.
                            screen.set_screen(
                                if (deps.is_some() && !deps_detached) || dialog.is_some() {
                                    Screen::Apps
                                } else {
                                    before_switcher
                                },
                            );
                        }
                        Some(flipper_ui::switcher::Action::Launch(name, kind)) => {
                            switcher = None;
                            // A terminal hidden with Alt+Tab gets the panel back as it was.
                            if cz::fb_handoff::is_hidden(&name) {
                                let title = recents.title(&name).unwrap_or(&name).to_string();
                                recents.open_titled(&name, &title, kind);
                                screen.set_screen(before_switcher);
                                let res = run_fb_app(
                                    &name,
                                    "",
                                    &[],
                                    None,
                                    &screen,
                                    &window,
                                    &mut frame,
                                    &mut sink,
                                    &mut input,
                                    &mut cz.uinput,
                                    #[cfg(feature = "remote")]
                                    &mut web,
                                );
                                if !matches!(res, Ok(cz::fb_handoff::Ran::Hidden)) {
                                    recents.close(&name);
                                }
                                was_app_panel = true;
                                cz.backlight.wake(Instant::now());
                                window.request_redraw();
                                continue;
                            }
                            // A card for an app that is still being installed has nothing to
                            // launch: what it leads back to is the log.
                            if deps.is_some() && pending_app!().as_deref() == Some(name.as_str()) {
                                deps_detached = false;
                                eprintln!("app            back to the install log (card)");
                                continue;
                            }
                            launch_card(
                                &screen,
                                &mut recents,
                                &mut stack,
                                &mut selected,
                                &mut scroll,
                                &name,
                                kind,
                                &net_now,
                            );
                            mgr_dirty |= name == MANAGER_TITLE;
                        }
                        Some(flipper_ui::switcher::Action::Kill(name, _)) => {
                            if cz::fb_handoff::kill_hidden(&name) {
                                recents.close(&name);
                                continue;
                            }
                            // Dropping the session signals the app's process group, so a
                            // game and the shell that launched it go together. The host
                            // compositor stays up for the other apps, so its output and
                            // workspace are handed back separately, just below.
                            #[cfg(feature = "wayland")]
                            if let Some(at) = wl_apps.iter().position(|a| a.name == name) {
                                let gone = wl_apps.remove(at);
                                let (gone_name, gone_place, gone_size) =
                                    (gone.name.clone(), gone.place.clone(), gone.size);
                                drop(gone);
                                // The output goes back to the host rather than being
                                // abandoned: sway can create an output and cannot destroy
                                // one, so an afternoon of launching and killing would climb
                                // to HEADLESS-40.
                                if let Some(host) = host.as_mut() {
                                    host.release(gone_place, gone_size.0, gone_size.1);
                                }
                                attention.remove(&gone_name);
                                if wl_front.as_deref() == Some(name.as_str()) {
                                    wl_front = None;
                                    was_app_panel = true;
                                    screen.set_screen(launched_from);
                                    window.request_redraw();
                                }
                                recents.close(&name);
                                eprintln!("app            {name} killed");
                                continue;
                            }
                            // Nothing to stop: a screen leaves the stack and that is the
                            // whole of it.
                            recents.close(&name);
                        }
                        None => {}
                    }
                    continue;
                }

                if screen.get_screen() == Screen::TextInput {
                    if let Some(input) = kb.as_mut() {
                        if input.release(event.key) {
                            kb_dirty = true;
                        }
                    }
                }
                // The passphrase is shown for as long as OK is down and no longer:
                // it is on screen in plain text, and a key that had to be pressed
                // twice to hide it again would be a way to leave it there.
                if screen.get_screen() == Screen::Wifi && event.key == FlipperKey::Ok {
                    if let wifi::Modal::Details(d) = &mut wifi_modal {
                        if d.reveal {
                            d.reveal = false;
                            wifi_dirty = true;
                        }
                    }
                }
                continue;
            }
            // With the deck open, nothing underneath sees a press.
            //
            // The switcher acts on releases, so a press went straight past it to
            // whatever it was drawn over: Back closed the deck on its release and
            // popped a menu level on its press, landing a level above where the
            // user had been. Everything the deck does with a key it does on the way
            // up, so a press has nowhere else to go.
            if switcher.is_some() {
                continue;
            }
            if screen.get_screen() == Screen::Detail
                && dialog.is_none()
                && cz::update_lock::holds(live.as_ref(), event.key)
            {
                eprintln!("  ignored      {} while the update runs", event.key.name());
                continue;
            }

            key_at = Some(Instant::now());
            // Report which on-screen slot a soft key sits under, and what it says
            // there, so the log proves the labels line up with the hardware
            // instead of us assuming it.
            let on_menu_now = screen.get_screen() == Screen::Menu;
            let shown = cz::soft_keys::shown(&screen);
            let slot = FlipperKey::SOFT_ROW.iter().position(|k| *k == event.key);
            let label = slot.and_then(|i| shown.as_ref().map(|l| l[i].as_str()));
            match (slot, label) {
                (Some(i), Some("")) => eprintln!("key {} -> slot {i}, no label", event.key.name()),
                (Some(i), Some(l)) => eprintln!("key {} -> slot {i} \"{l}\"", event.key.name()),
                (Some(i), None) => eprintln!("key {} -> slot {i}", event.key.name()),
                (None, _) => eprintln!("key {}", event.key.name()),
            }
            eprintln!(
                "  handled on   screen={:?} switcher={} stack={}",
                screen.get_screen(),
                if switcher.is_some() { "open" } else { "closed" },
                stack.len()
            );

            // A labelled soft key must do something, or the label is a lie.
            let labelled_soft = label.is_some_and(|l| !l.is_empty());

            // Tab belongs to the system, not to whatever is in front. It is
            // handled before the focused app is offered the key, which is what
            // lets a second app be brought forward at all. With nothing running
            // there is nothing to switch between, so it does nothing.
            // Say why nothing happened: an empty stack is a state the user cannot
            // see, and a key that silently does nothing is the hardest kind of
            // thing to report.
            if event.key == FlipperKey::AppSwitch && switcher.is_none() && recents.is_empty() {
                eprintln!("switcher       nothing running to switch to");
            }
            if event.key == FlipperKey::AppSwitch
                && switcher.is_none()
                && !recents.is_empty()
                && !dialog.as_ref().is_some_and(|d| d.act == DialogAct::LowBattery)
            {
                if screen.get_screen() == Screen::Menu {
                    if let Some(top) = stack.last_mut() {
                        top.1 = selected;
                        top.2 = scroll;
                    }
                }
                // A question stays asked. Switching away hides it, dismissing the
                // switcher brings it back, and it is still waiting for the same
                // answer: an install that needed approving is not something to lose
                // because the user looked at something else first.
                let inside_app = matches!(screen.get_screen(), Screen::AppLog);
                // What the user is looking at is the top card when it is a focused
                // app or one of our tracked screens, and either way that is what
                // the panel is showing right now. A terminal just hidden is what
                // the user was looking at, and its card already has its picture.
                let hidden_front = fb_front.take();
                let pending_id = pending_front!();
                let front = hidden_front.clone().or_else(|| {
                    front_card(pending_id.as_deref(), open_screen(screen.get_screen(), &stack))
                });
                // Something of ours in front means the focus starts one below it,
                // which is what makes Tab twice a switch to the previous app. An
                // app waiting on a question counts: it is what the user is looking
                // at.
                let on_top = front.is_some() || inside_app;
                // And it is the most recent thing by definition. Without this the
                // stack keeps whatever order it had, so a card that was in front
                // without being launched sat in the second slot: the very slot the
                // focus starts on, which made every switch land back on it.
                if let Some(name) = front.as_deref() {
                    let kind = recents.kind(name).unwrap_or(flipper_ui::switcher::Kind::App);
                    let title = recents.title(name).unwrap_or(name).to_string();
                    recents.open_titled(name, &title, kind);
                }
                if hidden_front.is_none() {
                    stash_front(&mut recents, front, &frame);
                }
                // Where dismissing the deck lands: the last screen of ours the user
                // was on, which is never an app and never the deck itself. Recording
                // the screen as it stands sent Back into the app the deck had been
                // opened over, which is the one thing Back from the deck must not do:
                // it is the way out, and the app stays running either way.
                before_switcher = match screen.get_screen() {
                    Screen::AppLog | Screen::Switcher => launched_from,
                    other => other,
                };
                eprintln!("switcher       opened over {:?}", before_switcher);
                swallow_release = Some(FlipperKey::AppSwitch);
                switcher = Some(flipper_ui::switcher::Switcher::open(&recents, on_top));
                switch_dirty = true;
                press.cancel();
                screen.set_screen(Screen::Switcher);
                continue;
            }

            // A soft key with no word over it does nothing, and Back goes with the
            // first slot (see cz::soft_keys). A dialog labels its own two keys, and
            // owns them below.
            if let Some(i) =
                cz::soft_keys::unlabelled(shown.as_ref(), event.key).filter(|_| dialog.is_none())
            {
                eprintln!("  ignored      no label over slot {i}");
                continue;
            }

            // The dependency flow owns the keys while it is on screen. Its dialog
            // goes through the normal dialog path below; the log does not, because
            // it scrolls.
            if let Some(stage) = deps.as_ref().filter(|_| !deps_detached) {
                let page = flipper_ui::theme::count::LOG_VISIBLE_LINES;
                if let Some(to) = event.key.jump(deps_offset, deps_log.len() as i32, page) {
                    deps_offset = to;
                    deps_follow = false;
                }
                match stage {
                    Deps::Checking(..) => continue,
                    Deps::Installing(..) => {
                        // Scroll, or leave. What must not happen is cancelling: an apt run
                        // stopped halfway leaves packages half configured. Leaving is not
                        // cancelling -- the install has its own thread and keeps sending
                        // lines into deps_log -- and a slow install cannot hold the panel
                        // for its whole length. Back is labelled on this screen, so it has
                        // to do something.
                        match event.key {
                            FlipperKey::Down => deps_offset += 1,
                            FlipperKey::Up => {
                                deps_offset = (deps_offset - 1).max(0);
                                deps_follow = false;
                            }
                            FlipperKey::Escape | FlipperKey::Back => {
                                // The card is what leads back here, so it gets the log as
                                // it looked when it was put aside. Without this the tile
                                // carries whatever it was last given -- nothing at all for
                                // an install started from the row, since the app has no
                                // output to draw one from yet.
                                stash_front(&mut recents, pending_app!(), &frame);
                                deps_detached = true;
                                screen.set_screen(launched_from);
                                eprintln!("app            left the install log; it keeps going");
                            }
                            _ => {}
                        }
                        continue;
                    }
                    Deps::Done(idx, result) => {
                        let idx = *idx;
                        let ok = result.is_ok();
                        match event.key {
                            FlipperKey::Down => deps_offset += 1,
                            FlipperKey::Up => {
                                deps_offset = (deps_offset - 1).max(0);
                                deps_follow = false;
                            }
                            // A failed install, started again from here under the same
                            // word the dialog used. Without it the way back is out to the
                            // list and in again, answering a question already answered.
                            FlipperKey::Run if !ok => {
                                match (apps.get(idx as usize).cloned(), deps_missing.clone()) {
                                    (Some(entry), Some(m)) => {
                                        eprintln!(
                                            "app            installing for {} again",
                                            entry.name
                                        );
                                        start_install!(idx, m);
                                    }
                                    // Nothing kept to repeat, so ask from the top rather
                                    // than guess at what was needed.
                                    _ => {
                                        deps = None;
                                        screen.set_screen(launched_from);
                                    }
                                }
                            }
                            FlipperKey::Escape | FlipperKey::Back => {
                                deps = None;
                                // Leaving without starting it: the card goes with
                                // the question. A card is something the user has
                                // running or a question they still owe an answer
                                // to, and this is neither.
                                if !ok {
                                    if let Some(entry) = apps.get(idx as usize) {
                                        recents.close(&entry.app_id());
                                    }
                                }
                                screen.set_screen(launched_from);
                            }
                            // A successful install runs the app it was for.
                            FlipperKey::Ok | FlipperKey::Run if ok => {
                                deps = None;
                                if let Some(entry) = apps.get(idx as usize) {
                                    {
                                        let _ = entry;
                                        // Back comes back to where begin_app! said it
                                        // was started, not to this log.
                                        if matches!(
                                            launched_from,
                                            Screen::Manager | Screen::ManagerInfo
                                        ) {
                                            mgr_dirty = true;
                                        }
                                        #[cfg(feature = "wayland")]
                                        {
                                            let app_id = entry.app_id();
                                            let args = take_args(&mut launch_args, &app_id);
                                            wl_front = start_hosted(
                                                entry,
                                                &apps,
                                                &mut host,
                                                &mut wl_apps,
                                                &mut recents,
                                                &args,
                                            );
                                            wl_since = Instant::now();
                                            wl_drawn = false;
                                            wl_fresh = true;
                                            // Anything pressed before the app existed
                                            // was not aimed at it. Back and AppSwitch
                                            // put the front app away, so a press left
                                            // in the queue sent the app that had just
                                            // started straight to the background,
                                            // which read as "it shows nothing until I
                                            // switch to it and back".
                                            drop_pending = true;
                                            if wl_front.is_some() {
                                                recents.open_titled(
                                                    &app_id,
                                                    &entry.name,
                                                    flipper_ui::switcher::Kind::App,
                                                );
                                            }
                                        }
                                        continue;
                                    }
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }
                    Deps::Asking(..) => {}
                }
            }

            // A dialog owns every key while it is open, exactly as the
            // prototype's modal does: `handleInput` returns before the scene sees
            // anything. Both buttons flash for 30ms before acting.
            if let Some(d) = dialog.as_ref() {
                match event.key {
                    // Not with no button to say so: that is a download showing its
                    // progress, and it is still running.
                    FlipperKey::Escape | FlipperKey::Back if !d.left.is_empty() => {
                        press.button(FlipperKey::Escape, 0, Instant::now() + flash);
                    }
                    FlipperKey::Ok | FlipperKey::Run if !d.right.is_empty() => {
                        press.button(FlipperKey::Run, 4, Instant::now() + flash);
                    }
                    // A dialog with one button is telling you something rather than
                    // asking, and Ok is the key a person reaches for to say they
                    // have read it. It acts on the only button there is.
                    //
                    // A dialog with no buttons at all is not one of those: a
                    // download reports its progress in this frame, and Ok there
                    // would dismiss the transfer's own display while it ran.
                    FlipperKey::Ok if d.right.is_empty() && !d.left.is_empty() => {
                        press.button(FlipperKey::Escape, 0, Instant::now() + flash);
                    }
                    _ => {}
                }
                continue;
            }

            // So does an open dropdown: up and down move through its options, Ok
            // takes one, and Back or Left closes it with nothing changed.
            if let Some(open) = dropdown.as_mut() {
                match event.key {
                    key if open.jump(key) => {}
                    FlipperKey::Ok | FlipperKey::Run if open.deeper().is_some() => {
                        dropdown = open.deeper();
                    }
                    FlipperKey::Left | FlipperKey::Right if open.shallower().is_some() => {
                        open.step_letter(event.key == FlipperKey::Right);
                    }
                    FlipperKey::Escape | FlipperKey::Back if open.shallower().is_some() => {
                        dropdown = open.shallower();
                    }
                    FlipperKey::Up | FlipperKey::Down => {
                        open.step(event.key == FlipperKey::Down);
                    }
                    FlipperKey::Ok | FlipperKey::Run => {
                        let picked = open.pick().map(|at| (open.choice, at));
                        match picked {
                            // On only once the password is confirmed on the device. The
                            // dropdown stays up until the prompt is drawn over it, on
                            // the very next turn, so nothing flickers between the two.
                            Some((cz::dropdown::Choice::Unlock, 1)) => confirm_lock = true,
                            Some((cz::dropdown::Choice::Unlock, _)) => {
                                dropdown = None;
                                cz::security::set_unlock(cz::security::Unlock::Keys);
                                menus::apply_stack(&screen, &stack, &net_now);
                            }
                            Some((cz::dropdown::Choice::VaultSize, at)) => {
                                dropdown = None;
                                cz::vault::set_size(at);
                                menus::apply_stack(&screen, &stack, &net_now);
                            }
                            Some((cz::dropdown::Choice::VaultPassphrase, at)) => {
                                dropdown = None;
                                cz::vault::set_own_passphrase(at == 1);
                                menus::apply_stack(&screen, &stack, &net_now);
                            }
                            Some((cz::dropdown::Choice::Posture, at)) => {
                                dropdown = None;
                                let to = flipper_ui::leds::cz::Posture::ALL[at];
                                if flipper_ui::leds::cz::set_posture(to) {
                                    eprintln!("stealth        set to {}", to.label());
                                    cz.last_posture_shown = to;
                                    link_scroll = apply_idle(&screen, &idle, link_scroll);
                                    #[cfg(feature = "remote")]
                                    {
                                        cz.kvm_sync_now = true;
                                    }
                                }
                                menus::apply_stack(&screen, &stack, &net_now);
                            }
                            Some((
                                cz::dropdown::Choice::TimeZone | cz::dropdown::Choice::City(_),
                                at,
                            )) => {
                                let zone = open.values[at].clone();
                                dropdown = None;
                                run_job!(cz::datetime::set_zone(zone));
                            }
                            Some((cz::dropdown::Choice::LowBattery, at)) => {
                                dropdown = None;
                                cz::low_battery::set_threshold(cz::low_battery::THRESHOLDS[at]);
                                menus::apply_stack(&screen, &stack, &net_now);
                            }
                            // Keys only shows the keys that will still log in first,
                            // or says that none would.
                            Some((cz::dropdown::Choice::Ssh, at)) => {
                                use cz::security::Ssh;
                                dropdown = None;
                                let to = cz::dropdown::SSH_AT[at];
                                if to == Ssh::Keys {
                                    dialog_when_found!(ssh_keys_dialog(cz::security::ssh_keys()));
                                } else if harden.is_some() {
                                    dialog = Some(busy_dialog());
                                } else {
                                    eprintln!("security       SSH to {to:?}");
                                    harden = Some(cz::security::set_ssh(to));
                                }
                                menus::apply_stack(&screen, &stack, &net_now);
                            }
                            // Asking only once the password is confirmed, and never
                            // for the password everyone knows.
                            Some((cz::dropdown::Choice::Sudo, at)) => {
                                dropdown = None;
                                if !cz::dropdown::SUDO_OPEN_AT[at] {
                                    let audit = cz::security::audit();
                                    let default = audit.and_then(|a| a.default_password);
                                    dialog = Some(sudo_ask_dialog(default != Some(false)));
                                } else if harden.is_some() {
                                    dialog = Some(busy_dialog());
                                } else {
                                    eprintln!("security       sudo to need no password");
                                    harden = Some(cz::security::set_sudo(false, None));
                                }
                                menus::apply_stack(&screen, &stack, &net_now);
                            }
                            Some((cz::dropdown::Choice::VncEncryption, at)) => {
                                dropdown = None;
                                if harden.is_some() {
                                    dialog = Some(busy_dialog());
                                } else {
                                    let required = cz::dropdown::VNC_ENCRYPTION_AT[at]
                                        == cz::vnc_password::Encryption::Required;
                                    harden = Some(cz::vnc_password::require_encryption(required));
                                }
                                menus::apply_stack(&screen, &stack, &net_now);
                            }
                            Some((cz::dropdown::Choice::TunnelScene, at)) => {
                                dropdown = None;
                                if dialog_soon.is_some() || qr_session.is_some() {
                                    dialog = Some(busy_dialog());
                                } else if let Some(&target) = cz::tunnel::SceneChoice::ALL.get(at) {
                                    if let Some(job) = cz::tunnel::pick_scene(target) {
                                        let (tx, rx) = std::sync::mpsc::channel();
                                        std::thread::spawn(move || {
                                            if let Some(lines) = job() {
                                                let _ = tx.send(Dialog {
                                                    lines,
                                                    left: "OK",
                                                    right: "",
                                                    act: DialogAct::None,
                                                });
                                            }
                                        });
                                        dialog_soon = Some(rx);
                                        dialog_soon_since = Some(Instant::now());
                                    }
                                }
                                menus::apply_stack(&screen, &stack, &net_now);
                                window.request_redraw();
                            }
                            Some((cz::dropdown::Choice::TunnelProfile, at)) => {
                                let chosen = open.values.get(at).cloned().filter(|v| !v.is_empty());
                                dropdown = None;
                                if dialog_soon.is_some() || qr_session.is_some() {
                                    dialog = Some(busy_dialog());
                                } else if let Some(job) = cz::tunnel::pick_profile(chosen) {
                                    let (tx, rx) = std::sync::mpsc::channel();
                                    std::thread::spawn(move || {
                                        if let Some(lines) = job() {
                                            let _ = tx.send(Dialog {
                                                lines,
                                                left: "OK",
                                                right: "",
                                                act: DialogAct::None,
                                            });
                                        }
                                    });
                                    dialog_soon = Some(rx);
                                    dialog_soon_since = Some(Instant::now());
                                }
                                menus::apply_stack(&screen, &stack, &net_now);
                                window.request_redraw();
                            }
                            Some((cz::dropdown::Choice::ShareUplink, at)) => {
                                let target = open
                                    .values
                                    .get(at)
                                    .cloned()
                                    .unwrap_or_else(|| String::from("direct"));
                                dropdown = None;
                                if dialog_soon.is_some() || qr_session.is_some() {
                                    dialog = Some(busy_dialog());
                                } else {
                                    let job = cz::tunnel::pick_share_uplink(target);
                                    let (tx, rx) = std::sync::mpsc::channel();
                                    std::thread::spawn(move || {
                                        if let Some(lines) = job() {
                                            let _ = tx.send(Dialog {
                                                lines,
                                                left: "OK",
                                                right: "",
                                                act: DialogAct::None,
                                            });
                                        }
                                    });
                                    dialog_soon = Some(rx);
                                    dialog_soon_since = Some(Instant::now());
                                }
                                menus::apply_stack(&screen, &stack, &net_now);
                                window.request_redraw();
                            }
                            None => dropdown = None,
                        }
                    }
                    FlipperKey::Escape | FlipperKey::Back | FlipperKey::Left => dropdown = None,
                    _ => {}
                }
                continue;
            }

            // A detail screen owns its keys: up and down scroll, esc returns to
            // the menu that opened it, and Update's run key starts the update.
            if let Some(detail::Live::Ethernet(w)) =
                live.as_ref().filter(|_| !on_settings(screen.get_screen(), &wifi_modal))
            {
                let ifaces = w.get();
                let count = ifaces.len() as i32;
                if let Some(to) = event.key.jump(eth_selected, count - 1, count) {
                    eth_selected = to;
                    detail_dirty = true;
                }
                match event.key {
                    FlipperKey::Down if count > 0 => {
                        eth_selected = (eth_selected + 1).rem_euclid(count);
                        detail_dirty = true;
                    }
                    FlipperKey::Up if count > 0 => {
                        eth_selected = (eth_selected - 1).rem_euclid(count);
                        detail_dirty = true;
                    }
                    FlipperKey::Ok | FlipperKey::Run => {
                        if let Some(port) = ifaces.get(eth_selected as usize) {
                            wifi_modal = wifi::Modal::Details(wifi::Detail::open_port(port));
                            wifi_dirty = true;
                        }
                    }
                    FlipperKey::Escape | FlipperKey::Back => {
                        press.soft(FlipperKey::Escape, 0, Instant::now() + flash);
                    }
                    _ => {}
                }
                continue;
            }

            // The Wi-Fi page owns its keys, and a modal over it owns them first:
            // the prototype's handleInput hands everything to the modal and returns
            // before the page sees any of it.
            //
            // Opening a modal is immediate rather than flashed. These rows have no
            // pressed state to show -- the page draws no fill under them -- so there
            // would be nothing for a deferral to make visible. A modal's own rows do
            // invert, and those go through the flash.
            if on_settings(screen.get_screen(), &wifi_modal) {
                let page = wifi::page_rows(&net_now);
                let dir = match event.key {
                    FlipperKey::Down => 1,
                    FlipperKey::Up => -1,
                    _ => 0,
                };
                let leaving = matches!(event.key, FlipperKey::Escape | FlipperKey::Back);
                // Assigned after the match rather than inside it: the arms hold a
                // borrow of the modal they would be replacing.
                let mut next: Option<wifi::Modal> = None;
                match &mut wifi_modal {
                    wifi::Modal::None if wifi_op.is_some() && !leaving => {}
                    wifi::Modal::None => {
                        let act = page.get(wifi_selected as usize).map(|r| r.act);
                        let radio = act == Some(wifi::Act::Radio);
                        let reachable: Vec<bool> =
                            page.iter().map(|r| r.act != wifi::Act::Divider).collect();
                        let rows = page.len() as i32;
                        if let Some(to) =
                            wifi::jump_selectable(&reachable, wifi_selected, event.key, rows)
                        {
                            wifi_selected = to;
                            wifi_dirty = true;
                        }
                        match event.key {
                            FlipperKey::Down | FlipperKey::Up => {
                                let at = wifi::next_selectable(&reachable, wifi_selected, dir);
                                if at >= 0 {
                                    wifi_selected = at;
                                }
                                wifi_dirty = true;
                            }
                            // Left, right and ok all flip the radio: wifi.js wires
                            // onToggle to all three. Only the chevron flashes -
                            // nothing is opening, so the selector must not fill.
                            FlipperKey::Left | FlipperKey::Right if radio => {
                                net.set_wifi_enabled(!net_now.wifi_enabled);
                                arrow = Some((
                                    if event.key == FlipperKey::Left { 1 } else { 2 },
                                    Instant::now()
                                        + Duration::from_millis(timing::CHEVRON_FLASH_MS as u64),
                                ));
                                wifi_dirty = true;
                            }
                            FlipperKey::Ok | FlipperKey::Run if radio => {
                                net.set_wifi_enabled(!net_now.wifi_enabled);
                                wifi_dirty = true;
                            }
                            FlipperKey::Ok | FlipperKey::Run => {
                                next = match act {
                                    Some(wifi::Act::Connected) => Some(wifi::Modal::Details(
                                        wifi::Detail::open(&net_now.ssid, &net_now.ssid, true),
                                    )),
                                    Some(wifi::Act::Visible) => {
                                        Some(wifi::Modal::Visible(wifi::List::default()))
                                    }
                                    Some(wifi::Act::ScanQr) => {
                                        Some(wifi::Modal::ScanQr(wifi::QrScan::open()))
                                    }
                                    Some(wifi::Act::Saved) => {
                                        Some(wifi::Modal::Saved(wifi::List::default()))
                                    }
                                    Some(wifi::Act::Hidden) => {
                                        ask_hidden_name!("", false);
                                        None
                                    }
                                    _ => None,
                                };
                                wifi_dirty = true;
                            }
                            _ if leaving => {
                                // Leaving gives up what the page was waiting on as
                                // well as what it was polling. The command itself
                                // carries on -- nmcli is not ours to stop -- but a
                                // result nobody is looking at must not sit here
                                // blocking the next one.
                                wifi_live = None;
                                wifi_op = None;
                                wifi_toast = None;
                                if wifi_parent == Screen::Idle {
                                    screen.set_breadcrumb("".into());
                                    screen.set_screen(Screen::Idle);
                                } else {
                                    menu_again!();
                                }
                            }
                            _ => {}
                        }
                    }
                    wifi::Modal::Visible(list) => {
                        let scan = wifi_live.as_ref().map(|l| l.scan.get()).unwrap_or_default();
                        let count = scan.networks.len() as i32;
                        let layout = wifi::list_layout(scan.ready, count);
                        if let Some(to) = event.key.jump(list.selected, count - 1, layout.visible) {
                            list.selected = to;
                            list.scroll =
                                wifi::keep_row_visible(to, list.scroll, layout.visible, count);
                            wifi_dirty = true;
                        }
                        match event.key {
                            FlipperKey::Down | FlipperKey::Up if count > 0 => {
                                list.selected = (list.selected + dir).rem_euclid(count);
                                list.scroll = wifi::keep_row_visible(
                                    list.selected,
                                    list.scroll,
                                    layout.visible,
                                    count,
                                );
                                wifi_dirty = true;
                            }
                            // One join at a time: a spinner is already up because
                            // nmcli is busy with the last one.
                            FlipperKey::Ok | FlipperKey::Run if count > 0 && wifi_op.is_none() => {
                                press.row(FlipperKey::Ok, Instant::now() + flash);
                                wifi_dirty = true;
                            }
                            // In Stealth the list only sweeps when you ask for it here.
                            FlipperKey::Power if scan.cached => {
                                let passive = flipper_ui::leds::cz::passive_enabled();
                                if let Some(live) = wifi_live.as_ref().filter(|_| !passive) {
                                    live.scan.sweep();
                                }
                                let said =
                                    if passive { "Locked by Passive" } else { "Scanning..." };
                                wifi_toast = Some((
                                    said.into(),
                                    Instant::now() + Duration::from_millis(timing::TOAST_MS as u64),
                                ));
                                wifi_dirty = true;
                            }
                            _ if leaving => {
                                next = Some(wifi::Modal::None);
                                wifi_toast = None;
                                wifi_dirty = true;
                            }
                            _ => {}
                        }
                    }
                    wifi::Modal::Saved(list) => {
                        let saved = wifi_live.as_ref().and_then(|l| l.saved.get());
                        let names = wifi::saved_names(saved.as_deref().unwrap_or(&[]));
                        let count = names.len() as i32;
                        let layout = wifi::list_layout(true, count);
                        if let Some(to) = event.key.jump(list.selected, count - 1, layout.visible) {
                            list.selected = to;
                            list.scroll =
                                wifi::keep_row_visible(to, list.scroll, layout.visible, count);
                            wifi_dirty = true;
                        }
                        match event.key {
                            FlipperKey::Down | FlipperKey::Up if count > 0 => {
                                list.selected = (list.selected + dir).rem_euclid(count);
                                list.scroll = wifi::keep_row_visible(
                                    list.selected,
                                    list.scroll,
                                    layout.visible,
                                    count,
                                );
                                wifi_dirty = true;
                            }
                            FlipperKey::Ok | FlipperKey::Run if count > 0 => {
                                press.row(FlipperKey::Ok, Instant::now() + flash);
                                wifi_dirty = true;
                            }
                            _ if leaving => {
                                next = Some(wifi::Modal::None);
                                wifi_dirty = true;
                            }
                            _ => {}
                        }
                    }
                    wifi::Modal::Details(d) => {
                        if let Some(ed) = d.editor.as_mut() {
                            use wifi::form::Action;
                            wifi_toast = None;
                            match ed.key(event.key) {
                                Action::Type(input, value) => {
                                    kb = Some(flipper_ui::keyboard::TextInput::draft(
                                        input.label(),
                                        &value,
                                    ));
                                    kb_for = KbFor::Setting(input, screen.get_screen());
                                    kb_dirty = true;
                                    screen.set_screen(Screen::TextInput);
                                }
                                Action::Cancel => d.editor = None,
                                Action::Message(msg) => {
                                    wifi_toast = Some((
                                        msg,
                                        Instant::now()
                                            + Duration::from_millis(timing::TOAST_MS as u64),
                                    ))
                                }
                                Action::Stay => {}
                            }
                            wifi_dirty = true;
                            continue;
                        }
                        let view = d.view();
                        let layout = wifi::detail_layout(view.content_h);
                        let act = view
                            .rows
                            .get(d.selected as usize)
                            .map(|r| r.act)
                            .unwrap_or(wifi::DetailAct::None);
                        match event.key {
                            FlipperKey::Down
                            | FlipperKey::Up
                            | FlipperKey::PageUp
                            | FlipperKey::PageDown
                            | FlipperKey::Home
                            | FlipperKey::End => {
                                let reachable = wifi::selectable(&view.rows);
                                let page = view
                                    .rows
                                    .iter()
                                    .filter(|r| r.y + r.h <= layout.inner_h)
                                    .count() as i32;
                                let at =
                                    wifi::jump_selectable(&reachable, d.selected, event.key, page)
                                        .unwrap_or_else(|| {
                                            wifi::next_selectable(&reachable, d.selected, dir)
                                        });
                                if at >= 0 {
                                    d.select(at, &view);
                                }
                                wifi_dirty = true;
                            }
                            FlipperKey::Left | FlipperKey::Right
                                if wifi_op.is_none()
                                    && view
                                        .rows
                                        .get(d.selected as usize)
                                        .is_some_and(|r| r.toggle) =>
                            {
                                wifi_op = d.toggle(act);
                                wifi_dirty = true;
                            }
                            FlipperKey::Ok | FlipperKey::Run => match act {
                                // Held, not pressed: the reveal lasts as long as the
                                // key is down, and since there is nothing for a
                                // press to do the row does not flash either.
                                wifi::DetailAct::Password => {
                                    d.reveal = true;
                                    wifi_dirty = true;
                                }
                                wifi::DetailAct::None => {}
                                _ if wifi_op.is_none() => {
                                    press.row(FlipperKey::Ok, Instant::now() + flash);
                                    wifi_dirty = true;
                                }
                                _ => {}
                            },
                            _ if leaving => {
                                next = Some(wifi::Modal::None);
                                wifi_dirty = true;
                            }
                            _ => {}
                        }
                    }
                    wifi::Modal::ScanQr(scan) => {
                        if (scan.timed_out || scan.error.is_some())
                            && matches!(event.key, FlipperKey::Ok | FlipperKey::Run)
                        {
                            *scan = wifi::QrScan::open();
                            wifi_dirty = true;
                        } else if scan.scanner.as_mut().is_some_and(|s| s.control_key(event.key)) {
                            wifi_dirty = true;
                        } else if leaving {
                            scan.scanner = None;
                            wifi_op = None;
                            wifi_toast = None;
                            next = Some(wifi::Modal::None);
                            wifi_dirty = true;
                        }
                    }
                    wifi::Modal::ShareQr(share) => {
                        if leaving || matches!(event.key, FlipperKey::Ok | FlipperKey::Run) {
                            let mut d = wifi::Detail::open(
                                &share.back_name,
                                &share.back_title,
                                share.back_active,
                            );
                            d.selected = share.back_selected;
                            d.scroll = share.back_scroll;
                            next = Some(wifi::Modal::Details(d));
                            wifi_dirty = true;
                        }
                    }
                }
                if let Some(modal) = next {
                    wifi_modal = modal;
                }
                continue;
            }

            // The idle screen's interface cards, which can outnumber the room for
            // them: a machine with several ports, a gadget and a VPN has more than
            // fits, so the keys move the window. How many fit comes from the screen,
            // which is where the geometry lives.
            if screen.get_screen() == Screen::Idle
                && matches!(
                    event.key,
                    FlipperKey::Up
                        | FlipperKey::Down
                        | FlipperKey::PageUp
                        | FlipperKey::PageDown
                        | FlipperKey::Home
                        | FlipperKey::End
                )
            {
                let lines = idle_address_lines(&screen, &idle);
                let room = screen.get_links_h() as i32;
                let last = flipper_ui::status::idle_scroll_max(&lines, room);
                link_scroll = match event.key {
                    FlipperKey::Down => (link_scroll + 1).min(last),
                    FlipperKey::Up => link_scroll.saturating_sub(1),
                    key => cz::idle::jump(&lines, link_scroll, room, key),
                };
                screen.set_link_offset(lines.get(link_scroll).map_or(0.0, |l| l.y as f32));
                window.request_redraw();
                continue;
            }

            // The 5G Modem app's main page: a cursor over its four items, Ok to open
            // or throw the one it is on, and its own soft keys. Its pages are rows on
            // the detail screen and take the keys below like any other.
            if let Some(detail::Live::Modem(m)) = live.as_mut().filter(|l| l.modem_main().is_some())
            {
                let count = m.items().len();
                let buttons = m.buttons();
                if let Some(to) = event.key.jump(m.selected as i32, count as i32 - 1, count as i32)
                {
                    m.selected = to as usize;
                    detail_dirty = true;
                }
                match event.key {
                    FlipperKey::Down if count > 0 => {
                        m.selected = (m.selected + 1) % count;
                        detail_dirty = true;
                    }
                    FlipperKey::Up if count > 0 => {
                        m.selected = (m.selected + count - 1) % count;
                        detail_dirty = true;
                    }
                    FlipperKey::Ok if count > 0 => {
                        press.row(FlipperKey::Ok, Instant::now() + flash)
                    }
                    FlipperKey::Escape | FlipperKey::Back => {
                        press.soft(FlipperKey::Escape, 0, Instant::now() + flash)
                    }
                    FlipperKey::View if !buttons[1].is_empty() => {
                        press.soft(FlipperKey::View, 1, Instant::now() + flash)
                    }
                    FlipperKey::Edit if !buttons[3].is_empty() => {
                        press.soft(FlipperKey::Edit, 3, Instant::now() + flash)
                    }
                    _ => {}
                }
                continue;
            }

            if let Some(detail::Live::QrFerry(ferry)) = live.as_mut() {
                match ferry.handle_key(event.key) {
                    cz::qr_ferry::FerryKeyResult::Handled => {
                        let sel = ferry.selected_row();
                        let vis = flipper_ui::theme::count::DETAIL_VISIBLE_ROWS;
                        if sel >= 0 {
                            if sel < detail_offset {
                                detail_offset = sel;
                            } else if sel >= detail_offset + vis {
                                detail_offset = sel - vis + 1;
                            }
                        } else {
                            detail_offset = 0;
                        }
                        detail_dirty = true;
                    }
                    cz::qr_ferry::FerryKeyResult::ExitToMenu => {
                        press.soft(FlipperKey::Escape, 0, Instant::now() + flash);
                    }
                }
                continue;
            }

            if let Some(open) = live.as_ref() {
                // The code covers the page, so only the key that closes it does
                // anything while it is up.
                if detail_qr {
                    if matches!(event.key, FlipperKey::Escape | FlipperKey::Back) {
                        press.soft(FlipperKey::Escape, 0, Instant::now() + flash);
                    }
                    continue;
                }
                let total = open.rows().len() as i32;
                let max = (total - flipper_ui::theme::count::DETAIL_VISIBLE_ROWS).max(0);
                if let detail::Live::Update(p) = open {
                    if event.key != FlipperKey::Ptt {
                        p.reset_taps();
                    } else if event.down && p.ptt(Instant::now()) {
                        eprintln!("action         update unlocked for --force");
                        detail_dirty = true;
                    }
                }
                let page = flipper_ui::theme::count::DETAIL_VISIBLE_ROWS;
                if let Some(to) = event.key.jump(detail_offset, max, page) {
                    detail_offset = to;
                    detail_dirty = true;
                }
                match event.key {
                    FlipperKey::Down => {
                        detail_offset = (detail_offset + 1).min(max);
                        detail_dirty = true;
                    }
                    FlipperKey::Up => {
                        detail_offset = (detail_offset - 1).max(0);
                        detail_dirty = true;
                    }
                    // A page's action row, while it is on screen: the SIM switch.
                    FlipperKey::Ok
                        if open.selected_row() >= 0 && detail_offset <= open.selected_row() =>
                    {
                        press.row(FlipperKey::Ok, Instant::now() + flash);
                    }
                    FlipperKey::Run | FlipperKey::Ok
                        if !open.buttons(detail_offset)[4].is_empty() =>
                    {
                        press.soft(FlipperKey::Run, 4, Instant::now() + flash);
                    }
                    FlipperKey::Escape | FlipperKey::Back => {
                        press.soft(FlipperKey::Escape, 0, Instant::now() + flash);
                    }
                    FlipperKey::View if !open.buttons(detail_offset)[1].is_empty() => {
                        press.soft(FlipperKey::View, 1, Instant::now() + flash);
                    }
                    FlipperKey::Edit if !open.buttons(detail_offset)[3].is_empty() => {
                        press.soft(FlipperKey::Edit, 3, Instant::now() + flash);
                    }
                    FlipperKey::Left | FlipperKey::Right => {
                        let forward = event.key == FlipperKey::Right;
                        if live.as_mut().is_some_and(|l| l.step_version(forward)) {
                            arrow = Some((
                                if forward { 2 } else { 1 },
                                Instant::now()
                                    + Duration::from_millis(timing::CHEVRON_FLASH_MS as u64),
                            ));
                            detail_dirty = true;
                        }
                    }
                    _ => {}
                }
                continue;
            }

            // The app manager: two tabs on the soft keys, a list to walk, and the
            // D-pad's Back to leave.
            if screen.get_screen() == Screen::Manager {
                // A notice is a row but not a choice, so the Install tab counts only
                // what is actually on offer.
                let count = if mgr_install {
                    if mgr_pickable {
                        mgr_offers.len() as i32
                    } else {
                        0
                    }
                } else {
                    apps.len() as i32
                };
                let page = flipper_ui::theme::count::LIST_VISIBLE_ROWS;
                if let Some(to) = event.key.jump(mgr_selected, count - 1, page) {
                    mgr_selected = to;
                }
                match event.key {
                    FlipperKey::Down if count > 0 => {
                        mgr_selected = (mgr_selected + 1).rem_euclid(count);
                    }
                    FlipperKey::Up if count > 0 => {
                        mgr_selected = (mgr_selected - 1).rem_euclid(count);
                    }
                    // Close leaves and takes the card with it, which is what makes
                    // it different from Back: backing out of the manager is not
                    // closing it, any more than backing out of an app stops the app.
                    FlipperKey::Escape => {
                        press.soft(FlipperKey::Escape, 0, Instant::now() + flash);
                    }
                    // M5 Store on [6] (`Power`) from the Installed tab.
                    FlipperKey::Power if !mgr_install && flipper_ui::m5::appstore_available() => {
                        press.soft(FlipperKey::Power, 2, Instant::now() + flash);
                    }
                    // Symmetric tab switch on [7] (`Edit`): Installed <-> Flipper.
                    FlipperKey::Edit if !mgr_install => {
                        mgr_install = true;
                        mgr_selected = 0;
                        mgr_scroll = 0;
                        if !matches!(shop, Shop::Opening(_)) {
                            let (tx, rx) = std::sync::mpsc::channel();
                            std::thread::spawn(move || {
                                let _ = tx.send(flipper_ui::catalogue::fetch_index());
                            });
                            shop = Shop::Opening(rx);
                            mgr_offers = offer_notice("Looking for apps");
                            mgr_pickable = false;
                        }
                        press.only(3, Instant::now() + flash);
                    }
                    FlipperKey::Edit if mgr_install => {
                        mgr_install = false;
                        mgr_selected = 0;
                        mgr_scroll = 0;
                        press.only(3, Instant::now() + flash);
                    }
                    // The last slot acts on the selected row, and the bar names what
                    // that is: Install asks about fetching it, View opens what is
                    // known about it. Either way it is what Ok does, reached by the
                    // key the button sits over.
                    FlipperKey::Run if count > 0 => {
                        press.soft(FlipperKey::Run, 4, Instant::now() + flash);
                    }
                    FlipperKey::Ok if count > 0 => {
                        press.row(FlipperKey::Ok, Instant::now() + flash);
                    }
                    // Back out of Install to the list it was reached from, and out
                    // of View to the menu. Without the first step the Install tab
                    // would be somewhere you can only leave by leaving the manager.
                    FlipperKey::Back if mgr_install => {
                        mgr_install = false;
                        mgr_selected = 0;
                        mgr_scroll = 0;
                        press.only(0, Instant::now() + flash);
                    }
                    FlipperKey::Back => {
                        menu_again!();
                        eprintln!("screen         menu");
                    }
                    _ => {}
                }
                if screen.get_screen() == Screen::Manager {
                    // Recounted: a tab key has just changed which list this is.
                    let count = match (mgr_install, mgr_pickable) {
                        (true, true) => mgr_offers.len() as i32,
                        (true, false) => 0,
                        (false, _) => apps.len() as i32,
                    };
                    let visible = flipper_ui::theme::count::LIST_VISIBLE_ROWS;
                    mgr_selected = mgr_selected.min((count - 1).max(0));
                    mgr_scroll = mgr_scroll.clamp(
                        (mgr_selected - visible + 1).max(0),
                        mgr_selected.min((count - visible).max(0)),
                    );
                    apply_manager(
                        &screen,
                        &apps,
                        &mgr_offers,
                        mgr_pickable,
                        mgr_install,
                        mgr_selected,
                        mgr_scroll,
                    );
                }
                continue;
            }

            // The manager's info page: Back leaves it, and the run key asks to remove
            // the app, where the image did not put it there.
            if screen.get_screen() == Screen::ManagerInfo {
                let removable = mgr_info.and_then(|i| apps.get(i)).is_some_and(|a| !a.shipped());
                match event.key {
                    FlipperKey::Back | FlipperKey::Escape => {
                        press.soft(FlipperKey::Escape, 0, Instant::now() + flash);
                    }
                    // Starting the app is the info page's business now: the list
                    // screen's slots are spoken for by the two tabs.
                    FlipperKey::Edit => {
                        press.soft(FlipperKey::Edit, 3, Instant::now() + flash);
                    }
                    FlipperKey::Run if removable => {
                        press.soft(FlipperKey::Run, 4, Instant::now() + flash);
                    }
                    _ => {}
                }
                continue;
            }

            // The app list, which is a browse: folders are entered and apps are
            // started.
            if screen.get_screen() == Screen::Apps {
                let rows = app_rows(&apps, &app_path);
                let count = rows.len() as i32;
                let page = flipper_ui::theme::count::LIST_VISIBLE_ROWS;
                if let Some(to) = event.key.jump(app_selected, count - 1, page) {
                    app_selected = to;
                }
                match event.key {
                    FlipperKey::Down if count > 0 => {
                        app_selected = (app_selected + 1).rem_euclid(count);
                    }
                    FlipperKey::Up if count > 0 => {
                        app_selected = (app_selected - 1).rem_euclid(count);
                    }
                    // Flash the row first and act when the flash ends, which is
                    // what a menu row does. Without it the only feedback was the
                    // screen changing, so an app that opens a dialog instead
                    // looked like it had ignored the key.
                    FlipperKey::Ok | FlipperKey::Run if count > 0 => {
                        press.row(FlipperKey::Ok, Instant::now() + flash);
                    }
                    // Out of a folder first, and out of the list only from the top:
                    // Back is one step up whatever it is standing in.
                    FlipperKey::Back | FlipperKey::Escape => {
                        if app_path.pop().is_some() {
                            app_selected = 0;
                            app_scroll = 0;
                        } else {
                            screen.set_screen(Screen::Menu);
                        }
                    }
                    _ => {}
                }
                let rows = app_rows(&apps, &app_path);
                let visible = flipper_ui::theme::count::LIST_VISIBLE_ROWS;
                app_selected = app_selected.min((rows.len() as i32 - 1).max(0));
                app_scroll = app_scroll.clamp(
                    (app_selected - visible + 1).max(0),
                    app_selected.min((rows.len() as i32 - visible).max(0)),
                );
                apply_app_list(
                    &screen,
                    &app_labels(&apps, &rows, &app_path),
                    app_selected,
                    &app_list_buttons(rows.len()),
                    app_scroll,
                    &app_path,
                );
                continue;
            }

            if screen.get_screen() == Screen::TextInput {
                if let Some(input) = kb.as_mut() {
                    let valid = kb_for.kind().warning(&input.text).is_empty();
                    let exit = match &mut kb_for {
                        KbFor::DateTime(edit) => edit.key(event.key),
                        _ => input.key(event.key, valid),
                    };
                    if let Some(exit) = exit {
                        finish_input(&mut press, exit);
                    }
                    kb_dirty = true;
                }
                continue;
            }

            if screen.get_screen() == Screen::Menu && qr_session.is_some() {
                if let Some(session) = qr_session.as_mut() {
                    match session.on_key(event.key) {
                        cz::qr_scanner::KeyAction::Close => {
                            qr_session = None;
                            cz::qr_scanner::QrScanSession::apply(&screen, None);
                            window.request_redraw();
                        }
                        cz::qr_scanner::KeyAction::Redraw => {
                            cz::qr_scanner::QrScanSession::apply(&screen, qr_session.as_ref());
                            window.request_redraw();
                        }
                        cz::qr_scanner::KeyAction::Consumed => {}
                    }
                }
                continue;
            }

            let visible = menus::rows(stack.last().unwrap().0);
            let rows = visible.len() as i32;
            let Some(row) = visible.get(selected as usize).copied() else {
                redraw_rows!();
                continue;
            };
            let is_toggle = matches!(
                row.act,
                menus::Act::Airplane
                    | menus::Act::Rail(_)
                    | menus::Act::CapUart
                    | menus::Act::LockAtBoot
                    | menus::Act::ShowClock
                    | menus::Act::Speaker
                    | menus::Act::AutoTime
            ) || matches!(row.act, menus::Act::Vault(v) if v.toggles());
            let is_step = matches!(
                row.act,
                menus::Act::Theme
                    | menus::Act::AppScale
                    | menus::Act::Backlight
                    | menus::Act::LcdTimeout
                    | menus::Act::EscHold
                    | menus::Act::AutoLock
                    | menus::Act::Audio
                    | menus::Act::UsbGadget
                    | menus::Act::HdmiMode
                    | menus::Act::KbdLayout
                    | menus::Act::DesktopVnc
                    | menus::Act::DesktopWs
                    | menus::Act::DesktopLayout
                    | menus::Act::DesktopAudioSink
                    | menus::Act::DesktopRes
                    | menus::Act::WebKvm
                    | menus::Act::KvmPinRotate
                    | menus::Act::Sharing
                    | menus::Act::TunnelRow(cz::tunnel::TunnelRow::Storage)
                    | menus::Act::SearchEngine
                    | menus::Act::TempUnit
                    | menus::Act::PowerUnit
                    | menus::Act::TimeFormat
            );

            let page = flipper_ui::theme::count::LIST_VISIBLE_ROWS;
            if let Some(to) = event.key.jump(selected, rows - 1, page).filter(|_| on_menu_now) {
                selected = to;
            }
            match (on_menu_now, event.key) {
                (true, FlipperKey::Back) | (true, FlipperKey::Escape) => {
                    if stack.len() > 1 {
                        stack.pop();
                        let (menu, sel, scr) = *stack.last().unwrap();
                        selected = sel;
                        scroll = scr;
                        menus::apply_stack(&screen, &stack, &net_now);
                        eprintln!(
                            "menu           back to {}",
                            if menu.title.is_empty() { "main" } else { menu.title }
                        );
                    } else {
                        if !std::ptr::eq(stack[0].0, &menus::MAIN) {
                            reset_menu_root(&mut stack);
                            (_, selected, scroll) = stack[0];
                            menus::apply_stack(&screen, &stack, &net_now);
                        }
                        screen.set_screen(Screen::Idle);
                        eprintln!("screen         idle");
                    }
                }
                (true, FlipperKey::Down) => selected = (selected + 1).rem_euclid(rows),
                (true, FlipperKey::Up) => selected = (selected - 1).rem_euclid(rows),
                // A row picked from a dropdown opens it, whichever way it is asked to
                // change: what would happen is shown before anything does.
                (true, FlipperKey::Ok | FlipperKey::Run | FlipperKey::Left | FlipperKey::Right)
                    if menus::dropdown_of(&row.act).is_some() =>
                {
                    let choice = menus::dropdown_of(&row.act).unwrap();
                    let runs_security_job = matches!(
                        choice,
                        cz::dropdown::Choice::Ssh
                            | cz::dropdown::Choice::Sudo
                            | cz::dropdown::Choice::VncEncryption
                    );
                    let runs_tunnel_job = matches!(
                        choice,
                        cz::dropdown::Choice::TunnelScene
                            | cz::dropdown::Choice::TunnelProfile
                            | cz::dropdown::Choice::ShareUplink
                    );
                    // Not while the row still says Checking, or an async change is already running.
                    dropdown = if (runs_security_job && harden.is_some())
                        || (runs_tunnel_job && (dialog_soon.is_some() || qr_session.is_some()))
                    {
                        dialog = Some(busy_dialog());
                        None
                    } else {
                        cz::dropdown::Open::new(choice, selected as usize)
                    };
                    if dropdown.is_some() {
                        eprintln!("menu           dropdown {}", row.label);
                    }
                }
                #[cfg(feature = "remote")]
                (true, FlipperKey::Left | FlipperKey::Right)
                    if matches!(row.stat, menus::Stat::KvmHttps) =>
                {
                    // Use the same confirmation as Enter before switching protocols.
                    press.row(FlipperKey::Ok, Instant::now() + flash);
                }
                (true, FlipperKey::Left) | (true, FlipperKey::Right) if is_toggle => {
                    match row.act {
                        menus::Act::Airplane => toggle_airplane!(),
                        menus::Act::Rail(rail) => {
                            if let Err(owner) = rail.toggle() {
                                cap_busy!(row.label.to_string(), &owner);
                            }
                        }
                        menus::Act::LockAtBoot => cz::security::toggle_lock_at_boot(),
                        menus::Act::ShowClock => flipper_ui::clock::toggle(),
                        menus::Act::Speaker => cz::speaker::toggle(),
                        menus::Act::AutoTime => run_job!(cz::datetime::toggle_automatic()),
                        menus::Act::Vault(row) => cz::vault::toggle(row),
                        menus::Act::CapUart => {
                            if let Some(next) = flipper_ui::leds::cz::toggle_cap_uart() {
                                if next != flipper_ui::leds::cz::cap_uart_live() {
                                    dialog = Some(Dialog {
                                        lines: vec![
                                            format!(
                                                "14P Cap UART set to {}",
                                                if next { "ON" } else { "OFF" }
                                            ),
                                            "Reboot now to apply?".into(),
                                        ],
                                        left: "Later",
                                        right: "Reboot",
                                        act: DialogAct::RebootNow,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                    arrow = Some((
                        if event.key == FlipperKey::Left { 1 } else { 2 },
                        Instant::now() + Duration::from_millis(timing::CHEVRON_FLASH_MS as u64),
                    ));
                    menus::apply_stack(&screen, &stack, &net_now);
                }
                (true, FlipperKey::Left) | (true, FlipperKey::Right) if is_step => {
                    let right = event.key == FlipperKey::Right;
                    let moved = match row.act {
                        menus::Act::Theme => {
                            let next = flipper_ui::theme_choice::step_and_save(right);
                            flipper_ui::apply_slint_palette!(
                                screen.global::<flipper_ui::ui::FlipperTheme>(),
                                next.palette()
                            );
                            window.request_redraw();
                            true
                        }
                        menus::Act::AppScale => {
                            flipper_ui::scale::step_and_save_mode(right);
                            true
                        }
                        menus::Act::Backlight => flipper_ui::leds::cz::step_backlight(right),
                        menus::Act::LcdTimeout => flipper_ui::leds::cz::step_lcd_timeout(right),
                        menus::Act::EscHold => cz::esc_hold::step(right),
                        menus::Act::AutoLock => cz::security::step_auto_lock(right),
                        menus::Act::Audio => flipper_ui::audio::step_volume(right),
                        menus::Act::UsbGadget => flipper_ui::leds::cz::step_usb_gadget(right),
                        menus::Act::HdmiMode => flipper_ui::leds::cz::step_hdmi_mode(right),
                        menus::Act::KbdLayout => flipper_ui::leds::cz::step_kbd_layout(right),
                        menus::Act::DesktopVnc => {
                            let next = flipper_ui::desktop::next_vnc(right);
                            if next == "lan" && cz::vnc_password::has_default_password() {
                                dialog = Some(lan_vnc_dialog());
                                false
                            } else {
                                switch_vnc!(next)
                            }
                        }
                        menus::Act::DesktopWs => flipper_ui::desktop::step_workspace(right),
                        menus::Act::DesktopLayout => flipper_ui::desktop::step_layout(right),
                        menus::Act::DesktopAudioSink => flipper_ui::desktop::toggle_audio_sink(),
                        menus::Act::DesktopRes => flipper_ui::desktop::step_resolution(right),
                        menus::Act::WebKvm => {
                            flipper_ui::leds::cz::step_web_kvm_mode(right);
                            #[cfg(feature = "remote")]
                            {
                                cz.kvm_sync_now = true;
                            }
                            true
                        }
                        menus::Act::KvmPinRotate => {
                            cz::kvm_pin::step_rotate();
                            true
                        }
                        menus::Act::Sharing => {
                            flipper_ui::leds::cz::step_share(right);
                            true
                        }
                        menus::Act::TunnelRow(_) => step_tunnel_storage!(),
                        menus::Act::SearchEngine => cz::search_engine::step(right),
                        menus::Act::TempUnit => {
                            flipper_ui::status::toggle_temp_unit();
                            link_scroll = apply_idle(&screen, &idle, link_scroll);
                            detail_dirty = true;
                            true
                        }
                        menus::Act::PowerUnit => {
                            flipper_ui::status::toggle_power_unit();
                            link_scroll = apply_idle(&screen, &idle, link_scroll);
                            true
                        }
                        menus::Act::TimeFormat => {
                            flipper_ui::clock::toggle_format();
                            true
                        }
                        _ => false,
                    };
                    if moved {
                        arrow = Some((
                            if right { 2 } else { 1 },
                            Instant::now() + Duration::from_millis(timing::CHEVRON_FLASH_MS as u64),
                        ));
                        menus::apply_stack(&screen, &stack, &net_now);
                    }
                }
                // Enter on the layout row's `More...` opens the picker, below.
                (true, FlipperKey::Ok) | (true, FlipperKey::Run)
                    if is_step
                        && !(matches!(row.act, menus::Act::KbdLayout)
                            && flipper_ui::leds::cz::kbd_on_more()) =>
                {
                    let moved = match row.act {
                        menus::Act::Theme => {
                            let next = flipper_ui::theme_choice::step_and_save(true);
                            flipper_ui::apply_slint_palette!(
                                screen.global::<flipper_ui::ui::FlipperTheme>(),
                                next.palette()
                            );
                            window.request_redraw();
                            true
                        }
                        menus::Act::AppScale => {
                            flipper_ui::scale::step_and_save_mode(true);
                            true
                        }
                        menus::Act::Backlight => flipper_ui::leds::cz::cycle_backlight(),
                        menus::Act::LcdTimeout => flipper_ui::leds::cz::cycle_lcd_timeout(),
                        menus::Act::EscHold => cz::esc_hold::cycle(),
                        menus::Act::AutoLock => cz::security::cycle_auto_lock(),
                        menus::Act::Audio => flipper_ui::audio::toggle_mute(),
                        menus::Act::UsbGadget => flipper_ui::leds::cz::step_usb_gadget(true),
                        menus::Act::HdmiMode => flipper_ui::leds::cz::step_hdmi_mode(true),
                        menus::Act::KbdLayout => flipper_ui::leds::cz::step_kbd_layout(true),
                        menus::Act::DesktopVnc => {
                            let next = flipper_ui::desktop::next_vnc(true);
                            if next == "lan" && cz::vnc_password::has_default_password() {
                                dialog = Some(lan_vnc_dialog());
                                false
                            } else {
                                switch_vnc!(next)
                            }
                        }
                        menus::Act::DesktopWs => flipper_ui::desktop::step_workspace(true),
                        menus::Act::DesktopLayout => flipper_ui::desktop::step_layout(true),
                        menus::Act::DesktopAudioSink => flipper_ui::desktop::toggle_audio_sink(),
                        menus::Act::DesktopRes => flipper_ui::desktop::step_resolution(true),
                        menus::Act::WebKvm => {
                            flipper_ui::leds::cz::step_web_kvm_mode(true);
                            #[cfg(feature = "remote")]
                            {
                                cz.kvm_sync_now = true;
                            }
                            true
                        }
                        menus::Act::KvmPinRotate => {
                            cz::kvm_pin::step_rotate();
                            true
                        }
                        menus::Act::Sharing => {
                            flipper_ui::leds::cz::step_share(true);
                            true
                        }
                        menus::Act::TunnelRow(_) => step_tunnel_storage!(),
                        menus::Act::SearchEngine => cz::search_engine::step(true),
                        menus::Act::TempUnit => {
                            flipper_ui::status::toggle_temp_unit();
                            link_scroll = apply_idle(&screen, &idle, link_scroll);
                            detail_dirty = true;
                            true
                        }
                        menus::Act::PowerUnit => {
                            flipper_ui::status::toggle_power_unit();
                            link_scroll = apply_idle(&screen, &idle, link_scroll);
                            true
                        }
                        menus::Act::TimeFormat => {
                            flipper_ui::clock::toggle_format();
                            true
                        }
                        _ => false,
                    };
                    if moved {
                        arrow = Some((
                            2,
                            Instant::now() + Duration::from_millis(timing::CHEVRON_FLASH_MS as u64),
                        ));
                        menus::apply_stack(&screen, &stack, &net_now);
                    }
                }
                (true, FlipperKey::Ok) | (true, FlipperKey::Run) if is_toggle => {
                    match row.act {
                        menus::Act::Airplane => toggle_airplane!(),
                        menus::Act::Rail(rail) => {
                            if let Err(owner) = rail.toggle() {
                                cap_busy!(row.label.to_string(), &owner);
                            }
                        }
                        menus::Act::LockAtBoot => cz::security::toggle_lock_at_boot(),
                        menus::Act::ShowClock => flipper_ui::clock::toggle(),
                        menus::Act::Speaker => cz::speaker::toggle(),
                        menus::Act::AutoTime => run_job!(cz::datetime::toggle_automatic()),
                        menus::Act::Vault(row) => cz::vault::toggle(row),
                        menus::Act::CapUart => {
                            if let Some(next) = flipper_ui::leds::cz::toggle_cap_uart() {
                                if next != flipper_ui::leds::cz::cap_uart_live() {
                                    dialog = Some(Dialog {
                                        lines: vec![
                                            format!(
                                                "14P Cap UART set to {}",
                                                if next { "ON" } else { "OFF" }
                                            ),
                                            "Reboot now to apply?".into(),
                                        ],
                                        left: "Later",
                                        right: "Reboot",
                                        act: DialogAct::RebootNow,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                    menus::apply_stack(&screen, &stack, &net_now);
                }
                (true, FlipperKey::Ok) | (true, FlipperKey::Run) => {
                    press.row(FlipperKey::Ok, Instant::now() + flash);
                }
                (_, FlipperKey::Ok) => {
                    screen.set_screen(Screen::Menu);
                    eprintln!("screen         menu (ok on idle)");
                }
                _ if labelled_soft => match slot {
                    Some(i) => press.soft(event.key, i, Instant::now() + flash),
                    None => press.row(event.key, Instant::now() + flash),
                },
                _ => {}
            }
        }
        if consumed > 0 {
            pending_input.drain(..consumed);
        }

        if let Some((pressed_key, pressed_slot)) = press.expired(Instant::now()) {
            let slot = pressed_slot;
            // The flash has been seen; now do what the button says.
            {
                let key = pressed_key;
                // A dialog's own buttons, resolved before anything else since it
                // was holding every key. Only while it is actually on screen: with
                // an app or the switcher in front it is covered, not asked, and a
                // soft key pressed over there is not an answer to it.
                let covered = switcher.is_some();
                if let Some(d) = dialog.take().filter(|_| !covered) {
                    #[cfg(feature = "remote")]
                    if let (Some(4), DialogAct::Https(action)) = (slot, &d.act) {
                        use flipper_ui::remote::Certificate;
                        use menus::HttpsAction::*;
                        let change = match action {
                            Enable => Certificate::set_enabled(true),
                            Disable => Certificate::set_enabled(false),
                            Regenerate => Certificate::regenerate().map(Some),
                            Fingerprint => unreachable!("fingerprint has no confirmation"),
                        };
                        match change {
                            Ok(hash) => {
                                // Replacing a saved certificate leaves existing HTTP sessions alone.
                                if *action != Regenerate
                                    || Certificate::current() != Certificate::Saved
                                {
                                    web = None;
                                    cz.active_kvm_cfg = None;
                                    cz.kvm_sync_now = true;
                                }
                                dialog = hash.map(|hash| certificate_info(Ok(hash)));
                            }
                            Err(e) => {
                                eprintln!("web kvm        HTTPS setting: {e}");
                                dialog = Some(Dialog {
                                    lines: vec![
                                        "Could not change Web KVM HTTPS.".into(),
                                        "Check the certificate and storage.".into(),
                                    ],
                                    left: "Back",
                                    right: "",
                                    act: DialogAct::None,
                                });
                            }
                        }
                        menus::apply_stack(&screen, &stack, &net_now);
                    }
                    if d.act == DialogAct::InstallDeps {
                        match (slot, deps.take()) {
                            // Install: run it, streaming output to the log.
                            (Some(4), Some(Deps::Asking(idx, m))) => start_install!(idx, m),
                            // Cancel, or a dialog with nothing behind it. The app
                            // never started, so its card goes: a card that leads
                            // back to a question nobody is asking any more is a
                            // dead end.
                            (_, stage) => {
                                if let Some(idx) = stage.as_ref().map(|s| match s {
                                    Deps::Checking(i, _)
                                    | Deps::Asking(i, _)
                                    | Deps::Installing(i, ..)
                                    | Deps::Done(i, _) => *i,
                                }) {
                                    if let Some(entry) = apps.get(idx as usize) {
                                        recents.close(&entry.app_id());
                                    }
                                }
                                screen.set_screen(launched_from);
                            }
                        }
                    } else if d.act == DialogAct::ForceUpdate {
                        if let Some(detail::Live::Update(p)) =
                            live.as_ref().filter(|_| slot == Some(4))
                        {
                            if p.start_update() {
                                eprintln!("action         forced update starting");
                                detail_dirty = true;
                            }
                        }
                    } else if d.act == DialogAct::SimSwitch {
                        // The selector first, then the restart that makes the modem
                        // read the card: it does not notice the swap by itself. The
                        // main page then says "Restarting modem" until it is back.
                        if let Some(detail::Live::Modem(m)) =
                            live.as_mut().filter(|_| slot == Some(4))
                        {
                            if let Some(card) = m.card() {
                                if modem_change.is_none() {
                                    let dev = m.physdev();
                                    let (tx, rx) = std::sync::mpsc::channel();
                                    std::thread::spawn(move || {
                                        let result = flipper_ui::simsel::set(card.other());
                                        if let (Ok(()), Some(dev)) = (&result, dev) {
                                            flipper_ui::mm::reset(&dev);
                                        }
                                        let _ = tx.send(result);
                                    });
                                    modem_change = Some((true, rx));
                                }
                                detail_dirty = true;
                            }
                        }
                    } else if d.act == DialogAct::Rollback {
                        if let Some(detail::Live::Update(p)) =
                            live.as_ref().filter(|_| slot == Some(4))
                        {
                            if p.start_rollback() {
                                eprintln!("action         rollback starting");
                                detail_dirty = true;
                            }
                        }
                    } else if slot == Some(4) && d.act == DialogAct::RebootNow {
                        eprintln!("action         rebooting to apply a change");
                        if power.is_none() {
                            power = Some(flipper_ui::system::power(false));
                        }
                    } else if slot == Some(4) && d.act == DialogAct::RebootToStock {
                        eprintln!("action         rebooting to the original OS");
                        if power.is_none() {
                            power = Some(flipper_ui::system::reboot_to_stock_os());
                        }
                    } else if slot == Some(4) && d.act == DialogAct::EnableCapUartAndReboot {
                        let _ = flipper_ui::leds::cz::set_cap_uart(true);
                        eprintln!("action         enabled Cap UART & rebooting for GPS");
                        if power.is_none() {
                            power = Some(flipper_ui::system::power(false));
                        }
                    } else if slot == Some(4) && d.act == DialogAct::AutoTimeOff {
                        run_job!(cz::datetime::set_automatic(false));
                        edit_time!();
                    } else if slot == Some(4) && d.act == DialogAct::EnableUsbGadget {
                        let _ = flipper_ui::leds::cz::enable_usb_gadget_net();
                        if screen.get_screen() == Screen::Menu {
                            menus::apply_stack(&screen, &stack, &net_now);
                        }
                        window.request_redraw();
                    } else if slot == Some(4) && d.act == DialogAct::VncLan {
                        if switch_vnc!("lan") && screen.get_screen() == Screen::Menu {
                            menus::apply_stack(&screen, &stack, &net_now);
                        }
                        window.request_redraw();
                    } else if slot == Some(4) && d.act == DialogAct::EnterDesktopInput {
                        let prev_screen = screen.get_screen();
                        let res = run_desktop_input(
                            &screen,
                            &window,
                            &mut frame,
                            &mut sink,
                            &mut input,
                            &mut cz.desktop_hid,
                            #[cfg(feature = "remote")]
                            &mut web,
                        );
                        cz.was_desktop_live = flipper_ui::desktop::socket_live();
                        if let Err(why) = res {
                            dialog = Some(Dialog {
                                lines: vec!["Desktop Input".into(), why],
                                left: "Back",
                                right: "",
                                act: DialogAct::None,
                            });
                        }
                        if prev_screen == Screen::Idle {
                            link_scroll = apply_idle(&screen, &idle, link_scroll);
                            screen.set_screen(Screen::Idle);
                        } else {
                            menu_again!();
                        }
                        was_app_panel = true;
                        drop_pending = true;
                        cz.backlight.touch(Instant::now());
                        window.request_redraw();
                    } else if let (
                        Some(4),
                        DialogAct::InstallEditor(_)
                        | DialogAct::InstallPackage(_)
                        | DialogAct::InstallBrowserForDocs,
                    ) = (slot, &d.act)
                    {
                        // cz-pkg shows apt at work and waits for Enter.
                        let (name, (prog, args)) = match d.act {
                            DialogAct::InstallEditor(i) => {
                                (cz::text_editor::EDITORS[i].name, cz::text_editor::installer(i))
                            }
                            DialogAct::InstallPackage(i) => {
                                let set = &cz::packages::PACKAGES[i];
                                (set.name, cz::packages::installer(set.name, set.debs))
                            }
                            DialogAct::InstallBrowserForDocs => {
                                let set = &cz::packages::PACKAGES[cz::packages::BROWSER];
                                (set.name, cz::packages::installer(set.name, set.debs))
                            }
                            _ => unreachable!("matched above"),
                        };
                        let res = run_fb_app(
                            name,
                            prog,
                            &args,
                            None,
                            &screen,
                            &window,
                            &mut frame,
                            &mut sink,
                            &mut input,
                            &mut cz.uinput,
                            #[cfg(feature = "remote")]
                            &mut web,
                        );
                        if let Err(why) = res {
                            dialog = Some(Dialog {
                                lines: vec![name.into(), why],
                                left: "Back",
                                right: "",
                                act: DialogAct::None,
                            });
                        } else if let DialogAct::InstallEditor(i) = d.act {
                            // An editor that went in is the one the user asked for.
                            if cz::text_editor::installed(i) && cz::text_editor::select(i) {
                                eprintln!("action         text editor {name}");
                            }
                        } else if d.act == DialogAct::InstallBrowserForDocs
                            && cz::packages::installed(cz::packages::BROWSER)
                        {
                            let url = detail::docs_url();
                            let browse_args = ["--hud", "/usr/bin/cz-browser", url.as_str()];
                            let res = run_fb_app(
                                "Help",
                                "/usr/bin/cz-flipper-term",
                                &browse_args,
                                None,
                                &screen,
                                &window,
                                &mut frame,
                                &mut sink,
                                &mut input,
                                &mut cz.uinput,
                                #[cfg(feature = "remote")]
                                &mut web,
                            );
                            if !matches!(res, Ok(cz::fb_handoff::Ran::Hidden)) {
                                recents.close("Help");
                            }
                            if let Err(why) = res {
                                let words: Vec<String> =
                                    why.split(' ').map(str::to_string).collect();
                                let mut lines = vec!["Help".into()];
                                lines.extend(dialog_wrap(&words));
                                dialog = Some(Dialog {
                                    lines,
                                    left: "Back",
                                    right: "",
                                    act: DialogAct::None,
                                });
                            }
                        }
                        was_app_panel = true;
                        drop_pending = true;
                        cz.backlight.wake(Instant::now());
                        menu_again!();
                        window.request_redraw();
                    } else if let (Some(4), DialogAct::AuthorizeKey(key)) = (slot, &d.act) {
                        confirm_for = Some(Confirmed::AuthorizeKey(key.clone()));
                    } else if slot == Some(4) && d.act == DialogAct::RotateHostKeys {
                        confirm_for = Some(Confirmed::RotateHostKeys);
                    } else if slot == Some(4) && d.act == DialogAct::CreateVault {
                        if cz::vault::own_passphrase() {
                            change_password = Some(cz::unlock::Purpose::NewVault);
                        } else {
                            confirm_for = Some(Confirmed::CreateVault);
                        }
                    } else if slot == Some(4) && d.act == DialogAct::SetWipePin {
                        change_password = Some(cz::unlock::Purpose::WipePin);
                    } else if slot == Some(4) && d.act == DialogAct::ClearWipePin {
                        if harden.is_some() {
                            dialog = Some(busy_dialog());
                        } else {
                            eprintln!("vault          turning the wipe PIN off");
                            harden = Some(cz::vault::clear_wipe_pin());
                        }
                    } else if slot == Some(4) && d.act == DialogAct::RemoveVault {
                        if harden.is_some() {
                            dialog = Some(busy_dialog());
                        } else {
                            eprintln!("vault          deleting");
                            harden = Some(cz::vault::remove());
                            menus::apply_stack(&screen, &stack, &net_now);
                        }
                    } else if slot == Some(4) && d.act == DialogAct::UndoHarden {
                        confirm_for = Some(Confirmed::UndoHarden);
                    } else if slot == Some(4) && d.act == DialogAct::SudoAsk {
                        confirm_for = Some(Confirmed::SudoAsk);
                    } else if let (Some(4), DialogAct::Harden(new_password)) = (slot, &d.act) {
                        if *new_password {
                            change_password = Some(cz::unlock::Purpose::Change);
                            harden_change = true;
                        } else {
                            confirm_for = Some(Confirmed::Harden);
                        }
                    } else if slot == Some(4) && d.act == DialogAct::SshKeysOnly {
                        if harden.is_some() {
                            dialog = Some(busy_dialog());
                        } else {
                            eprintln!("security       SSH to keys only");
                            harden = Some(cz::security::set_ssh(cz::security::Ssh::Keys));
                        }
                    } else if slot == Some(4) && d.act == DialogAct::ClearAirplane {
                        net.set_airplane(false);
                        flipper_ui::mm::reset_all_after(flipper_ui::mm::RADIO_SETTLE);
                        // menu.js proceeds to the action the dialog interrupted.
                        open_detail!(menus::Detail::Modem);
                        if let Some(detail::Live::Modem(m)) = live.as_ref() {
                            m.switched();
                        }
                    } else if let DialogAct::Install(idx) = d.act {
                        // Confirmed, or backed out of. The queue is the runtime first
                        // and the app second, so a script is never on the device
                        // ahead of the thing that starts it.
                        if let Some(offer) = match &shop {
                            Shop::Open(o) => o.get(idx),
                            _ => None,
                        }
                        .filter(|_| slot == Some(4))
                        {
                            use flipper_ui::catalogue::{needs, Needs};
                            let offers = match &shop {
                                Shop::Open(offers) => offers.as_slice(),
                                _ => &[],
                            };
                            let mut queue = Vec::new();
                            if let Needs::Runtime(runtime) = needs(offer, &apps, offers) {
                                queue.push(runtime.clone());
                            }
                            queue.push(offer.clone());
                            let total: u64 = queue.iter().map(|q| q.size).sum();
                            let of = queue.len();
                            let first = queue[0].name.clone();
                            let (tx, rx) = std::sync::mpsc::channel();
                            let root = flipper_ui::bundle::root();
                            std::thread::spawn(move || {
                                for (i, item) in queue.iter().enumerate() {
                                    let _ = tx.send(Step::Begin(item.name.clone(), i, of));
                                    let mut failed = None;
                                    flipper_ui::catalogue::install(item, &root, |p| {
                                        match p {
                                            flipper_ui::fetch::Progress::Fetching(so_far, all) => {
                                                let _ = tx.send(Step::Fetching(so_far, all));
                                            }
                                            flipper_ui::fetch::Progress::Failed(e) => {
                                                failed = Some(e)
                                            }
                                            flipper_ui::fetch::Progress::Ready(_) => {}
                                        };
                                    });
                                    if let Some(e) = failed {
                                        let _ = tx.send(Step::Failed(e));
                                        return;
                                    }
                                }
                                let _ = tx.send(Step::Done);
                            });
                            eprintln!("apps           installing {first}");
                            installing = Some(Installing {
                                name: first.clone(),
                                at: 0,
                                of,
                                so_far: 0,
                                total,
                                rx,
                            });
                            // The same dialog frame carries the progress, so the
                            // question becomes the answer in place rather than
                            // closing and reopening under the person's hands.
                            dialog = Some(Dialog {
                                lines: vec![first, "starting".into()],
                                left: "",
                                right: "",
                                act: DialogAct::None,
                            });
                        }
                    } else if let DialogAct::Uninstall(idx) = d.act {
                        // Confirmed, or backed out of: Back leaves the info page up.
                        if let Some(app) = apps.get(idx).cloned().filter(|_| slot == Some(4)) {
                            // A running app holds its files open and its window on the
                            // panel; removing it under itself is not what anyone meant.
                            #[cfg(feature = "wayland")]
                            let running = wl_apps.iter().any(|a| a.name == app.app_id());
                            #[cfg(not(feature = "wayland"))]
                            let running = false;
                            if running {
                                dialog = Some(Dialog {
                                    lines: vec![
                                        app.name.clone(),
                                        "is running: close it first".into(),
                                    ],
                                    left: "Back",
                                    right: "",
                                    act: DialogAct::None,
                                });
                            } else {
                                let name = app.name.clone();
                                let (tx, rx) = std::sync::mpsc::channel();
                                std::thread::Builder::new()
                                    .name("app-uninstall".into())
                                    .spawn(move || {
                                        let _ = tx.send(app.uninstall_from_panel());
                                    })
                                    .ok();
                                uninstalling = Some((name.clone(), rx));
                                dialog = Some(Dialog {
                                    lines: vec![name, "removing...".into()],
                                    left: "",
                                    right: "",
                                    act: DialogAct::None,
                                });
                            }
                        }
                    } else if d.act == DialogAct::LowBattery {
                        low_battery.acknowledge();
                        if screen.get_backdrop() {
                            screen.set_backdrop(false);
                        }
                        #[cfg(feature = "wayland")]
                        if let Some(prev) = low_bat_prev_wl.take() {
                            if wl_front.is_none() && wl_apps.iter().any(|a| a.name == prev) {
                                wl_front = Some(prev);
                                wl_fresh = true;
                                was_app_panel = true;
                                drop_pending = true;
                            }
                        }
                        window.request_redraw();
                        eprintln!("battery        low-battery popup acknowledged");
                    }
                } else if screen.get_screen() == Screen::TextInput {
                    let value =
                        kb.take().and_then(|input| (key == FlipperKey::Ok).then_some(input.text));
                    match &kb_for {
                        KbFor::Setting(input, over) => {
                            if let (Some(value), wifi::Modal::Details(d)) = (value, &mut wifi_modal)
                            {
                                if let Some(editor) = d.editor.as_mut() {
                                    editor.set(*input, value);
                                }
                            }
                            wifi_dirty = true;
                            screen.set_screen(*over);
                        }
                        KbFor::HiddenName { .. } => {
                            wifi_dirty = true;
                            screen.set_screen(Screen::Wifi);
                            if let Some(ssid) = value {
                                kb = Some(flipper_ui::keyboard::TextInput::draft(
                                    &format!("Password for {ssid}"),
                                    "",
                                ));
                                kb_for = KbFor::Passphrase { ssid, hidden: true, retry: None };
                                kb_dirty = true;
                                screen.set_screen(Screen::TextInput);
                            }
                        }
                        KbFor::Passphrase { ssid, hidden, .. } => {
                            let (ssid, hidden) = (ssid.clone(), *hidden);
                            wifi_dirty = true;
                            screen.set_screen(Screen::Wifi);
                            if let Some(password) = value {
                                let (joining, draft) = (ssid.clone(), password.clone());
                                wifi_op = Some((
                                    wifi::Op::JoinKeyed { ssid, hidden, draft },
                                    wifi::spawn_op(move || {
                                        if hidden {
                                            flipper_ui::wifi::connect_hidden(&joining, &password)
                                        } else {
                                            flipper_ui::wifi::connect(&joining, &password)
                                        }
                                    }),
                                ));
                            } else if hidden {
                                ask_hidden_name!(&ssid, false);
                            }
                        }
                        KbFor::KvmPin => {
                            if let Some(pin) = value {
                                if cz::kvm_pin::save(&pin) {
                                    #[cfg(feature = "remote")]
                                    {
                                        cz.kvm_sync_now = true;
                                    }
                                } else {
                                    dialog = Some(Dialog {
                                        lines: vec!["Could not save the PIN.".into()],
                                        left: "Back",
                                        right: "",
                                        act: DialogAct::None,
                                    });
                                }
                            }
                            menu_again!();
                        }
                        KbFor::DateTime(edit) => {
                            menu_again!();
                            if let Some(job) = value.and_then(|_| edit.set()) {
                                run_job!(job);
                            }
                        }
                        KbFor::SessionName => {
                            if let (Some(slug), Some(detail::Live::Session(sess))) =
                                (value, live.as_mut())
                            {
                                sess.start_with_name(Some(&slug));
                            }
                            detail_dirty = true;
                            screen.set_screen(Screen::Detail);
                        }
                        #[cfg(feature = "wayland")]
                        KbFor::App { .. } => app_kb_done!(value),
                    }
                // A modal's row has shown its press; now do what it says. Every one
                // of these hands the work to a thread: nmcli takes ten to
                // twenty-five seconds over a join on a slow AP.
                } else if on_settings(screen.get_screen(), &wifi_modal) {
                    let toast_for = Duration::from_millis(timing::TOAST_MS as u64);
                    let mut next: Option<wifi::Modal> = None;
                    match &mut wifi_modal {
                        wifi::Modal::Visible(list) => {
                            let scan = wifi_live.as_ref().map(|l| l.scan.get()).unwrap_or_default();
                            let saved =
                                wifi_live.as_ref().and_then(|l| l.saved.get()).unwrap_or_default();
                            if let Some(picked) = scan.networks.get(list.selected as usize) {
                                let ssid = picked.ssid.clone();
                                let known = wifi::saved_match(&saved, &ssid);
                                if net_now.wifi_connected && net_now.ssid == ssid {
                                    // Nothing to do, said out loud: without this the
                                    // press looks like it was swallowed.
                                    wifi_toast = Some((
                                        "Already connected".into(),
                                        Instant::now() + toast_for,
                                    ));
                                } else if let Some(profile) = known {
                                    // A profile for it already exists, so nmcli has
                                    // the passphrase and there is nothing to ask.
                                    let name = profile.clone();
                                    wifi_op = Some((
                                        wifi::Op::JoinSaved(ssid),
                                        wifi::spawn_op(move || {
                                            flipper_ui::wifi::connect(&name, "")
                                        }),
                                    ));
                                } else if picked.security.is_empty() {
                                    // An open network has no passphrase to collect.
                                    let name = ssid.clone();
                                    wifi_op = Some((
                                        wifi::Op::JoinOpen,
                                        wifi::spawn_op(move || {
                                            flipper_ui::wifi::connect(&name, "")
                                        }),
                                    ));
                                } else {
                                    kb = Some(flipper_ui::keyboard::TextInput::draft(
                                        &format!("Password for {ssid}"),
                                        "",
                                    ));
                                    kb_for = KbFor::Passphrase { ssid, hidden: false, retry: None };
                                    kb_dirty = true;
                                    screen.set_screen(Screen::TextInput);
                                }
                            }
                            wifi_dirty = true;
                        }
                        // A saved profile opens its settings, and the list it was
                        // picked from closes rather than staying behind it: back
                        // from the settings is back to the page, which is what
                        // wifi.js does here.
                        wifi::Modal::Saved(list) => {
                            let saved =
                                wifi_live.as_ref().and_then(|l| l.saved.get()).unwrap_or_default();
                            if let Some(profile) = saved.get(list.selected as usize) {
                                let title = if profile.ssid.is_empty() {
                                    &profile.name
                                } else {
                                    &profile.ssid
                                };
                                let active = net_now.wifi_connected && net_now.ssid == profile.name;
                                next = Some(wifi::Modal::Details(wifi::Detail::open(
                                    &profile.name,
                                    title,
                                    active,
                                )));
                            }
                            wifi_dirty = true;
                        }
                        wifi::Modal::Details(d) => {
                            let view = d.view();
                            let name = d.name.clone();
                            match view.rows.get(d.selected as usize).map(|r| r.act) {
                                Some(wifi::DetailAct::Disconnect) => {
                                    wifi_op = Some((
                                        wifi::Op::Profile,
                                        wifi::spawn_op(move || flipper_ui::wifi::disconnect(&name)),
                                    ));
                                }
                                Some(wifi::DetailAct::Forget) => {
                                    wifi_op = Some((
                                        wifi::Op::Profile,
                                        wifi::spawn_op(move || flipper_ui::wifi::forget(&name)),
                                    ));
                                }
                                // A toggle flips on ok as well as on left and right,
                                // matching the onToggle branch there.
                                Some(
                                    act @ (wifi::DetailAct::AutoJoin
                                    | wifi::DetailAct::PowerSaving
                                    | wifi::DetailAct::UnlimitedRetries),
                                ) if wifi_op.is_none() => {
                                    wifi_op = d.toggle(act);
                                }
                                Some(wifi::DetailAct::ShareQr) => {
                                    if let Some(det) = d.details.as_ref().filter(|det| det.known) {
                                        let payload = wifi::format_wifi_qr(
                                            &det.ssid,
                                            &det.password,
                                            det.hidden,
                                        );
                                        if let Some(image) = wifi::share_qr_image(&payload) {
                                            next = Some(wifi::Modal::ShareQr(Box::new(
                                                wifi::ShareQr {
                                                    ssid: det.ssid.clone(),
                                                    open_net: det.password.is_empty(),
                                                    hidden: det.hidden,
                                                    image,
                                                    back_name: d.name.clone(),
                                                    back_title: d.title.clone(),
                                                    back_active: d.active,
                                                    back_selected: d.selected,
                                                    back_scroll: d.scroll,
                                                },
                                            )));
                                        } else {
                                            wifi_toast = Some((
                                                "QR payload too long".into(),
                                                Instant::now() + toast_for,
                                            ));
                                        }
                                    }
                                }
                                Some(card @ (wifi::DetailAct::Card(_) | wifi::DetailAct::Mac)) => {
                                    if let Some(details) = d.details.as_ref().filter(|d| d.known) {
                                        match wifi::form::open(details, card, d.active) {
                                            Ok(editor) => {
                                                d.editor = Some(editor);
                                                wifi_toast = None;
                                            }
                                            Err(msg) => {
                                                wifi_toast =
                                                    Some((msg.into(), Instant::now() + toast_for))
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                            wifi_dirty = true;
                        }
                        wifi::Modal::None | wifi::Modal::ScanQr(_) | wifi::Modal::ShareQr(_) => {}
                    }
                    if let Some(modal) = next {
                        wifi_modal = modal;
                    }
                } else if screen.get_screen() == Screen::Modem {
                    use flipper_ui::modem::{Page, What};
                    let (what, config, open) = match live.as_ref() {
                        Some(detail::Live::Modem(m)) => {
                            let items = m.items();
                            (items.get(m.selected).copied(), !items.is_empty(), true)
                        }
                        _ => (None, false, false),
                    };
                    let next = match (key, what) {
                        (FlipperKey::Escape, _) => None,
                        (FlipperKey::Ok | FlipperKey::View, Some(What::Sim)) => Some(Page::Sim),
                        (FlipperKey::View, Some(What::Radio)) => Some(Page::Device),
                        (FlipperKey::Ok, Some(What::Signal)) => Some(Page::Signal),
                        (FlipperKey::Ok, Some(What::Network)) => Some(Page::Network),
                        // Only with a modem on screen, as buttons() shows it.
                        (FlipperKey::Edit, _) if config => Some(Page::Config),
                        // The radio switch: the M.2 slot's rfkill line, where there is
                        // one. The screen follows from sysfs on the redraw.
                        (FlipperKey::Ok, Some(What::Radio)) => {
                            if let Some(detail::Live::Modem(m)) = live.as_ref() {
                                if m.has_switch() {
                                    let block = !flipper_ui::mm::m2_blocked();
                                    if modem_change.is_none() {
                                        let dev = m.physdev();
                                        let (tx, rx) = std::sync::mpsc::channel();
                                        std::thread::spawn(move || {
                                            let result = flipper_ui::mm::set_m2_blocked(block);
                                            if let (Ok(()), false, Some(dev)) =
                                                (&result, block, dev)
                                            {
                                                flipper_ui::mm::reset_after(
                                                    &dev,
                                                    flipper_ui::mm::RADIO_SETTLE,
                                                );
                                            }
                                            let _ = tx.send(result);
                                        });
                                        modem_change = Some((false, rx));
                                    }
                                    detail_dirty = true;
                                }
                            }
                            Some(Page::Main)
                        }
                        _ => Some(Page::Main),
                    };
                    match next {
                        None => {
                            live = None;
                            menu_again!();
                        }
                        Some(Page::Main) => {}
                        Some(page) if open => {
                            if let Some(detail::Live::Modem(m)) = live.as_mut() {
                                m.page = page;
                            }
                            detail_offset = 0;
                            let trail =
                                menus::crumb(&stack, &format!("5G Modem > {}", page.title()));
                            screen.set_breadcrumb(trail.as_str().into());
                            screen.set_screen(Screen::Detail);
                            detail_dirty = true;
                            eprintln!("modem          page {}", page.title());
                        }
                        Some(_) => {}
                    }
                } else if matches!(screen.get_screen(), Screen::Detail | Screen::Ethernet) {
                    match key {
                        // Back to the menu that opened this screen. Dropping the
                        // watch stops its poller.
                        FlipperKey::Escape if detail_qr => {
                            detail_qr = false;
                            detail_dirty = true;
                        }
                        // The switch, the 5G Modem app's SIM page's first line: asks
                        // first, since the modem restarts and is gone for about a minute.
                        FlipperKey::Ok
                            if matches!(&live, Some(detail::Live::Modem(m))
                                if m.page == flipper_ui::modem::Page::Sim && !m.switching()) =>
                        {
                            if let Some(card) = match &live {
                                Some(detail::Live::Modem(m)) => m.card(),
                                _ => None,
                            } {
                                dialog = Some(Dialog {
                                    lines: vec![
                                        format!("Switch to {}?", card.other().name()),
                                        "The modem restarts".into(),
                                    ],
                                    left: "Cancel",
                                    right: "Switch",
                                    act: DialogAct::SimSwitch,
                                });
                            }
                        }
                        // A page of the 5G Modem app goes back to its main page.
                        FlipperKey::Escape
                            if matches!(&live, Some(detail::Live::Modem(m))
                                if m.page != flipper_ui::modem::Page::Main) =>
                        {
                            if let Some(detail::Live::Modem(m)) = live.as_mut() {
                                m.page = flipper_ui::modem::Page::Main;
                            }
                            let trail = menus::crumb(&stack, menus::Detail::Modem.title());
                            screen.set_breadcrumb(trail.as_str().into());
                            screen.set_screen(Screen::Modem);
                            detail_dirty = true;
                        }
                        FlipperKey::Escape if parked.is_some() => {
                            if let Some((mut prev, offset)) = parked.take() {
                                if let detail::Live::Session(session) = &mut prev {
                                    session.refresh();
                                }
                                let title = match &prev {
                                    detail::Live::Session(_) => menus::Detail::Session.title(),
                                    _ => menus::Detail::System.title(),
                                };
                                live = Some(prev);
                                detail_offset = offset;
                                let trail = menus::crumb(&stack, title);
                                screen.set_breadcrumb(trail.as_str().into());
                            }
                            detail_dirty = true;
                        }
                        // The run can start while the press shows.
                        FlipperKey::Escape if cz::update_lock::is_locked(live.as_ref()) => {}
                        FlipperKey::Escape => {
                            live = None;
                            menu_again!();
                        }
                        FlipperKey::Edit
                            if live
                                .as_ref()
                                .is_some_and(|l| l.buttons(detail_offset)[3] == "QR") =>
                        {
                            detail_qr = true;
                            detail_dirty = true;
                        }
                        FlipperKey::Run if matches!(live, Some(detail::Live::Desktop(_))) => {
                            let res = run_desktop_input(
                                &screen,
                                &window,
                                &mut frame,
                                &mut sink,
                                &mut input,
                                &mut cz.desktop_hid,
                                #[cfg(feature = "remote")]
                                &mut web,
                            );
                            cz.was_desktop_live = flipper_ui::desktop::socket_live();
                            if let Err(why) = res {
                                dialog = Some(Dialog {
                                    lines: vec!["Desktop Input".into(), why],
                                    left: "Back",
                                    right: "",
                                    act: DialogAct::None,
                                });
                            }
                            let trail = menus::crumb(&stack, menus::Detail::Desktop.title());
                            screen.set_breadcrumb(trail.as_str().into());
                            detail_dirty = true;
                            was_app_panel = true;
                            drop_pending = true;
                            cz.backlight.touch(Instant::now());
                            window.request_redraw();
                        }
                        // Software Revisions, over System info, when there is a record
                        // to show: the key is blank otherwise.
                        FlipperKey::View
                            if !detail_qr
                                && live.as_ref().is_some_and(|l| {
                                    l.buttons(detail_offset)[1] == "Revisions"
                                }) =>
                        {
                            // The record System info already read, rather than
                            // asking for it again on this thread.
                            let install = match &live {
                                Some(detail::Live::System(w)) => w.get().install,
                                _ => Default::default(),
                            };
                            if let Some(system) = live.take() {
                                parked = Some((system, detail_offset));
                            }
                            live = Some(detail::Live::Revisions(install));
                            detail_offset = 0;
                            let trail = menus::crumb(
                                &stack,
                                &format!(
                                    "{} > {}",
                                    menus::Detail::System.title(),
                                    menus::Detail::Revisions.title()
                                ),
                            );
                            screen.set_breadcrumb(trail.as_str().into());
                            detail_dirty = true;
                        }
                        FlipperKey::Run
                            if matches!(
                                live,
                                Some(
                                    detail::Live::System(_)
                                        | detail::Live::Revisions(_)
                                        | detail::Live::About(_)
                                )
                            ) =>
                        {
                            if let Some((at, _)) =
                                live.as_ref().and_then(|l| l.next_stop(detail_offset))
                            {
                                detail_offset = at;
                                detail_dirty = true;
                            }
                        }
                        // Update. A forced one asks first: it may install an older
                        // build, or the same one again.
                        FlipperKey::Run if matches!(live, Some(detail::Live::Update(_))) => {
                            if let Some(detail::Live::Update(p)) = live.as_ref() {
                                if !p.idle() {
                                } else if p.forced() {
                                    if let Some(lbl) = p.chosen_label() {
                                        dialog = Some(Dialog {
                                            lines: vec![format!("Reinstall {lbl}?")],
                                            left: "Back",
                                            right: "Update",
                                            act: DialogAct::ForceUpdate,
                                        });
                                    }
                                } else if p.start_update() {
                                    eprintln!("action         update starting");
                                    detail_dirty = true;
                                }
                            }
                        }
                        // Rollback deletes the newer build, so it asks first.
                        FlipperKey::Edit
                            if live
                                .as_ref()
                                .is_some_and(|l| l.buttons(detail_offset)[3] == "Rollback") =>
                        {
                            if let Some(kept_lbl) = match &live {
                                Some(detail::Live::Update(p)) => p.kept().map(|k| k.shown()),
                                _ => None,
                            } {
                                dialog = Some(Dialog {
                                    lines: vec![
                                        format!("Go back to {kept_lbl}?"),
                                        "Restores the previous Cyberdeck build".into(),
                                    ],
                                    left: "Back",
                                    right: "Rollback",
                                    act: DialogAct::Rollback,
                                });
                            }
                        }
                        FlipperKey::View if matches!(live, Some(detail::Live::Session(_))) => {
                            let active = matches!(
                                live,
                                Some(detail::Live::Session(ref s)) if s.is_active()
                            );
                            if active {
                                if let Some(prev) = live.take() {
                                    parked = Some((prev, detail_offset));
                                }
                                live = Some(detail::Live::open(menus::Detail::QrFerry));
                                detail_offset = 0;
                                let trail = menus::crumb(
                                    &stack,
                                    &format!(
                                        "{} > {}",
                                        menus::Detail::Session.title(),
                                        menus::Detail::QrFerry.title()
                                    ),
                                );
                                screen.set_breadcrumb(trail.as_str().into());
                                detail_dirty = true;
                            } else {
                                kb = Some(flipper_ui::keyboard::TextInput::draft(
                                    "Session Name",
                                    "",
                                ));
                                kb_for = KbFor::SessionName;
                                kb_dirty = true;
                                screen.set_screen(Screen::TextInput);
                                press.cancel();
                            }
                        }
                        FlipperKey::Edit if matches!(live, Some(detail::Live::Session(_))) => {
                            if let Some(detail::Live::Session(sess)) = live.as_mut() {
                                sess.write_report();
                            }
                            detail_dirty = true;
                        }
                        FlipperKey::Run if matches!(live, Some(detail::Live::Session(_))) => {
                            if let Some(detail::Live::Session(sess)) = live.as_mut() {
                                if sess.is_active() {
                                    sess.stop_active();
                                } else {
                                    sess.start_with_name(None);
                                }
                            }
                            detail_dirty = true;
                        }
                        // The channel, on the soft key its label sits over.
                        FlipperKey::View if live.as_mut().is_some_and(|l| l.step_channel()) => {
                            detail_dirty = true;
                        }
                        _ => {}
                    }
                } else if key == FlipperKey::Ok && screen.get_screen() == Screen::Apps {
                    let rows = app_rows(&apps, &app_path);
                    // A folder is walked into rather than started.
                    if let Some(AppRow::Folder(name, _)) = rows.get(app_selected as usize) {
                        app_path.push(name.clone());
                        app_selected = 0;
                        app_scroll = 0;
                        let rows = app_rows(&apps, &app_path);
                        apply_app_list(
                            &screen,
                            &app_labels(&apps, &rows, &app_path),
                            app_selected,
                            &app_list_buttons(rows.len()),
                            app_scroll,
                            &app_path,
                        );
                        continue;
                    }
                    // Check what it needs before starting it. An app whose
                    // packages are missing would otherwise die on import with its
                    // traceback in the journal and nothing on screen.
                    let at = match rows.get(app_selected as usize) {
                        Some(AppRow::App(at)) => *at as i32,
                        _ => -1,
                    };
                    // Its install is already running and its log was put aside: this row
                    // is how the user asks for it back. Checking again would start a
                    // second check for work already in flight and throw away the log of
                    // the first, which is what left a hidden build with no way back to it.
                    if deps.is_some()
                        && deps_detached
                        && apps.get(at as usize).map(flipper_ui::app::AppEntry::app_id)
                            == pending_app!()
                    {
                        deps_detached = false;
                        eprintln!("app            back to the install log");
                        continue;
                    }
                    let _ = begin_app!(at);
                } else if (key == FlipperKey::Ok || key == FlipperKey::Run)
                    && screen.get_screen() == Screen::Manager
                    && mgr_install
                {
                    // The Install tab: what it costs and what it drags along, asked
                    // before a byte is fetched rather than reported afterwards.
                    use flipper_ui::app::human_size;
                    use flipper_ui::catalogue::{needs, Needs};
                    let offers = match &shop {
                        Shop::Open(offers) => offers.as_slice(),
                        _ => &[],
                    };
                    if let Some(offer) = offers.get(mgr_selected as usize) {
                        let roots = flipper_ui::bundle::roots();
                        if offer.present(&roots) {
                            say!(
                                vec![offer.name.clone(), "is already installed".into()],
                                NOTICE_FOR
                            );
                        } else {
                            dialog = Some(match needs(offer, &apps, offers) {
                                Needs::Nothing => Dialog {
                                    lines: vec![offer.name.clone(), human_size(offer.size)],
                                    left: "Back",
                                    right: "Install",
                                    act: DialogAct::Install(mgr_selected as usize),
                                },
                                Needs::Runtime(runtime) => Dialog {
                                    lines: vec![
                                        offer.name.clone(),
                                        format!("needs {}", runtime.name),
                                        human_size(offer.size + runtime.size),
                                    ],
                                    left: "Back",
                                    right: "Install",
                                    act: DialogAct::Install(mgr_selected as usize),
                                },
                                Needs::Unavailable(runtime) => Dialog {
                                    lines: vec![
                                        offer.name.clone(),
                                        format!("needs the {runtime} runtime"),
                                        "which is not on offer".into(),
                                    ],
                                    left: "Back",
                                    right: "",
                                    act: DialogAct::None,
                                },
                            });
                        }
                    }
                } else if (key == FlipperKey::Ok || key == FlipperKey::Run)
                    && screen.get_screen() == Screen::Manager
                {
                    if let Some(app) = apps.get(mgr_selected as usize) {
                        mgr_info = Some(mgr_selected as usize);
                        let rows = manager_info_rows(app);
                        screen.set_detail_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
                        screen.set_detail_offset(0);
                        screen.set_detail_at_start(false);
                        screen.set_detail_at_end(false);
                        let remove = if app.shipped() { "" } else { "Uninstall" };
                        screen.set_detail_buttons(menus::labels(&["Back", "", "", "Run", remove]));
                        screen.set_breadcrumb(manager_info_trail(app).as_str().into());
                        screen.set_screen(Screen::ManagerInfo);
                        eprintln!("screen         app manager: {}", app.name);
                    }
                } else if key == FlipperKey::Power
                    && screen.get_screen() == Screen::Manager
                    && !mgr_install
                {
                    let res = run_fb_app(
                        "M5 Store",
                        flipper_ui::m5::APPSTORE_BIN,
                        &[],
                        Some(std::path::Path::new(flipper_ui::m5::APPLAUNCH_ROOT)),
                        &screen,
                        &window,
                        &mut frame,
                        &mut sink,
                        &mut input,
                        &mut cz.uinput,
                        #[cfg(feature = "remote")]
                        &mut web,
                    );
                    if let Err(why) = res {
                        let words: Vec<String> = why.split(' ').map(str::to_string).collect();
                        let mut lines = vec!["M5 Store".into()];
                        lines.extend(dialog_wrap(&words));
                        dialog =
                            Some(Dialog { lines, left: "Back", right: "", act: DialogAct::None });
                    }
                    let _ = boot_apps.discover_now();
                    apps = flipper_ui::bundle::discover_all(&flipper_ui::bundle::roots());
                    apps_dirty = true;
                    mgr_selected = mgr_selected.min((apps.len() as i32 - 1).max(0));
                    let visible = flipper_ui::theme::count::LIST_VISIBLE_ROWS;
                    mgr_scroll = mgr_scroll.clamp(
                        (mgr_selected - visible + 1).max(0),
                        mgr_selected.min((apps.len() as i32 - visible).max(0)),
                    );
                    apply_manager(
                        &screen,
                        &apps,
                        &mgr_offers,
                        mgr_pickable,
                        mgr_install,
                        mgr_selected,
                        mgr_scroll,
                    );
                    was_app_panel = true;
                    drop_pending = true;
                    cz.backlight.wake(Instant::now());
                    window.request_redraw();
                } else if key == FlipperKey::Escape && screen.get_screen() == Screen::Manager {
                    // Close, which is the one that takes the card with it. Back
                    // leaves the manager where it was, the way backing out of an app
                    // leaves the app running.
                    recents.close(MANAGER_TITLE);
                    mgr_info = None;
                    menu_again!();
                    eprintln!("screen         menu (app manager closed)");
                } else if key == FlipperKey::Edit && screen.get_screen() == Screen::ManagerInfo {
                    if let Some(at) = mgr_info {
                        let _ = begin_app!(at as i32);
                    }
                } else if key == FlipperKey::Escape && screen.get_screen() == Screen::ManagerInfo {
                    mgr_info = None;
                    apply_manager(
                        &screen,
                        &apps,
                        &mgr_offers,
                        mgr_pickable,
                        mgr_install,
                        mgr_selected,
                        mgr_scroll,
                    );
                    screen.set_screen(Screen::Manager);
                } else if key == FlipperKey::Run && screen.get_screen() == Screen::ManagerInfo {
                    if let Some((at, app)) = mgr_info
                        .and_then(|i| apps.get(i).map(|a| (i, a)))
                        .filter(|(_, a)| !a.shipped())
                    {
                        dialog = Some(Dialog {
                            lines: vec![app.name.clone(), "will be removed".into()],
                            left: "Back",
                            right: "Uninstall",
                            act: DialogAct::Uninstall(at),
                        });
                    }
                } else if screen.get_screen() == Screen::Idle {
                    // The idle soft keys: see cz::idle for which key opens what.
                    use cz::idle::Act;
                    match cz::idle::act(key) {
                        Some(Act::Menu) => {
                            screen.set_screen(Screen::Menu);
                            eprintln!("screen         menu");
                        }
                        Some(Act::Wifi) => {
                            open_wifi!();
                            screen.set_breadcrumb("> Wi-Fi".into());
                            screen.set_screen(Screen::Wifi);
                        }
                        Some(Act::Terminal) => {
                            let term_bin = cz::idle::terminal(|p| std::path::Path::new(p).exists());
                            let res = run_fb_app(
                                "Terminal",
                                term_bin,
                                &[],
                                None,
                                &screen,
                                &window,
                                &mut frame,
                                &mut sink,
                                &mut input,
                                &mut cz.uinput,
                                #[cfg(feature = "remote")]
                                &mut web,
                            );
                            if !matches!(res, Ok(cz::fb_handoff::Ran::Hidden)) {
                                recents.close("Terminal");
                            }
                            if let Err(why) = res {
                                dialog = Some(Dialog {
                                    lines: vec!["Terminal".into(), why],
                                    left: "Back",
                                    right: "",
                                    act: DialogAct::None,
                                });
                            }
                            was_app_panel = true;
                            drop_pending = true;
                            cz.backlight.wake(Instant::now());
                            window.request_redraw();
                        }
                        Some(Act::SysMon) => {
                            apps = boot_apps.discover_now();
                            apps_dirty = true;
                            if let Some(at) = menus::find_host_app(&apps, "sysmon") {
                                let _ = begin_app!(at as i32);
                            } else {
                                live = Some(detail::Live::open(menus::Detail::System));
                                detail_offset = 0;
                                detail_qr = false;
                                detail_dirty = true;
                                screen.set_breadcrumb("> System info".into());
                                screen.set_screen(Screen::Detail);
                            }
                        }
                        Some(Act::Kali) => {
                            stack.clear();
                            stack.push((&menus::KALI, 0, 0));
                            selected = 0;
                            scroll = 0;
                            recents.open(menus::KALI.title, flipper_ui::switcher::Kind::Screen);
                            menus::apply_menu(&screen, &menus::KALI, &net_now);
                            screen.set_screen(Screen::Menu);
                        }
                        None => {}
                    }
                } else if (key == FlipperKey::Ok || key == FlipperKey::Run)
                    && screen.get_screen() == Screen::Menu
                {
                    let visible = menus::rows(stack.last().unwrap().0);
                    let Some(row) = visible.get(selected as usize).copied() else {
                        continue;
                    };
                    match &row.act {
                        menus::Act::Sub(next) => {
                            // A submenu the switcher tracks joins the stack, and
                            // stays there: leaving it is not closing it, any more
                            // than backing out of an app stops the app. Kill in the
                            // switcher is what removes one.
                            if menus::is_card_menu(next) {
                                recents.open(next.title, flipper_ui::switcher::Kind::Screen);
                            }
                            if std::ptr::eq(*next, &menus::TUNNEL_VPN) {
                                cz::tunnel::sync_from_live();
                            }
                            stack.last_mut().unwrap().1 = selected;
                            stack.last_mut().unwrap().2 = scroll;
                            stack.push((next, 0, 0));
                            selected = 0;
                            scroll = 0;
                            menus::apply_stack(&screen, &stack, &net_now);
                            eprintln!("menu           {}", next.title);
                        }
                        menus::Act::Manager => {
                            recents.open(MANAGER_TITLE, flipper_ui::switcher::Kind::Screen);
                            apps = boot_apps.discover_now();
                            apps_dirty = true;
                            mgr_install = false;
                            mgr_selected = 0;
                            mgr_scroll = 0;
                            mgr_info = None;
                            apply_manager(
                                &screen,
                                &apps,
                                &mgr_offers,
                                mgr_pickable,
                                mgr_install,
                                mgr_selected,
                                mgr_scroll,
                            );
                            screen.set_screen(Screen::Manager);
                            press.cancel();
                            eprintln!("screen         app manager");
                        }
                        menus::Act::Apps => {
                            // Read the folder again: a bundle copied onto the
                            // device between two visits belongs in this list.
                            let scan = Instant::now();
                            apps = boot_apps.discover_now();
                            apps_dirty = true;
                            eprintln!(
                                "apps           {} found in {:.1}ms",
                                apps.len(),
                                scan.elapsed().as_secs_f32() * 1000.0
                            );
                            // Opened at the top, whatever folder was last looked in:
                            // the list is entered from the menu, and arriving deep
                            // inside it with no sign of where would read as a bug.
                            app_path.clear();
                            app_selected = 0;
                            app_scroll = 0;
                            let rows = app_rows(&apps, &app_path);
                            apply_app_list(
                                &screen,
                                &app_labels(&apps, &rows, &app_path),
                                app_selected,
                                &app_list_buttons(rows.len()),
                                app_scroll,
                                &app_path,
                            );
                            screen.set_screen(Screen::Apps);
                            // `pressed` is shared by both lists, so a flash still
                            // running here would land on whichever app row is
                            // selected on arrival.
                            press.cancel();
                            eprintln!("screen         apps");
                        }
                        // The prototype blocks this row while airplane mode is on
                        // and offers to turn it off, rather than opening a modem
                        // whose radio is off.
                        menus::Act::Detail(menus::Detail::Modem) if net_now.airplane => {
                            dialog = Some(Dialog {
                                lines: vec![
                                    "To use 5G Modem you need".into(),
                                    "to turn off Airplane Mode".into(),
                                ],
                                left: "Cancel",
                                right: "Turn Off",
                                act: DialogAct::ClearAirplane,
                            });
                        }
                        menus::Act::Detail(which) => open_detail!(*which),
                        // The Wi-Fi page, with its two pollers. They start here and
                        // stop when the page is left, which is what wifi.js's
                        // enter() and exit() do: a scan list and the saved profiles
                        // are several nmcli processes a minute between them, and
                        // nothing else on the device wants either.
                        menus::Act::Wifi => {
                            open_wifi!();
                            stack.last_mut().unwrap().1 = selected;
                            stack.last_mut().unwrap().2 = scroll;
                            let trail = menus::crumb(&stack, "Wi-Fi");
                            screen.set_breadcrumb(trail.as_str().into());
                            screen.set_screen(Screen::Wifi);
                            // `pressed` is shared, so a flash still running here
                            // would land on whichever row is selected on arrival.
                            press.cancel();
                            eprintln!("screen         wi-fi");
                        }
                        #[cfg(feature = "remote")]
                        menus::Act::KvmHttps(action) => {
                            dialog = Some(if remote.is_some() {
                                Dialog {
                                    lines: vec!["Use the managed Web KVM".into(), "to configure HTTPS.".into()],
                                    left: "Back", right: "", act: DialogAct::None,
                                }
                            } else {
                                certificate_prompt(*action)
                            });
                        }
                        menus::Act::KvmPinSet => {
                            kb = Some(flipper_ui::keyboard::TextInput::draft(cz::kvm_pin::TITLE, ""));
                            kb_for = KbFor::KvmPin;
                            kb_dirty = true;
                            screen.set_screen(Screen::TextInput);
                            press.cancel();
                        }
                        menus::Act::SetTime if cz::datetime::is_automatic() => {
                            dialog = Some(Dialog {
                                lines: vec![
                                    "Automatic Time is on.".into(),
                                    "Turn it off to set the".into(),
                                    "date and time yourself.".into(),
                                ],
                                left: "Cancel",
                                right: "Turn Off",
                                act: DialogAct::AutoTimeOff,
                            });
                        }
                        menus::Act::SetTime => edit_time!(),
                        menus::Act::ChangePassword | menus::Act::GeneratePassword
                        | menus::Act::ChangeVncPassword | menus::Act::GenerateVncPassword | menus::Act::ShowVncPassword
                        | menus::Act::RotateHostKeys | menus::Act::Harden | menus::Act::UndoHarden
                            if harden.is_some() =>
                        {
                            dialog = Some(busy_dialog());
                        }
                        menus::Act::ChangePassword => change_password = Some(cz::unlock::Purpose::Change),
                        menus::Act::Vault(_) if harden.is_some() => dialog = Some(busy_dialog()),
                        menus::Act::Vault(row) => {
                            use cz::{unlock::Purpose, vault::Row};
                            match row {
                                Row::Create | Row::WipePin | Row::Remove => dialog = Some(vault_dialog(*row)),
                                Row::Unlock => change_password = Some(Purpose::OpenVault),
                                Row::Change => change_password = Some(Purpose::ChangeVault),
                                Row::UseLogin => confirm_for = Some(Confirmed::LinkVault),
                                Row::Lock => {
                                    eprintln!("vault          locking");
                                    harden = Some(cz::vault::lock_now());
                                    menus::apply_stack(&screen, &stack, &net_now);
                                }
                                _ => {}
                            }
                        }
                        menus::Act::GeneratePassword => {
                            confirm_for = Some(Confirmed::Preview(cz::unlock::Preview::Login));
                        }
                        menus::Act::ChangeVncPassword => {
                            change_password = Some(cz::unlock::Purpose::ChangeVnc);
                        }
                        menus::Act::GenerateVncPassword => {
                            confirm_for = Some(Confirmed::Preview(cz::unlock::Preview::NewVnc));
                        }
                        menus::Act::ShowVncPassword => {
                            confirm_for = Some(Confirmed::Preview(cz::unlock::Preview::CurrentVnc));
                        }
                        menus::Act::RotateHostKeys => {
                            dialog = Some(Dialog {
                                lines: vec![
                                    "Replace SSH host keys?".into(),
                                    "Clients will see a new".into(),
                                    "device fingerprint.".into(),
                                ],
                                left: "Cancel", right: "Replace", act: DialogAct::RotateHostKeys,
                            });
                        }
                        menus::Act::Harden => {
                            dialog_when_found!(harden_dialog(&cz::security::plan()));
                        }
                        menus::Act::UndoHarden => {
                            dialog_when_found!(undo_dialog(&cz::security::undo_plan()));
                        }
                        menus::Act::KvmPinNew => {
                            cz::kvm_pin::renew();
                            #[cfg(feature = "remote")]
                            {
                                cz.kvm_sync_now = true;
                            }
                            menus::apply_stack(&screen, &stack, &net_now);
                        }
                        menus::Act::Editor(i) => {
                            let ed = &cz::text_editor::EDITORS[*i];
                            if cz::text_editor::installed(*i) {
                                if cz::text_editor::select(*i) {
                                    eprintln!("action         text editor {}", ed.name);
                                }
                                menus::apply_stack(&screen, &stack, &net_now);
                            } else {
                                // Name what is being agreed to: its size, and that
                                // it comes over the network.
                                dialog = Some(Dialog {
                                    lines: vec![
                                        format!("Install {}?", ed.name),
                                        format!("It takes about {} MB, and", ed.mb),
                                        "it needs a network connection.".into(),
                                    ],
                                    left: "Cancel",
                                    right: "Install",
                                    act: DialogAct::InstallEditor(*i),
                                });
                            }
                        }
                        menus::Act::Package(i) if !cz::packages::installed(*i) => {
                            let set = &cz::packages::PACKAGES[*i];
                            dialog = Some(Dialog {
                                lines: vec![
                                    format!("Install {}?", set.name),
                                    format!("It takes about {} MB, and", set.mb),
                                    "it needs a network connection.".into(),
                                ],
                                left: "Cancel",
                                right: "Install",
                                act: DialogAct::InstallPackage(*i),
                            });
                        }
                        menus::Act::Reboot => {
                            eprintln!("action         reboot");
                            if power.is_none() { power = Some(flipper_ui::system::power(false)); }
                        }
                        menus::Act::RebootToStock => {
                            press.cancel();
                            dialog = Some(Dialog {
                                lines: vec![
                                    "Reboot to Original OS?".into(),
                                    "Kali stays on the card, but the device".into(),
                                    "starts the other system from now on.".into(),
                                ],
                                left: "Cancel",
                                right: "Reboot",
                                act: DialogAct::RebootToStock,
                            });
                        }
                        menus::Act::Shutdown => {
                            eprintln!("action         shutdown");
                            if power.is_none() { power = Some(flipper_ui::system::power(true)); }
                        }
                        menus::Act::HostApp(bundle_key) => {
                            apps = boot_apps.discover_now();
                            apps_dirty = true;
                            if let Some(at) = menus::find_host_app(&apps, bundle_key) {
                                press.cancel();
                                let _ = begin_app!(at as i32);
                            } else {
                                dialog = Some(Dialog {
                                    lines: vec![row.label.into(), "bundle not found".into()],
                                    left: "Back",
                                    right: "",
                                    act: DialogAct::None,
                                });
                            }
                        }
                        menus::Act::HelpDocs => {
                            if cz::packages::installed(cz::packages::BROWSER) {
                                let url = detail::docs_url();
                                let browse_args = ["--hud", "/usr/bin/cz-browser", url.as_str()];
                                let res = run_fb_app(
                                    row.label,
                                    "/usr/bin/cz-flipper-term",
                                    &browse_args,
                                    None,
                                    &screen,
                                    &window,
                                    &mut frame,
                                    &mut sink,
                                    &mut input,
                                    &mut cz.uinput,
                                    #[cfg(feature = "remote")]
                                    &mut web,
                                );
                                if !matches!(res, Ok(cz::fb_handoff::Ran::Hidden)) {
                                    recents.close(row.label);
                                }
                                if let Err(why) = res {
                                    let words: Vec<String> =
                                        why.split(' ').map(str::to_string).collect();
                                    let mut lines = vec![row.label.into()];
                                    lines.extend(dialog_wrap(&words));
                                    dialog = Some(Dialog {
                                        lines,
                                        left: "Back",
                                        right: "",
                                        act: DialogAct::None,
                                    });
                                }
                                was_app_panel = true;
                                drop_pending = true;
                                cz.backlight.wake(Instant::now());
                                menus::apply_stack(&screen, &stack, &net_now);
                                window.request_redraw();
                            } else {
                                let set = &cz::packages::PACKAGES[cz::packages::BROWSER];
                                dialog = Some(Dialog {
                                    lines: vec![
                                        format!("Install {}?", set.name),
                                        format!("It takes about {} MB, and", set.mb),
                                        "it needs a network connection.".into(),
                                    ],
                                    left: "Cancel",
                                    right: "Install",
                                    act: DialogAct::InstallBrowserForDocs,
                                });
                            }
                        }
                        menus::Act::FbApp { .. } | menus::Act::KbdLayout => {
                            let (prog, args) = match row.act {
                                menus::Act::FbApp { prog, args, .. } => (prog, args),
                                _ => {
                                    flipper_ui::leds::cz::kbd_leave_more();
                                    flipper_ui::leds::cz::KBD_PICKER
                                }
                            };
                            let res = run_fb_app(
                                row.label,
                                prog,
                                args,
                                None,
                                &screen,
                                &window,
                                &mut frame,
                                &mut sink,
                                &mut input,
                                &mut cz.uinput,
                                #[cfg(feature = "remote")]
                                &mut web,
                            );
                            if !matches!(res, Ok(cz::fb_handoff::Ran::Hidden)) {
                                recents.close(row.label);
                            }
                            if let Err(why) = res {
                                let words: Vec<String> =
                                    why.split(' ').map(str::to_string).collect();
                                let mut lines = vec![row.label.into()];
                                lines.extend(dialog_wrap(&words));
                                dialog = Some(Dialog {
                                    lines,
                                    left: "Back",
                                    right: "",
                                    act: DialogAct::None,
                                });
                            }
                            was_app_panel = true;
                            drop_pending = true;
                            cz.backlight.wake(Instant::now());
                            menus::apply_stack(&screen, &stack, &net_now);
                            window.request_redraw();
                        }
                        menus::Act::LockScreen => {
                            lock.want_now = true;
                        }
                        menus::Act::DesktopInput => {
                            stack.last_mut().unwrap().1 = selected;
                            stack.last_mut().unwrap().2 = scroll;
                            let res = run_desktop_input(
                                &screen,
                                &window,
                                &mut frame,
                                &mut sink,
                                &mut input,
                                &mut cz.desktop_hid,
                                #[cfg(feature = "remote")]
                                &mut web,
                            );
                            cz.was_desktop_live = flipper_ui::desktop::socket_live();
                            if let Err(why) = res {
                                dialog = Some(Dialog {
                                    lines: vec!["Desktop Input".into(), why],
                                    left: "Back",
                                    right: "",
                                    act: DialogAct::None,
                                });
                            }
                            menu_again!();
                            was_app_panel = true;
                            drop_pending = true;
                            cz.backlight.touch(Instant::now());
                            window.request_redraw();
                        }
                        menus::Act::DesktopLaunch(subcmd) => {
                            let sent = flipper_ui::desktop::launch_desktop_action(subcmd);
                            let what = if sent { "sent to the desktop" } else { "needs the desktop" };
                            say!(vec![row.label.to_string(), what.into()], NOTICE_FOR);
                            window.request_redraw();
                        }
                        menus::Act::QrClipboard => {
                            let session = cz::qr_clipboard::open();
                            cz::qr_scanner::QrScanSession::apply(&screen, Some(&session));
                            qr_session = Some(session);
                            window.request_redraw();
                        }
                        menus::Act::TunnelRow(trow) => {
                            if dialog_soon.is_some() || qr_session.is_some() {
                                dialog = Some(busy_dialog());
                            } else if let Some(ram_only) = cz::tunnel::qr_scan_ram_only(*trow) {
                                let session = cz::tunnel::open_qr_session(ram_only);
                                cz::qr_scanner::QrScanSession::apply(&screen, Some(&session));
                                qr_session = Some(session);
                                window.request_redraw();
                            } else if let Some(job) = cz::tunnel::activate_row(*trow) {
                                let (tx, rx) = std::sync::mpsc::channel();
                                std::thread::spawn(move || {
                                    if let Some(lines) = job() {
                                        let _ = tx.send(Dialog {
                                            lines,
                                            left: "OK",
                                            right: "",
                                            act: DialogAct::None,
                                        });
                                    }
                                });
                                dialog_soon = Some(rx);
                                dialog_soon_since = Some(Instant::now());
                            } else {
                                menus::apply_stack(&screen, &stack, &net_now);
                                screen.set_menu_buttons(menus::labels(&menus::menu_buttons(
                                    stack.last().unwrap().0,
                                    selected,
                                )));
                                window.request_redraw();
                            }
                        }
                        menus::Act::Airplane
                        | menus::Act::Theme
                        | menus::Act::AppScale
                        | menus::Act::Backlight
                        | menus::Act::LcdTimeout
                        | menus::Act::EscHold
                        | menus::Act::TempUnit
                        | menus::Act::PowerUnit
                        | menus::Act::LowBattery
                        | menus::Act::LockMode
                        | menus::Act::SshLogin
                        | menus::Act::SudoMode
                        | menus::Act::VncEncryption
                        | menus::Act::AutoLock
                        | menus::Act::LockAtBoot
                        | menus::Act::ShowClock
                        | menus::Act::Speaker
                        | menus::Act::TimeZone
                        | menus::Act::TimeFormat
                        | menus::Act::AutoTime
                        | menus::Act::Audio
                        | menus::Act::Rail(_)
                        | menus::Act::UsbGadget
                        | menus::Act::HdmiMode
                        | menus::Act::DesktopVnc
                        | menus::Act::DesktopWs
                        | menus::Act::DesktopLayout
                        | menus::Act::DesktopAudioSink
                        | menus::Act::DesktopRes
                        | menus::Act::Stealth
                        | menus::Act::WebKvm
                        | menus::Act::KvmPinRotate
                        | menus::Act::Sharing
                        | menus::Act::ShareUplink
                        | menus::Act::SearchEngine
                        // Installed: the set has nothing more to offer.
                        | menus::Act::Package(_)
                        | menus::Act::CapUart => {}
                    }
                }
            }
        }

        // The chevron flash is its own timer: it is shorter-lived than a scene
        // change and must not be tangled up with the press flash.
        if arrow.is_some_and(|(_, until)| Instant::now() >= until) {
            arrow = None;
        }

        // Every hosted app's card, once a second, in front or not. Kept out of the
        // front-app block on purpose: it lived there at first, so cards were refreshed
        // only while an app had the panel, which is never true while the deck is open
        // and is the one moment they are looked at.
        #[cfg(all(feature = "wayland", feature = "remote"))]
        // Nothing is on the panel for us, so nobody reads frames: a backgrounded app
        // keeps drawing for its own sake and we stop looking.
        #[cfg(feature = "wayland")]
        if wl_front.is_none() {
            for app in wl_apps.iter_mut() {
                app.session.stream(false);
            }
        }

        // Only while the deck is open, and every card it is showing: the neighbours
        // are on screen as strips beside the focused one, and a strip of a picture
        // that stopped moving is exactly what a dead tile looks like. An app with no
        // card in the deck is not photographed into a drawer.
        #[cfg(feature = "wayland")]
        if switcher.is_some() && carded.elapsed() >= card_watched {
            carded = Instant::now();
            let shown: Vec<String> = switcher
                .as_ref()
                .map(|sw| sw.shown().into_iter().map(str::to_string).collect())
                .unwrap_or_default();
            for name in shown {
                if let Some(app) = wl_apps.iter_mut().find(|a| a.name == name) {
                    let took = Instant::now();
                    // Whatever the reader has fetched since last time, then ask for the
                    // next. The frame is already panel-sized and grey, so a card is the
                    // frame itself: no fit, no copy, no wait.
                    if let Some(bytes) = app.session.fresh() {
                        recents.snapshot(&name, bytes);
                        switch_dirty = true;
                        card_count += 1;
                        card_time += took.elapsed();
                    }
                    app.session.snap();
                }
            }
            // A deck that is already open holds its own copy of the cards, so the new
            // pictures have to be handed to it: updating Recents alone left the deck
            // showing whatever each app looked like when it was opened.
            if let Some(sw) = switcher.as_mut() {
                if sw.refresh_from(&recents) {
                    switch_dirty = true;
                }
            }
        }

        // What the cards cost, as a share of one core, so the refresh rate is chosen
        // on a number rather than on a feeling.
        #[cfg(feature = "wayland")]
        if card_count > 0 && card_reported.elapsed() >= Duration::from_secs(1) {
            let secs = card_reported.elapsed().as_secs_f32();
            if perflog {
                eprintln!(
                    "cards          {} in {:.1}s, {:.1} ms each, {:.0}% of a core",
                    card_count,
                    secs,
                    card_time.as_secs_f32() * 1000.0 / card_count as f32,
                    card_time.as_secs_f32() * 100.0 / secs,
                );
            }
            card_count = 0;
            card_time = Duration::ZERO;
            card_reported = Instant::now();
        }

        // Stash the front screen's buffer only when a new frame was actually committed,
        // avoiding a 54 KB allocation + memcpy every second on a static screen.
        if switcher.is_none()
            && !cz.backlight.asleep()
            && frames != last_stashed_frame
            && card_stash.elapsed() >= Duration::from_secs(1)
        {
            card_stash = Instant::now();
            last_stashed_frame = frames;
            let pending_id = pending_front!();
            let front = front_card(pending_id.as_deref(), open_screen(screen.get_screen(), &stack));
            stash_front(&mut recents, front, &frame);
        }

        // A hidden terminal whose shell has gone has no card any more.
        for gone in cz::fb_handoff::reap_hidden() {
            eprintln!("fb-app         {gone} exited while hidden");
            recents.close(&gone);
            if let Some(sw) = switcher.as_mut() {
                if sw.refresh_from(&recents) {
                    switch_dirty = true;
                }
            }
        }

        // The switcher, while it is open. Its cards are rebuilt on every frame of
        // an animation, which is what an animation is; at rest nothing changes and
        // the loop settles.
        if let Some(sw) = switcher.as_mut() {
            match sw.tick() {
                Some(flipper_ui::switcher::Action::Launch(name, kind)) => {
                    switcher = None;
                    // A terminal hidden with Alt+Tab gets the panel back as it was.
                    if cz::fb_handoff::is_hidden(&name) {
                        let title = recents.title(&name).unwrap_or(&name).to_string();
                        recents.open_titled(&name, &title, kind);
                        screen.set_screen(before_switcher);
                        let res = run_fb_app(
                            &name,
                            "",
                            &[],
                            None,
                            &screen,
                            &window,
                            &mut frame,
                            &mut sink,
                            &mut input,
                            &mut cz.uinput,
                            #[cfg(feature = "remote")]
                            &mut web,
                        );
                        if !matches!(res, Ok(cz::fb_handoff::Ran::Hidden)) {
                            recents.close(&name);
                        }
                        was_app_panel = true;
                        cz.backlight.wake(Instant::now());
                        window.request_redraw();
                        continue;
                    }
                    // A hosted app has been drawing all along on its own output, so
                    // bringing it back is naming it: the next turn of the loop reads
                    // its frame and puts it on the panel.
                    #[cfg(feature = "wayland")]
                    if wl_apps.iter().any(|a| a.name == name) {
                        let title = wl_apps
                            .iter()
                            .find(|a| a.name == name)
                            .map(|a| a.title.clone())
                            .unwrap_or_else(|| name.clone());
                        wl_front = Some(name.clone());
                        wl_since = Instant::now();
                        wl_drawn = false;
                        wl_fresh = true;
                        // Our own UI goes back to the screen behind the deck. Left on
                        // the deck it would draw a switcher that is no longer open.
                        screen.set_screen(before_switcher);
                        // Back from here goes where the deck was opened over, not
                        // where the app happened to be started an hour ago.
                        launched_from = before_switcher;
                        recents.open_titled(&name, &title, kind);
                        eprintln!(
                            "app            front is {name} (card, back goes to {:?})",
                            launched_from
                        );
                        continue;
                    }
                    if deps.is_some() && pending_app!().as_deref() == Some(name.as_str()) {
                        deps_detached = false;
                        eprintln!("app            back to the install log (card, tick)");
                        continue;
                    }
                    launch_card(
                        &screen,
                        &mut recents,
                        &mut stack,
                        &mut selected,
                        &mut scroll,
                        &name,
                        kind,
                        &net_now,
                    );
                    mgr_dirty |= name == MANAGER_TITLE;
                }
                Some(flipper_ui::switcher::Action::Close) => {
                    eprintln!("switcher       closing back to {:?} (tick)", before_switcher);
                    switcher = None;
                    screen.set_screen(if (deps.is_some() && !deps_detached) || dialog.is_some() {
                        Screen::Apps
                    } else {
                        before_switcher
                    });
                }
                Some(flipper_ui::switcher::Action::Kill(name, _)) => {
                    if cz::fb_handoff::kill_hidden(&name) {
                        recents.close(&name);
                        continue;
                    }
                    // Dropping the session signals the app's process group, so a game
                    // and the shell that launched it go together. The host compositor
                    // stays up, and its output is released just below.
                    #[cfg(feature = "wayland")]
                    if let Some(at) = wl_apps.iter().position(|a| a.name == name) {
                        let gone = wl_apps.remove(at);
                        let (gone_name, gone_place, gone_size) =
                            (gone.name.clone(), gone.place.clone(), gone.size);
                        drop(gone);
                        if let Some(host) = host.as_mut() {
                            host.release(gone_place, gone_size.0, gone_size.1);
                        }
                        attention.remove(&gone_name);
                        if wl_front.as_deref() == Some(name.as_str()) {
                            wl_front = None;
                            was_app_panel = true;
                            screen.set_screen(launched_from);
                            window.request_redraw();
                        }
                        recents.close(&name);
                        eprintln!("app            {name} killed");
                        continue;
                    }
                    recents.close(&name);
                }
                None => {}
            }
        }
        if let Some(sw) = switcher.as_ref().filter(|sw| sw.animating() || switch_dirty) {
            switch_dirty = sw.animating();
            let cards: Vec<flipper_ui::ui::SwitchCard> =
                sw.placed().into_iter().map(|p| card_of(&p, &mut card_images)).collect();
            screen.set_switch_cards(slint::ModelRc::new(slint::VecModel::from(cards)));
            screen.set_switch_can_kill(sw.can_kill());
            screen.set_switch_pressed_slot(press.soft_slot());
            screen.set_switch_empty("No running apps".into());
        }

        // The pad, which only the text-input screen has anything to do with. Read
        // even when another screen is up so a stroke that started elsewhere does
        // not arrive as one enormous jump the moment the keyboard opens.
        while let Some(touch) = pad.as_mut().and_then(flipper_ui::evdev::TouchpadSource::poll) {
            if screen.get_screen() != Screen::TextInput {
                continue;
            }
            let Some(input) = kb.as_mut() else { continue };
            let _ = input.touch(touch);
            kb_dirty = true;
        }

        // Advance the dependency flow. Each stage hands over on its own channel,
        // so nothing here waits on a subprocess.

        // The install log is its own screen: it can outlast several frames and has
        // more lines than a dialog can hold.
        if switcher.is_none()
            && !deps_detached
            && matches!(deps, Some(Deps::Installing(..)) | Some(Deps::Done(..)))
        {
            let visible = flipper_ui::theme::count::LOG_VISIBLE_LINES;
            let total = deps_log.len() as i32;
            let bottom = (total - visible).max(0);
            // Following stops when the user scrolls back and resumes when they
            // return to the bottom, so a long apt run can be read as it goes.
            if deps_offset >= bottom {
                deps_follow = true;
            }
            // Follow in both stages, not just while installing: the last lines
            // arrive in the same iteration as the result, so a check for
            // Installing here leaves them off the bottom of the screen for good.
            if deps_follow {
                deps_offset = bottom;
            }
            deps_offset = deps_offset.clamp(0, bottom);
            let window: Vec<slint::SharedString> = deps_log
                .iter()
                .skip(deps_offset as usize)
                .take(visible as usize)
                .map(|l| slint::SharedString::from(l.as_str()))
                .collect();
            let done = matches!(deps, Some(Deps::Done(_, Ok(()))));
            screen.set_app_title(
                match &deps {
                    Some(Deps::Done(_, Ok(()))) => "Ready",
                    Some(Deps::Done(_, Err(_))) => "Failed",
                    _ => "Working",
                }
                .into(),
            );
            screen.set_app_lines(slint::ModelRc::new(slint::VecModel::from(window)));
            screen.set_app_log_total(total);
            screen.set_app_log_offset(deps_offset);
            // A failed install offers the same key it was started with, and the same
            // word: Install again, not something called Retry.
            let again = matches!(&deps, Some(Deps::Done(_, Err(_)))) && deps_missing.is_some();
            // Back leaves the log in every state but the first check, which takes no keys.
            let back = if matches!(deps, Some(Deps::Checking(..))) { "" } else { "Back" };
            screen.set_app_buttons(menus::labels(&if done {
                [back, "", "", "", "Run"]
            } else if again {
                [back, "", "", "", "Install"]
            } else {
                [back, "", "", "", ""]
            }));
            screen.set_screen(Screen::AppLog);
        }

        // An open detail screen repaints when its poller has something new, and
        // on the frame after a key moved its scroll.
        if let Some(detail::Live::Ethernet(w)) = live.as_ref() {
            if w.take_dirty() || detail_dirty {
                detail_dirty = false;
                let ifaces = w.get();
                eth_selected = eth_selected.clamp(0, (ifaces.len() as i32 - 1).max(0));
                screen.set_eth_links(slint::ModelRc::new(slint::VecModel::from(
                    detail::eth_links(&ifaces),
                )));
                screen.set_eth_selected(eth_selected);
                if let wifi::Modal::Details(d) = &mut wifi_modal {
                    match ifaces.iter().find(|port| port.name == d.name) {
                        Some(port) => d.follow(port),
                        None => wifi_modal = wifi::Modal::None,
                    }
                    wifi_dirty = true;
                }
            }
        } else if let Some(m) = live.as_ref().and_then(detail::Live::modem_main) {
            if m.take_dirty() || detail_dirty {
                detail_dirty = false;
                detail::apply_modem(&screen, m);
            }
        } else if let Some(open) = live.as_ref() {
            if open.take_dirty() || detail_dirty {
                detail_dirty = false;
                let ferry_img = match open {
                    detail::Live::QrFerry(f) => f.export_image(),
                    _ => None,
                };
                if let Some(img) = ferry_img {
                    screen.set_detail_qr(img);
                    screen.set_detail_buttons(menus::labels(&["", "", "", "", ""]));
                } else {
                    let rows = open.rows();
                    let max =
                        (rows.len() as i32 - flipper_ui::theme::count::DETAIL_VISIBLE_ROWS).max(0);
                    detail_offset = detail_offset.clamp(0, max);
                    screen.set_detail_qr(if detail_qr {
                        open.qr().unwrap_or_default()
                    } else {
                        slint::Image::default()
                    });
                    screen.set_detail_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
                    screen.set_detail_selected(open.selected_row());
                    screen.set_detail_asides(open.asides());
                    screen.set_detail_offset(detail_offset);
                    screen.set_detail_buttons(menus::labels(&if detail_qr {
                        cz::soft_keys::QR_BACK
                    } else {
                        open.buttons(detail_offset)
                    }));
                    let (at_start, at_end) = open.chevron_ends();
                    screen.set_detail_at_start(at_start);
                    screen.set_detail_at_end(at_end);
                }
            }
        }

        // The Update screen's step mark turns while it checks, runs, or waits for the
        // shell to restart. Like the wifi spinner, the frame index is what says it moved.
        if let Some(detail::Live::Update(p)) = live.as_ref() {
            if p.spinning() {
                let frame = (started.elapsed().as_millis() / timing::SPIN_FRAME_MS.max(1) as u128)
                    as i32
                    % flipper_ui::theme::metric::SPIN_FRAMES;
                if frame != detail_spin {
                    detail_spin = frame;
                    screen.set_detail_spin(frame);
                    window.request_redraw();
                }
            }
        }

        if live.is_some()
            && !matches!(
                screen.get_screen(),
                Screen::Detail | Screen::Ethernet | Screen::Modem | Screen::Switcher
            )
            && !(screen.get_screen() == Screen::TextInput
                && matches!(kb_for, KbFor::SessionName | KbFor::Setting(..)))
        {
            live = None;
            wifi_modal = wifi::Modal::None;
        }
        if wifi_live.is_some()
            && !matches!(screen.get_screen(), Screen::Wifi | Screen::Switcher)
            // The passphrase keyboard is this page's own: the scan list is still
            // open behind it and the join it is collecting for needs the watcher.
            && !(screen.get_screen() == Screen::TextInput
                && matches!(
                    kb_for,
                    KbFor::HiddenName { .. } | KbFor::Passphrase { .. } | KbFor::Setting(..)
                ))
        {
            wifi_live = None;
            wifi_op = None;
            wifi_toast = None;
            wifi_modal = wifi::Modal::None;
        }

        // A modem came, went, or a network/gadget summary says something new.
        let current_menu = stack.last().unwrap().0;
        if (menus::is_network_menu(current_menu) || menus::is_kali_menu(current_menu))
            && screen.get_screen() == Screen::Menu
        {
            let fresh = menus::modem_entries();
            if fresh != modem_entries {
                modem_entries = fresh;
                let count = menus::rows(current_menu).len();
                selected = selected.clamp(0, (count as i32 - 1).max(0));
                scroll = clamp_menu_scroll(
                    scroll,
                    selected,
                    count,
                    flipper_ui::theme::count::LIST_VISIBLE_ROWS,
                );
                menus::apply_stack(&screen, &stack, &net_now);
                screen
                    .set_menu_buttons(menus::labels(&menus::menu_buttons(current_menu, selected)));
            }
            if share_shown.1.elapsed() >= Duration::from_millis(500) {
                let fresh = (
                    flipper_ui::leds::cz::share_status(),
                    cz::tunnel::share_uplink_status(),
                    cz::tunnel::summary_status(),
                    flipper_ui::leds::cz::usb_gadget_mode(),
                );
                share_shown.1 = Instant::now();
                if fresh != share_shown.0 {
                    share_shown.0 = fresh;
                    menus::apply_stack(&screen, &stack, &net_now);
                }
            }
        }
        if std::ptr::eq(stack.last().unwrap().0, &menus::TUNNEL_VPN)
            && screen.get_screen() == Screen::Menu
            && tunnel_live_shown.1.elapsed() >= Duration::from_millis(500)
        {
            let fresh = (
                cz::tunnel::scene_status(),
                cz::tunnel::row_status(cz::tunnel::TunnelRow::PortalGrace),
            );
            tunnel_live_shown.1 = Instant::now();
            if fresh != tunnel_live_shown.0 {
                tunnel_live_shown.0 = fresh;
                menus::apply_stack(&screen, &stack, &net_now);
            }
        }

        // Radio state moved, so any row whose status reads it has to be rebuilt.
        if net.take_dirty() {
            #[cfg(feature = "wayland")]
            let was = net_now.portal;
            net_now = net.get();
            // Behind a captive portal: the Browser opens on the page that brings the
            // portal's sign-in up. Once each time a network turns out to be one, not on
            // every reading after, so closing it is not undone by the next recheck.
            // Nothing when it is not installed: there is no network to install it
            // over.
            #[cfg(feature = "wayland")]
            if net_now.portal && !was {
                apps = boot_apps.discover_now();
                apps_dirty = true;
                let browser = apps
                    .iter()
                    .position(|a| a.bundle.file_name().is_some_and(|f| f == BROWSER_BUNDLE));
                match browser {
                    Some(at) if menus::can_host_apps() => {
                        let page = flipper_ui::net::portal_page();
                        eprintln!("net            behind a captive portal, opening {page}");
                        launch_args = Some((apps[at].app_id(), vec![page]));
                        let _ = open_app!(at, "for a captive portal");
                    }
                    _ => {
                        eprintln!("net            behind a captive portal, and no Browser to open")
                    }
                }
            }
            menus::refresh_stack(&screen, &stack, &net_now);
            // The settings modal puts Disconnect at the top only for the live
            // connection, and which one that is may be what just changed.
            if let Some(d) = wifi_modal.network() {
                d.active = net_now.wifi_connected && net_now.ssid == d.name;
            }
            wifi_dirty = true;
        }

        // The Wi-Fi page: what landed on its own since the last frame, and then the
        // frame itself.
        if matches!(screen.get_screen(), Screen::Wifi | Screen::Ethernet) {
            // Live 30 FPS IMX219 Wi-Fi QR viewfinder frame & decode check.
            if let wifi::Modal::ScanQr(scan) = &mut wifi_modal {
                use cz::qr_scanner::ScanOutcome;
                let mut close_scan = false;
                if let Some(scanner) = scan.scanner.as_mut() {
                    wifi_dirty |= scanner.tick(Instant::now());
                    if let Some(img) = scanner.poll_frame() {
                        scan.frame = Some(img);
                        wifi_dirty = true;
                    }
                }
                if let Some(outcome) = scan.try_finish() {
                    match outcome {
                        Ok(ScanOutcome::Decoded(qr)) => {
                            if net_now.wifi_connected && net_now.ssid == qr.ssid {
                                close_scan = true;
                            } else {
                                scan.joining_ssid = Some(qr.ssid.clone());
                                let op_kind = if qr.password.is_empty() {
                                    wifi::Op::JoinOpen
                                } else {
                                    wifi::Op::JoinKeyed {
                                        ssid: qr.ssid.clone(),
                                        hidden: qr.hidden,
                                        draft: String::new(),
                                    }
                                };
                                wifi_op =
                                    Some((op_kind, wifi::spawn_op(move || wifi::connect_qr(&qr))));
                            }
                        }
                        Ok(ScanOutcome::TimedOut) => scan.timed_out = true,
                        Ok(ScanOutcome::Cancelled) => {
                            close_scan = true;
                        }
                        Err(e) => {
                            scan.error = Some(e);
                        }
                    }
                    wifi_dirty = true;
                }
                if close_scan {
                    wifi_modal = wifi::Modal::None;
                }
            }

            // A profile's settings arrived.
            if let wifi::Modal::Details(d) = &mut wifi_modal {
                if let Some(result) =
                    d.editor.as_mut().and_then(|ed| ed.trial_mut().poll(&mut wifi_dirty))
                {
                    let message = match result {
                        Ok(message) => {
                            d.editor = None;
                            d.reload();
                            message.to_owned()
                        }
                        Err(error) => {
                            eprintln!("wifi           {error}");
                            wifi::one_line(
                                &wifi::reason(&error),
                                flipper_ui::theme::metric::WIFI_MODAL_W
                                    - 2 * flipper_ui::theme::metric::WIFI_TOAST_PAD,
                            )
                        }
                    };
                    wifi_toast = Some((
                        message,
                        Instant::now() + Duration::from_millis(timing::TOAST_MS as u64),
                    ));
                }
                if let Some(details) = d.port.as_ref().and_then(wifi::Port::news) {
                    d.show(details);
                    wifi_dirty = true;
                }
                if let Some(rx) = d.rx.as_ref() {
                    match rx.try_recv() {
                        Ok(details) => {
                            d.show(details);
                            d.rx = None;
                            wifi_dirty = true;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => {}
                        Err(_) => d.rx = None,
                    }
                }
            }

            // A write landed. What its failure means depends on what was asked
            // for, which is why the op is remembered alongside the receiver.
            if let Some((op, rx)) = wifi_op.take() {
                let toast_for = Duration::from_millis(timing::TOAST_MS as u64);
                match rx.try_recv() {
                    // The toggle already updated its row when pressed.
                    Ok(Ok(())) if matches!(op, wifi::Op::Setting) => {}
                    // Joined, left or deleted. Either way the modal was about a
                    // state that has just changed, so it closes and the page behind
                    // it reports the new one; its own poller picks the rest up.
                    Ok(Ok(())) => {
                        wifi_modal = wifi::Modal::None;
                        wifi_dirty = true;
                    }
                    Ok(Err(e)) => {
                        eprintln!("wifi           {e}");
                        match &op {
                            wifi::Op::JoinKeyed { ssid, hidden: true, .. }
                                if flipper_ui::wifi::not_found(&e) =>
                            {
                                ask_hidden_name!(ssid, true);
                            }
                            // Only a password typed for this attempt can be edited again.
                            // Never import saved credentials or a scanned QR secret.
                            wifi::Op::JoinSaved(ssid) | wifi::Op::JoinKeyed { ssid, .. } => {
                                let (draft, hidden) = match &op {
                                    wifi::Op::JoinKeyed { draft, hidden, .. } => {
                                        (draft.as_str(), *hidden)
                                    }
                                    _ => ("", false),
                                };
                                kb = Some(flipper_ui::keyboard::TextInput::draft(
                                    &format!("Password for {ssid}"),
                                    draft,
                                ));
                                kb_for = KbFor::Passphrase {
                                    ssid: ssid.clone(),
                                    hidden,
                                    retry: Some(flipper_ui::wifi::retry_hint(&e)),
                                };
                                kb_dirty = true;
                                screen.set_screen(Screen::TextInput);
                            }
                            // An open network has no passphrase to ask for, so
                            // there is nowhere to go but back to the list.
                            wifi::Op::JoinOpen => {
                                wifi_toast =
                                    Some(("Connection failed".into(), Instant::now() + toast_for));
                            }
                            wifi::Op::Profile | wifi::Op::Setting => {
                                if let wifi::Modal::Details(d) = &mut wifi_modal {
                                    d.reload();
                                }
                                wifi_toast = Some((
                                    wifi::one_line(
                                        &e,
                                        flipper_ui::theme::metric::WIFI_MODAL_W
                                            - 2 * flipper_ui::theme::metric::WIFI_TOAST_PAD,
                                    ),
                                    Instant::now() + toast_for,
                                ));
                            }
                        }
                        wifi_dirty = true;
                    }
                    // Still out: put it back and look again next frame.
                    Err(std::sync::mpsc::TryRecvError::Empty) => wifi_op = Some((op, rx)),
                    Err(_) => {}
                }
            }

            if wifi_toast.as_ref().is_some_and(|(_, until)| Instant::now() >= *until) {
                wifi_toast = None;
                wifi_dirty = true;
            }

            // The spinner turns while a modal is waiting on something. The loop
            // repaints only when something moved, so the frame index is what says
            // it did.
            let busy = wifi_op.as_ref().is_some_and(|(op, _)| op.shows_busy())
                || matches!(&wifi_modal, wifi::Modal::Details(d) if d.editor.as_ref().is_some_and(|ed| ed.trial().busy()));
            let waiting = busy
                || match &wifi_modal {
                    wifi::Modal::Visible(_) => {
                        !wifi_live.as_ref().is_some_and(|l| l.scan.get().ready)
                    }
                    wifi::Modal::Details(d) => d.loading(),
                    _ => false,
                };
            if waiting {
                let frame = (started.elapsed().as_millis() / timing::SPIN_FRAME_MS.max(1) as u128)
                    as i32
                    % flipper_ui::theme::metric::SPIN_FRAMES;
                if frame != wifi_spin {
                    wifi_spin = frame;
                    wifi_dirty = true;
                }
            }

            if wifi_live.as_ref().is_some_and(|l| l.take_dirty()) || wifi_dirty {
                wifi_dirty = false;
                // The rows can shrink underneath the cursor: turning the radio off
                // leaves the toggle and nothing else.
                let page = wifi::page_rows(&net_now);
                wifi_selected = wifi_selected.clamp(0, (page.len() as i32 - 1).max(0));
                apply_wifi(
                    &screen,
                    &net_now,
                    wifi_selected,
                    &wifi_modal,
                    wifi_live.as_ref(),
                    WifiModalState {
                        spin: wifi_spin,
                        toast: wifi_toast.as_ref().map(|(t, _)| t.as_str()).unwrap_or(""),
                        busy,
                        pressed: if press.row_pressed() {
                            match &wifi_modal {
                                wifi::Modal::Visible(list) | wifi::Modal::Saved(list) => {
                                    list.selected
                                }
                                wifi::Modal::Details(d) => d.selected,
                                wifi::Modal::None
                                | wifi::Modal::ScanQr(_)
                                | wifi::Modal::ShareQr(_) => -1,
                            }
                        } else {
                            -1
                        },
                    },
                );
            }
        }

        // Nothing repaints unless something changed, so an unattended run needs
        // a reason to redraw. Reuse the animated-icon cadence.
        let auto_period = if bench {
            Duration::ZERO
        } else {
            Duration::from_millis(timing::ICON_FRAME_MS as u64)
        };
        if auto && last_auto.elapsed() >= auto_period {
            selected = (selected + 1).rem_euclid(menus::rows(stack.last().unwrap().0).len() as i32);
            last_auto = Instant::now();
        }

        // Offer the Cardputer as keyboard and mouse when the desktop comes up, or
        // when a phone opens the Desktop tab in the Web KVM. Not for a Web KVM tab
        // on a computer: that brings its own keyboard.
        let mut offer_input = false;
        if cz.cfg_dirty {
            cz.cfg_dirty = false;
            let now_live = flipper_ui::desktop::socket_live();
            let now_vnc = flipper_ui::desktop::vnc_mode();
            if now_live != cz.was_desktop_live || now_vnc != cz.last_vnc_shown {
                let rising = now_live && !cz.was_desktop_live;
                cz.was_desktop_live = now_live;
                cz.last_vnc_shown = now_vnc;
                link_scroll = apply_idle(&screen, &idle, link_scroll);
                // From idle too: the menu opens with the rows it already has.
                if matches!(screen.get_screen(), Screen::Menu | Screen::Idle) {
                    menus::apply_stack(&screen, &stack, &net_now);
                }
                #[cfg(feature = "remote")]
                let web_keyboard = flipper_ui::remote::vnc::keyboard_tab_open();
                #[cfg(not(feature = "remote"))]
                let web_keyboard = false;
                if rising && web_keyboard {
                    eprintln!(
                        "desktop        up for a Web KVM tab with a keyboard: no input offer"
                    );
                }
                offer_input = rising && !web_keyboard && !flipper_ui::evdev::hdmi_connected();
                window.request_redraw();
            }
        }
        // A VNC session can keep Sway alive across cable changes. Check the
        // physical connector independently of the desktop socket transitions.
        if hdmi_poll.elapsed() >= Duration::from_secs(1) {
            hdmi_poll = Instant::now();
            let was_shown = hdmi.shown;
            // It stays while a menu is open, so the way home does not flash the
            // ordinary idle screen. It is read again only where it can be seen.
            let info = if !flipper_ui::desktop::socket_live()
                || !flipper_ui::evdev::hdmi_connected()
            {
                flipper_ui::ui::HdmiInfo::default()
            } else if screen.get_screen() == Screen::Idle && (!was_shown || !cz.backlight.asleep())
            {
                if !was_shown && !lock.sealed {
                    cz.backlight.wake(Instant::now());
                }
                cz::desktop_hud::hdmi_info(&flipper_ui::desktop::snapshot(), cz.last_posture_shown)
            } else {
                hdmi.clone()
            };
            if info != hdmi {
                let toggled = info.shown != hdmi.shown;
                screen.set_hdmi(info.clone());
                hdmi = info;
                // The room for the address list changed.
                if toggled {
                    link_scroll = apply_idle(&screen, &idle, link_scroll);
                }
            }
        }
        #[cfg(feature = "remote")]
        if cz.was_desktop_live && flipper_ui::remote::vnc::take_touch_tab() {
            offer_input = true;
        }
        if offer_input {
            #[cfg(feature = "wayland")]
            let app_busy = wl_front.is_some();
            #[cfg(not(feature = "wayland"))]
            let app_busy = false;
            let on_desktop_menu = screen.get_screen() == Screen::Menu
                && stack.last().is_some_and(|(m, _, _)| m.title == "Kali Desktop");
            let dialog_free = dialog.as_ref().is_none_or(|d| d.act == DialogAct::LowBattery);
            if !on_desktop_menu
                && dialog_free
                && !app_busy
                && matches!(screen.get_screen(), Screen::Idle | Screen::Menu)
            {
                if dialog.as_ref().is_some_and(|d| d.act == DialogAct::LowBattery) {
                    low_battery.notify_preempted();
                    if press.dialog_slot() >= 0 {
                        press.cancel();
                    }
                    if screen.get_backdrop() {
                        screen.set_backdrop(false);
                    }
                }
                cz.backlight.wake(Instant::now());
                dialog = Some(Dialog {
                    lines: vec![
                        "Kali Desktop is active".into(),
                        "Use Cardputer as keyboard & mouse?".into(),
                    ],
                    left: "Back",
                    right: "Use Input",
                    act: DialogAct::EnterDesktopInput,
                });
                window.request_redraw();
            }
        }

        if cz.backlight.asleep() && active_viewers == 0 {
            power_live = None;
        } else {
            let on_idle = screen.get_screen() == Screen::Idle;
            let back_on_idle = on_idle && (!was_idle || was_app_panel);
            was_idle = on_idle;
            let poll = sensor_poll.elapsed() >= Duration::from_secs(5);
            let mut changed =
                on_idle && (poll || back_on_idle) && cz::idle_badges::refresh(&screen);
            if poll {
                sensor_poll = Instant::now();
                changed |= idle.refresh_sensors();
            }
            if changed {
                link_scroll = apply_idle(&screen, &idle, link_scroll);
            }
            // Started on the idle screen, kept under the deck, dropped anywhere else.
            match screen.get_screen() {
                Screen::Idle if power_live.is_none() => {
                    power_live = Some(flipper_ui::watch::Watch::spawn(
                        "watch-power",
                        Duration::from_secs(5),
                        idle.power_flow(),
                        flipper_ui::status::charger_power,
                    ));
                }
                Screen::Idle | Screen::Switcher => {}
                _ => power_live = None,
            }
            if let Some(power) = power_live.as_ref().filter(|w| w.take_dirty()) {
                let unit = flipper_ui::status::power_unit();
                let before = idle.power_text(unit);
                idle.set_power(power.get());
                if idle.power_text(unit) != before {
                    link_scroll = apply_idle(&screen, &idle, link_scroll);
                }
            }
            if link_poll.elapsed() >= Duration::from_secs(10) {
                link_poll = Instant::now();
                if idle.refresh_links() {
                    link_scroll = apply_idle(&screen, &idle, link_scroll);
                    eprintln!("links          {} interface(s)", idle.links.len());
                }
            }
        }

        // Keep the selection inside the viewport. Navigation wraps, so jumping
        // from the last row to the first has to scroll all the way back.
        let visible = flipper_ui::theme::count::LIST_VISIBLE_ROWS;
        scroll = clamp_menu_scroll(
            scroll,
            selected,
            menus::rows(stack.last().unwrap().0).len(),
            visible,
        );

        if screen.get_screen() == Screen::Menu {
            let want_btns = menus::menu_buttons(stack.last().unwrap().0, selected);
            if want_btns != last_menu_buttons {
                last_menu_buttons = want_btns;
                screen.set_menu_buttons(menus::labels(&want_btns));
            }
        }
        screen.set_selected(selected);
        screen.set_scroll(scroll);
        // A dialog's press flash belongs to its own button, so the row underneath
        // must not fill at the same time.
        screen.set_pressed(press.row_pressed());
        screen.set_arrow_pressed(arrow.map_or(0, |(dir, _)| dir));
        // A notice whose time is up closes, though not while one of its buttons is
        // flashing: that press would then land on the screen underneath once the
        // dialog had gone.
        if notice.as_ref().is_some_and(|(_, until)| Instant::now() >= *until) && !press.showing() {
            if let Some((lines, _)) = notice.take() {
                if dialog.as_ref().is_some_and(|d| d.lines == lines) {
                    dialog = None;
                }
            }
        }
        // A dropdown shows only over the menu it was opened on: the switcher, or
        // anything that takes the screen away, closes it.
        if screen.get_screen() != Screen::Menu || switcher.is_some() {
            dropdown = None;
        }
        if dropdown != last_drop {
            last_drop = dropdown.clone();
            cz::dropdown::show(&screen, dropdown.as_ref());
        }
        // Only when the dialog actually changed.
        //
        // Handing Slint a freshly built model is a change even when its contents
        // are identical, so doing this every iteration marked the whole window
        // dirty every iteration and the panel repainted forever. On a static
        // screen that pinned the remote view at its frame cap and kept the SPI
        // bus busy for nothing. Setting a scalar property to the same value is
        // free, because Slint compares it; a model is not.
        // The switcher is part of the key: a dialog does not draw over the cards,
        // and closing the switcher has to put it back, which means the comparison
        // has to notice the switcher opening and closing.
        let covered = switcher.is_some();
        let dialog_key = (
            covered,
            dialog.as_ref().filter(|_| !covered).map(|d| (d.lines.clone(), d.left, d.right)),
        );
        if dialog_key != last_dialog {
            last_dialog = dialog_key;
            screen.set_modal_lines(slint::ModelRc::new(slint::VecModel::from(
                dialog
                    .as_ref()
                    .filter(|_| !covered)
                    .map(|d| {
                        d.lines
                            .iter()
                            .map(|l| slint::SharedString::from(l.as_str()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            )));
            screen.set_modal_left(dialog.as_ref().map_or("", |d| d.left).into());
            screen.set_modal_right(dialog.as_ref().map_or("", |d| d.right).into());
        }
        screen.set_modal_pressed_slot(press.dialog_slot());
        screen.set_detail_pressed_slot(if screen.get_screen() == Screen::Detail {
            press.soft_slot()
        } else {
            -1
        });
        screen.set_detail_row_pressed(screen.get_screen() == Screen::Detail && press.row_pressed());
        let on_modem = screen.get_screen() == Screen::Modem;
        screen.set_modem_pressed_slot(if on_modem { press.soft_slot() } else { -1 });
        screen.set_modem_pressed(on_modem && press.row_pressed());
        screen.set_idle_pressed_slot(press.soft_slot());
        screen.set_menu_pressed_slot(press.soft_slot());
        screen.set_app_pressed_slot(press.soft_slot());
        // A switch, lock or exit can happen after input was polled. Mask
        // before painting that same frame, including any modal backdrop.
        let typing = screen.get_screen() == Screen::TextInput;
        if !typing || lock.locked || switcher.is_some() || dialog.is_some() || press.showing() {
            kb_dirty |= reveal.update(false, false, false);
        }
        if typing {
            if let Some(input) = kb.as_mut() {
                let cursor_on = input.cursor_visible();
                let second = kb_for.second();
                if kb_dirty || cursor_on != kb_cursor_shown || second != kb_second_shown {
                    kb_dirty = false;
                    kb_cursor_shown = cursor_on;
                    kb_second_shown = second;
                    kb_for.kind().apply(&screen, input, reveal, cursor_on);
                }
            }
        } else if screen.get_kb_secret() {
            screen.set_kb_text("".into());
            screen.set_kb_secret(false);
            screen.set_kb_revealed(false);
            screen.set_kb_peeking(false);
            kb_dirty = true;
        }
        screen.set_kb_pressed_slot(press.soft_slot());
        // The strip's phase restarts whenever the selection moves. MenuLine.js
        // measures elapsed time from `_selectedAt`, not from a global clock, so the
        // first frame drawn after a row lights up is frame 1. Without the reset a
        // newly selected row can land on frame 0, which is what the unselected row
        // was already showing, and the motion is missed entirely.
        let animates_icon = screen.get_screen() == Screen::Menu
            && menus::rows(stack.last().unwrap().0)
                .get(selected as usize)
                .is_some_and(|r| r.frames > 1);
        if selected != last_selected {
            last_selected = selected;
            tick = 0;
            icon_tick = Instant::now();
            screen.set_tick(tick);
        } else if animates_icon
            && icon_tick.elapsed() >= Duration::from_millis(timing::ICON_FRAME_MS as u64)
        {
            icon_tick = Instant::now();
            tick += 1;
            screen.set_tick(tick);
        }
        slint::platform::update_timers_and_animations();

        // An app or background command that has been started and has not finished yet.
        {
            #[cfg(feature = "wayland")]
            let wl_wait = (wl_front.is_some() && !wl_drawn).then_some(wl_since);
            #[cfg(not(feature = "wayland"))]
            let wl_wait: Option<Instant> = None;
            let spin_since = wl_wait.or_else(|| dialog_soon.as_ref().and(dialog_soon_since));
            let starting = spin_since.is_some();
            if let Some(since) = spin_since {
                let step = since.elapsed().as_millis() / timing::SPIN_FRAME_MS.max(1) as u128;
                let frame = (step % flipper_ui::theme::metric::SPIN_FRAMES.max(1) as u128) as i32;
                if frame != app_spin {
                    app_spin = frame;
                    screen.set_app_spin(frame);
                    window.request_redraw();
                }
            }
            if starting != app_starting {
                app_starting = starting;
                screen.set_app_starting(starting);
                window.request_redraw();
            }
        }

        // Whose picture the panel is showing. An app that has drawn owns it, and our
        // own UI must not commit over it: the status line ticks once a second, which
        // is damage, which would put the Apps list on top of a running game for a
        // frame every second.
        #[cfg(feature = "wayland")]
        let app_owns_panel = wl_front.is_some() && wl_drawn && !matches!(kb_for, KbFor::App { .. });
        #[cfg(not(feature = "wayland"))]
        let app_owns_panel = false;

        // Taking the panel back from an app needs the whole panel, not the damage.
        // An app's frame covers all of it, and ours are committed damage-only, so the
        // first frame back would repaint a clock over a game's last picture and leave
        // the rest of it there: the panel reads as blank while the browser view, which
        // takes whole frames, looks perfectly healthy.
        let taking_back = was_app_panel && !app_owns_panel;
        was_app_panel = app_owns_panel;
        // Ours again, so the app's last frame is no longer what anybody is looking
        // at and a viewer arriving now wants our own buffer.
        #[cfg(feature = "remote")]
        if !app_owns_panel {
            app_frame_seen.clear();
        }
        if taking_back {
            window.request_redraw();
        }

        // Latency instrumentation: how long from a key being handled to the frame
        // that reflects it being handed to the sinks.
        let render_start = Instant::now();
        // Not drawn at all while an app owns the panel. Rendering our own scene took
        // about 9ms of every frame and went nowhere: the panel had the app's picture
        // and the browser view had the same. Slint paints the whole buffer whenever it
        // does render, and taking the panel back forces one, so nothing is lost.
        let damage = if app_owns_panel { None } else { render_into(&window, &mut frame) };
        render_total += render_start.elapsed();
        // Slint is told to treat every render as a new buffer, so `frame` is complete
        // whatever the damage says, and claiming all of it is honest.
        let damage = match (damage, taking_back) {
            (_, true) => Some(flipper_ui::Rect::new(0, 0, PANEL_W, PANEL_H)),
            (other, false) => other,
        };

        if let Some(damage) = damage {
            let commit_start = Instant::now();
            let composed = Frame::new(&frame, PANEL_W, PANEL_H);
            // Sealed, the panel shows nothing at all; Web KVM goes on seeing the shell.
            if let Some(sink) = sink.as_mut() {
                if !app_owns_panel && !lock.sealed {
                    sink.commit(composed, damage)?;
                }
            }
            #[cfg(feature = "wayland")]
            if let Some(tap) = rec_tap.as_mut().filter(|_| !app_owns_panel) {
                tap.frame(wl_front.as_deref(), &frame, PANEL_W, PANEL_H);
            }
            #[cfg(feature = "remote")]
            if let Some(view) = web.as_mut() {
                if !app_owns_panel {
                    view.commit(composed, damage)?;
                }
            }
            let took = commit_start.elapsed();
            commit_total += took;
            commit_worst = commit_worst.max(took);
            frames += 1;

            if frames == 1 {
                eprintln!(
                    "first frame committed: {}x{} panel, damage {}x{} at ({}, {})",
                    PANEL_W, PANEL_H, damage.w, damage.h, damage.x, damage.y
                );
                // And to the kernel log, where the rest of the boot is: this is the
                // moment the panel stops being blank, so it is the only line in here
                // worth timestamping against the driver messages around it. The boot
                // menu logs its own progress the same way.
                flipper_ui::logline!("czctl          first frame on the panel");
                if boot_apps_pending {
                    boot_apps_pending = false;
                    boot_apps.spawn();
                }
            }
            if let Some(t) = key_at.take() {
                eprintln!(
                    "latency        key -> commit {:.1}ms (render {:.1} commit {:.1})",
                    t.elapsed().as_secs_f32() * 1000.0,
                    render_total.as_secs_f32() * 0.0,
                    took.as_secs_f32() * 1000.0
                );
            }
            if frames == 2 {
                match sink.as_ref() {
                    Some(sink) => {
                        eprintln!("flush path    {}", sink.flush_path());
                        eprintln!("fb format     {}", sink.format());
                    }
                    None => eprintln!("flush path    headless, browser only"),
                }
            }
            if max_frames.is_some_and(|max| frames >= max) {
                report(frames, &started, render_total, commit_total, commit_worst);
                return Ok(());
            }
        }

        let fast_ui = press.showing() || arrow.is_some();
        #[cfg(feature = "wayland")]
        let wl_waiting = (wl_front.is_some() && !wl_drawn) || wl_draining;
        #[cfg(not(feature = "wayland"))]
        let wl_waiting = false;
        // Poll at the interactive rate only while waiting for a possible peek.
        let busy_ui = alt.waiting
            || wl_waiting
            || switcher.as_ref().is_some_and(|s| s.animating())
            || installing.is_some()
            || uninstalling.is_some()
            || power.is_some()
            || modem_change.is_some()
            || deps.is_some()
            || wifi_op.is_some()
            || dialog_soon.is_some()
            || qr_session.is_some()
            || !matches!(shop, Shop::Closed | Shop::Open(_) | Shop::Shut)
            || !matches!(wifi_modal, wifi::Modal::None)
            || lock.tab_down_since.is_some()
            || auto;
        let cam_qr_live = (screen.get_screen() == Screen::Wifi
            && matches!(&wifi_modal, wifi::Modal::ScanQr(s) if s.scanner.is_some()))
            || (screen.get_screen() == Screen::Menu
                && qr_session.as_ref().is_some_and(|s| s.is_camera_streaming()));
        let wait_for = if fast_ui {
            Duration::from_millis(2)
        } else if cam_qr_live {
            Duration::from_millis(8)
        } else if busy_ui {
            Duration::from_millis(16)
        } else if active_viewers > 0 {
            Duration::from_millis(30)
        } else if cz.backlight.asleep() {
            Duration::from_millis(500)
        } else if animates_icon
            || switcher.is_some()
            || live.is_some()
            || notice.is_some()
            || lock.awake_until.is_some()
            || (screen.get_screen() == Screen::TextInput && kb_for.second().is_some())
        {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(250)
        };
        pace(
            bench,
            input.as_ref(),
            wait_for,
            !pending_input.is_empty()
                || cz::fb_handoff::switch_asked()
                || confirm_lock
                || change_password.is_some()
                || confirm_for.is_some()
                || dialog_soon.is_some()
                || (lock.sealed && lock.prompt_wanted),
        );
    }
}

#[cfg(feature = "remote")]
use cz::sync_managed_web_kvm;

/// How `--panel`, `--headless` and `--wayland` were asked to run.
struct PanelArgs {
    /// The DRM device, when not the one the panel is usually on.
    kms_device: Option<String>,
    /// Stop after this many frames.
    max_frames: Option<u64>,
    /// Press keys by itself, as `--auto` and `--bench` do.
    auto: bool,
    /// Report the per-frame cost.
    bench: bool,
    /// Where the browser view listens.
    remote: Option<String>,
    /// Where the browser view's assets are.
    assets: Option<String>,
    /// No panel and no buttons: the browser view only.
    headless: bool,
    /// Draw into the host compositor rather than onto the panel.
    wayland: bool,
}

#[cfg(not(all(feature = "device", feature = "slint")))]
fn panel(_args: PanelArgs) -> std::io::Result<()> {
    Err(std::io::Error::other("rebuild with --features device,slint"))
}

#[cfg(all(test, feature = "slint"))]
mod switcher_settings_tests {
    use super::*;

    #[test]
    fn clamp_menu_scroll_never_panics_when_previous_selection_exceeds_short_submenu() {
        let visible = flipper_ui::theme::count::LIST_VISIBLE_ROWS;
        assert_eq!(clamp_menu_scroll(2, 7, 3, visible), 0);
        assert_eq!(clamp_menu_scroll(5, 11, 6, visible), 0);
        assert_eq!(clamp_menu_scroll(0, 7, 8, visible), 2);
        assert_eq!(clamp_menu_scroll(4, 2, 10, visible), 2);
    }

    #[test]
    fn idle_kali_has_no_menu_parent_and_home_restores_main() {
        let mut stack = vec![(&menus::KALI, 0, 0)];
        assert_eq!(open_screen(flipper_ui::ui::Screen::Menu, &stack), Some(menus::KALI.title));
        reset_menu_root(&mut stack);
        assert!(std::ptr::eq(stack[0].0, &menus::MAIN));

        let mut stack = vec![(&menus::MAIN, 4, 1), (&menus::KALI, 0, 0)];
        reset_menu_root(&mut stack);
        assert_eq!(stack.len(), 1);
        assert_eq!((stack[0].1, stack[0].2), (4, 1));
    }

    #[test]
    fn open_screen_attributes_settings_submenus_to_settings_card() {
        use flipper_ui::ui::Screen;
        let stack =
            vec![(&menus::MAIN, 8, 3), (&menus::SETTINGS, 4, 0), (&menus::SETTINGS_INFO, 2, 0)];
        assert_eq!(open_screen(Screen::Menu, &stack), Some("Settings"));
        assert_eq!(open_screen(Screen::Manager, &stack), Some(MANAGER_TITLE));
        assert_eq!(open_screen(Screen::Detail, &stack), None);
        assert_eq!(menu_child_index(&menus::SETTINGS, &menus::SETTINGS_APPS), 2);
    }

    #[test]
    fn duplicate_nfc_labels_show_origin_hint_only_on_duplicate_rows() {
        use flipper_ui::app::{assign_app_ids, cmp_menu_order, AppEntry, DebMeta, FbdevExec};
        let mut apps = vec![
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
            AppEntry {
                name: "Sub-GHz Scout".into(),
                key: "Wireless-cz-subghz".into(),
                group: vec!["Wireless".into()],
                bundle: std::path::PathBuf::from("/usr/share/czctl/apps/Wireless/cz-subghz.fap.sh"),
                wayland: "/usr/bin/cz-deck --subghz".into(),
                ..Default::default()
            },
        ];
        assign_app_ids(&mut apps);
        apps.sort_by(cmp_menu_order);

        let path = vec!["Wireless".to_string()];
        let rows = app_rows(&apps, &path);
        let labels = app_labels(&apps, &rows, &path);
        assert_eq!(labels.len(), 3);
        assert_eq!(labels[0].label, "NFC");
        assert_eq!(labels[1].label, "NFC");
        assert_eq!(labels[1].status, "m5");
        assert_eq!(labels[2].label, "Sub-GHz Scout");

        let trail = app_trail(&path);
        assert_eq!(duplicate_title_subtitle(&labels, 0, &trail), "kali · cz:nfc");
        let m5_hint = duplicate_title_subtitle(&labels, 1, &trail);
        assert!(m5_hint.starts_with("m5 · m5cardputerzero-cap-cc1101"), "{m5_hint}");
        // Non-duplicate row shows no subtitle clutter.
        assert_eq!(duplicate_title_subtitle(&labels, 2, &trail), "");
    }
}
