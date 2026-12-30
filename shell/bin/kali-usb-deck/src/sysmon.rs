//! System Monitor (`kali-usb-deck --sysmon`): four live pages (CPU, Memory, Graph, Procs)
//! read directly from `/proc` and `/sys` once per second.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::io::Read;
use std::time::{Duration, Instant};

use flipctl_app::paint::Surface;
use flipctl_app::{theme, Key, StatusSource};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::flipctl_pages::{CanvasText, DetailRow, FlipperTheme, PanelStatus, SysmonWindow};

const TICK: Duration = Duration::from_secs(1);
/// Over less time than this, one jiffy reads as several percent.
const SHORTEST_SPAN: Duration = Duration::from_millis(500);
const HISTORY: usize = theme::PANEL_W as usize - 6;
/// The rows under the heading.
const WINDOW: usize = theme::count::DETAIL_VISIBLE_ROWS as usize;
const PROCS: usize = 24;
const PANEL_W: usize = theme::PANEL_W as usize;
const TOP: usize = 13;

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[derive(Clone, Default)]
struct Cpu {
    busy: Vec<u64>,
    total: Vec<u64>,
}

fn read_cpu() -> Cpu {
    let stat = read("/proc/stat");
    let mut cpu = Cpu::default();
    for line in stat.lines() {
        if !line.starts_with("cpu") {
            break;
        }
        let fields: Vec<u64> =
            line.split_whitespace().skip(1).filter_map(|f| f.parse().ok()).collect();
        if fields.len() < 5 {
            continue;
        }
        let total: u64 = fields.iter().sum();
        let idle = fields[3] + fields[4];
        cpu.busy.push(total - idle);
        cpu.total.push(total);
    }
    cpu
}

fn load(now: &Cpu, before: &Cpu) -> Vec<i32> {
    now.busy
        .iter()
        .zip(now.total.iter())
        .enumerate()
        .map(|(i, (busy, total))| {
            let (was_busy, was_total) = match (before.busy.get(i), before.total.get(i)) {
                (Some(b), Some(t)) => (*b, *t),
                _ => return 0,
            };
            let span = total.saturating_sub(was_total);
            if span == 0 {
                return 0;
            }
            (busy.saturating_sub(was_busy) * 100 / span).min(100) as i32
        })
        .collect()
}

fn meminfo() -> Vec<(String, u64)> {
    read("/proc/meminfo")
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            let value = rest.split_whitespace().next()?.parse().ok()?;
            Some((name.to_string(), value))
        })
        .collect()
}

fn field(info: &[(String, u64)], name: &str) -> u64 {
    info.iter().find(|(n, _)| n == name).map_or(0, |(_, v)| *v)
}

fn size(kb: u64) -> String {
    let bytes = kb as f64 * 1024.0;
    if bytes >= 1e9 {
        format!("{:.1}G", bytes / 1e9)
    } else if bytes >= 1e6 {
        format!("{}M", (bytes / 1e6).round() as u64)
    } else {
        format!("{}K", (bytes / 1e3).round() as u64)
    }
}

fn temperatures() -> Vec<(String, i32)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/thermal") else {
        return out;
    };
    let mut zones: Vec<std::path::PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("thermal_zone"))
        })
        .collect();
    zones.sort();
    for zone in zones {
        let name = read(&zone.join("type").to_string_lossy()).trim().to_string();
        let milli: i32 = read(&zone.join("temp").to_string_lossy()).trim().parse().unwrap_or(0);
        if !name.is_empty() && milli != 0 {
            out.push((name, milli / 1000));
        }
    }
    out
}

#[derive(Clone)]
struct Proc {
    pid: u32,
    name: String,
    jiffies: u64,
    rss_kb: u64,
}

enum Stat {
    KernelThread,
    Process(Proc),
}

fn parse_stat(pid: u32, stat: &str) -> Option<Stat> {
    const PF_KTHREAD: u64 = 0x0020_0000;
    let (open, close) = (stat.find('(')?, stat.rfind(')')?);
    let rest: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    if rest.len() < 22 {
        return None;
    }
    let number = |at: usize| rest[at].parse::<u64>().unwrap_or(0);
    if number(6) & PF_KTHREAD != 0 {
        return Some(Stat::KernelThread);
    }
    Some(Stat::Process(Proc {
        pid,
        name: stat[open + 1..close].to_string(),
        jiffies: number(11) + number(12),
        rss_kb: number(21) * 4,
    }))
}

/// Three of four processes are kernel threads, which are not listed: each is read once.
#[derive(Default)]
struct Scanner {
    kernel_threads: BTreeSet<u32>,
}

impl Scanner {
    fn scan(&mut self) -> Vec<Proc> {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        let pids: BTreeSet<u32> =
            entries.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect();
        // A process may get the pid of a thread that ended.
        self.kernel_threads.retain(|pid| pids.contains(pid));
        let mut out = Vec::new();
        let mut buf = [0; 1024];
        for pid in pids {
            if self.kernel_threads.contains(&pid) {
                continue;
            }
            let read = std::fs::File::open(format!("/proc/{pid}/stat"))
                .and_then(|mut file| file.read(&mut buf));
            let Ok(len) = read else { continue };
            match parse_stat(pid, &String::from_utf8_lossy(&buf[..len])) {
                Some(Stat::KernelThread) => {
                    self.kernel_threads.insert(pid);
                }
                Some(Stat::Process(process)) => out.push(process),
                None => {}
            }
        }
        out
    }
}

#[derive(Copy, Clone, PartialEq)]
enum View {
    Cpu,
    Memory,
    Graph,
    Procs,
}

impl View {
    fn next(self) -> Self {
        match self {
            Self::Cpu => Self::Memory,
            Self::Memory => Self::Graph,
            Self::Graph => Self::Procs,
            Self::Procs => Self::Cpu,
        }
    }

    fn previous(self) -> Self {
        match self {
            Self::Cpu => Self::Procs,
            Self::Memory => Self::Cpu,
            Self::Graph => Self::Memory,
            Self::Procs => Self::Graph,
        }
    }
}

struct Monitor {
    page: View,
    rows_last: usize,
    scroll: usize,
    cpu: Cpu,
    loads: Vec<i32>,
    mem: Vec<(String, u64)>,
    temps: Vec<(String, i32)>,
    temp_unit: flipctl_app::status::TempUnit,
    scanner: Scanner,
    scanned: Instant,
    procs: Vec<Proc>,
    proc_load: Vec<(u32, String, i32, u64)>,
    cpu_history: Vec<i32>,
    mem_history: Vec<i32>,
    hz: u64,
    cores: u64,
}

impl Monitor {
    fn new() -> Self {
        Self {
            page: View::Cpu,
            rows_last: 0,
            scroll: 0,
            cpu: read_cpu(),
            loads: Vec::new(),
            mem: meminfo(),
            temps: temperatures(),
            temp_unit: flipctl_app::status::load_temp_unit(),
            scanner: Scanner::default(),
            scanned: Instant::now(),
            procs: Vec::new(),
            proc_load: Vec::new(),
            cpu_history: Vec::new(),
            mem_history: Vec::new(),
            hz: 100,
            cores: std::thread::available_parallelism().map_or(1, |n| n.get() as u64),
        }
    }

    fn show(&mut self, page: View) {
        if page == self.page {
            return;
        }
        self.page = page;
        self.scroll = 0;
        if page == View::Procs {
            // The last reading stays until there is a new one.
            self.procs = self.scanner.scan();
            self.scanned = Instant::now();
        }
    }

    fn tick(&mut self) {
        let cpu = read_cpu();
        self.loads = load(&cpu, &self.cpu);
        self.cpu = cpu;
        self.mem = meminfo();
        self.temps = temperatures();
        if self.page == View::Procs {
            self.charge_processes();
        }
        let cpu_now = self.loads.first().copied().unwrap_or(0);
        self.push(cpu_now);
    }

    fn charge_processes(&mut self) {
        let elapsed = self.scanned.elapsed();
        if elapsed < SHORTEST_SPAN {
            return;
        }
        let procs = self.scanner.scan();
        self.scanned = Instant::now();
        let span = (elapsed.as_secs_f64() * self.hz as f64 * self.cores as f64).max(1.0);
        let mut charged: Vec<(u32, String, i32, u64)> = procs
            .iter()
            .filter_map(|p| {
                let before = self.procs.iter().find(|old| old.pid == p.pid)?;
                let gained = p.jiffies.saturating_sub(before.jiffies);
                Some((
                    p.pid,
                    p.name.clone(),
                    (gained as f64 / span * 100.0).round() as i32,
                    p.rss_kb,
                ))
            })
            .collect();
        sort_processes(&mut charged);
        self.proc_load = charged;
        self.procs = procs;
    }

    /// The scroll position that shows the last row.
    fn end(&self) -> usize {
        self.rows_last.saturating_sub(WINDOW)
    }

    fn scroll(&mut self, key: Key) {
        let last = self.end();
        match key {
            Key::Down => self.scroll = (self.scroll + 1).min(last),
            Key::Up => self.scroll = self.scroll.saturating_sub(1),
            _ => {
                let to = key.flipper().jump(self.scroll as i32, last as i32, WINDOW as i32);
                self.scroll = to.map_or(self.scroll, |to| to as usize);
            }
        }
    }

    fn push(&mut self, cpu_now: i32) {
        let total = field(&self.mem, "MemTotal");
        let available = field(&self.mem, "MemAvailable");
        let used = total.saturating_sub(available);
        let mem_pct = (used * 100).checked_div(total).unwrap_or(0) as i32;
        for (history, value) in [(&mut self.cpu_history, cpu_now), (&mut self.mem_history, mem_pct)]
        {
            history.push(value);
            if history.len() > HISTORY {
                let excess = history.len() - HISTORY;
                history.drain(0..excess);
            }
        }
    }

    fn total_load(&self) -> i32 {
        self.loads.first().copied().unwrap_or(0)
    }

    fn mem_percent(&self) -> i32 {
        self.mem_history.last().copied().unwrap_or(0)
    }
}

/// The busiest first. Equal ones have a fixed order, or they would swap places each second.
fn sort_processes(charged: &mut [(u32, String, i32, u64)]) {
    charged.sort_by_key(|(pid, _, load, rss)| (Reverse(*load), Reverse(*rss), *pid));
}

enum Row {
    Pair(String, String),
    Gauge(String, i32),
    Divider,
}

impl Row {
    fn placed(&self) -> DetailRow {
        match self {
            Row::Pair(label, value) => DetailRow {
                kind: 0,
                label: label.into(),
                value: value.into(),
                percent: 0,
                dim: false,
            },
            Row::Gauge(label, percent) => DetailRow {
                kind: 2,
                label: label.into(),
                value: SharedString::new(),
                percent: (*percent).clamp(0, 100),
                dim: false,
            },
            Row::Divider => DetailRow {
                kind: 1,
                label: SharedString::new(),
                value: SharedString::new(),
                percent: 0,
                dim: false,
            },
        }
    }
}

/// `Close`, then the four pages, the one shown in brackets.
fn buttons(page: View) -> [&'static str; 5] {
    let label = |of: View, name, shown| if page == of { shown } else { name };
    [
        "Close",
        label(View::Cpu, "CPU", "[CPU]"),
        label(View::Memory, "Mem", "[Mem]"),
        label(View::Graph, "Graph", "[Graph]"),
        label(View::Procs, "Procs", "[Procs]"),
    ]
}

#[derive(Debug, PartialEq)]
enum Leave {
    Close,
    /// The app goes on, and keeps its history.
    Background,
}

fn leaves(key: Key) -> Option<Leave> {
    match key {
        Key::Escape => Some(Leave::Close),
        Key::Back => Some(Leave::Background),
        _ => None,
    }
}

/// The page a key asks for: its soft key, or Left and Right through all four.
fn page_for(key: Key, page: View) -> View {
    match key {
        Key::View => View::Cpu,
        Key::Power => View::Memory,
        Key::Edit => View::Graph,
        Key::Run => View::Procs,
        Key::Right => page.next(),
        Key::Left => page.previous(),
        _ => page,
    }
}

fn cpu_rows(m: &Monitor) -> (String, Vec<Row>) {
    let rows = m
        .loads
        .iter()
        .skip(1)
        .enumerate()
        .map(|(i, pct)| Row::Gauge(format!("C{i}"), *pct))
        .collect();
    (format!("CPU {}%", m.total_load()), rows)
}

fn memory_rows(m: &Monitor) -> (String, Vec<Row>) {
    let total = field(&m.mem, "MemTotal");
    let available = field(&m.mem, "MemAvailable");
    let used = total.saturating_sub(available);
    let swap_total = field(&m.mem, "SwapTotal");
    let swap_used = swap_total.saturating_sub(field(&m.mem, "SwapFree"));

    let mut rows = vec![
        Row::Pair("Used".into(), format!("{} / {}", size(used), size(total))),
        Row::Gauge("Memory".into(), m.mem_percent()),
    ];
    if let Some(swap_pct) = (swap_used * 100).checked_div(swap_total) {
        rows.push(Row::Gauge("Swap".into(), swap_pct as i32));
    } else {
        rows.push(Row::Pair("Swap".into(), "none".into()));
    }
    rows.push(Row::Divider);
    rows.push(Row::Pair("Cached".into(), size(field(&m.mem, "Cached"))));
    rows.push(Row::Pair("Buffers".into(), size(field(&m.mem, "Buffers"))));
    rows.push(Row::Pair("Dirty".into(), size(field(&m.mem, "Dirty"))));
    rows.push(Row::Pair("Shared".into(), size(field(&m.mem, "Shmem"))));
    if !m.temps.is_empty() {
        rows.push(Row::Divider);
        for (name, celsius) in &m.temps {
            rows.push(Row::Pair(
                name.clone(),
                format!("{}{}", m.temp_unit.whole(*celsius), m.temp_unit.label()),
            ));
        }
    }
    ("Memory".into(), rows)
}

fn procs_rows(m: &Monitor) -> (String, Vec<Row>) {
    let rows: Vec<Row> = m
        .proc_load
        .iter()
        .take(PROCS)
        .map(|(_, name, pct, rss)| Row::Pair(name.clone(), format!("{pct}% {}", size(*rss))))
        .collect();
    let rows = if rows.is_empty() {
        vec![Row::Pair("No readings yet".into(), String::new())]
    } else {
        rows
    };
    (format!("Processes {}", m.procs.len()), rows)
}

const CPU_LABEL_Y: i32 = TOP as i32;
const CPU_GRAPH_Y: i32 = TOP as i32 + 11;
const GRAPH_H: i32 = 56;
const MEM_LABEL_Y: i32 = CPU_GRAPH_Y + GRAPH_H + 2;
const MEM_GRAPH_Y: i32 = MEM_LABEL_Y + 11;
const GRAPH_X: i32 = 2;
const GRAPH_W: i32 = PANEL_W as i32 - 2 * GRAPH_X;

#[allow(clippy::too_many_arguments)]
fn graph(
    surface: &mut Surface,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    history: &[i32],
    ink: flipctl_app::pixel::Gray8,
    dim: flipctl_app::pixel::Gray8,
) {
    surface.round_frame(x, y, w, h, 2, ink);
    let (inner_w, inner_h) = (w - 2, h - 2);
    let shown = history.len().min(inner_w as usize);
    for (i, value) in history[history.len() - shown..].iter().enumerate() {
        let column = x + 1 + inner_w - shown as i32 + i as i32;
        let filled = (*value).clamp(0, 100) * inner_h / 100;
        let tone = if *value >= 80 { ink } else { dim };
        for row in 0..filled {
            surface.pixel(column, y + h - 2 - row, tone);
        }
    }
    for i in (1..inner_w).step_by(4) {
        surface.pixel(x + i, y + h / 2, dim);
    }
}

fn graph_page(m: &Monitor) -> (slint::Image, Vec<CanvasText>) {
    let pal = flipctl_app::theme_choice::load().palette();
    let rgb = |(r, g, b): (u8, u8, u8)| flipctl_app::pixel::Gray8::from_rgb(r, g, b);
    let (ground, ink, dim) = (rgb(pal.white), rgb(pal.black), rgb(pal.status_dim));
    let mut surface = Surface::panel();
    surface.clear(ground);
    graph(&mut surface, GRAPH_X, CPU_GRAPH_Y, GRAPH_W, GRAPH_H, &m.cpu_history, ink, dim);
    graph(&mut surface, GRAPH_X, MEM_GRAPH_Y, GRAPH_W, GRAPH_H, &m.mem_history, ink, dim);

    let total = field(&m.mem, "MemTotal");
    let used = total.saturating_sub(field(&m.mem, "MemAvailable"));
    let right_x = PANEL_W as i32 - 4;
    let label = |x: i32, y: i32, text: String, ends_at_x: bool| CanvasText {
        x: x as f32,
        y: y as f32,
        text: text.into(),
        font: 0,
        align: if ends_at_x { 1 } else { -1 },
        white: false,
    };
    let texts = vec![
        label(4, CPU_LABEL_Y, format!("CPU {}%", m.total_load()), false),
        label(right_x, CPU_LABEL_Y, format!("{} min", m.cpu_history.len() / 60), true),
        label(4, MEM_LABEL_Y, format!("MEM {}%", m.mem_percent()), false),
        label(right_x, MEM_LABEL_Y, format!("{} / {}", size(used), size(total)), true),
    ];
    (flipctl_app::picture(&surface), texts)
}

fn draw(ui: &SysmonWindow, m: &mut Monitor) {
    ui.set_buttons(ModelRc::new(VecModel::from(buttons(m.page).map(SharedString::from).to_vec())));
    ui.set_graph(m.page == View::Graph);
    if m.page == View::Graph {
        let (picture, texts) = graph_page(m);
        ui.set_picture(picture);
        ui.set_texts(ModelRc::new(VecModel::from(texts)));
        return;
    }
    let (title, rows) = match m.page {
        View::Cpu => cpu_rows(m),
        View::Memory => memory_rows(m),
        View::Procs => procs_rows(m),
        View::Graph => unreachable!("the picture is drawn above"),
    };
    m.rows_last = rows.len();
    m.scroll = m.scroll.min(m.end());
    let offset = m.scroll;
    ui.set_heading(title.into());
    ui.set_offset(offset as i32);
    ui.set_rows(ModelRc::new(VecModel::from(rows.iter().map(Row::placed).collect::<Vec<_>>())));
}

pub fn run() -> Result<(), slint::PlatformError> {
    let ui = SysmonWindow::new()?;
    let mut cur_theme = flipctl_app::theme_choice::load();
    flipctl_app::apply_slint_palette!(ui.global::<FlipperTheme>(), cur_theme.palette());
    let mut m = Monitor::new();
    draw(&ui, &mut m);

    let mut status = StatusSource::new(Duration::from_secs(2));
    flipctl_app::apply_status!(&ui, PanelStatus, status.current());

    let monitor = std::rc::Rc::new(std::cell::RefCell::new(m));
    let ticking = ui.as_weak();
    let watched = monitor.clone();
    let tick = slint::Timer::default();
    tick.start(slint::TimerMode::Repeated, TICK, move || {
        let Some(ui) = ticking.upgrade() else {
            return;
        };
        let next_theme = flipctl_app::theme_choice::load();
        if next_theme != cur_theme {
            cur_theme = next_theme;
            flipctl_app::apply_slint_palette!(ui.global::<FlipperTheme>(), cur_theme.palette());
        }
        let mut m = watched.borrow_mut();
        m.temp_unit = flipctl_app::status::load_temp_unit();
        m.tick();
        draw(&ui, &mut m);
        if let Some(now) = status.poll() {
            flipctl_app::apply_status!(&ui, PanelStatus, now);
        }
    });

    let keys = ui.as_weak();
    let pressed = monitor.clone();
    ui.on_keyed(move |text, down| {
        let Some(ui) = keys.upgrade() else {
            return;
        };
        let Some(key) = Key::from_slint(text.as_str()) else {
            return;
        };
        ui.set_pressed_slot(match (down, key.soft_slot()) {
            (true, Some(slot)) => slot as i32,
            _ => -1,
        });
        if !down {
            return;
        }
        let mut m = pressed.borrow_mut();
        match leaves(key) {
            Some(Leave::Close) => {
                let _ = slint::quit_event_loop();
                return;
            }
            Some(Leave::Background) => return flipctl_app::leave(),
            None => {}
        }
        m.scroll(key);
        let page = page_for(key, m.page);
        m.show(page);
        draw(&ui, &mut m);
    });

    ui.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_keeps_its_slot_and_every_page_has_a_key() {
        let pages = [View::Cpu, View::Memory, View::Graph, View::Procs];
        let keys = [Key::View, Key::Power, Key::Edit, Key::Run];
        for (i, page) in pages.into_iter().enumerate() {
            let shown = buttons(page);
            assert_eq!(shown[0], "Close");
            assert!(shown.iter().all(|label| !label.is_empty()));
            assert!(shown[i + 1].starts_with('['));
            for (key, wanted) in keys.into_iter().zip(pages) {
                assert!(page_for(key, page) == wanted);
                assert_eq!(key.soft_slot(), pages.iter().position(|p| *p == wanted).map(|n| n + 1));
            }
            assert!(page_for(Key::Right, page) == pages[(i + 1) % 4]);
            assert!(page_for(Key::Left, page) == pages[(i + 3) % 4]);
        }
    }

    #[test]
    fn a_stat_line_is_a_process_or_a_kernel_thread() {
        let line = |name: &str, flags: u64| {
            format!("7 ({name}) S 1 7 7 0 -1 {flags} 0 0 0 0 30 12 0 0 20 0 1 0 5 9000 250 0")
        };
        let Some(Stat::Process(p)) = parse_stat(7, &line("a (b) c", 0x0040_0000)) else {
            panic!("a process");
        };
        assert_eq!((p.pid, p.name.as_str(), p.jiffies, p.rss_kb), (7, "a (b) c", 42, 1000));
        assert!(matches!(parse_stat(7, &line("kworker", 0x0420_8060)), Some(Stat::KernelThread)));
        assert!(parse_stat(7, "").is_none());
    }

    #[test]
    fn processes_are_scanned_only_on_their_page() {
        let mut m = Monitor::new();
        m.tick();
        assert!(m.procs.is_empty());

        m.show(View::Procs);
        assert!(m.procs.iter().any(|p| p.pid == std::process::id()));
        m.tick();
        assert!(m.proc_load.is_empty(), "too soon to tell");
        m.scanned -= TICK;
        m.tick();
        assert!(!m.proc_load.is_empty());

        // The other pages do not lose it.
        m.show(View::Cpu);
        m.show(View::Procs);
        assert!(!m.proc_load.is_empty(), "the last reading until the next one");
    }

    #[test]
    fn equal_processes_keep_their_order() {
        let of = |pid: u32, load: i32, rss: u64| (pid, format!("p{pid}"), load, rss);
        let mut one = vec![of(9, 0, 50), of(3, 0, 50), of(5, 2, 10), of(4, 0, 90)];
        let mut two = one.clone();
        two.reverse();
        sort_processes(&mut one);
        sort_processes(&mut two);
        assert_eq!(one, two);
        assert_eq!(one.iter().map(|p| p.0).collect::<Vec<_>>(), [5, 4, 3, 9]);
    }

    #[test]
    fn back_keeps_the_app_and_only_close_ends_it() {
        assert_eq!(leaves(Key::Back), Some(Leave::Background));
        assert_eq!(leaves(Key::Escape), Some(Leave::Close));
        assert_eq!(leaves(Key::Down), None);
    }

    #[test]
    fn the_last_row_of_every_page_can_be_seen() {
        let window = flipctl_app::render::panel();
        let ui = SysmonWindow::new().expect("create SysmonWindow");
        ui.show().expect("show");
        let mut m = Monitor::new();
        m.push(0);
        let temps = |last: &str| vec![("cpu-thermal".to_string(), 50), (last.to_string(), 51)];
        let procs = |last: &str| {
            let name = |i: usize| if i + 1 == PROCS { last.to_string() } else { format!("p{i}") };
            (0..PROCS).map(|i| (i as u32, name(i), 0, 0)).collect::<Vec<_>>()
        };
        for page in [View::Memory, View::Procs] {
            m.show(page);
            let mut frames = Vec::new();
            for (last, key) in [("first", Key::Up), ("first", Key::End), ("other", Key::End)] {
                (m.temps, m.proc_load) = (temps(last), procs(last));
                draw(&ui, &mut m);
                (0..40).for_each(|_| m.scroll(Key::Up));
                m.scroll(key);
                draw(&ui, &mut m);
                // A refresh leaves the page where it is.
                let was = m.scroll;
                draw(&ui, &mut m);
                assert_eq!(m.scroll, was);
                frames.push(flipctl_app::render::frame(&window));
            }
            assert_eq!(m.scroll + WINDOW, m.rows_last);
            assert!(frames[1] != frames[0], "it scrolls");
            assert!(frames[1] != frames[2], "the last row is on the panel at the end");
        }
    }

    #[test]
    fn sysmon_renders_detail_and_graph_pages() {
        let window = flipctl_app::render::panel();
        let ui = SysmonWindow::new().expect("create SysmonWindow");
        let cur = flipctl_app::theme_choice::load();
        flipctl_app::apply_slint_palette!(ui.global::<FlipperTheme>(), cur.palette());
        let mut m = Monitor::new();
        m.tick();
        draw(&ui, &mut m);
        ui.show().expect("show");
        let frame_bytes =
            usize::from(flipctl_app::theme::PANEL_W) * usize::from(flipctl_app::theme::PANEL_H) * 3;
        let frame = flipctl_app::render::frame(&window);
        assert_eq!(frame.len(), frame_bytes);

        m.show(View::Graph);
        draw(&ui, &mut m);
        let graph_frame = flipctl_app::render::frame(&window);
        assert_eq!(graph_frame.len(), frame_bytes);
    }

    #[test]
    fn memory_rows_follow_temperature_unit() {
        use flipctl_app::status::TempUnit;
        let mut m = Monitor::new();
        m.temps = vec![("cpu-thermal".into(), 50)];
        m.temp_unit = TempUnit::Celsius;
        let (_, rows_c) = memory_rows(&m);
        assert!(rows_c
            .iter()
            .any(|r| matches!(r, Row::Pair(k, v) if k == "cpu-thermal" && v == "50C")));

        m.temp_unit = TempUnit::Fahrenheit;
        let (_, rows_f) = memory_rows(&m);
        assert!(rows_f
            .iter()
            .any(|r| matches!(r, Row::Pair(k, v) if k == "cpu-thermal" && v == "122F")));
    }
}
