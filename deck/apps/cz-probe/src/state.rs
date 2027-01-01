//! State machine and view models, without Slint.

use cz_cap::{BusFault, Rail, RailError, RailStatus};
use cz_hub::{Kind, Target};
use cz_kit::geometry::fit_px;
use cz_kit::keys::DeckKey;
use cz_kit::nav::ListNav;
use cz_kit::screen::{Body, Col, Detail, Screen, Table};
use cz_kit::{Chip, Kv, Row, Softkey, Tone};
use serde::Serialize;

use crate::arb::{I2cBusInfo, PinLockReason, SkippedUartPort, UartDiscovery, UartPortInfo};
use crate::i2c::{fault_text, I2cResponder, I2cScanResult, ResponderClass, KEYBOARD_BUS};
use crate::ioe;
use crate::uart::{self, UartEvent};

pub const APP: &str = "cz-probe";
pub const TITLE: &str = "Probe Bench";

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    I2c,
    I2cDetail,
    Uart,
    UartDetail,
    Rails,
    /// The M5IOE1 power chip
    Chip,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    RefreshArb,
    ReadRails,
    SetRail {
        rail: Rail,
        on: bool,
    },
    StartI2cScan {
        bus: u32,
    },
    StopI2cScan,
    StartUart {
        dev: String,
        fixed_baud: Option<u32>,
    },
    StopUart,
    LaunchTio {
        dev: String,
        baud: u32,
    },
    Publish(Target),
    SaveReport {
        prefix: String,
        json: String,
    },
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    ArbRefreshed {
        buses: Vec<I2cBusInfo>,
        i2c_lock: Option<PinLockReason>,
        uart: UartDiscovery,
        passive: bool,
        now_unix: u64,
    },
    I2cFinished {
        bus: u32,
        result: Result<I2cScanResult, String>,
    },
    I2cBlocked {
        bus: u32,
        reason: PinLockReason,
    },
    Uart(UartEvent),
    Rails {
        rails: RailStatus,
        fault: Option<BusFault>,
        /// Only for `View::Chip`, and only from a bus that works
        chip: Option<ioe::Status>,
    },
    RailSet {
        rail: Rail,
        on: bool,
        result: Result<(), RailError>,
    },
    Saved {
        result: Result<String, String>,
    },
    TioResult {
        result: Result<String, String>,
    },
}

#[derive(Serialize)]
struct I2cReport<'a> {
    app: &'static str,
    timestamp_utc: String,
    kind: &'static str,
    bus: u32,
    dev: String,
    ext_count: usize,
    sys_count: usize,
    responders: &'a [I2cResponder],
}

#[derive(Serialize)]
struct UartReport<'a> {
    app: &'static str,
    timestamp_utc: String,
    kind: &'static str,
    dev: &'a str,
    baud: Option<u32>,
    rx_only: bool,
    score: Option<u8>,
    rx_bytes: usize,
    preview: &'a [String],
    skipped_ports: &'a [SkippedUartPort],
}

const I2C_COLS: &[Col] = &[
    ("Addr", 6, 36, false),
    ("Class", 46, 44, false),
    ("Mode", 94, 32, false),
    ("Device Hint", 130, 178, false),
];

const RAIL_COLS: &[Col] = &[("Rail", 6, 238, false)];
const RAILS: [Rail; 3] = [Rail::Grove5v, Rail::GroveI2c, Rail::Ext5v];

pub struct Model {
    pub view: View,
    pub help: bool,
    pub passive: bool,
    pub now_unix: u64,
    pub toast: String,

    pub buses: Vec<I2cBusInfo>,
    pub bus_idx: usize,
    pub i2c_lock: Option<PinLockReason>,
    pub i2c_busy: bool,
    pub i2c_scan: Option<I2cScanResult>,
    pub i2c_error: Option<String>,
    pub i2c_nav: ListNav,
    pub i2c_detail_nav: ListNav,

    pub uart_disc: UartDiscovery,
    pub uart_idx: usize,
    pub uart_scanning: bool,
    pub uart_testing_baud: Option<u32>,
    pub uart_manual_baud_idx: Option<usize>,
    pub uart_locked_baud: Option<u32>,
    pub uart_locked_score: Option<u8>,
    /// The best speed so far and its score, while none is good enough to lock.
    pub uart_best: Option<(u32, u8)>,
    pub uart_rx_bytes: usize,
    pub uart_preview: Vec<String>,
    pub uart_blocked: Option<PinLockReason>,
    pub uart_error: Option<String>,
    pub uart_hub_published: Option<String>,
    pub uart_detail_nav: ListNav,
    pub uart_main_nav: ListNav,

    /// `None` until the first read is done.
    pub rails: Option<RailStatus>,
    pub rail_fault: Option<BusFault>,
    pub rail_busy: Option<Rail>,
    pub rail_holder: Option<String>,
    pub rail_nav: ListNav,
    pub chip: Option<ioe::Status>,
    pub chip_nav: ListNav,
    /// Where `Back` goes from the power chip
    chip_from: View,
    pub help_nav: ListNav,
}

impl Model {
    pub fn new(
        buses: Vec<I2cBusInfo>,
        i2c_lock: Option<PinLockReason>,
        uart_disc: UartDiscovery,
        passive: bool,
        now_unix: u64,
    ) -> Self {
        let mut i2c_main = ListNav::compact_table();
        i2c_main.set_len(0);
        let mut i2c_detail_nav = ListNav::detail();
        i2c_detail_nav.set_len(9);
        let mut uart_main_nav = ListNav::detail();
        uart_main_nav.set_len(9);
        let mut uart_detail_nav = ListNav::detail();
        uart_detail_nav.set_len(9);
        let mut rail_nav = ListNav::table();
        rail_nav.set_len(RAILS.len());
        let mut help_nav = ListNav::detail();
        help_nav.set_len(7);
        Self {
            view: View::I2c,
            help: false,
            passive,
            now_unix,
            toast: String::new(),
            buses,
            bus_idx: 0,
            i2c_lock,
            i2c_busy: false,
            i2c_scan: None,
            i2c_error: None,
            i2c_nav: i2c_main,
            i2c_detail_nav,
            uart_disc,
            uart_idx: 0,
            uart_scanning: false,
            uart_testing_baud: None,
            uart_manual_baud_idx: None,
            uart_locked_baud: None,
            uart_locked_score: None,
            uart_best: None,
            uart_rx_bytes: 0,
            uart_preview: Vec::new(),
            uart_blocked: None,
            uart_error: None,
            uart_hub_published: None,
            uart_detail_nav,
            uart_main_nav,
            rails: None,
            rail_fault: None,
            rail_busy: None,
            rail_holder: None,
            rail_nav,
            chip: None,
            chip_nav: ListNav::detail(),
            chip_from: View::I2c,
            help_nav,
        }
    }

    pub fn current_bus(&self) -> Option<&I2cBusInfo> {
        self.buses.get(self.bus_idx)
    }

    pub fn current_bus_num(&self) -> u32 {
        self.current_bus().map(|b| b.bus).unwrap_or(1)
    }

    pub fn selected_responder(&self) -> Option<&I2cResponder> {
        self.i2c_scan
            .as_ref()
            .and_then(|s| self.i2c_nav.selected(&s.responders))
    }

    pub fn current_uart(&self) -> Option<&UartPortInfo> {
        self.uart_disc.usable.get(self.uart_idx)
    }

    fn manual_baud(&self) -> Option<u32> {
        self.uart_manual_baud_idx.map(|i| uart::BAUDS[i])
    }

    fn known_uart_baud(&self) -> Option<u32> {
        self.manual_baud()
            .or(self.uart_locked_baud)
            .or(self.uart_best.map(|b| b.0))
    }

    pub fn effective_uart_baud(&self) -> u32 {
        self.known_uart_baud()
            .or(self.uart_testing_baud)
            .unwrap_or(uart::BAUDS[0])
    }

    fn reset_uart_session_state(&mut self) {
        self.uart_scanning = false;
        self.uart_testing_baud = None;
        self.uart_locked_baud = None;
        self.uart_locked_score = None;
        self.uart_best = None;
        self.uart_rx_bytes = 0;
        self.uart_preview.clear();
        self.uart_blocked = None;
        self.uart_error = None;
        self.uart_hub_published = None;
    }

    fn switch_to_uart(&mut self, out: &mut Vec<Effect>) {
        if self.i2c_busy {
            self.i2c_busy = false;
            out.push(Effect::StopI2cScan);
        } else {
            out.push(Effect::StopI2cScan);
        }
        self.view = View::Uart;
        out.push(Effect::RefreshArb);
    }

    fn switch_to_i2c(&mut self, out: &mut Vec<Effect>) {
        // The pins of the header and of the Grove port are for I2C now.
        if !self.current_uart().is_some_and(UartPortInfo::on_usb) {
            self.uart_scanning = false;
            self.uart_testing_baud = None;
            out.push(Effect::StopUart);
        }
        self.view = View::I2c;
        out.push(Effect::RefreshArb);
    }

    fn switch_to_rails(&mut self, out: &mut Vec<Effect>) {
        // Both hold a port or the Cap lock.
        self.i2c_busy = false;
        self.uart_scanning = false;
        self.uart_testing_baud = None;
        out.push(Effect::StopI2cScan);
        out.push(Effect::StopUart);
        self.view = View::Rails;
        out.push(Effect::ReadRails);
    }

    fn open_chip(&mut self, out: &mut Vec<Effect>) {
        self.chip_from = self.view;
        self.chip = None;
        self.chip_nav = ListNav::detail();
        self.chip_nav.set_len(self.chip_items().len());
        self.view = View::Chip;
        out.push(Effect::ReadRails);
    }

    fn chip_items(&self) -> Vec<Kv> {
        ioe::items(self.chip.as_ref(), self.rails.as_ref())
    }

    fn power_chip_selected(&self) -> bool {
        self.current_bus_num() == KEYBOARD_BUS
            && self
                .selected_responder()
                .is_some_and(|r| r.addr == ioe::ADDR)
    }

    fn selected_rail(&self) -> Rail {
        RAILS[self.rail_nav.sel.min(RAILS.len() - 1)]
    }

    fn rail_on(&self, rail: Rail) -> Option<bool> {
        let rails = self.rails.as_ref()?;
        match rail {
            Rail::Grove5v => rails.grove_5v_out,
            Rail::GroveI2c => rails.grove_fun,
            Rail::Ext5v => rails.ext_5v_out,
        }
    }

    /// Why the selected rail cannot change now.
    fn rail_blocked(&self) -> Option<&'static str> {
        match self.rail_on(self.selected_rail()) {
            _ if self.rail_busy.is_some() => Some("Switching..."),
            _ if self.rail_holder.is_some() => Some("Locked: Cap in use"),
            Some(_) => None,
            None if self.rails.is_none() => Some("Reading the rails..."),
            None if self.rail_fault.is_some() => Some("i2c-1 is blocked"),
            None => Some("No such rail here"),
        }
    }

    fn toggle_rail(&mut self, out: &mut Vec<Effect>) {
        if let Some(why) = self.rail_blocked() {
            self.toast = why.into();
            return;
        }
        let rail = self.selected_rail();
        let on = self.rail_on(rail) == Some(false);
        self.rail_busy = Some(rail);
        out.push(Effect::SetRail { rail, on });
    }

    fn cycle_bus(&mut self, out: &mut Vec<Effect>) {
        if self.buses.len() < 2 {
            self.toast = format!("Only i2c-{}", self.current_bus_num());
            return;
        }
        out.push(Effect::StopI2cScan);
        self.i2c_busy = false;
        self.bus_idx = (self.bus_idx + 1) % self.buses.len();
        self.i2c_scan = None;
        self.i2c_error = None;
        self.i2c_nav.set_len(0);
        // The map that is open is not of this bus.
        self.view = View::I2c;
        self.toast = format!("Bus i2c-{}", self.current_bus_num());
        out.push(Effect::RefreshArb);
    }

    fn cycle_uart_port(&mut self, out: &mut Vec<Effect>) {
        if self.uart_disc.usable.is_empty() {
            self.toast = "No free UART".into();
            return;
        }
        if self.uart_disc.usable.len() == 1 {
            self.toast = format!("Only {}", self.uart_disc.usable[0].name);
            return;
        }
        out.push(Effect::StopUart);
        self.uart_idx = (self.uart_idx + 1) % self.uart_disc.usable.len();
        self.reset_uart_session_state();
        if let Some(port) = self.current_uart() {
            self.toast = format!("Port {}", port.name);
        }
    }

    fn push_selected_i2c_hub(&mut self, out: &mut Vec<Effect>) {
        let Some(resp) = self.selected_responder() else {
            self.toast = "No I2C target".into();
            return;
        };
        if let Some(target) = resp.hub_target() {
            self.toast = format!("Hub: {}", target.value);
            out.push(Effect::Publish(target));
        } else {
            self.toast = "[SYS] onboard addr".into();
        }
    }

    fn save_i2c_report(&mut self, out: &mut Vec<Effect>) {
        let Some(scan) = &self.i2c_scan else {
            self.toast = "Scan I2C first".into();
            return;
        };
        let payload = I2cReport {
            app: APP,
            timestamp_utc: cz_kit::system::rfc3339(self.now_unix),
            kind: "i2c",
            bus: scan.bus,
            dev: format!("/dev/i2c-{}", scan.bus),
            ext_count: scan.ext_count(),
            sys_count: scan.sys_count(),
            responders: &scan.responders,
        };
        let json = serde_json::to_string_pretty(&payload).unwrap_or_default();
        out.push(Effect::SaveReport {
            prefix: format!("i2c_bus{}", scan.bus),
            json,
        });
    }

    fn save_uart_report(&mut self, out: &mut Vec<Effect>) {
        let Some(port) = self.current_uart() else {
            self.toast = "No UART port".into();
            return;
        };
        let payload = UartReport {
            app: APP,
            timestamp_utc: cz_kit::system::rfc3339(self.now_unix),
            kind: "uart",
            dev: &port.path,
            baud: self.known_uart_baud(),
            rx_only: true,
            score: self.uart_locked_score.or(self.uart_best.map(|b| b.1)),
            rx_bytes: self.uart_rx_bytes,
            preview: &self.uart_preview,
            skipped_ports: &self.uart_disc.skipped,
        };
        let json = serde_json::to_string_pretty(&payload).unwrap_or_default();
        out.push(Effect::SaveReport {
            prefix: format!("uart_{}", port.name),
            json,
        });
    }

    fn trigger_i2c_scan(&mut self, out: &mut Vec<Effect>) {
        if self.passive {
            self.toast = "Passive: scan locked".into();
            return;
        }
        if let Some(reason) = &self.i2c_lock {
            self.toast = format!("Busy: {}", reason.chip_label());
            return;
        }
        if self.i2c_busy {
            return;
        }
        let bus = self.current_bus_num();
        self.i2c_busy = true;
        self.i2c_error = None;
        out.push(Effect::StartI2cScan { bus });
    }

    fn toggle_uart_scan(&mut self, out: &mut Vec<Effect>) {
        if self.uart_scanning {
            self.uart_scanning = false;
            self.uart_testing_baud = None;
            out.push(Effect::StopUart);
            self.toast = "UART stopped".into();
        } else {
            self.start_uart(out);
        }
    }

    /// Listen from the start, at the speed that the user set or at each in turn.
    fn start_uart(&mut self, out: &mut Vec<Effect>) {
        let Some(port) = self.current_uart() else {
            self.toast = "No free UART".into();
            return;
        };
        let dev = port.path.clone();
        self.reset_uart_session_state();
        let fixed_baud = self.manual_baud();
        self.uart_scanning = true;
        self.uart_testing_baud = Some(fixed_baud.unwrap_or(uart::BAUDS[0]));
        out.push(Effect::StartUart { dev, fixed_baud });
    }

    fn cycle_baud(&mut self, out: &mut Vec<Effect>) {
        self.uart_manual_baud_idx = match self.uart_manual_baud_idx {
            None => Some(0),
            Some(i) if i + 1 < uart::BAUDS.len() => Some(i + 1),
            Some(_) => None,
        };
        // The speed that was found and its text are not of this one.
        let scanning = self.uart_scanning;
        self.reset_uart_session_state();
        if scanning {
            out.push(Effect::StopUart);
            self.start_uart(out);
        }
        self.toast = match self.manual_baud() {
            Some(baud) => format!("Baud {baud}"),
            None => "Baud Auto".into(),
        };
    }

    fn trigger_open_tio(&mut self, out: &mut Vec<Effect>) {
        let Some(port) = self.current_uart() else {
            self.toast = "No free UART".into();
            return;
        };
        let dev = port.path.clone();
        let baud = self.effective_uart_baud();
        self.uart_scanning = false;
        self.uart_testing_baud = None;
        out.push(Effect::StopUart);
        out.push(Effect::LaunchTio { dev, baud });
    }

    fn publish_uart_target(&mut self, out: &mut Vec<Effect>) {
        let Some(port) = self.current_uart() else {
            self.toast = "No UART port".into();
            return;
        };
        let dev = port.path.clone();
        let name = port.name.clone();
        let baud = self.effective_uart_baud();
        let val = format!("{dev}@{baud}");
        let score = self.uart_locked_score.or(self.uart_best.map(|b| b.1));
        let label = match score {
            Some(sc) => format!("UART RX {baud} ({sc}%)"),
            None => format!("UART {baud}"),
        };
        self.uart_hub_published = Some(val.clone());
        self.toast = format!("Hub: {name}@{baud}");
        out.push(Effect::Publish(Target::new(Kind::Serial, val, APP, label)));
    }

    pub fn key(&mut self, k: DeckKey, out: &mut Vec<Effect>) -> bool {
        self.toast.clear();
        if k == DeckKey::Help {
            self.help = !self.help;
            self.help_nav.select(0);
            return true;
        }
        if self.help {
            match k {
                DeckKey::Soft(0) | DeckKey::Back | DeckKey::Esc | DeckKey::Enter => {
                    self.help = false;
                }
                k if self.help_nav.key(k) => {}
                _ => return false,
            }
            return true;
        }
        if let DeckKey::Soft(slot) = k {
            let keys = self.softkeys();
            if !keys.get(usize::from(slot)).is_some_and(Softkey::usable) {
                self.toast = self.why_not(slot).unwrap_or_default();
                return true;
            }
        }
        match self.view {
            View::I2c => self.key_i2c(k, out),
            View::I2cDetail => self.key_i2c_detail(k, out),
            View::Uart => self.key_uart(k, out),
            View::UartDetail => self.key_uart_detail(k, out),
            View::Rails => self.key_rails(k, out),
            View::Chip => self.key_chip(k),
        }
    }

    /// What is missing for a soft key that cannot be used now.
    fn why_not(&self, slot: u8) -> Option<String> {
        let busy = |r: &PinLockReason| format!("Busy: {}", r.chip_label());
        match (self.view, slot) {
            (View::Rails, 4) => self.rail_blocked().map(Into::into),
            (View::Rails | View::Chip, _) => None,
            (View::Uart | View::UartDetail, _) => Some("No free UART".into()),
            (_, 4) if self.passive => Some("Passive: scan locked".into()),
            (_, 4) => self.i2c_lock.as_ref().map(busy),
            (_, 3) => self
                .i2c_scan
                .is_none()
                .then(|| "Scan I2C first".to_string()),
            (View::I2c, 1) | (View::I2cDetail, 2) if self.selected_responder().is_some() => {
                Some("[SYS] onboard addr".into())
            }
            (View::I2cDetail, 2) => Some("No I2C target".into()),
            (View::I2c, 1) if self.i2c_scan.is_some() => Some("No I2C target".into()),
            _ => Some(format!("Only i2c-{}", self.current_bus_num())),
        }
    }

    fn key_i2c(&mut self, k: DeckKey, out: &mut Vec<Effect>) -> bool {
        match k {
            DeckKey::Soft(0) | DeckKey::Esc => {
                out.push(Effect::StopI2cScan);
                out.push(Effect::StopUart);
                out.push(Effect::Quit);
            }
            k if self.i2c_nav.key(k) => {}
            DeckKey::Left => self.switch_to_rails(out),
            DeckKey::Right | DeckKey::Soft(2) => self.switch_to_uart(out),
            DeckKey::Enter => {
                if self.power_chip_selected() {
                    self.open_chip(out);
                } else if self.i2c_scan.is_some() {
                    self.i2c_detail_nav = ListNav::detail();
                    self.i2c_detail_nav.set_len(9);
                    self.view = View::I2cDetail;
                } else {
                    self.trigger_i2c_scan(out);
                }
            }
            DeckKey::Soft(1) => {
                if self.i2c_scan.is_some() {
                    self.push_selected_i2c_hub(out);
                } else {
                    self.cycle_bus(out);
                }
            }
            DeckKey::Soft(3) => self.save_i2c_report(out),
            DeckKey::Soft(4) => self.trigger_i2c_scan(out),
            _ => return false,
        }
        true
    }

    fn key_i2c_detail(&mut self, k: DeckKey, out: &mut Vec<Effect>) -> bool {
        match k {
            DeckKey::Soft(0) | DeckKey::Back | DeckKey::Esc => {
                self.view = View::I2c;
            }
            k if self.i2c_detail_nav.key(k) => {}
            DeckKey::Soft(1) => self.cycle_bus(out),
            DeckKey::Soft(2) => self.push_selected_i2c_hub(out),
            DeckKey::Soft(3) => self.save_i2c_report(out),
            DeckKey::Soft(4) => self.trigger_i2c_scan(out),
            _ => return false,
        }
        true
    }

    fn key_uart(&mut self, k: DeckKey, out: &mut Vec<Effect>) -> bool {
        match k {
            DeckKey::Soft(0) | DeckKey::Esc => {
                out.push(Effect::StopI2cScan);
                out.push(Effect::StopUart);
                out.push(Effect::Quit);
            }
            k if self.uart_main_nav.key(k) => {}
            DeckKey::Left => self.switch_to_i2c(out),
            DeckKey::Right | DeckKey::Soft(2) => self.switch_to_rails(out),
            DeckKey::Enter => {
                self.uart_detail_nav = ListNav::detail();
                self.uart_detail_nav.set_len(self.uart_detail_items().len());
                self.view = View::UartDetail;
            }
            DeckKey::Soft(1) => self.cycle_uart_port(out),
            DeckKey::Soft(3) => self.trigger_open_tio(out),
            DeckKey::Soft(4) => self.toggle_uart_scan(out),
            _ => return false,
        }
        true
    }

    fn key_uart_detail(&mut self, k: DeckKey, out: &mut Vec<Effect>) -> bool {
        match k {
            DeckKey::Soft(0) | DeckKey::Back | DeckKey::Esc => {
                self.view = View::Uart;
            }
            k if self.uart_detail_nav.key(k) => {}
            DeckKey::Soft(1) => self.cycle_baud(out),
            DeckKey::Soft(2) => self.publish_uart_target(out),
            DeckKey::Soft(3) => self.save_uart_report(out),
            DeckKey::Soft(4) => self.toggle_uart_scan(out),
            _ => return false,
        }
        true
    }

    fn key_rails(&mut self, k: DeckKey, out: &mut Vec<Effect>) -> bool {
        match k {
            DeckKey::Soft(0) | DeckKey::Esc => out.push(Effect::Quit),
            k if self.rail_nav.key(k) => {}
            DeckKey::Left => self.switch_to_uart(out),
            DeckKey::Right | DeckKey::Soft(2) => self.switch_to_i2c(out),
            DeckKey::Soft(1) => self.open_chip(out),
            DeckKey::Enter | DeckKey::Soft(4) => self.toggle_rail(out),
            _ => return false,
        }
        true
    }

    fn key_chip(&mut self, k: DeckKey) -> bool {
        match k {
            DeckKey::Soft(0) | DeckKey::Back | DeckKey::Esc => self.view = self.chip_from,
            k => return self.chip_nav.key(k),
        }
        true
    }

    pub fn apply(&mut self, msg: Msg, out: &mut Vec<Effect>) {
        match msg {
            Msg::ArbRefreshed {
                buses,
                i2c_lock,
                uart,
                passive,
                now_unix,
            } => {
                let prev_bus = self.current_bus_num();
                self.buses = buses;
                if let Some(pos) = self.buses.iter().position(|b| b.bus == prev_bus) {
                    self.bus_idx = pos;
                } else {
                    self.bus_idx = 0;
                }
                self.i2c_lock = i2c_lock;
                let prev_uart = self.current_uart().map(|p| p.path.clone());
                self.uart_disc = uart;
                if let Some(prev) = prev_uart {
                    if let Some(pos) = self.uart_disc.usable.iter().position(|p| p.path == prev) {
                        self.uart_idx = pos;
                    } else {
                        self.uart_idx = 0;
                        if self.uart_scanning {
                            out.push(Effect::StopUart);
                        }
                        self.reset_uart_session_state();
                    }
                } else {
                    self.uart_idx = 0;
                }
                self.passive = passive;
                self.now_unix = now_unix;
            }
            Msg::I2cFinished { bus, result } => {
                if bus != self.current_bus_num() {
                    return;
                }
                self.i2c_busy = false;
                match result {
                    Ok(scan) => {
                        let ext = scan.ext_count();
                        let sys = scan.sys_count();
                        self.i2c_nav.set_len(scan.responders.len());
                        self.i2c_error = None;
                        self.i2c_scan = Some(scan);
                        self.toast = format!("{ext} EXT / {sys} SYS");
                    }
                    Err(e) => {
                        // An older result would hide the error.
                        self.i2c_scan = None;
                        self.i2c_nav.set_len(0);
                        self.i2c_error = Some(e);
                        self.toast = "I2C scan error".into();
                    }
                }
            }
            Msg::I2cBlocked { bus, reason } => {
                if bus != self.current_bus_num() {
                    return;
                }
                self.i2c_busy = false;
                self.toast = format!("Busy: {}", reason.chip_label());
                self.i2c_lock = Some(reason);
            }
            Msg::Uart(ev) => match ev {
                UartEvent::TestingBaud {
                    dev: _,
                    baud,
                    best,
                    rx_bytes,
                } => {
                    self.uart_testing_baud = Some(baud);
                    self.uart_best = best;
                    self.uart_rx_bytes = rx_bytes;
                }
                UartEvent::Locked {
                    dev,
                    baud,
                    score,
                    preview,
                    rx_bytes,
                } => {
                    self.uart_testing_baud = Some(baud);
                    self.uart_locked_baud = Some(baud);
                    self.uart_locked_score = Some(score);
                    self.uart_best = None;
                    self.uart_rx_bytes = rx_bytes;
                    self.uart_preview = preview;
                    let val = format!("{dev}@{baud}");
                    self.uart_hub_published = Some(val.clone());
                    self.toast = format!("Locked {baud}");
                    out.push(Effect::Publish(Target::new(
                        Kind::Serial,
                        val,
                        APP,
                        format!("UART RX {baud} ({score}%)"),
                    )));
                }
                UartEvent::LiveRx {
                    dev: _,
                    baud,
                    preview,
                    rx_bytes,
                } => {
                    self.uart_locked_baud = Some(baud);
                    self.uart_rx_bytes = rx_bytes;
                    self.uart_preview = preview;
                }
                UartEvent::Blocked { dev: _, reason } => {
                    self.uart_scanning = false;
                    self.uart_testing_baud = None;
                    self.toast = format!("Busy: {}", reason.chip_label());
                    self.uart_blocked = Some(reason);
                }
                UartEvent::Error { dev: _, message } => {
                    self.uart_scanning = false;
                    self.uart_testing_baud = None;
                    self.uart_error = Some(message);
                    self.toast = "UART error".into();
                }
            },
            Msg::Rails { rails, fault, chip } => {
                // This read started before the view opened.
                if self.view == View::Chip && chip.is_none() && fault.is_none() {
                    out.push(Effect::ReadRails);
                }
                self.rails = Some(rails);
                self.rail_fault = fault;
                self.chip = chip;
            }
            Msg::RailSet { rail, on, result } => {
                self.rail_busy = None;
                if let (Ok(()), Some(rails)) = (&result, &mut self.rails) {
                    match rail {
                        Rail::Grove5v => rails.grove_5v_out = Some(on),
                        Rail::GroveI2c => rails.grove_fun = Some(on),
                        Rail::Ext5v => rails.ext_5v_out = Some(on),
                    }
                }
                self.toast = match (result, rail) {
                    (Ok(()), Rail::Grove5v) => format!("Grove 5V {}", on_off(on)),
                    (Ok(()), Rail::GroveI2c) => format!("Grove on {}", grove_bus(on)),
                    (Ok(()), Rail::Ext5v) => format!("14P 5V {}", on_off(on)),
                    (Err(RailError::Busy(_)), _) => "Locked: Cap in use".into(),
                    (Err(RailError::Bus(fault)), _) => fault.to_string(),
                    (Err(RailError::Io(e)), _) => e,
                };
                out.push(Effect::ReadRails);
            }
            Msg::Saved { result } => {
                self.toast = match result {
                    Ok(path) => {
                        let name = path.rsplit('/').next().unwrap_or(&path);
                        format!("Saved {name}")
                    }
                    Err(msg) => cz_kit::system::save_error("Save", &msg, 40),
                };
            }
            Msg::TioResult { result } => {
                self.toast = result.unwrap_or_else(|why| why);
            }
        }
        self.uart_detail_nav.set_len(self.uart_detail_items().len());
    }

    fn i2c_lock_items(&self, reason: &PinLockReason) -> Vec<Kv> {
        let bus = self.current_bus_num();
        vec![
            Kv::new("State", "BUS LOCKED (probe blocked)").tone(Tone::Warn),
            Kv::new("Bus", format!("/dev/i2c-{bus}")).tone(Tone::Fg),
            Kv::new("Owner", fit_px(&reason.owner_text(), 218)).tone(Tone::Bad),
            Kv::new("Policy", "Protects active Cap / GNSS / RF").tone(Tone::Dim),
            Kv::new("Next", "Close the app that holds the Cap").tone(Tone::Ok),
        ]
    }

    fn uart_lock_items(&self, reason: Option<&PinLockReason>) -> Vec<Kv> {
        let mut items = Vec::new();
        if let Some(r) = reason {
            items.push(Kv::new("State", "PORT BUSY (safe skip)").tone(Tone::Warn));
            items.push(Kv::new("Owner", fit_px(&r.owner_text(), 218)).tone(Tone::Bad));
        } else {
            items.push(Kv::new("State", "No unlocked serial ports").tone(Tone::Warn));
        }
        for s in self.uart_disc.skipped.iter().take(4) {
            items.push(
                Kv::new(
                    fit_px(&s.name, 62),
                    fit_px(&format!("skipped: {}", s.reason.owner_text()), 218),
                )
                .tone(Tone::Dim),
            );
        }
        if items.len() < 7 {
            items.push(Kv::new("Next", "Attach USB UART or close Cap app").tone(Tone::Ok));
        }
        items
    }

    fn uart_main_items(&self) -> Vec<Kv> {
        let Some(port) = self.current_uart() else {
            return self.uart_lock_items(self.uart_blocked.as_ref());
        };
        if let Some(reason) = &self.uart_blocked {
            return self.uart_lock_items(Some(reason));
        }
        let state_text = if let Some(err) = &self.uart_error {
            (fit_px(err, 224), Tone::Bad)
        } else if let Some(baud) = self.uart_locked_baud {
            let sc = self
                .uart_locked_score
                .map(|s| format!(" ({s}%)"))
                .unwrap_or_default();
            (format!("LOCKED {baud} 8N1{sc}"), Tone::Ok)
        } else if let Some((baud, score)) = self.uart_best {
            let doing = if self.uart_scanning {
                "RX scan"
            } else {
                "Idle"
            };
            (format!("{doing}, best {baud} ({score}%)"), Tone::Warn)
        } else if self.uart_scanning {
            let b = self.uart_testing_baud.unwrap_or(uart::BAUDS[0]);
            (format!("RX scan @ {b} bps..."), Tone::Accent)
        } else if let Some(baud) = self.manual_baud() {
            (format!("Idle (manual {baud})"), Tone::Dim)
        } else {
            ("Idle".into(), Tone::Dim)
        };
        let hub_text = self
            .uart_hub_published
            .as_deref()
            .map(|s| fit_px(s, 224))
            .unwrap_or_else(|| "--".into());
        let rx_line = |idx: usize| -> (String, Tone) {
            let start = self.uart_preview.len().saturating_sub(3);
            match self.uart_preview.get(start + idx) {
                Some(line) => (fit_px(line, 232), Tone::Fg),
                None if self.uart_scanning => ("(listening...)".into(), Tone::Dim),
                None => ("--".into(), Tone::Dim),
            }
        };
        let (rx0, t0) = rx_line(0);
        let (rx1, t1) = rx_line(1);
        let (rx2, t2) = rx_line(2);
        let skipped_summary = if self.uart_disc.skipped.is_empty() {
            format!("{} B received", self.uart_rx_bytes)
        } else {
            format!(
                "{} skipped ({})",
                self.uart_disc.skipped.len(),
                self.uart_disc.skipped[0].name
            )
        };
        vec![
            Kv::new("Port", format!("{} ({})", port.path, port.kind_label)).tone(Tone::Accent),
            Kv::new("State", state_text.0).tone(state_text.1),
            Kv::new("Safety", "RX-ONLY (0 TX bytes written)").tone(Tone::Ok),
            Kv::new("Hub", hub_text).tone(Tone::Dim),
            Kv::new("RX 1", rx0).tone(t0),
            Kv::new("RX 2", rx1).tone(t1),
            Kv::new("RX 3", rx2).tone(t2),
            Kv::new("Info", fit_px(&skipped_summary, 224)).tone(Tone::Dim),
        ]
    }

    fn uart_detail_items(&self) -> Vec<Kv> {
        let mut items = Vec::new();
        let mode = match (self.manual_baud(), self.uart_locked_baud, self.uart_best) {
            (Some(baud), ..) => format!("Manual {baud} bps"),
            (None, Some(baud), _) => format!("Auto, found {baud} bps"),
            (None, None, Some((baud, score))) => format!("Auto, best {baud} bps ({score}%)"),
            _ => "Auto (9600 to 921600)".into(),
        };
        items.push(Kv::new("Baud", mode).tone(Tone::Accent));
        items.push(Kv::new("Bytes", format!("{} RX / 0 TX", self.uart_rx_bytes)).tone(Tone::Ok));
        for (idx, line) in self.uart_preview.iter().rev().take(6).rev().enumerate() {
            items.push(Kv::new(format!("L{}", idx + 1), fit_px(line, 232)));
        }
        for s in &self.uart_disc.skipped {
            items.push(
                Kv::new(
                    fit_px(&s.name, 62),
                    fit_px(&format!("busy: {}", s.reason.owner_text()), 220),
                )
                .tone(Tone::Warn),
            );
        }
        items
    }

    pub fn softkeys(&self) -> Vec<Softkey> {
        if self.help {
            let mut keys = vec![Softkey::close(true)];
            keys.resize_with(5, Softkey::none);
            return keys;
        }
        match self.view {
            View::I2c => {
                let ext_sel = self
                    .selected_responder()
                    .is_some_and(|r| r.class == ResponderClass::Ext);
                let k5_label = if !ext_sel && self.buses.len() > 1 && self.i2c_scan.is_none() {
                    "Bus"
                } else {
                    "ToHub"
                };
                let k5_enabled = ext_sel || (self.buses.len() > 1 && self.i2c_scan.is_none());
                vec![
                    Softkey::close(false),
                    Softkey::new(k5_label).enabled(k5_enabled),
                    Softkey::new("UART"),
                    Softkey::new("Save").enabled(self.i2c_scan.is_some() && !self.i2c_busy),
                    Softkey::probe("Scan", self.passive)
                        .enabled(!self.i2c_busy && self.i2c_lock.is_none()),
                ]
            }
            View::I2cDetail => {
                let ext_sel = self
                    .selected_responder()
                    .is_some_and(|r| r.class == ResponderClass::Ext);
                vec![
                    Softkey::close(true),
                    Softkey::new("Bus").enabled(self.buses.len() > 1),
                    Softkey::new("ToHub").enabled(ext_sel),
                    Softkey::new("Save").enabled(self.i2c_scan.is_some() && !self.i2c_busy),
                    Softkey::probe("Scan", self.passive)
                        .enabled(!self.i2c_busy && self.i2c_lock.is_none()),
                ]
            }
            View::Uart => {
                let has_port = self.current_uart().is_some();
                vec![
                    Softkey::close(false),
                    Softkey::new("Port").enabled(has_port),
                    Softkey::new("Rails"),
                    Softkey::new("Open tio").enabled(has_port),
                    self.scan_key(),
                ]
            }
            View::UartDetail => {
                let has_port = self.current_uart().is_some();
                vec![
                    Softkey::close(true),
                    Softkey::new("Baud"),
                    Softkey::new("ToHub").enabled(has_port),
                    Softkey::new("Save").enabled(has_port),
                    self.scan_key(),
                ]
            }
            View::Rails => {
                let rail = self.selected_rail();
                let label = match (rail, self.rail_on(rail) == Some(true)) {
                    (Rail::GroveI2c, true) => "To UART",
                    (Rail::GroveI2c, false) => "To I2C",
                    (_, true) => "Turn off",
                    (_, false) => "Turn on",
                };
                vec![
                    Softkey::close(false),
                    Softkey::new("Chip"),
                    Softkey::new("I2C"),
                    Softkey::none(),
                    Softkey::new(label).enabled(self.rail_blocked().is_none()),
                ]
            }
            View::Chip => {
                let mut keys = vec![Softkey::close(true)];
                keys.resize_with(5, Softkey::none);
                keys
            }
        }
    }

    fn scan_key(&self) -> Softkey {
        Softkey::new(if self.uart_scanning { "Stop" } else { "Scan" })
            .active(self.uart_scanning)
            .enabled(self.current_uart().is_some())
    }

    /// Where the Grove pins go and whether the port has power, for the bus that `want_i2c` names.
    fn grove_chip(&self, want_i2c: bool) -> Option<Chip> {
        if self.rail_fault.is_some() {
            return Some(Chip::new("[BUS FAULT]", Tone::Warn));
        }
        let i2c = self.rail_on(Rail::GroveI2c)?;
        let power = self.rail_on(Rail::Grove5v)?;
        let tone = match (i2c == want_i2c, power) {
            (false, _) => Tone::Warn,
            (true, false) => Tone::Dim,
            (true, true) => Tone::Ok,
        };
        let power = if power { "5V" } else { "off" };
        Some(Chip::new(
            format!("[Grove {} {power}]", grove_bus(i2c)),
            tone,
        ))
    }

    pub fn chips(&self) -> Vec<Chip> {
        let mut chips = Vec::new();
        match self.view {
            View::I2c | View::I2cDetail => {
                if let Some(reason) = &self.i2c_lock {
                    chips.push(Chip::new(reason.chip_label(), Tone::Warn));
                } else if self.passive {
                    chips.push(Chip::new("[PASSIVE]", Tone::Warn));
                }
                chips.extend(self.grove_chip(true));
            }
            View::Uart | View::UartDetail => {
                chips.push(Chip::new("[RX-ONLY]", Tone::Ok));
                if let Some(baud) = self.uart_locked_baud {
                    chips.push(Chip::new(format!("[{baud}]"), Tone::Accent));
                } else if let Some(reason) = self
                    .uart_blocked
                    .as_ref()
                    .or_else(|| self.uart_disc.skipped.first().map(|s| &s.reason))
                {
                    chips.push(Chip::new(reason.chip_label(), Tone::Warn));
                } else {
                    chips.extend(self.grove_chip(false));
                }
            }
            View::Rails => {
                if self.rail_holder.is_some() {
                    chips.push(Chip::new("[CAP LOCKED]", Tone::Warn));
                }
            }
            View::Chip => {}
        }
        chips
    }

    fn render_help(&self) -> Screen {
        let items = [
            Kv::new("What", "Find I2C devices, read UART logs"),
            Kv::new("Views", "Left/Right: I2C, UART, Rails"),
            Kv::new("I2C", "Enter opens the address map"),
            Kv::new("UART", "Only receives, never sends"),
            Kv::new("Rails", "Port power, Grove on I2C or UART"),
            Kv::new("Chip", "M5IOE1 power chip, from Rails or 0x4f"),
            Kv::new("Passive", "Locks the I2C scan"),
        ];
        Screen {
            title: "Help".into(),
            softkeys: self.softkeys(),
            body: Body::Detail(
                Detail::windowed("Probe Bench Help", &self.help_nav, &items).key_w(62),
            ),
            ..Default::default()
        }
    }

    fn rails_body(&self) -> Body {
        let header = match (&self.rail_holder, self.rail_fault) {
            (_, Some(fault)) => fault_text(KEYBOARD_BUS, fault),
            (Some(holder), _) => fit_px(&format!("In use by {holder}"), 300),
            _ => "Grove port and 14-pin header".into(),
        };
        Body::Table(
            Table::windowed(RAIL_COLS, &self.rail_nav, |i| {
                let rail = RAILS[i];
                let state = self.rail_on(rail);
                let on = state == Some(true);
                let (title, sub) = match rail {
                    Rail::Grove5v => ("Grove 5V", "Power on the Grove port"),
                    Rail::GroveI2c if state.is_none() => ("Grove pins", "I2C bus 1 or UART"),
                    Rail::GroveI2c if on => ("Grove pins", "I2C bus 1 on GPIO2/3"),
                    Rail::GroveI2c => ("Grove pins", "UART on GPIO14/15"),
                    Rail::Ext5v => ("14P 5V", "Power for the Cap and its UART"),
                };
                let badge = match (rail, state) {
                    _ if self.rail_busy == Some(rail) || self.rails.is_none() => "[...]",
                    (_, None) if self.rail_fault.is_some() => "[?]",
                    (_, None) => "[N/A]",
                    (Rail::GroveI2c, Some(true)) => "[I2C]",
                    (Rail::GroveI2c, Some(false)) => "[UART]",
                    (_, Some(true)) => "[ON]",
                    (_, Some(false)) => "[OFF]",
                };
                let tone = if on { Tone::Ok } else { Tone::Dim };
                Row::new([title]).sub(sub).badge(badge, tone)
            })
            .header(header)
            .badge(268, 44),
        )
    }

    pub fn render(&self) -> Screen {
        if self.help {
            return self.render_help();
        }
        let bus_num = self.current_bus_num();
        let (title, busy, body) = match self.view {
            View::I2c => {
                let body = if let Some(reason) = &self.i2c_lock {
                    let items = self.i2c_lock_items(reason);
                    let mut nav = ListNav::detail();
                    nav.set_len(items.len());
                    Body::Detail(
                        Detail::windowed(
                            format!("BUS LOCKED: /dev/i2c-{bus_num} in use"),
                            &nav,
                            &items,
                        )
                        .key_w(58),
                    )
                } else {
                    let empty = if let Some(err) = &self.i2c_error {
                        err.clone()
                    } else if self.i2c_busy {
                        format!("Scanning /dev/i2c-{bus_num}...")
                    } else if self.passive {
                        "Passive locks the scan".into()
                    } else {
                        "Not scanned yet".into()
                    };
                    let header = match &self.i2c_scan {
                        Some(s) => format!(
                            "i2c-{}  {} EXT / {} SYS  Enter: {}",
                            s.bus,
                            s.ext_count(),
                            s.sys_count(),
                            if self.power_chip_selected() {
                                "status"
                            } else {
                                "matrix"
                            }
                        ),
                        None => {
                            let adapter = self
                                .current_bus()
                                .map(|b| b.adapter.as_str())
                                .unwrap_or("i2c");
                            format!("/dev/i2c-{bus_num}  {adapter}")
                        }
                    };
                    let rows = self
                        .i2c_scan
                        .as_ref()
                        .map(|s| s.responders.as_slice())
                        .unwrap_or(&[]);
                    Body::Table(
                        Table::windowed(I2C_COLS, &self.i2c_nav, |i| {
                            let r = &rows[i];
                            Row::new([
                                r.addr_hex(),
                                r.class.tag().to_string(),
                                r.mode_label().to_string(),
                                fit_px(&r.hint, 178),
                            ])
                            .tone(r.class.tone())
                        })
                        .compact(true)
                        .header(header)
                        .empty(empty),
                    )
                };
                ("I2C Matrix".into(), self.i2c_busy, body)
            }
            View::I2cDetail => {
                let mut items = Vec::with_capacity(9);
                let summary = match self.selected_responder() {
                    Some(r) => format!(
                        "{} {} {} ({})",
                        r.addr_hex(),
                        r.class.tag(),
                        r.hint,
                        r.hub_value()
                    ),
                    None => format!("/dev/i2c-{bus_num} 0x03..0x77"),
                };
                items.push(Kv::new("Sel", fit_px(&summary, 278)).tone(Tone::Accent));
                if let Some(scan) = &self.i2c_scan {
                    for (k, v, tone) in scan.matrix_rows() {
                        items.push(Kv::new(k, v).tone(tone));
                    }
                } else if let Some(err) = &self.i2c_error {
                    items.push(Kv::new("Err", err.clone()).tone(Tone::Warn));
                }
                let mut nav = self.i2c_detail_nav;
                nav.set_len(items.len());
                (
                    format!("i2c-{bus_num} Map"),
                    self.i2c_busy,
                    Body::Detail(
                        Detail::windowed(
                            format!("i2c-{bus_num} matrix (0x03..0x77)  UU=sys  ..=n/a"),
                            &nav,
                            &items,
                        )
                        .key_w(28),
                    ),
                )
            }
            View::Uart => {
                let items = self.uart_main_items();
                let mut nav = self.uart_main_nav;
                nav.set_len(items.len());
                let heading = match self.current_uart() {
                    Some(p) if self.uart_blocked.is_none() => {
                        format!("{}  RX-ONLY 8N1  Enter: detail", p.path)
                    }
                    _ => "UART LOCKED: active pin owner".into(),
                };
                (
                    "UART RX".into(),
                    self.uart_scanning && self.uart_locked_baud.is_none(),
                    Body::Detail(Detail::windowed(heading, &nav, &items).key_w(62)),
                )
            }
            View::UartDetail => {
                let items = self.uart_detail_items();
                let mut nav = self.uart_detail_nav;
                nav.set_len(items.len());
                (
                    "UART Detail".into(),
                    self.uart_scanning && self.uart_locked_baud.is_none(),
                    Body::Detail(
                        Detail::windowed("Serial log, baud override & locks", &nav, &items)
                            .key_w(62),
                    ),
                )
            }
            View::Rails => ("Rails".into(), false, self.rails_body()),
            View::Chip => {
                let (heading, tone) = ioe::heading(self.chip.as_ref(), self.rail_fault);
                (
                    "Power Chip".into(),
                    false,
                    Body::Detail(
                        Detail::windowed(heading, &self.chip_nav, &self.chip_items())
                            .heading_tone(tone)
                            .key_w(62),
                    ),
                )
            }
        };

        Screen {
            title,
            chips: self.chips(),
            softkeys: self.softkeys(),
            busy,
            progress: String::new(),
            toast: self.toast.clone(),
            search_view: false,
            body,
            popup: None,
            keep_awake: false,
        }
    }
}

fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

fn grove_bus(i2c: bool) -> &'static str {
    if i2c {
        "I2C"
    } else {
        "UART"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arb::I2cBusInfo;
    use crate::i2c::parse_i2cdetect;

    fn sample_model(passive: bool, locked: Option<PinLockReason>) -> Model {
        Model::new(
            vec![I2cBusInfo {
                bus: 1,
                adapter: "bcm2835".into(),
                present: true,
            }],
            locked,
            UartDiscovery {
                usable: vec![UartPortInfo {
                    path: "/dev/ttyUSB0".into(),
                    name: "ttyUSB0".into(),
                    kind_label: "USB UART".into(),
                }],
                skipped: Vec::new(),
            },
            passive,
            1_797_929_100,
        )
    }

    #[test]
    fn opens_idle_and_locks_in_passive_or_for_a_cap() {
        let mut m = sample_model(true, None);
        let s = m.render();
        assert_eq!(s.softkeys[0].label, "Close");
        assert!(s.softkeys[4].locked, "Scan must lock under Passive");
        let mut out = Vec::new();
        m.key(DeckKey::Soft(4), &mut out);
        assert!(out.is_empty());

        let m_locked = sample_model(
            false,
            Some(PinLockReason::CzCap("cz-loramon (pid 99)".into())),
        );
        let sl = m_locked.render();
        assert!(sl.text().contains("BUS LOCKED"), "{}", sl.text());
        assert!(sl.text().contains("cz-loramon (pid 99)"), "{}", sl.text());
        assert!(!sl.softkeys[4].enabled);
    }

    #[test]
    fn i2c_scan_publish_save_and_uart_handoff_closes_fd_first() {
        let mut m = sample_model(false, None);
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/probe/i2cdetect_1.txt"
        ))
        .unwrap();
        let scan = parse_i2cdetect(1, &raw).unwrap();
        let mut out = Vec::new();
        m.apply(
            Msg::I2cFinished {
                bus: 1,
                result: Ok(scan),
            },
            &mut out,
        );
        out.clear();
        m.key(DeckKey::Soft(1), &mut out);
        assert!(
            matches!(&out[0], Effect::Publish(t) if t.value == "i2c-1:0x3c" && t.kind == Kind::Serial)
        );

        out.clear();
        m.key(DeckKey::Soft(3), &mut out);
        assert!(matches!(&out[0], Effect::SaveReport { prefix, .. } if prefix == "i2c_bus1"));

        out.clear();
        m.key(DeckKey::Soft(2), &mut out);
        assert_eq!(m.view, View::Uart);
        assert!(out.contains(&Effect::StopI2cScan));

        out.clear();
        m.key(DeckKey::Soft(4), &mut out);
        assert!(
            matches!(&out[0], Effect::StartUart { dev, fixed_baud: None } if dev == "/dev/ttyUSB0")
        );

        out.clear();
        m.apply(
            Msg::Uart(UartEvent::Locked {
                dev: "/dev/ttyUSB0".into(),
                baud: 115_200,
                score: 96,
                preview: vec!["U-Boot 2025.01".into()],
                rx_bytes: 64,
            }),
            &mut out,
        );
        assert!(
            matches!(&out[0], Effect::Publish(t) if t.value == "/dev/ttyUSB0@115200" && t.kind == Kind::Serial)
        );

        out.clear();
        m.key(DeckKey::Soft(3), &mut out);
        assert_eq!(
            out,
            vec![
                Effect::StopUart,
                Effect::LaunchTio {
                    dev: "/dev/ttyUSB0".into(),
                    baud: 115_200
                }
            ]
        );
    }

    fn locked(baud: u32) -> Msg {
        Msg::Uart(UartEvent::Locked {
            dev: "/dev/ttyUSB0".into(),
            baud,
            score: 96,
            preview: vec!["U-Boot 2025.01".into()],
            rx_bytes: 64,
        })
    }

    fn press(m: &mut Model, k: DeckKey) -> Vec<Effect> {
        let mut out = Vec::new();
        m.key(k, &mut out);
        out
    }

    /// The effects of `ToHub`, `Save` and `Open tio`: all of them name a speed.
    fn speeds(m: &mut Model) -> [u32; 3] {
        m.view = View::UartDetail;
        let hub = match &press(m, DeckKey::Soft(2))[..] {
            [Effect::Publish(t)] => t.value.rsplit('@').next().unwrap().parse().unwrap(),
            out => panic!("{out:?}"),
        };
        let saved = match &press(m, DeckKey::Soft(3))[..] {
            [Effect::SaveReport { json, .. }] => {
                let v: serde_json::Value = serde_json::from_str(json).unwrap();
                v["baud"].as_u64().unwrap() as u32
            }
            out => panic!("{out:?}"),
        };
        m.view = View::Uart;
        let tio = match &press(m, DeckKey::Soft(3))[..] {
            [Effect::StopUart, Effect::LaunchTio { baud, .. }] => *baud,
            out => panic!("{out:?}"),
        };
        [hub, saved, tio]
    }

    #[test]
    fn a_speed_set_by_hand_wins_over_the_one_that_was_found() {
        let mut m = sample_model(false, None);
        m.view = View::Uart;
        press(&mut m, DeckKey::Soft(4));
        m.apply(locked(115_200), &mut Vec::new());
        assert_eq!(speeds(&mut m), [115_200; 3]);
        assert!(!m.uart_scanning);

        // Stopped. The next speeds are 115200 and 57600.
        m.view = View::UartDetail;
        press(&mut m, DeckKey::Soft(1));
        press(&mut m, DeckKey::Soft(1));
        assert_eq!(m.toast, "Baud 57600");
        assert_eq!((m.uart_locked_baud, m.uart_locked_score), (None, None));
        assert!(m.uart_preview.is_empty() && m.uart_hub_published.is_none());
        assert!(m.render().text().contains("Manual 57600 bps"));
        assert_eq!(speeds(&mut m), [57_600; 3]);
        assert!(!m.render().chips.iter().any(|c| c.text == "[115200]"));

        // While it listens, each change starts it again.
        press(&mut m, DeckKey::Soft(4));
        m.apply(locked(57_600), &mut Vec::new());
        m.view = View::UartDetail;
        let out = press(&mut m, DeckKey::Soft(1));
        assert!(
            matches!(
                &out[..],
                [
                    Effect::StopUart,
                    Effect::StartUart {
                        fixed_baud: Some(38_400),
                        ..
                    }
                ]
            ),
            "{out:?}"
        );
        assert_eq!((m.uart_locked_baud, m.toast.as_str()), (None, "Baud 38400"));
        assert_eq!(speeds(&mut m), [38_400; 3]);

        // Past the last speed it finds one by itself again.
        m.view = View::UartDetail;
        for _ in 0..uart::BAUDS.len() - 2 {
            press(&mut m, DeckKey::Soft(1));
        }
        assert_eq!(
            (m.uart_manual_baud_idx, m.toast.as_str()),
            (None, "Baud Auto")
        );
        assert_eq!(m.effective_uart_baud(), 115_200);
    }

    #[test]
    fn the_best_speed_so_far_is_a_hint() {
        let mut m = sample_model(false, None);
        m.view = View::Uart;
        press(&mut m, DeckKey::Soft(4));
        let testing = |baud, best| {
            Msg::Uart(UartEvent::TestingBaud {
                dev: "/dev/ttyUSB0".into(),
                baud,
                best,
                rx_bytes: 40,
            })
        };
        m.apply(testing(9_600, None), &mut Vec::new());
        assert!(m.render().text().contains("RX scan @ 9600 bps"));
        m.apply(testing(9_600, Some((57_600, 72))), &mut Vec::new());
        let s = m.render();
        assert!(
            s.text().contains("RX scan, best 57600 (72%)"),
            "{}",
            s.text()
        );
        assert!(s.busy, "it goes on");
        assert_eq!(speeds(&mut m), [57_600; 3]);
        assert!(m.render().text().contains("Idle, best 57600 (72%)"));
    }

    #[test]
    fn the_detail_starts_and_stops_and_never_opens_a_terminal() {
        let mut m = sample_model(false, None);
        m.view = View::UartDetail;
        assert_eq!(m.softkeys()[4].label, "Scan");
        let out = press(&mut m, DeckKey::Soft(4));
        assert!(matches!(&out[..], [Effect::StartUart { .. }]), "{out:?}");
        m.apply(locked(115_200), &mut Vec::new());
        assert_eq!(m.softkeys()[4].label, "Stop");
        assert_eq!(press(&mut m, DeckKey::Soft(4)), [Effect::StopUart]);
        assert_eq!(m.view, View::UartDetail);
        assert!(
            m.render().text().contains("U-Boot 2025.01"),
            "the text stays"
        );
        assert!(m.softkeys().iter().all(|k| k.label != "Open tio"));
    }

    #[test]
    fn a_soft_key_does_only_what_it_says() {
        let mut m = sample_model(false, None);
        m.buses.push(I2cBusInfo {
            bus: 2,
            adapter: "other".into(),
            present: true,
        });
        let raw = include_str!("../tests/fixtures/probe/i2cdetect_1.txt");
        let scan = parse_i2cdetect(1, raw).unwrap();
        let sys = scan
            .responders
            .iter()
            .position(|r| r.class != ResponderClass::Ext)
            .unwrap();
        m.apply(
            Msg::I2cFinished {
                bus: 1,
                result: Ok(scan),
            },
            &mut Vec::new(),
        );
        m.i2c_nav.select(sys);
        assert!(!m.softkeys()[1].usable());
        assert!(press(&mut m, DeckKey::Soft(1)).is_empty());
        assert_eq!(
            (m.current_bus_num(), m.toast.as_str()),
            (1, "[SYS] onboard addr")
        );
        assert!(m.i2c_scan.is_some());

        // On the map, the key says Bus. Its map goes with the old bus.
        press(&mut m, DeckKey::Enter);
        assert_eq!(
            (m.view, m.softkeys()[1].label.as_str()),
            (View::I2cDetail, "Bus")
        );
        press(&mut m, DeckKey::Soft(1));
        assert_eq!((m.view, m.current_bus_num()), (View::I2c, 2));
        assert!(m.i2c_scan.is_none());

        for (slot, why) in [(3, "Scan I2C first"), (4, "Passive: scan locked")] {
            m.passive = true;
            assert!(press(&mut m, DeckKey::Soft(slot)).is_empty());
            assert_eq!(m.toast, why);
        }
        m.view = View::Uart;
        m.uart_disc.usable.clear();
        for slot in [1, 3, 4] {
            assert!(press(&mut m, DeckKey::Soft(slot)).is_empty());
            assert_eq!(m.toast, "No free UART");
        }
    }

    #[test]
    fn only_a_scan_on_the_shared_pins_ends_for_i2c() {
        for (name, stops) in [("ttyUSB0", false), ("ttyACM0", false), ("ttyS0", true)] {
            let mut m = sample_model(false, None);
            m.uart_disc.usable[0].name = name.into();
            m.uart_disc.usable[0].path = format!("/dev/{name}");
            m.view = View::Uart;
            press(&mut m, DeckKey::Soft(4));
            let out = press(&mut m, DeckKey::Left);
            assert_eq!(m.view, View::I2c);
            assert_eq!(out.contains(&Effect::StopUart), stops, "{name}");
            assert_eq!(m.uart_scanning, !stops, "{name}");
            // The rails can take the power of either.
            let out = press(&mut m, DeckKey::Left);
            assert!(
                out.contains(&Effect::StopUart) && !m.uart_scanning,
                "{name}"
            );
        }
    }

    #[test]
    fn a_port_that_is_gone_leaves_nothing_to_the_next_one() {
        let mut m = sample_model(false, None);
        m.view = View::Uart;
        press(&mut m, DeckKey::Soft(4));
        m.apply(locked(57_600), &mut Vec::new());
        let mut out = Vec::new();
        let uart = UartDiscovery {
            usable: vec![UartPortInfo {
                path: "/dev/ttyACM0".into(),
                name: "ttyACM0".into(),
                kind_label: "USB CDC".into(),
            }],
            skipped: Vec::new(),
        };
        m.apply(
            Msg::ArbRefreshed {
                buses: m.buses.clone(),
                i2c_lock: None,
                uart,
                passive: false,
                now_unix: 0,
            },
            &mut out,
        );
        assert_eq!(out, [Effect::StopUart]);
        assert_eq!((m.uart_locked_baud, m.uart_scanning), (None, false));
        assert_eq!(m.effective_uart_baud(), 115_200);
    }

    #[test]
    fn rails_toggle_only_when_the_cap_is_free() {
        let mut m = sample_model(false, None);
        let mut out = Vec::new();
        let rails = RailStatus {
            ext_5v_out: Some(true),
            ext_usb_gpio_fun: Some(false),
            grove_5v_out: Some(false),
            grove_fun: Some(false),
        };
        m.view = View::Rails;
        m.key(DeckKey::Soft(4), &mut out);
        assert!(
            out.is_empty() && m.render().text().contains("[...]"),
            "nothing is read yet"
        );
        m.view = View::I2c;
        m.apply(
            Msg::Rails {
                rails,
                fault: None,
                chip: None,
            },
            &mut out,
        );
        // The Grove pins are on the UART, so an I2C scan would not reach the port.
        assert!(m
            .render()
            .chips
            .iter()
            .any(|c| c.text == "[Grove UART off]" && c.tone == Tone::Warn));

        m.key(DeckKey::Left, &mut out);
        assert_eq!(m.view, View::Rails);
        assert!(out.contains(&Effect::StopI2cScan) && out.contains(&Effect::StopUart));
        out.clear();
        m.key(DeckKey::Soft(4), &mut out);
        m.key(DeckKey::Soft(4), &mut out);
        assert_eq!(out.len(), 1, "one switch at a time");
        let mut done = Vec::new();
        m.apply(
            Msg::RailSet {
                rail: Rail::Grove5v,
                on: true,
                result: Ok(()),
            },
            &mut done,
        );
        assert_eq!(
            (done, m.rail_on(Rail::Grove5v)),
            (vec![Effect::ReadRails], Some(true))
        );
        m.key(DeckKey::Down, &mut out);
        assert_eq!(m.softkeys()[4].label, "To I2C");
        m.key(DeckKey::Enter, &mut out);
        m.apply(
            Msg::RailSet {
                rail: Rail::GroveI2c,
                on: true,
                result: Ok(()),
            },
            &mut Vec::new(),
        );
        assert_eq!(
            out,
            vec![
                Effect::SetRail {
                    rail: Rail::Grove5v,
                    on: true
                },
                Effect::SetRail {
                    rail: Rail::GroveI2c,
                    on: true
                },
            ]
        );

        out.clear();
        m.key(DeckKey::Down, &mut out);
        m.key(DeckKey::Soft(4), &mut out);
        assert_eq!(
            out,
            vec![Effect::SetRail {
                rail: Rail::Ext5v,
                on: false
            }]
        );
        m.apply(
            Msg::RailSet {
                rail: Rail::Ext5v,
                on: false,
                result: Ok(()),
            },
            &mut Vec::new(),
        );

        out.clear();
        m.rail_holder = Some("cz-loramon (pid 99)".into());
        m.key(DeckKey::Soft(4), &mut out);
        assert!(out.is_empty());
        assert!(m.render().text().contains("cz-loramon (pid 99)"));
    }

    #[test]
    fn a_blocked_bus_is_named_and_the_grove_switch_still_works() {
        let mut m = sample_model(false, None);
        let mut out = Vec::new();
        let raw = include_str!("../tests/fixtures/probe/i2cdetect_1.txt");
        m.apply(
            Msg::I2cFinished {
                bus: 1,
                result: parse_i2cdetect(1, raw),
            },
            &mut out,
        );
        let error = fault_text(1, BusFault::SclStuckOrTimeout);
        assert_eq!(fit_px(&error, 300), error, "the whole text fits");
        m.apply(
            Msg::I2cFinished {
                bus: 1,
                result: Err(error.clone()),
            },
            &mut out,
        );
        let text = m.render().text();
        assert!(text.contains(&error) && !text.contains("0x3c"), "{text}");

        let rails = RailStatus {
            grove_fun: Some(false),
            ..RailStatus::default()
        };
        let fault = Some(BusFault::SclStuckOrTimeout);
        m.apply(
            Msg::Rails {
                rails,
                fault,
                chip: None,
            },
            &mut out,
        );
        assert!(m.chips().iter().any(|c| c.text == "[BUS FAULT]"));
        m.switch_to_rails(&mut out);
        let text = m.render().text();
        assert!(text.contains("SCL stuck") && text.contains("[?]"), "{text}");
        out.clear();
        m.key(DeckKey::Enter, &mut out);
        assert_eq!((out.len(), m.toast.as_str()), (0, "i2c-1 is blocked"));
        m.key(DeckKey::Down, &mut out);
        m.key(DeckKey::Enter, &mut out);
        assert_eq!(
            out,
            vec![Effect::SetRail {
                rail: Rail::GroveI2c,
                on: true
            }]
        );
    }

    #[test]
    fn the_power_chip_opens_from_its_address_and_from_the_rails() {
        let mut m = sample_model(true, None);
        let mut out = Vec::new();
        let raw = include_str!("../tests/fixtures/probe/i2cdetect_1.txt");
        m.apply(
            Msg::I2cFinished {
                bus: 1,
                result: parse_i2cdetect(1, raw),
            },
            &mut out,
        );
        while m.selected_responder().unwrap().addr != ioe::ADDR {
            assert!(m.render().text().contains("Enter: matrix"));
            m.key(DeckKey::Down, &mut out);
        }
        assert!(m.render().text().contains("Enter: status"));
        out.clear();
        m.key(DeckKey::Enter, &mut out);
        assert_eq!((m.view, &out), (View::Chip, &vec![Effect::ReadRails]));
        assert!(m.render().text().contains("Reading the power chip"));

        // An answer from before the view opened has no chip in it.
        let rails = RailStatus::default();
        let answer = |chip, fault| Msg::Rails { rails, fault, chip };
        out.clear();
        m.apply(answer(None, None), &mut out);
        assert_eq!(out, vec![Effect::ReadRails]);
        out.clear();
        let chip = ioe::Status {
            source: ioe::Source::Live,
            bound: true,
            snapshot: ioe::Snapshot::parse("hw_version=0x06\npwr_off_delay_ms=8000\n"),
        };
        m.apply(answer(Some(chip), None), &mut out);
        let text = m.render().text();
        assert!(
            out.is_empty() && text.contains("V0.6 (retail)") && text.contains("8000 ms"),
            "{text}"
        );
        // Old values must not stay on the screen when the bus stops.
        m.apply(answer(None, Some(BusFault::SdaStuckLow)), &mut out);
        let text = m.render().text();
        assert!(
            out.is_empty() && text.contains("i2c-1 is blocked") && !text.contains("8000"),
            "{text}"
        );

        m.key(DeckKey::Esc, &mut out);
        assert_eq!(m.view, View::I2c);
        m.key(DeckKey::Left, &mut out);
        m.key(DeckKey::Soft(1), &mut out);
        assert_eq!(m.view, View::Chip);
        m.key(DeckKey::Soft(0), &mut out);
        assert_eq!(m.view, View::Rails);
        // The same address on another bus is not this chip.
        m.buses[0].bus = 3;
        m.view = View::I2c;
        assert!(!m.power_chip_selected());
    }

    #[test]
    fn help_opens_over_any_view_and_goes_back_to_it() {
        let mut m = sample_model(false, None);
        let mut out = Vec::new();
        m.key(DeckKey::Soft(2), &mut out);
        out.clear();
        m.key(DeckKey::Help, &mut out);
        let s = m.render();
        assert_eq!(
            (s.title.as_str(), s.softkeys[0].label.as_str()),
            ("Help", "Back")
        );
        assert!(s.softkeys[1..].iter().all(|k| k.label.is_empty()));
        m.key(DeckKey::Soft(0), &mut out);
        assert!(!m.help && m.view == View::Uart && out.is_empty());
    }
}
