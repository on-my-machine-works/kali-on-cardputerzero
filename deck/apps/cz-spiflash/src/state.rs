//! Pure Slint-free state machine and view-model builders for `cz-spiflash`.

use std::path::PathBuf;

use cz_kit::geometry::{cols, fit, fit_px, human_bytes};
use cz_kit::keys::DeckKey;
use cz_kit::nav::ListNav;
use cz_kit::screen::{Body, Detail, Screen, Table};
use cz_kit::{Chip, Kv, Row, Softkey, Tone};
use serde::Serialize;

use crate::parse_binwalk::PartitionEntry;
use crate::parse_flashrom::{ChipInfo, ProbeResult};
use crate::verify::DualReadReport;

/// Temporary directory for dual-read dumps (registered with `cz_runner::register_temp`).
pub const TEMP_DIR: &str = "/tmp/cz-spiflash";

/// Guided 4-step workflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Step {
    Bus = 0,
    Probe = 1,
    DualRead = 2,
    Map = 3,
}

impl Step {
    pub fn title(self) -> &'static str {
        match self {
            Step::Bus => "1/4 Bus Picker",
            Step::Probe => "2/4 Probe Chip",
            Step::DualRead => "3/4 Dual-Read",
            Step::Map => "4/4 Partitions",
        }
    }
}

/// Supported SPI bus speeds for `linux_spi`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum SpiSpeed {
    Khz500,
    Mhz1,
    Mhz2,
    Mhz4,
    Mhz8,
}

impl SpiSpeed {
    pub fn khz(self) -> u32 {
        match self {
            SpiSpeed::Khz500 => 500,
            SpiSpeed::Mhz1 => 1000,
            SpiSpeed::Mhz2 => 2000,
            SpiSpeed::Mhz4 => 4000,
            SpiSpeed::Mhz8 => 8000,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SpiSpeed::Khz500 => "500 kHz",
            SpiSpeed::Mhz1 => "1 MHz",
            SpiSpeed::Mhz2 => "2 MHz",
            SpiSpeed::Mhz4 => "4 MHz",
            SpiSpeed::Mhz8 => "8 MHz",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            SpiSpeed::Khz500 => "500k",
            SpiSpeed::Mhz1 => "1MHz",
            SpiSpeed::Mhz2 => "2MHz",
            SpiSpeed::Mhz4 => "4MHz",
            SpiSpeed::Mhz8 => "8MHz",
        }
    }

    pub fn next(self) -> Self {
        match self {
            SpiSpeed::Khz500 => SpiSpeed::Mhz1,
            SpiSpeed::Mhz1 => SpiSpeed::Mhz2,
            SpiSpeed::Mhz2 => SpiSpeed::Mhz4,
            SpiSpeed::Mhz4 => SpiSpeed::Mhz8,
            SpiSpeed::Mhz8 => SpiSpeed::Khz500,
        }
    }
}

/// Read-only programmer presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ProgrammerPreset {
    ExtSpi,
    Ch341a,
    Serprog,
    Dummy,
}

impl ProgrammerPreset {
    pub const ALL: &'static [ProgrammerPreset] = &[
        ProgrammerPreset::ExtSpi,
        ProgrammerPreset::Ch341a,
        ProgrammerPreset::Serprog,
        ProgrammerPreset::Dummy,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ProgrammerPreset::ExtSpi => "14-pin EXT SPI",
            ProgrammerPreset::Ch341a => "USB-A CH341A",
            ProgrammerPreset::Serprog => "USB Serprog",
            ProgrammerPreset::Dummy => "Dummy Self-Test",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            ProgrammerPreset::ExtSpi => "EXT",
            ProgrammerPreset::Ch341a => "USB",
            ProgrammerPreset::Serprog => "TTY",
            ProgrammerPreset::Dummy => "SIM",
        }
    }

    /// Exact `-p <arg>` string passed to `flashrom`.
    pub fn flashrom_arg(self, speed: SpiSpeed) -> String {
        match self {
            ProgrammerPreset::ExtSpi => {
                format!(
                    "linux_spi:dev={},spispeed={}",
                    crate::header::DEVICE,
                    speed.khz()
                )
            }
            ProgrammerPreset::Ch341a => "ch341a_spi".into(),
            ProgrammerPreset::Serprog => "serprog:dev=/dev/ttyACM0:115200".into(),
            ProgrammerPreset::Dummy => "dummy:emulate=W25Q128FV".into(),
        }
    }

    /// Compact strip label (`<= 17` chars).
    pub fn strip_label(self, speed: SpiSpeed) -> String {
        match self {
            ProgrammerPreset::ExtSpi => format!("[EXT SPI {}]", speed.short()),
            ProgrammerPreset::Ch341a => "[USB CH341A]".into(),
            ProgrammerPreset::Serprog => "[USB SERPROG]".into(),
            ProgrammerPreset::Dummy => "[DUMMY W25Q128]".into(),
        }
    }
}

/// Side effect requested by the state machine for the UI/runner layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Quit,
    RunProbe,
    RunDualRead,
    RunBinwalk,
    Stop,
}

/// Which Slint body widget is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum BodyMode {
    /// Step 1 & Step 4: DeckTabs + DeckBanner + DeckTable (4 visible rows).
    StepTable = 0,
    /// Step 2 & Step 3: DeckTabs + DeckBanner + DeckDetail (8 visible lines).
    StepDetail = 1,
    /// Drilldown full-screen DeckDetail (10 visible lines).
    FullDetail = 2,
}

/// Saved capture metadata JSON.
#[derive(Serialize)]
struct CaptureReport<'a> {
    app: &'static str,
    timestamp_utc: String,
    programmer: String,
    spi_speed_khz: u32,
    chip: Option<&'a ChipInfo>,
    sha256: &'a str,
    size_bytes: u64,
    verified: bool,
    partitions: &'a [PartitionEntry],
}

/// Application state (owned by `Rc<RefCell<State>>` on the UI thread).
pub struct State {
    pub step: Step,
    pub programmer: ProgrammerPreset,
    pub speed: SpiSpeed,

    pub busy: bool,
    pub progress: String,
    pub toast: String,

    pub probe: Option<ProbeResult>,
    pub dual_read: Option<DualReadReport>,
    pub dual_read_error: Option<String>,
    /// The chip that was on the clip when the dual-read started.
    read_chip: Option<ChipInfo>,
    pub partitions: Vec<PartitionEntry>,
    pub binwalk_error: Option<String>,
    pub last_saved: Option<PathBuf>,

    pub bus_nav: ListNav,
    pub probe_nav: ListNav,
    pub read_nav: ListNav,
    pub map_nav: ListNav,

    pub in_detail: bool,
    pub detail_heading: String,
    pub detail_items: Vec<Kv>,
    pub detail_nav: ListNav,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

const MAPPING: &str = "binwalk";

impl State {
    pub const BUS_COLUMNS: &'static [(&'static str, u32, u32, bool)] = &[
        ("Bus", 6, 30, false),
        ("Programmer", 40, 198, false),
        ("Speed", 242, 66, true),
    ];

    pub const MAP_COLUMNS: &'static [(&'static str, u32, u32, bool)] = &[
        ("Offset", 6, 50, false),
        ("Size", 58, 42, true),
        ("Signature", 104, 152, false),
    ];

    pub fn new() -> Self {
        let mut bus_nav = ListNav::table();
        bus_nav.set_len(ProgrammerPreset::ALL.len());
        Self {
            step: Step::Bus,
            programmer: ProgrammerPreset::ExtSpi,
            speed: SpiSpeed::Mhz2,
            busy: false,
            progress: String::new(),
            toast: String::new(),
            probe: None,
            dual_read: None,
            dual_read_error: None,
            read_chip: None,
            partitions: Vec::new(),
            binwalk_error: None,
            last_saved: None,
            bus_nav,
            probe_nav: ListNav::detail(),
            read_nav: ListNav::detail(),
            map_nav: ListNav::table(),
            in_detail: false,
            detail_heading: String::new(),
            detail_items: Vec::new(),
            detail_nav: ListNav::detail(),
        }
    }

    /// Active `-p <arg>` string for `flashrom`.
    pub fn programmer_arg(&self) -> String {
        self.programmer.flashrom_arg(self.speed)
    }

    /// Step 4 is strictly gated until dual-read SHA-256 matches.
    pub fn step4_unlocked(&self) -> bool {
        self.dual_read.as_ref().is_some_and(|r| r.matched)
    }

    /// Whether `Save` is available (verified dump present on disk).
    pub fn can_save(&self) -> bool {
        self.dual_read
            .as_ref()
            .and_then(|r| r.verified_path())
            .is_some()
    }

    /// Detected chip info, if any.
    pub fn chip_info(&self) -> Option<&ChipInfo> {
        match &self.probe {
            Some(ProbeResult::Found(c)) => Some(c),
            _ => None,
        }
    }

    /// The chip that the dump is from. The clip can be on another one by now.
    fn dump_chip(&self) -> Option<&ChipInfo> {
        self.read_chip.as_ref().or(self.chip_info())
    }

    fn forget_map(&mut self) {
        self.partitions.clear();
        self.binwalk_error = None;
        self.map_nav.set_len(0);
    }

    fn forget_dump(&mut self) {
        self.dual_read = None;
        self.dual_read_error = None;
        self.read_chip = None;
        self.read_nav.set_len(0);
        self.forget_map();
    }

    fn begin(&mut self, progress: &str) {
        self.busy = true;
        self.progress = progress.into();
    }

    pub fn begin_probe(&mut self) {
        self.begin("probe");
        self.probe = None;
    }

    pub fn begin_dual_read(&mut self) {
        self.forget_dump();
        self.read_chip = self.chip_info().cloned();
        self.begin("read 1/2");
    }

    pub fn begin_scan(&mut self) {
        self.forget_map();
        self.begin(MAPPING);
    }

    pub fn apply_stop(&mut self) {
        self.busy = false;
        let scanning = std::mem::take(&mut self.progress) == MAPPING;
        if scanning {
            self.binwalk_error = Some("Scan stopped".into());
        }
        self.toast = "Stopped".into();
    }

    /// Apply probe result from Step 2.
    pub fn apply_probe(&mut self, result: ProbeResult) {
        self.busy = false;
        self.progress.clear();
        match &result {
            ProbeResult::Found(c) => {
                self.toast = format!("Found {}", c.name);
                if self.read_chip.as_ref().is_some_and(|read| read != c) {
                    self.forget_dump();
                }
            }
            ProbeResult::NotFound(_) => {
                self.toast = "No chip found".into();
            }
            ProbeResult::Error(_) => {
                self.toast = "Probe failed".into();
            }
        }
        self.probe = Some(result);
        self.probe_nav.set_len(self.probe_kvs().len());
    }

    /// Apply dual-read verification result from Step 3.
    pub fn apply_dual_read(&mut self, report: DualReadReport) {
        self.busy = false;
        self.progress.clear();
        self.dual_read_error = None;
        self.forget_map();
        if report.matched {
            self.toast = "SHA-256 MATCH".into();
        } else {
            self.toast = "MISMATCH: check clip".into();
            if self.step == Step::Map {
                self.step = Step::DualRead;
            }
        }
        self.dual_read = Some(report);
        self.read_nav.set_len(self.read_kvs().len());
    }

    /// Record a dual-read command/IO error.
    pub fn apply_dual_read_error(&mut self, err: String) {
        self.busy = false;
        self.progress.clear();
        self.forget_dump();
        self.dual_read_error = Some(err);
        self.toast = "Dual-read failed".into();
        self.read_nav.set_len(self.read_kvs().len());
    }

    /// Apply binwalk partition entries from Step 4.
    pub fn apply_partitions(&mut self, entries: Vec<PartitionEntry>, error: Option<String>) {
        self.busy = false;
        self.progress.clear();
        self.binwalk_error = error;
        let count = entries.len();
        self.partitions = entries;
        self.map_nav.set_len(count);
        if self.binwalk_error.is_none() {
            self.toast = format!("{count} signatures");
        } else {
            self.toast = "binwalk failed".into();
        }
    }

    /// Handle one normalised [`DeckKey`].
    pub fn on_key(&mut self, key: DeckKey) -> Action {
        // Clear stale toast on any navigation key.
        self.toast.clear();

        if self.in_detail {
            return self.on_detail_key(key);
        }

        match key {
            DeckKey::Esc | DeckKey::Soft(0) if self.step == Step::Bus => Action::Quit,
            DeckKey::Esc | DeckKey::Soft(0) | DeckKey::Back | DeckKey::Left => {
                self.step = match self.step {
                    Step::Bus | Step::Probe => Step::Bus,
                    Step::DualRead => Step::Probe,
                    Step::Map => Step::DualRead,
                };
                Action::None
            }
            k if self.step == Step::Bus && self.busy && self.bus_nav.clone().key(k) => {
                // What the tool finds belongs to the programmer that it runs on.
                self.toast = "Busy: Stop first".into();
                Action::None
            }
            k if self.active_nav_mut().key(k) => {
                if self.step == Step::Bus {
                    self.sync_selected_programmer();
                }
                Action::None
            }
            DeckKey::Right => self.try_advance_step(),
            DeckKey::Enter => self.on_enter(),
            DeckKey::Soft(1) => {
                match self.step {
                    Step::Bus | Step::Probe if self.has_speed() && !self.busy => {
                        self.speed = self.speed.next();
                        self.toast = format!("Speed: {}", self.speed.label());
                    }
                    Step::Bus | Step::Probe if self.busy => self.toast = "Busy: Stop first".into(),
                    Step::Bus | Step::Probe => self.toast = "Only EXT SPI has a speed".into(),
                    Step::DualRead | Step::Map => self.on_soft_save(),
                }
                Action::None
            }
            DeckKey::Soft(2) => self.on_soft_step(),
            DeckKey::Soft(3) => {
                self.open_detail();
                Action::None
            }
            DeckKey::Soft(4) => self.on_soft_run(),
            _ => Action::None,
        }
    }

    fn on_detail_key(&mut self, key: DeckKey) -> Action {
        match key {
            DeckKey::Esc | DeckKey::Back | DeckKey::Soft(0) => {
                self.in_detail = false;
                Action::None
            }
            k if self.detail_nav.key(k) => Action::None,
            DeckKey::Soft(4) => {
                self.on_soft_save();
                Action::None
            }
            _ => Action::None,
        }
    }

    /// flashrom sets the clock of the header only.
    fn has_speed(&self) -> bool {
        self.programmer == ProgrammerPreset::ExtSpi
    }

    fn sync_selected_programmer(&mut self) {
        let Some(&p) = ProgrammerPreset::ALL.get(self.bus_nav.sel) else {
            return;
        };
        if p != self.programmer {
            self.programmer = p;
            // Another programmer has another chip on it.
            self.probe = None;
            self.probe_nav.set_len(0);
            self.forget_dump();
        }
    }

    fn active_nav_mut(&mut self) -> &mut ListNav {
        match self.step {
            Step::Bus => &mut self.bus_nav,
            Step::Probe => &mut self.probe_nav,
            Step::DualRead => &mut self.read_nav,
            Step::Map => &mut self.map_nav,
        }
    }

    fn on_soft_step(&mut self) -> Action {
        match self.step {
            Step::Map => {
                self.step = Step::Bus;
                Action::None
            }
            _ => self.try_advance_step(),
        }
    }

    fn try_advance_step(&mut self) -> Action {
        match self.step {
            Step::Bus => {
                self.sync_selected_programmer();
                self.step = Step::Probe;
                Action::None
            }
            Step::Probe => {
                self.step = Step::DualRead;
                Action::None
            }
            Step::DualRead => {
                if self.step4_unlocked() {
                    self.step = Step::Map;
                    if self.partitions.is_empty() && !self.busy {
                        Action::RunBinwalk
                    } else {
                        Action::None
                    }
                } else {
                    self.toast = self.step4_lock_message().into();
                    Action::None
                }
            }
            Step::Map => Action::None,
        }
    }

    fn step4_lock_message(&self) -> &'static str {
        match &self.dual_read {
            Some(r) if !r.matched => "MISMATCH: check clip",
            _ => "Verify SHA-256 first",
        }
    }

    fn on_enter(&mut self) -> Action {
        match self.step {
            Step::Bus => {
                self.sync_selected_programmer();
                self.step = Step::Probe;
                Action::None
            }
            Step::Probe => {
                if self.chip_info().is_some() {
                    self.step = Step::DualRead;
                    Action::None
                } else if !self.busy {
                    Action::RunProbe
                } else {
                    Action::None
                }
            }
            Step::DualRead => {
                if self.step4_unlocked() {
                    self.step = Step::Map;
                    if self.partitions.is_empty() && !self.busy {
                        Action::RunBinwalk
                    } else {
                        Action::None
                    }
                } else if self.dual_read.as_ref().is_some_and(|r| !r.matched) {
                    self.toast = "MISMATCH: check clip".into();
                    Action::None
                } else if !self.busy {
                    Action::RunDualRead
                } else {
                    Action::None
                }
            }
            Step::Map => {
                self.open_detail();
                Action::None
            }
        }
    }

    fn on_soft_run(&mut self) -> Action {
        if self.busy {
            return Action::Stop;
        }
        match self.step {
            Step::Bus => {
                self.sync_selected_programmer();
                self.step = Step::Probe;
                Action::RunProbe
            }
            Step::Probe => Action::RunProbe,
            Step::DualRead => Action::RunDualRead,
            Step::Map => {
                if self.step4_unlocked() {
                    Action::RunBinwalk
                } else {
                    self.toast = self.step4_lock_message().into();
                    Action::None
                }
            }
        }
    }

    fn on_soft_save(&mut self) {
        if !self.can_save() {
            self.toast = "Verify dump first".into();
            return;
        }
        match self.save_capture() {
            Ok(dir) => {
                let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("saved");
                self.toast = format!("Saved {name}");
                self.last_saved = Some(dir);
            }
            Err(e) => {
                self.toast = cz_kit::system::save_error("Not saved", &e.to_string(), 40);
            }
        }
    }

    /// Save verified firmware dump + partition map JSON to
    /// `~/captures/firmware/spi-<chip>-<stamp>/`.
    pub fn save_capture(&self) -> std::io::Result<PathBuf> {
        let report = self.dual_read.as_ref().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "no verified dump")
        })?;
        let src_bin = report.verified_path().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "dump SHA-256 mismatch")
        })?;

        let base = cz_kit::system::captures_dir("firmware")?;
        let chip_slug = self
            .dump_chip()
            .map(ChipInfo::slug)
            .unwrap_or_else(|| "unknown".into());
        let stamp = cz_kit::system::stamp_now();
        let out_dir = base.join(format!("spi-{chip_slug}-{stamp}"));
        std::fs::create_dir_all(&out_dir)?;

        let bin_dst = out_dir.join("firmware.bin");
        std::fs::copy(src_bin, &bin_dst)?;

        let unix_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let payload = CaptureReport {
            app: crate::APP,
            timestamp_utc: cz_kit::system::rfc3339(unix_now),
            programmer: self.programmer_arg(),
            spi_speed_khz: self.speed.khz(),
            chip: self.dump_chip(),
            sha256: &report.read1_sha256,
            size_bytes: report.read1_bytes,
            verified: report.matched,
            partitions: &self.partitions,
        };
        let json = serde_json::to_string_pretty(&payload).map_err(std::io::Error::other)?;
        std::fs::write(out_dir.join("partition_map.json"), json)?;
        Ok(out_dir)
    }

    /// Open full-screen `DeckDetail` for the active step's selected item.
    pub fn open_detail(&mut self) {
        let (heading, items) = match self.step {
            Step::Bus => {
                let mut items = vec![
                    Kv::new("Preset", self.programmer.name()).tone(Tone::Accent),
                    Kv::new("Arg", self.programmer_arg()),
                    Kv::new("SPI Speed", self.speed.label()),
                    Kv::new("Safety", "READ-ONLY (no erase/write)").tone(Tone::Ok),
                    Kv::new(
                        "Probe cmd",
                        format!("flashrom -p {}", self.programmer_arg()),
                    ),
                    Kv::new("Temp dir", crate::work_dir().display().to_string()),
                ];
                if self.programmer == ProgrammerPreset::ExtSpi {
                    items.insert(2, Kv::new("Pins", "G7 CS1, G11 CLK, G10 MO, G9 MI"));
                    items.insert(
                        3,
                        Kv::new("Levels", "3.3 V signals, 5 V power pins").tone(Tone::Warn),
                    );
                }
                (format!("Programmer: {}", self.programmer.name()), items)
            }
            Step::Probe => ("Chip Probe Detail".into(), self.probe_detail_kvs()),
            Step::DualRead => ("Dual-Read Verification".into(), self.dual_read_detail_kvs()),
            Step::Map => {
                if let Some(p) = self.map_nav.selected(&self.partitions) {
                    (
                        format!("{} ({})", p.hex_offset, fit(&p.kind, 34)),
                        partition_detail_kvs(p),
                    )
                } else {
                    (
                        "Partition Map".into(),
                        vec![Kv::new("Status", "No partition selected").tone(Tone::Dim)],
                    )
                }
            }
        };
        self.detail_heading = heading;
        self.detail_items = items;
        self.detail_nav = ListNav::detail();
        self.detail_nav.set_len(self.detail_items.len());
        self.in_detail = true;
    }

    // ---- View-model helpers ----

    pub fn body_mode(&self) -> BodyMode {
        if self.in_detail {
            BodyMode::FullDetail
        } else {
            match self.step {
                Step::Bus | Step::Map => BodyMode::StepTable,
                Step::Probe | Step::DualRead => BodyMode::StepDetail,
            }
        }
    }

    pub fn strip_view_title(&self) -> String {
        if self.in_detail {
            "Detail".into()
        } else {
            self.step.title().into()
        }
    }

    /// Always includes the `[READ-ONLY]` safety chip.
    pub fn chips(&self) -> Vec<Chip> {
        vec![Chip::new("[READ-ONLY]", Tone::Ok)]
    }

    /// Banner text under the step tabs (52 cols max).
    pub fn banner(&self) -> (String, Tone) {
        let text = match self.step {
            Step::Bus => format!("cmd: flashrom -p {}", self.programmer_arg()),
            Step::Probe => format!("probe: flashrom -p {}", self.programmer_arg()),
            Step::DualRead => format!(
                "2x read -> {}/read{{1,2}}.bin + SHA-256",
                crate::work_dir().display()
            ),
            Step::Map => {
                let chip = self
                    .dump_chip()
                    .map(ChipInfo::display_name)
                    .unwrap_or_else(|| "verified.bin".into());
                format!("binwalk: {} ({} entries)", chip, self.partitions.len())
            }
        };
        let tone = match self.step {
            Step::DualRead if self.dual_read_error.is_some() => Tone::Bad,
            Step::DualRead if self.dual_read.as_ref().is_some_and(|r| !r.matched) => Tone::Bad,
            Step::DualRead if self.step4_unlocked() => Tone::Ok,
            _ => Tone::Dim,
        };
        (fit(&text, 52), tone)
    }

    /// Softkey bar (keys 4..=8):
    /// `[4] Close/Back | [5] Speed/Save | [6] Step | [7] Detail | [8] this step or Stop`.
    /// Strictly read/verify-only: never exposes erase or write.
    pub fn softkeys(&self) -> [Softkey; 5] {
        let save = Softkey::new("Save").enabled(self.can_save());
        if self.in_detail {
            return [
                Softkey::close(true),
                Softkey::none(),
                Softkey::none(),
                Softkey::none(),
                save,
            ];
        }
        let run_label = match self.step {
            Step::Bus | Step::Probe => "Probe",
            Step::DualRead => "Read",
            Step::Map => "Scan",
        };
        [
            Softkey::close(self.step != Step::Bus),
            match self.step {
                Step::Bus | Step::Probe => {
                    Softkey::new("Speed").enabled(self.has_speed() && !self.busy)
                }
                Step::DualRead | Step::Map => save,
            },
            Softkey::new("Step"),
            Softkey::new("Detail"),
            if self.busy {
                Softkey::new("Stop").active(true)
            } else {
                Softkey::new(run_label)
            },
        ]
    }

    /// Visible rows for Step 1 (Programmer picker).
    pub fn bus_rows(&self) -> Vec<Row> {
        let all: Vec<Row> = ProgrammerPreset::ALL
            .iter()
            .map(|&p| {
                let speed_cell = match p {
                    ProgrammerPreset::ExtSpi => self.speed.label().to_string(),
                    ProgrammerPreset::Ch341a => "USB".into(),
                    ProgrammerPreset::Serprog => "115200".into(),
                    ProgrammerPreset::Dummy => "SIM".into(),
                };
                Row::new([
                    fit_px(p.short_tag(), 30),
                    fit_px(p.name(), 198),
                    fit_px(&speed_cell, 66),
                ])
                .sub(fit_px(&p.flashrom_arg(self.speed), 300))
                .tone(if p == self.programmer {
                    Tone::Accent
                } else {
                    Tone::Fg
                })
            })
            .collect();
        self.bus_nav.window(&all).to_vec()
    }

    /// Key/value lines for Step 2 (Probe JEDEC ID).
    pub fn probe_kvs(&self) -> Vec<Kv> {
        let val_cols = cols(314 - 84);
        match &self.probe {
            Some(ProbeResult::Found(c)) => vec![
                Kv::new("Status", fit("CHIP DETECTED", val_cols)).tone(Tone::Ok),
                Kv::new("Vendor", fit(&c.vendor, val_cols)),
                Kv::new("Chip", fit(&c.display_name(), val_cols)).tone(Tone::Accent),
                Kv::new(
                    "Size",
                    fit(
                        &format!("{} kB ({})", c.size_kb, human_bytes(c.size_bytes())),
                        val_cols,
                    ),
                ),
                Kv::new("Bus", fit(&c.bus, val_cols)),
                Kv::new("Prog", fit(&self.programmer_arg(), val_cols)).tone(Tone::Dim),
                Kv::new("Next", fit("Step 3 Dual-Read", val_cols)).tone(Tone::Ok),
            ],
            Some(ProbeResult::NotFound(msg)) => vec![
                Kv::new("Status", fit("NOT FOUND", val_cols)).tone(Tone::Bad),
                Kv::new("Error", fit(msg, val_cols)).tone(Tone::Bad),
                Kv::new("Prog", fit(&self.programmer_arg(), val_cols)).tone(Tone::Dim),
                Kv::new("Hint", fit("Check SOIC-8 clip, VCC, CS/CLK", val_cols)).tone(Tone::Warn),
            ],
            Some(ProbeResult::Error(msg)) => vec![
                Kv::new("Status", fit("ERROR", val_cols)).tone(Tone::Bad),
                Kv::new("Detail", fit(msg, val_cols)).tone(Tone::Bad),
                Kv::new("Prog", fit(&self.programmer_arg(), val_cols)).tone(Tone::Dim),
            ],
            None => vec![
                Kv::new(
                    "Status",
                    fit(
                        if self.busy {
                            "Probing JEDEC ID..."
                        } else {
                            "Ready to probe"
                        },
                        val_cols,
                    ),
                )
                .tone(if self.busy { Tone::Warn } else { Tone::Dim }),
                Kv::new("Preset", fit(self.programmer.name(), val_cols)),
                Kv::new("Arg", fit(&self.programmer_arg(), val_cols)).tone(Tone::Dim),
                Kv::new("Mode", fit("READ-ONLY (probe only)", val_cols)).tone(Tone::Ok),
            ],
        }
    }

    fn probe_detail_kvs(&self) -> Vec<Kv> {
        let mut kvs = self.probe_kvs();
        if let Some(ProbeResult::Found(c)) = &self.probe {
            if !c.flashrom_version.is_empty() {
                kvs.push(Kv::new("flashrom", c.flashrom_version.clone()).tone(Tone::Dim));
            }
            if !c.programmer.is_empty() {
                kvs.push(Kv::new("Driver", c.programmer.clone()).tone(Tone::Dim));
            }
        }
        kvs
    }

    /// Key/value lines for Step 3 (Dual-Read & SHA-256 Match Check).
    pub fn read_kvs(&self) -> Vec<Kv> {
        let val_cols = cols(314 - 84);
        if let Some(err) = &self.dual_read_error {
            return vec![
                Kv::new("Verdict", fit("READ ERROR", val_cols)).tone(Tone::Bad),
                Kv::new("Error", fit(err, val_cols)).tone(Tone::Bad),
                Kv::new("Step 4", fit("LOCKED: dual-read required", val_cols)).tone(Tone::Bad),
            ];
        }
        match &self.dual_read {
            Some(r) => {
                let verdict_tone = if r.matched { Tone::Ok } else { Tone::Bad };
                let step4_msg = if r.matched {
                    "UNLOCKED: map ready"
                } else {
                    "LOCKED: hashes differ"
                };
                vec![
                    Kv::new("Verdict", fit(r.verdict(), val_cols)).tone(verdict_tone),
                    Kv::new("Read 1", hash_ends(&r.read1_sha256)).tone(Tone::Fg),
                    Kv::new("Read 2", hash_ends(&r.read2_sha256)).tone(verdict_tone),
                    Kv::new(
                        "Size",
                        fit(
                            &format!("{} B ({})", r.read1_bytes, human_bytes(r.read1_bytes)),
                            val_cols,
                        ),
                    ),
                    Kv::new(
                        "Chip",
                        fit(
                            &self
                                .dump_chip()
                                .map(ChipInfo::display_name)
                                .unwrap_or_else(|| self.programmer.name().into()),
                            val_cols,
                        ),
                    ),
                    Kv::new("Step 4", fit(step4_msg, val_cols)).tone(verdict_tone),
                ]
            }
            None => vec![
                Kv::new(
                    "Verdict",
                    fit(
                        if self.busy {
                            "Reading flash (2x)..."
                        } else {
                            "Not yet read"
                        },
                        val_cols,
                    ),
                )
                .tone(if self.busy { Tone::Warn } else { Tone::Dim }),
                Kv::new("Read 1", fit("--", val_cols)).tone(Tone::Dim),
                Kv::new("Read 2", fit("--", val_cols)).tone(Tone::Dim),
                Kv::new("Policy", fit("2 identical reads unlock Step 4", val_cols))
                    .tone(Tone::Accent),
            ],
        }
    }

    fn dual_read_detail_kvs(&self) -> Vec<Kv> {
        let Some(r) = &self.dual_read else {
            return self.read_kvs();
        };
        let tone = if r.matched { Tone::Ok } else { Tone::Bad };
        let (h1a, h1b) = split_hash(&r.read1_sha256);
        let (h2a, h2b) = split_hash(&r.read2_sha256);
        vec![
            Kv::new("Verdict", r.verdict()).tone(tone),
            Kv::new("R1 SHA[0]", h1a),
            Kv::new("R1 SHA[1]", h1b),
            Kv::new("R2 SHA[0]", h2a).tone(tone),
            Kv::new("R2 SHA[1]", h2b).tone(tone),
            Kv::new("R1 Size", format!("{} bytes", r.read1_bytes)),
            Kv::new("R2 Size", format!("{} bytes", r.read2_bytes)),
            Kv::new("File 1", fit(&r.read1_path.display().to_string(), 38)).tone(Tone::Dim),
            Kv::new("File 2", fit(&r.read2_path.display().to_string(), 38)).tone(Tone::Dim),
        ]
    }

    /// Visible rows for Step 4 (Partition & Compression Map).
    pub fn map_rows(&self) -> Vec<Row> {
        let total = self.total_image_bytes().max(1) as f32;
        let all: Vec<Row> = self
            .partitions
            .iter()
            .map(|p| {
                let end_frac = ((p.offset + p.size_gap) as f32 / total).clamp(0.05, 1.0);
                let size_frac = (p.size_gap as f32 / total).clamp(0.05, 1.0);
                let sub_preview = p
                    .description
                    .split_once(',')
                    .map(|(_, rest)| rest.trim())
                    .unwrap_or("");
                Row::new([
                    fit_px(&p.hex_offset, 50),
                    fit_px(&human_bytes(p.size_gap), 42),
                    fit_px(&p.kind, 152),
                ])
                .sub(fit_px(sub_preview, 300))
                .tone(partition_tone(&p.kind))
                .bars(size_frac, end_frac)
            })
            .collect();
        self.map_nav.window(&all).to_vec()
    }

    /// Total firmware image size in bytes (from verified dump or last entry).
    pub fn total_image_bytes(&self) -> u64 {
        if let Some(r) = &self.dual_read {
            if r.read1_bytes > 0 {
                return r.read1_bytes;
            }
        }
        self.partitions
            .last()
            .map(|p| p.offset.saturating_add(p.size_gap))
            .unwrap_or(0)
    }

    /// Build the declarative `cz_kit::screen::Screen` for the current state.
    pub fn render(&self) -> Screen {
        let (banner, tone) = self.banner();
        let body = if self.in_detail {
            Body::Detail(
                Detail::windowed(&self.detail_heading, &self.detail_nav, &self.detail_items)
                    .key_w(82),
            )
        } else {
            match self.step {
                Step::Bus => {
                    let rows = self.bus_rows();
                    let mut t =
                        Table::windowed(Self::BUS_COLUMNS, &self.bus_nav, |_| Row::default())
                            .header(banner)
                            .header_tone(tone);
                    t.rows = rows;
                    Body::Table(t)
                }
                Step::Probe => {
                    let all = self.probe_kvs();
                    let mut nav = self.probe_nav;
                    nav.set_len(all.len());
                    let d = Detail::windowed(banner, &nav, &all);
                    Body::Detail(d.heading_tone(tone).key_w(82))
                }
                Step::DualRead => {
                    let all = self.read_kvs();
                    let mut nav = self.read_nav;
                    nav.set_len(all.len());
                    let d = Detail::windowed(banner, &nav, &all);
                    Body::Detail(d.heading_tone(tone).key_w(82))
                }
                Step::Map => {
                    let empty = self.binwalk_error.clone().unwrap_or_else(|| {
                        if self.busy {
                            "Scanning…".into()
                        } else {
                            "No signatures found".into()
                        }
                    });
                    let rows = self.map_rows();
                    let mut t =
                        Table::windowed(Self::MAP_COLUMNS, &self.map_nav, |_| Row::default())
                            .bar(264, 42)
                            .header(banner)
                            .header_tone(tone)
                            .empty(empty);
                    t.rows = rows;
                    Body::Table(t)
                }
            }
        };
        Screen {
            title: self.strip_view_title(),
            chips: self.chips(),
            softkeys: self.softkeys().to_vec(),
            busy: self.busy,
            progress: self.progress.clone(),
            toast: self.toast.clone(),
            search_view: false,
            body,
            popup: None,
            keep_awake: false,
        }
    }

    /// Visible rows of the active `DeckDetail` (either Step 2/3 or full drilldown).
    pub fn visible_detail_kvs(&self) -> (String, Vec<Kv>, i32, i32, i32) {
        if self.in_detail {
            let win = self.detail_nav.window(&self.detail_items).to_vec();
            return (
                fit(&self.detail_heading, 52),
                win,
                self.detail_nav.sel_in_window(),
                self.detail_nav.len as i32,
                self.detail_nav.top as i32,
            );
        }
        match self.step {
            Step::Probe => {
                let all = self.probe_kvs();
                let mut nav = self.probe_nav;
                nav.set_len(all.len());
                (
                    "JEDEC Probe Result".into(),
                    nav.window(&all).to_vec(),
                    nav.sel_in_window(),
                    nav.len as i32,
                    nav.top as i32,
                )
            }
            Step::DualRead => {
                let all = self.read_kvs();
                let mut nav = self.read_nav;
                nav.set_len(all.len());
                (
                    "Dual-Read SHA-256 Verification".into(),
                    nav.window(&all).to_vec(),
                    nav.sel_in_window(),
                    nav.len as i32,
                    nav.top as i32,
                )
            }
            _ => (String::new(), Vec::new(), -1, 0, 0),
        }
    }
}

fn partition_tone(kind: &str) -> Tone {
    let lower = kind.to_ascii_lowercase();
    if lower.contains("squashfs") || lower.contains("jffs2") || lower.contains("filesystem") {
        Tone::Ok
    } else if lower.contains("uimage") || lower.contains("kernel") || lower.contains("elf") {
        Tone::Accent
    } else if lower.contains("gzip") || lower.contains("lzma") || lower.contains("xz") {
        Tone::Warn
    } else {
        Tone::Fg
    }
}

fn partition_detail_kvs(p: &PartitionEntry) -> Vec<Kv> {
    let mut out = vec![
        Kv::new("Offset Hex", p.hex_offset.clone()).tone(Tone::Accent),
        Kv::new("Offset Dec", p.offset.to_string()),
        Kv::new(
            "Size/Gap",
            format!("{} B ({})", p.size_gap, human_bytes(p.size_gap)),
        )
        .tone(Tone::Ok),
        Kv::new("Type", fit(&p.kind, 38)).tone(partition_tone(&p.kind)),
    ];
    for (idx, chunk) in wrap_text(&p.description, 38).into_iter().enumerate() {
        let key = if idx == 0 { "Desc" } else { "" };
        out.push(Kv::new(key, chunk));
    }
    out
}

fn wrap_text(s: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Both ends of a digest. One that differs in its tail only must not look the same.
fn hash_ends(h: &str) -> String {
    if h.len() <= 32 || !h.is_ascii() {
        return h.to_string();
    }
    format!("{}..{}", &h[..16], &h[h.len() - 16..])
}

fn split_hash(h: &str) -> (String, String) {
    if h.len() > 32 {
        (h[..32].to_string(), h[32..].to_string())
    } else {
        (h.to_string(), String::new())
    }
}

/// Path helper for dual-read temporary files inside [`TEMP_DIR`].
pub fn temp_read_paths() -> (PathBuf, PathBuf) {
    let dir = crate::work_dir();
    (dir.join("read1.bin"), dir.join("read2.bin"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_binwalk::parse_binwalk;
    use crate::parse_flashrom::parse_probe;
    use crate::verify::verify_dual_read;
    use cz_runner::fixture::read_fixture;

    #[test]
    fn speed_cycles_and_updates_linux_spi_arg() {
        let mut st = State::new();
        assert_eq!(st.programmer, ProgrammerPreset::ExtSpi);
        assert_eq!(st.speed, SpiSpeed::Mhz2);
        assert_eq!(
            st.programmer_arg(),
            "linux_spi:dev=/dev/spidev0.1,spispeed=2000"
        );

        st.on_key(DeckKey::Soft(1)); // 4 MHz
        assert_eq!(st.speed, SpiSpeed::Mhz4);
        assert_eq!(
            st.programmer_arg(),
            "linux_spi:dev=/dev/spidev0.1,spispeed=4000"
        );

        st.on_key(DeckKey::Soft(1)); // 8 MHz
        assert_eq!(st.speed, SpiSpeed::Mhz8);
        st.on_key(DeckKey::Soft(1)); // 500 kHz
        assert_eq!(st.speed, SpiSpeed::Khz500);
        assert_eq!(
            st.programmer_arg(),
            "linux_spi:dev=/dev/spidev0.1,spispeed=500"
        );
    }

    #[test]
    fn no_preset_uses_the_chip_select_of_the_display() {
        for p in ProgrammerPreset::ALL {
            assert!(
                !p.flashrom_arg(SpiSpeed::Mhz2).contains("spidev0.0"),
                "{p:?}"
            );
        }
    }

    #[test]
    fn step4_is_strictly_gated_until_sha256_matches() {
        let mut st = State::new();
        assert!(!st.step4_unlocked());

        // Advance Step 1 -> Step 2 -> Step 3.
        st.on_key(DeckKey::Right);
        assert_eq!(st.step, Step::Probe);
        st.on_key(DeckKey::Right);
        assert_eq!(st.step, Step::DualRead);

        // Attempt to enter Step 4 before dual-read: refused!
        st.on_key(DeckKey::Right);
        assert_eq!(st.step, Step::DualRead);
        assert!(st.toast.contains("SHA-256"));

        // Feed mismatched files -> still refused!
        let p1 = std::env::temp_dir().join(format!("cz-spiflash-sm-m1-{}.bin", std::process::id()));
        let p2 = std::env::temp_dir().join(format!("cz-spiflash-sm-m2-{}.bin", std::process::id()));
        std::fs::write(&p1, b"read-one-data").unwrap();
        std::fs::write(&p2, b"read-two-diff").unwrap();
        let bad_report = verify_dual_read(&p1, &p2).unwrap();
        assert!(!bad_report.matched);
        st.apply_dual_read(bad_report);
        assert!(!st.step4_unlocked());

        st.on_key(DeckKey::Right);
        assert_eq!(st.step, Step::DualRead);
        st.on_key(DeckKey::Enter);
        assert_eq!(st.step, Step::DualRead);
        // Right must never enter Step 4 when locked.
        st.on_key(DeckKey::Right);
        assert_ne!(st.step, Step::Map);

        // Now feed matching files -> unlocks Step 4!
        std::fs::write(&p2, b"read-one-data").unwrap();
        let ok_report = verify_dual_read(&p1, &p2).unwrap();
        assert!(ok_report.matched);
        st.step = Step::DualRead;
        st.apply_dual_read(ok_report);
        assert!(st.step4_unlocked());

        let act = st.on_key(DeckKey::Enter);
        assert_eq!(st.step, Step::Map);
        assert_eq!(act, Action::RunBinwalk);

        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
    }

    fn report(sha1: &str, sha2: &str) -> DualReadReport {
        DualReadReport {
            read1_path: "/tmp/read1.bin".into(),
            read2_path: "/tmp/read2.bin".into(),
            read1_sha256: sha1.into(),
            read2_sha256: sha2.into(),
            read1_bytes: 393_216,
            read2_bytes: 393_216,
            matched: sha1 == sha2,
        }
    }

    fn mapped() -> State {
        let mut st = State::new();
        st.step = Step::Probe;
        st.begin_probe();
        st.apply_probe(parse_probe(
            &read_fixture("spiflash/flashrom_probe.txt").unwrap(),
        ));
        st.on_key(DeckKey::Enter);
        st.begin_dual_read();
        st.apply_dual_read(report(&"a".repeat(64), &"a".repeat(64)));
        assert_eq!(st.on_key(DeckKey::Enter), Action::RunBinwalk);
        st.begin_scan();
        let map = parse_binwalk(
            &read_fixture("spiflash/binwalk.txt").unwrap(),
            Some(393_216),
        );
        st.apply_partitions(map, None);
        assert_eq!(st.partitions.len(), 4);
        st
    }

    #[test]
    fn a_second_chip_gets_nothing_of_the_first() {
        // On the same clip. The new chip also reads well both times.
        let mut st = mapped();
        st.binwalk_error = Some("old".into());
        st.step = Step::DualRead;
        assert_eq!(st.on_key(DeckKey::Soft(4)), Action::RunDualRead);
        st.begin_dual_read();
        assert!(st.partitions.is_empty() && !st.can_save() && !st.step4_unlocked());
        st.apply_dual_read(report(&"b".repeat(64), &"b".repeat(64)));
        assert!(st.partitions.is_empty() && st.binwalk_error.is_none());
        assert!(st.can_save());
        assert_eq!(
            st.on_key(DeckKey::Enter),
            Action::RunBinwalk,
            "the new dump gets a map of its own"
        );

        // A read that fails leaves nothing to save either.
        let mut st = mapped();
        st.apply_dual_read_error("No EEPROM/flash device found.".into());
        assert!(st.partitions.is_empty() && !st.can_save());

        let mut st = mapped();
        let first = st.chip_info().unwrap().clone();
        st.begin_probe();
        st.apply_probe(ProbeResult::Found(first.clone()));
        assert!(st.can_save(), "the same chip keeps its dump");
        st.begin_probe();
        st.apply_probe(ProbeResult::NotFound("no flash device".into()));
        assert!(st.can_save(), "the clip is off");
        assert_eq!(st.dump_chip(), Some(&first), "and the dump keeps its name");
        let other = ChipInfo {
            name: "MX25L6406E".into(),
            ..first
        };
        st.begin_probe();
        st.apply_probe(ProbeResult::Found(other));
        assert!(st.dual_read.is_none() && st.partitions.is_empty() && !st.can_save());
        assert_eq!(st.toast, "Found MX25L6406E");
    }

    #[test]
    fn another_programmer_starts_from_nothing() {
        let mut st = mapped();
        st.step = Step::Bus;
        st.on_key(DeckKey::Down);
        assert_eq!(st.programmer, ProgrammerPreset::Ch341a);
        assert!(st.probe.is_none() && st.dual_read.is_none() && st.partitions.is_empty());
        assert!(!st.step4_unlocked() && !st.can_save());

        // The picker stays where it is while a tool runs.
        let mut st = mapped();
        st.step = Step::Bus;
        st.begin_probe();
        for k in [DeckKey::Down, DeckKey::End, DeckKey::PageDown] {
            st.on_key(k);
            assert_eq!(
                (st.programmer, st.bus_nav.sel),
                (ProgrammerPreset::ExtSpi, 0)
            );
            assert_eq!(st.toast, "Busy: Stop first");
        }
        st.on_key(DeckKey::Soft(1));
        assert_eq!(st.speed, SpiSpeed::Mhz2);
    }

    #[test]
    fn stop_ends_each_run() {
        let mut st = State::new();
        for (step, label) in [(Step::Probe, "Probe"), (Step::DualRead, "Read")] {
            st.step = step;
            assert_eq!(st.softkeys()[4].label, label);
            if step == Step::Probe {
                st.begin_probe();
            } else {
                st.begin_dual_read();
            }
            let sk = st.softkeys()[4].clone();
            assert!(sk.label == "Stop" && sk.usable());
            assert_eq!(st.on_key(DeckKey::Soft(4)), Action::Stop);
            st.apply_stop();
            assert!(!st.busy && st.progress.is_empty() && st.dual_read_error.is_none());
            assert_eq!(
                (st.toast.as_str(), st.softkeys()[4].label.as_str()),
                ("Stopped", label)
            );
        }
        let mut st = mapped();
        st.begin_scan();
        assert_eq!(st.on_key(DeckKey::Soft(4)), Action::Stop);
        st.apply_stop();
        assert!(st.can_save(), "the dump is whole");
        assert!(st.render().text().contains("Scan stopped"));
        st.on_key(DeckKey::Left);
        assert_eq!(st.on_key(DeckKey::Right), Action::RunBinwalk);

        // A stopped probe says nothing about the map.
        let mut st = mapped();
        st.begin_probe();
        st.apply_stop();
        assert_eq!((st.partitions.len(), st.binwalk_error), (4, None));
    }

    #[test]
    fn speed_is_for_the_header_only() {
        let mut st = State::new();
        assert!(st.softkeys()[1].usable());
        for p in &ProgrammerPreset::ALL[1..] {
            st.on_key(DeckKey::Down);
            assert_eq!(st.programmer, *p);
            assert!(!st.softkeys()[1].usable());
            st.on_key(DeckKey::Soft(1));
            assert_eq!(st.speed, SpiSpeed::Mhz2);
            assert_eq!(st.toast, "Only EXT SPI has a speed");
        }
    }

    #[test]
    fn a_difference_at_the_end_of_a_digest_shows() {
        let one = "0123456789abcdef".repeat(4);
        let two = format!("{}0", &one[..63]);
        let mut st = State::new();
        st.step = Step::DualRead;
        st.apply_dual_read(report(&one, &two));
        let kvs = st.read_kvs();
        assert_eq!(kvs[1].value, "0123456789abcdef..0123456789abcdef");
        assert_eq!(kvs[2].value, "0123456789abcdef..0123456789abcde0");
        assert!(kvs.iter().all(|kv| cz_kit::row_px(&kv.value) <= 230));
        let Body::Detail(d) = st.render().body else {
            panic!()
        };
        assert_eq!(d.heading_tone, Some(Tone::Bad));
        st.apply_dual_read(report(&one, &one));
        let Body::Detail(d) = st.render().body else {
            panic!()
        };
        assert_eq!(d.heading_tone, Some(Tone::Ok));
    }

    #[test]
    fn full_4_step_flow_save_and_esc_quit() {
        let mut st = State::new();
        // Status strip always shows [READ-ONLY].
        assert!(st.chips().iter().any(|c| c.text == "[READ-ONLY]"));
        // Never exposes erase/write softkeys.
        for sk in st.softkeys() {
            let l = sk.label.to_ascii_lowercase();
            assert!(!l.contains("write") && !l.contains("erase"));
        }

        // Step 1 -> Step 2
        st.on_key(DeckKey::Down); // CH341A
        assert_eq!(st.programmer, ProgrammerPreset::Ch341a);
        st.on_key(DeckKey::Enter);
        assert_eq!(st.step, Step::Probe);

        // Step 2: probe fixture
        let probe_txt = read_fixture("spiflash/flashrom_probe.txt").unwrap();
        st.apply_probe(parse_probe(&probe_txt));
        assert_eq!(st.chip_info().unwrap().name, "W25Q128.V");
        st.on_key(DeckKey::Enter);
        assert_eq!(st.step, Step::DualRead);

        // Step 3: dual-read matching files
        let p1 = std::env::temp_dir().join(format!("cz-spiflash-save1-{}.bin", std::process::id()));
        let p2 = std::env::temp_dir().join(format!("cz-spiflash-save2-{}.bin", std::process::id()));
        std::fs::write(&p1, b"VERIFIED_SPI_FIRMWARE_IMAGE").unwrap();
        std::fs::write(&p2, b"VERIFIED_SPI_FIRMWARE_IMAGE").unwrap();
        let rep = verify_dual_read(&p1, &p2).unwrap();
        st.apply_dual_read(rep);
        assert!(st.can_save());

        // Step 4: binwalk fixture + detail drilldown
        st.on_key(DeckKey::Enter);
        assert_eq!(st.step, Step::Map);
        let bw_txt = read_fixture("spiflash/binwalk.txt").unwrap();
        st.apply_partitions(parse_binwalk(&bw_txt, Some(393_216)), None);
        assert_eq!(st.partitions.len(), 4);

        // Open detail with Enter, exit detail with Esc (does not quit app).
        st.on_key(DeckKey::Enter);
        assert!(st.in_detail);
        assert_eq!(st.on_key(DeckKey::Esc), Action::None);
        assert!(!st.in_detail);

        // Save to temp CZ_CAPTURES_DIR with Save.
        let cap_root = std::env::temp_dir().join(format!("cz-spiflash-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cap_root);
        std::env::set_var("CZ_CAPTURES_DIR", &cap_root);
        assert_eq!(
            st.softkeys().map(|k| k.label),
            ["Back", "Save", "Step", "Detail", "Scan"]
        );
        st.on_key(DeckKey::Soft(1));
        let saved_dir = st.last_saved.clone().expect("saved dir");
        assert!(saved_dir.join("firmware.bin").exists());
        assert!(saved_dir.join("partition_map.json").exists());
        let json_txt = std::fs::read_to_string(saved_dir.join("partition_map.json")).unwrap();
        assert!(json_txt.contains("W25Q128.V"));
        assert!(json_txt.contains("Squashfs filesystem"));

        // [4] and Esc step back, and leave the app from the first step only.
        for (key, step) in [
            (DeckKey::Soft(0), Step::DualRead),
            (DeckKey::Esc, Step::Probe),
            (DeckKey::Soft(0), Step::Bus),
        ] {
            assert_eq!(st.on_key(key), Action::None);
            assert_eq!(st.step, step);
        }
        assert_eq!(
            st.softkeys().map(|k| k.label),
            ["Close", "Speed", "Step", "Detail", "Probe"]
        );
        assert_eq!(st.on_key(DeckKey::Soft(0)), Action::Quit);
        assert_eq!(st.on_key(DeckKey::Esc), Action::Quit);

        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
        let _ = std::fs::remove_dir_all(&cap_root);
    }
}
