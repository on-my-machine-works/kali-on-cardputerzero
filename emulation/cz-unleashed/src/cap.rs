// SPDX-License-Identifier: MIT
//! CardputerZero `CC1101 + NFC` Cap: raw hardware access.
//!
//! The Cap carries the same two radios as a Flipper Zero, on the 14-pin header:
//!
//! | Part        | Bus                                   | Lines (`/dev/gpiochip0`)               |
//! |-------------|---------------------------------------|----------------------------------------|
//! | `CC1101`    | `/dev/spidev0.1` (SPI0 CE1), mode 0   | GDO0 = 15, RF_SW0 = 14 (RF_SW1 = GDO2) |
//! | `ST25R3916` | `/dev/spidev0.2` (CS2 = GPIO22), mode 1 | IRQ = 23 (rising)                    |
//!
//! `/dev/spidev0.2` is not in the boot config: its overlay
//! (`spi0-spidev2-gpio22-overlay`) is loaded once a CC1101 has answered, so
//! GPIO22 stays free for other Caps (see `ensure_nfc_spidev`). It is unloaded
//! with the power: its driver holds GPIO22 at 3.3 V, which sends 18 mA into a
//! Cap without power.
//!
//! Power: `GPIO26` (POWER_EN) and the M5IOE1 `ext_5v_out` rail. The radios share
//! the LCD's SPI bus and load it while the rail is on and POWER_EN is low, so
//! POWER_EN is never driven low, and it is let go only after the rail is off.
//! The M5IOE1 `ext_usb_gpio_fun` mux routes the header's P0/P1 to GPIO26/GPIO23
//! only at `0`. At `1` they go to port 4 of the USB hub, and the Cap has no power at all.
//!
//! With the rail on, the Cap's Grove port and the header's I2C pins are on
//! `i2c-1`, the bus of the keyboard and of the M5IOE1 itself: a fault there
//! stops the keys (see `check_bus`).
//!
//! The deck apps have the same bus check, power order and pin handling in
//! `deck/crates/cz-cap/src/{bus,power,sysfs}.rs`. Change both together.
//!
//! While the 5 V of the Cap rises, a command for the LCD can arrive broken and
//! stop it. `rail_on` keeps the bus quiet for that time. After it, `check_lcd`
//! looks for the LCD's sign of life, and `cz-cap check-lcd` does the rest
//! (`deck/crates/cz-cap/src/{power,lcd}.rs`).
//!
//! Everything here is plain `ioctl(2)`s on `spidev` and the GPIO character
//! device (uAPI v2), so the panel needs no extra crate or library.

use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

pub const CC1101_SPI: &str = "/dev/spidev0.1";
/// Counts the messages of `CC1101_SPI`, each when it begins.
const CC1101_MESSAGES: &str = "/sys/bus/spi/devices/spi0.1/statistics/messages";
pub const GPIOCHIP: &str = "/dev/gpiochip0";
pub const GPIO_RF_SW0: u32 = 14;
pub const GPIO_GDO0: u32 = 15;
pub const GPIO_POWER_EN: u32 = 26;
const GPIO_NFC_CS: u32 = 22;
/// Not on the header: the LCD sends a pulse here for each frame.
const GPIO_LCD_TE: u32 = 5;
const LED_EXT5V: &str = "/sys/class/leds/ext_5v_out/brightness";
const LED_USB_MUX: &str = "/sys/class/leds/ext_usb_gpio_fun/brightness";

// ── spidev ──────────────────────────────────────────────────────────────────

#[repr(C)]
#[derive(Default)]
struct SpiIocTransfer {
    tx_buf: u64,
    rx_buf: u64,
    len: u32,
    speed_hz: u32,
    delay_usecs: u16,
    bits_per_word: u8,
    cs_change: u8,
    tx_nbits: u8,
    rx_nbits: u8,
    word_delay_usecs: u8,
    pad: u8,
}
const _: () = assert!(std::mem::size_of::<SpiIocTransfer>() == 32);

const SPI_IOC_MESSAGE_1: libc::c_ulong = 0x4020_6B00; // _IOW('k', 0, char[32])
const SPI_IOC_WR_MODE: libc::c_ulong = 0x4001_6B01;
const SPI_IOC_WR_BITS_PER_WORD: libc::c_ulong = 0x4001_6B03;
const SPI_IOC_WR_MAX_SPEED_HZ: libc::c_ulong = 0x4004_6B04;
/// The mode of a device without a chip select.
const SPI_NO_CS: u8 = 0x40;

pub struct Spi {
    file: File,
    speed_hz: u32,
}

impl Spi {
    pub fn open(path: &str, mode: u8, speed_hz: u32) -> io::Result<Spi> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let fd = file.as_raw_fd();
        let bits: u8 = 8;
        unsafe {
            if libc::ioctl(fd, SPI_IOC_WR_MODE, &mode as *const u8) < 0
                || libc::ioctl(fd, SPI_IOC_WR_BITS_PER_WORD, &bits as *const u8) < 0
                || libc::ioctl(fd, SPI_IOC_WR_MAX_SPEED_HZ, &speed_hz as *const u32) < 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Spi { file, speed_hz })
    }

    /// One full-duplex transfer with chip select held: `buf` is sent and
    /// replaced by what came back.
    pub fn xfer(&self, buf: &mut [u8]) -> io::Result<()> {
        let tr = SpiIocTransfer {
            tx_buf: buf.as_ptr() as u64,
            rx_buf: buf.as_mut_ptr() as u64,
            len: buf.len() as u32,
            speed_hz: self.speed_hz,
            bits_per_word: 8,
            ..Default::default()
        };
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), SPI_IOC_MESSAGE_1, &tr) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Send one byte, then keep the bus for `time`: no other device gets a
    /// message through. For `SPI_NO_CS`, so that no chip takes the byte.
    fn hold_bus(&self, time: Duration) {
        let byte = 0u8;
        let tr = SpiIocTransfer {
            tx_buf: &byte as *const u8 as u64,
            len: 1,
            speed_hz: self.speed_hz,
            delay_usecs: time.as_micros() as u16,
            bits_per_word: 8,
            ..Default::default()
        };
        unsafe { libc::ioctl(self.file.as_raw_fd(), SPI_IOC_MESSAGE_1, &tr) };
    }
}

// ── GPIO character device, uAPI v2 ─────────────────────────────────────────

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct GpioV2LineAttribute {
    id: u32,
    padding: u32,
    value: u64, // union: flags / values / debounce_period_us
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct GpioV2LineConfigAttribute {
    attr: GpioV2LineAttribute,
    mask: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct GpioV2LineConfig {
    flags: u64,
    num_attrs: u32,
    padding: [u32; 5],
    attrs: [GpioV2LineConfigAttribute; 10],
}

#[repr(C)]
struct GpioV2LineRequest {
    offsets: [u32; 64],
    consumer: [u8; 32],
    config: GpioV2LineConfig,
    num_lines: u32,
    event_buffer_size: u32,
    padding: [u32; 5],
    fd: i32,
}

#[repr(C)]
#[derive(Default)]
struct GpioV2LineValues {
    bits: u64,
    mask: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GpioV2LineEvent {
    pub timestamp_ns: u64,
    pub id: u32, // 1 = rising, 2 = falling
    pub offset: u32,
    pub seqno: u32,
    pub line_seqno: u32,
    padding: [u32; 6],
}

const _: () = assert!(std::mem::size_of::<GpioV2LineConfig>() == 272);
const _: () = assert!(std::mem::size_of::<GpioV2LineRequest>() == 592);
const _: () = assert!(std::mem::size_of::<GpioV2LineEvent>() == 48);

const GPIO_V2_GET_LINE_IOCTL: libc::c_ulong = 0xC250_B407;
const GPIO_V2_LINE_GET_VALUES_IOCTL: libc::c_ulong = 0xC010_B40E;
const GPIO_V2_LINE_SET_VALUES_IOCTL: libc::c_ulong = 0xC010_B40F;
const GPIO_V2_LINE_FLAG_INPUT: u64 = 1 << 2;
const GPIO_V2_LINE_FLAG_OUTPUT: u64 = 1 << 3;
const GPIO_V2_LINE_FLAG_EDGE_RISING: u64 = 1 << 4;
const GPIO_V2_LINE_FLAG_EDGE_FALLING: u64 = 1 << 5;
const GPIO_V2_LINE_FLAG_BIAS_PULL_UP: u64 = 1 << 8;
const GPIO_V2_LINE_FLAG_BIAS_PULL_DOWN: u64 = 1 << 9;
const GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES: u32 = 2;
pub const GPIO_EVENT_RISING: u32 = 1;

/// One requested GPIO line. Dropping it releases the line; on this BSP a
/// released output keeps its level and direction.
pub struct GpioLine {
    file: File,
}

pub enum LineMode {
    Input,
    /// the pull stays after the line is given back
    InputPullUp,
    InputPullDown,
    InputBothEdges,
    InputRising,
    Output(bool),
}

impl GpioLine {
    pub fn request(offset: u32, mode: LineMode, consumer: &str) -> io::Result<GpioLine> {
        let chip = OpenOptions::new().read(true).write(true).open(GPIOCHIP)?;
        let mut req = GpioV2LineRequest {
            offsets: [0; 64],
            consumer: [0; 32],
            config: GpioV2LineConfig::default(),
            num_lines: 1,
            event_buffer_size: 0,
            padding: [0; 5],
            fd: -1,
        };
        req.offsets[0] = offset;
        for (d, s) in req.consumer.iter_mut().zip(consumer.bytes().take(31)) {
            *d = s;
        }
        match mode {
            LineMode::Input => req.config.flags = GPIO_V2_LINE_FLAG_INPUT,
            LineMode::InputPullUp => {
                req.config.flags = GPIO_V2_LINE_FLAG_INPUT | GPIO_V2_LINE_FLAG_BIAS_PULL_UP;
            }
            LineMode::InputPullDown => {
                req.config.flags = GPIO_V2_LINE_FLAG_INPUT | GPIO_V2_LINE_FLAG_BIAS_PULL_DOWN;
            }
            LineMode::InputBothEdges => {
                req.config.flags = GPIO_V2_LINE_FLAG_INPUT
                    | GPIO_V2_LINE_FLAG_EDGE_RISING
                    | GPIO_V2_LINE_FLAG_EDGE_FALLING;
                // the kernel's cap (16 x lines is the default: far too few for
                // a 4 kHz OOK burst between two reads)
                req.event_buffer_size = 1024;
            }
            LineMode::InputRising => {
                req.config.flags = GPIO_V2_LINE_FLAG_INPUT | GPIO_V2_LINE_FLAG_EDGE_RISING;
            }
            LineMode::Output(v) => {
                req.config.flags = GPIO_V2_LINE_FLAG_OUTPUT;
                req.config.num_attrs = 1;
                req.config.attrs[0] = GpioV2LineConfigAttribute {
                    attr: GpioV2LineAttribute {
                        id: GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES,
                        padding: 0,
                        value: v as u64,
                    },
                    mask: 1,
                };
            }
        }
        let rc = unsafe { libc::ioctl(chip.as_raw_fd(), GPIO_V2_GET_LINE_IOCTL, &mut req) };
        if rc < 0 || req.fd < 0 {
            return Err(io::Error::last_os_error());
        }
        GpioLine::from_file(unsafe { <File as std::os::unix::io::FromRawFd>::from_raw_fd(req.fd) })
    }

    /// The kernel hands out lines whose reads block until the next edge, and a
    /// CC1101 with nothing to say, or one that lost its power, sends none.
    pub(crate) fn from_file(file: File) -> io::Result<GpioLine> {
        let fd = file.as_raw_fd();
        // SAFETY: both calls take the flags by value, on a file this owns.
        let rc = unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK)
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(GpioLine { file })
    }

    pub fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }

    pub fn get(&self) -> io::Result<bool> {
        let mut v = GpioV2LineValues { bits: 0, mask: 1 };
        let rc = unsafe { libc::ioctl(self.fd(), GPIO_V2_LINE_GET_VALUES_IOCTL, &mut v) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(v.bits & 1 != 0)
    }

    pub fn set(&self, level: bool) -> io::Result<()> {
        let mut v = GpioV2LineValues {
            bits: level as u64,
            mask: 1,
        };
        let rc = unsafe { libc::ioctl(self.fd(), GPIO_V2_LINE_SET_VALUES_IOCTL, &mut v) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// For a line with edge detection.
    pub fn wait_for_edge(&self, limit: Duration) -> bool {
        let mut fds = libc::pollfd {
            fd: self.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid `pollfd`.
        unsafe { libc::poll(&mut fds, 1, limit.as_millis() as i32) == 1 }
    }

    /// Edge events queued so far. Never waits: without one it is `WouldBlock`.
    pub fn read_events(&mut self, out: &mut Vec<GpioV2LineEvent>) -> io::Result<usize> {
        let mut raw = [GpioV2LineEvent::default(); 64];
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(raw.as_mut_ptr() as *mut u8, std::mem::size_of_val(&raw))
        };
        let n = self.file.read(bytes)?;
        let k = n / std::mem::size_of::<GpioV2LineEvent>();
        out.extend_from_slice(&raw[..k]);
        Ok(k)
    }
}

/// Hand a line back as an input (a released output would keep driving).
pub fn release_as_input(offset: u32) {
    drop(GpioLine::request(offset, LineMode::Input, "cz-cap-release"));
}

pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

// ── Power and the M5IOE1 muxes ──────────────────────────────────────────────

fn led_on(path: &str) -> Option<bool> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .map(|v| v != 0)
}

/// The header's P0/P1 go to the USB hub, so the Cap's POWER_EN is not on GPIO26. A header
/// that was given up is not asked: on a blocked bus that takes seconds.
pub fn header_on_usb_hub() -> bool {
    !given_up() && led_on(LED_USB_MUX).unwrap_or(false)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BusFault {
    /// a transfer fails, after a second when SCL is held low
    Scl,
    /// SDA is held low: every read gives zeros, with no error
    Sda,
}

/// The 14-pin header, for as long as this process runs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Header {
    Untouched,
    InUse,
    /// No CC1101 answered. A Cap must not be attached while the device is on,
    /// so there is no reason to power the header and ask again.
    NoCap,
    Fault(BusFault),
}

static HEADER: Mutex<Header> = Mutex::new(Header::Untouched);

fn header() -> MutexGuard<'static, Header> {
    HEADER.lock().unwrap_or_else(|e| e.into_inner())
}

/// A copy: the lock is not held on.
fn header_state() -> Header {
    *header()
}

/// The header stays without power until the app is opened again.
pub fn given_up() -> bool {
    matches!(header_state(), Header::NoCap | Header::Fault(_))
}

thread_local! {
    /// Each radio asks on its own thread, and tries again on its own.
    static HELD: Cell<bool> = const { Cell::new(false) };
}

/// The app that had the Cap when this thread last asked for it is done with it.
pub fn released() -> bool {
    HELD.get() && !taken()
}

/// Whether another app works with the Cap now.
pub fn taken() -> bool {
    let path = lock_path();
    CapLock::take_at(&path).is_none() && owner_runs(&path)
}

/// The status word for a radio that is not there.
pub fn absent() -> &'static str {
    match header_state() {
        _ if HELD.get() => "HELD",
        Header::Fault(BusFault::Scl) => "SCL",
        Header::Fault(BusFault::Sda) => "SDA",
        _ if header_on_usb_hub() => "USB",
        _ => "NONE",
    }
}

const I2C_BUS: &str = "/dev/i2c-1";
const I2C_SLAVE_FORCE: libc::c_ulong = 0x0706;
const I2C_SMBUS: libc::c_ulong = 0x0720;
const KEYPAD_ADDR: libc::c_ulong = 0x34;
/// The TCA8418's configuration register: the keyboard driver sets it to 0x19.
const KEYPAD_CFG: u8 = 0x01;
/// The rail needs this long before a chip on it answers.
const RAIL_RAMP: Duration = Duration::from_millis(30);
/// The 5 V of the Cap is gone 2.4 ms after the switch.
const RAIL_FALL: Duration = Duration::from_millis(20);
/// Longer than the rail rises, and shorter than `RAIL_RAMP`.
const QUIET: Duration = Duration::from_millis(20);
/// A full picture of the LCD takes 38 ms.
const PICTURE: Duration = Duration::from_millis(60);
/// How long to wait for a deck app that gives the Cap back at its end.
const HANDOFF: Duration = Duration::from_millis(500);

#[repr(C)]
struct SmbusIoctl {
    read_write: u8,
    command: u8,
    size: u32,
    data: *mut u8,
}

fn classify(read: &io::Result<u8>) -> Result<(), BusFault> {
    match read {
        Ok(0x00) => Err(BusFault::Sda),
        Ok(0xFF) | Err(_) => Err(BusFault::Scl),
        Ok(_) => Ok(()),
    }
}

/// Read one register of the keyboard controller, one that takes no key event
/// from the driver: 0.6 ms, or a second with SCL held low.
pub fn check_bus() -> Result<(), BusFault> {
    let Ok(dev) = OpenOptions::new().read(true).write(true).open(I2C_BUS) else {
        return Ok(()); // (nothing is known)
    };
    // SAFETY: the address goes by value. The driver owns it, hence "force".
    if unsafe { libc::ioctl(dev.as_raw_fd(), I2C_SLAVE_FORCE as _, KEYPAD_ADDR) } < 0 {
        return Ok(());
    }
    let read = || {
        let mut data = [0u8; 34]; // (union i2c_smbus_data)
                                  // I2C_SMBUS_READ, I2C_SMBUS_BYTE_DATA
        let mut args = SmbusIoctl {
            read_write: 1,
            command: KEYPAD_CFG,
            size: 2,
            data: data.as_mut_ptr(),
        };
        // SAFETY: both buffers outlive the call.
        if unsafe { libc::ioctl(dev.as_raw_fd(), I2C_SMBUS as _, &mut args) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(data[0])
    };
    let t0 = Instant::now();
    let first = classify(&read());
    if first.is_ok() || t0.elapsed() > Duration::from_millis(100) {
        return first;
    }
    thread::sleep(Duration::from_millis(5)); // (a rail coming up can spoil one read)
    classify(&read())
}

/// True while the bus works. A fault gives the header up: the rail is asked to
/// go off, on a thread, as the M5IOE1 that switches it is on the blocked bus.
pub fn bus_ok(power: &mut Option<GpioLine>) -> bool {
    let mut state = header();
    if let Header::Fault(_) = *state {
        return false;
    }
    let Err(fault) = check_bus() else { return true };
    eprintln!("cz-cap: i2c-1 {fault:?} is stuck: the header is given up");
    *state = Header::Fault(fault);
    let line = power.take();
    thread::spawn(move || power_down(line));
    false
}

/// Turn the 5 V rail on if it is off, with the keyboard's bus checked before
/// and after. False for a header that was given up.
pub fn power_up(power: &mut Option<GpioLine>) -> bool {
    let waited = HELD.replace(false);
    if given_up() || !bus_ok(power) {
        return false;
    }
    {
        // An app that is closing turns the rail off at its end. A hidden one is
        // stopped and keeps the lock: the Cap is used without it. One that works
        // in the background (the libnfc bridge) still talks to the chips.
        let limit = if waited { Duration::ZERO } else { HANDOFF };
        let path = lock_path();
        let _lock = match CapLock::wait(&path, limit) {
            None if owner_runs(&path) => {
                HELD.set(true);
                return false;
            }
            lock => lock,
        };
        *header() = Header::InUse;
        raise_nfc_select();
        if led_on(LED_EXT5V) == Some(false) {
            rail_on();
            thread::sleep(RAIL_RAMP);
        }
    }
    let ok = bus_ok(power);
    if ok {
        check_lcd();
    }
    ok
}

/// Switch the 5 V on while the LCD gets no data.
fn rail_on() {
    let switch = || {
        let _ = fs::write(LED_EXT5V, "1");
    };
    let Ok(spi) = Spi::open(CC1101_SPI, SPI_NO_CS, 4_000_000) else {
        return switch();
    };
    let messages = || fs::read_to_string(CC1101_MESSAGES).ok();
    let before = messages();
    thread::scope(|s| {
        s.spawn(|| spi.hold_bus(QUIET));
        // (a piece of a picture that is on its way comes first)
        let start = Instant::now();
        while before.is_some() && messages() == before && start.elapsed() < PICTURE {
            thread::sleep(Duration::from_micros(300));
        }
        switch();
    });
    // The device keeps its mode for the next program.
    let _ = Spi::open(CC1101_SPI, 0, 4_000_000);
}

/// Drive POWER_EN high, for a CC1101 that does not answer without it. False
/// when that broke the bus.
pub fn assert_power_en(power: &mut Option<GpioLine>) -> bool {
    if power.is_none() {
        *power = GpioLine::request(GPIO_POWER_EN, LineMode::Output(true), "cz-cap-power").ok();
        thread::sleep(Duration::from_millis(30));
        check_lcd();
    }
    bus_ok(power)
}

/// No Cap here: the header goes cold until the app is opened again.
pub fn no_cap(power: &mut Option<GpioLine>) {
    *header() = Header::NoCap;
    power_down(power.take());
}

/// The end of the bridge. After a fault the rail was already asked to go off.
pub fn close_header(power: &mut Option<GpioLine>) {
    if header_state() == Header::InUse {
        power_down(power.take());
    } else if power.take().is_some() {
        release_as_input(GPIO_POWER_EN);
    }
}

/// For a bridge that was killed and could not do it.
pub fn close_header_after_bridge() {
    if check_bus().is_ok() {
        power_down(None);
    }
}

/// The 5 V rail off, then POWER_EN let go (as an input: the Cap ties it to its
/// own 5 V, so it falls with the rail), then the NFC chip's select pin. Not
/// while another app has the Cap.
fn power_down(power: Option<GpioLine>) {
    let Some(lock) = CapLock::take_at(&lock_path()) else {
        return;
    };
    if process_running("meshtasticd") {
        return; // (it uses a Cap without the lock)
    }
    let _ = fs::write(LED_EXT5V, "0");
    // sudo alone takes longer to start than the rail to fall, and without the
    // overlay the select pin keeps its level.
    let overlay = remove_nfc_overlay();
    thread::sleep(RAIL_FALL);
    drop(power);
    release_as_input(GPIO_POWER_EN);
    let alive = lcd_alive();
    if let Some(mut removal) = overlay {
        let _ = removal.wait();
    }
    release_nfc_select();
    drop(lock); // (the next app does not wait for a reset of the LCD)
    if !alive {
        reset_lcd();
    }
}

/// Three frames of the LCD.
const PULSE_WAIT: Duration = Duration::from_millis(50);

/// After the Cap got or lost its power: a working LCD sends a pulse within 16 ms.
fn lcd_alive() -> bool {
    GpioLine::request(GPIO_LCD_TE, LineMode::InputRising, "cz-cap-lcd")
        .is_ok_and(|te| te.wait_for_edge(PULSE_WAIT))
}

/// Without a pulse, or with the pin in use: `cz-cap` looks closer and resets it.
fn reset_lcd() {
    let _ = Command::new("/usr/bin/cz-cap")
        .arg("check-lcd")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status();
}

fn check_lcd() {
    if !lcd_alive() {
        reset_lcd();
    }
}

/// Pull the NFC chip's select pin up, for a header that gets power: the Cap has
/// no resistor on it, and a selected chip takes the LCD's data as commands. Only
/// a pull, as the pin is an output of a LoRa Cap. With the overlay loaded, its
/// driver holds the pin and this does nothing.
fn raise_nfc_select() {
    drop(GpioLine::request(
        GPIO_NFC_CS,
        LineMode::InputPullUp,
        "cz-cap-select",
    ));
}

fn remove_nfc_overlay() -> Option<Child> {
    if !Path::new(NFC_SPI).exists() {
        return None;
    }
    Command::new("sudo")
        .args(["-n", "/usr/bin/dtoverlay", "-r", NFC_OVERLAY])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

/// The NFC chip's select pin becomes an input, once its overlay is gone.
fn release_nfc_select() {
    drop(GpioLine::request(
        GPIO_NFC_CS,
        LineMode::InputPullDown,
        "cz-cap-release",
    ));
}

fn process_running(name: &str) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    entries
        .flatten()
        .any(|e| fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == name))
}

fn lock_path() -> PathBuf {
    let var = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    var("CZ_CAP_LOCK").unwrap_or_else(|| {
        // SAFETY: no preconditions.
        let own = || PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }));
        var("CZ_RUNTIME_DIR")
            .unwrap_or_else(own)
            .join("cz-cap.lock")
    })
}

/// Whether the app that has the lock (`{"pid":N,...}`) runs, so not one that
/// czctl has stopped. An owner that is not known counts as running.
fn owner_runs(path: &Path) -> bool {
    let owner = fs::read_to_string(path).unwrap_or_default();
    let pid = owner.split_once("\"pid\":").and_then(|(_, rest)| {
        let end = rest.find([',', '}'])?;
        rest[..end].trim().parse().ok()
    });
    !matches!(
        pid.and_then(crate::subghz::engine_state),
        Some('T' | 't' | 'Z')
    )
}

/// The deck apps' `cz-cap.lock`, held while the rail is switched.
struct CapLock(Option<File>);

impl CapLock {
    /// None when another app keeps the Cap for all of `limit`.
    fn wait(path: &Path, limit: Duration) -> Option<CapLock> {
        let t0 = Instant::now();
        loop {
            let lock = CapLock::take_at(path);
            if lock.is_some() || t0.elapsed() >= limit {
                return lock;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// None while another app has the Cap.
    fn take_at(path: &Path) -> Option<CapLock> {
        let Ok(file) = File::open(path) else {
            return Some(CapLock(None)); // (no app has used a Cap since boot)
        };
        // SAFETY: `file` is open.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        (rc == 0).then_some(CapLock(Some(file)))
    }
}

impl Drop for CapLock {
    fn drop(&mut self) {
        if let Some(file) = &self.0 {
            // By name: a child that is being started has a copy of the file.
            // SAFETY: `file` is open.
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

pub fn spi_nodes_present() -> bool {
    Path::new(CC1101_SPI).exists()
}

/// A CC1101 has answered: this is the CC1101 + NFC Cap.
static CAP_SEEN: AtomicBool = AtomicBool::new(false);
static NFC_OVERLAY_FAILED: AtomicBool = AtomicBool::new(false);
pub const NFC_SPI: &str = "/dev/spidev0.2";
const NFC_OVERLAY: &str = "spi0-spidev2-gpio22-overlay";

pub fn cap_seen() {
    CAP_SEEN.store(true, Ordering::Relaxed);
}

/// The ST25R3916's `spidev`: with the Cap seen and no node yet, load its
/// overlay (`sudo -n dtoverlay`, allowed by czctl-helpers, not again after it
/// failed) and wait for udev to give the node to the `spi` group. True if it
/// can be opened.
pub fn ensure_nfc_spidev() -> bool {
    let usable = || {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(NFC_SPI)
            .is_ok()
    };
    if Path::new(NFC_SPI).exists() || !CAP_SEEN.load(Ordering::Relaxed) {
        return usable();
    }
    if NFC_OVERLAY_FAILED.load(Ordering::Relaxed) {
        return false;
    }
    let loaded = Command::new("sudo")
        .args(["-n", "/usr/bin/dtoverlay", NFC_OVERLAY])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !loaded {
        NFC_OVERLAY_FAILED.store(true, Ordering::Relaxed);
        eprintln!("cz-cap: could not load the {NFC_OVERLAY} overlay for {NFC_SPI}");
        return false;
    }
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        if usable() {
            eprintln!("cz-cap: {NFC_SPI} from the {NFC_OVERLAY} overlay");
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    NFC_OVERLAY_FAILED.store(true, Ordering::Relaxed);
    eprintln!("cz-cap: {NFC_SPI} not usable after loading {NFC_OVERLAY}");
    false
}

// ── CC1101 ──────────────────────────────────────────────────────────────────

pub const MARC_IDLE: u8 = 0x01;
pub const MARC_RX: u8 = 0x0D;
pub const MARC_TX: u8 = 0x13;
const SRES: u8 = 0x30;
const SCAL: u8 = 0x33;
const SRX: u8 = 0x34;
const STX: u8 = 0x35;
const SIDLE: u8 = 0x36;
const SPWD: u8 = 0x39;
const SFRX: u8 = 0x3A;
const SFTX: u8 = 0x3B;
const SNOP: u8 = 0x3D;
const REG_IOCFG2: usize = 0x00;
const REG_IOCFG0: usize = 0x02;
const REG_PKTCTRL0: usize = 0x08;
const IOCFG_HIGH_Z: u8 = 0x2E;
pub const CC1101_NREGS: usize = 0x2F;

pub struct Cc1101 {
    spi: Spi,
    rf_sw0: Option<GpioLine>,
    pub version: u8,
}

/// The Cap's (and the Flipper's) antenna path for a frequency:
/// RF_SW0 on GPIO14, RF_SW1 on the chip's own GDO2.
pub fn antenna_path(freq_hz: u32) -> (bool, u8) {
    if freq_hz < 374_000_000 {
        (false, 0x6F)
    } else if freq_hz < 650_500_000 {
        (true, 0x2F)
    } else {
        (true, 0x6F)
    }
}

/// The CC1101's own bands (datasheet: 300-348, 387-464, 779-928 MHz). What
/// a region allows is the firmware's to decide, as on a Flipper.
pub fn in_cc1101_band(freq_hz: u32) -> bool {
    matches!(freq_hz, 299_000_000..=348_000_000 | 386_000_000..=464_000_000 | 778_000_000..=928_000_000)
}

/// PKTCTRL0.PKT_FORMAT = 3: asynchronous serial, TX data on GDO0 (how the
/// Flipper transmits; a packet-mode set-up uses the FIFO, not bridged).
pub fn is_async_serial(regs: &[u8; CC1101_NREGS]) -> bool {
    (regs[REG_PKTCTRL0] >> 4) & 3 == 3
}

impl Cc1101 {
    /// Open the chip and check it is one (PARTNUM 0x00, a non-zero VERSION:
    /// a Cap with no power reads all zeros).
    pub fn open() -> io::Result<Cc1101> {
        let spi = Spi::open(CC1101_SPI, 0, 4_000_000)?;
        let mut c = Cc1101 {
            spi,
            rf_sw0: None,
            version: 0,
        };
        c.version = c.probe();
        if c.version == 0 {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no CC1101 answers"));
        }
        Ok(c)
    }

    /// PARTNUM/VERSION: the VERSION, or 0 when the part does not answer.
    pub fn probe(&self) -> u8 {
        let _ = self.strobe(SNOP); // (wakes it from SLEEP)
        thread::sleep(Duration::from_micros(300));
        let part = self.status_reg(0x30);
        let ver = self.status_reg(0x31);
        if part == 0x00 && ver != 0x00 && ver != 0xFF {
            ver
        } else {
            0
        }
    }

    fn strobe(&self, cmd: u8) -> u8 {
        let mut b = [cmd];
        let _ = self.spi.xfer(&mut b);
        b[0]
    }

    fn status_reg(&self, addr: u8) -> u8 {
        let mut b = [0xC0 | addr, 0];
        let _ = self.spi.xfer(&mut b);
        b[1]
    }

    fn write_burst(&self, addr: u8, data: &[u8]) {
        let mut b = Vec::with_capacity(data.len() + 1);
        b.push(0x40 | addr);
        b.extend_from_slice(data);
        let _ = self.spi.xfer(&mut b);
    }

    pub fn marcstate(&self) -> u8 {
        self.status_reg(0x35) & 0x1F
    }

    /// SPI's CHIP_RDYn: wait for the crystal after SLEEP.
    fn wait_ready(&self) -> bool {
        for _ in 0..40 {
            if self.strobe(SNOP) & 0x80 == 0 {
                return true;
            }
            thread::sleep(Duration::from_micros(250));
        }
        false
    }

    fn wait_state(&self, want: u8, max: Duration) -> bool {
        let t0 = Instant::now();
        loop {
            if self.marcstate() == want {
                return true;
            }
            if t0.elapsed() > max {
                return false;
            }
            thread::sleep(Duration::from_micros(100));
        }
    }

    pub fn reset(&self) {
        self.wait_ready();
        self.strobe(SRES);
        thread::sleep(Duration::from_millis(1));
        self.wait_ready();
    }

    fn set_rf_switch(&mut self, sw0: bool) {
        if self.rf_sw0.is_none() {
            self.rf_sw0 = GpioLine::request(GPIO_RF_SW0, LineMode::Output(sw0), "cz-cap-rfsw").ok();
        }
        if let Some(l) = &self.rf_sw0 {
            let _ = l.set(sw0);
        }
    }

    /// Take the firmware's receive set-up as it is, with GDO0 as the
    /// asynchronous data output and the Cap's antenna path for `freq_hz`,
    /// then calibrate and enter RX. False if the chip did not reach RX.
    pub fn start_rx(&mut self, regs: &[u8; CC1101_NREGS], pa: &[u8; 8], freq_hz: u32) -> bool {
        self.wait_ready();
        self.strobe(SIDLE);
        self.wait_state(MARC_IDLE, Duration::from_millis(5));
        let (sw0, iocfg2) = antenna_path(freq_hz);
        let mut r = *regs;
        r[REG_IOCFG2] = iocfg2;
        r[REG_IOCFG0] = 0x0D;
        // 0x00-0x28, then TEST2-0; FSTEST/PTEST/AGCTEST (0x29-0x2B) are not
        // to be written
        self.write_burst(0x00, &r[..0x29]);
        self.write_burst(0x2C, &r[0x2C..CC1101_NREGS]);
        self.write_burst(0x3E, pa);
        self.set_rf_switch(sw0);
        self.strobe(SCAL);
        self.wait_state(MARC_IDLE, Duration::from_millis(5));
        self.strobe(SFRX);
        self.strobe(SRX);
        self.wait_state(MARC_RX, Duration::from_millis(5))
    }

    /// Take the firmware's transmit set-up as it is, in IDLE, with GDO0
    /// tri-stated (in asynchronous TX it is the chip's data input: the
    /// caller drives it once this returns) and the antenna path for
    /// `freq_hz`, then calibrate. `enter_tx` starts the carrier.
    pub fn load_tx(&mut self, regs: &[u8; CC1101_NREGS], pa: &[u8; 8], freq_hz: u32) -> bool {
        self.wait_ready();
        self.strobe(SIDLE);
        self.wait_state(MARC_IDLE, Duration::from_millis(5));
        let (sw0, iocfg2) = antenna_path(freq_hz);
        let mut r = *regs;
        r[REG_IOCFG2] = iocfg2;
        r[REG_IOCFG0] = IOCFG_HIGH_Z;
        self.write_burst(0x00, &r[..0x29]);
        self.write_burst(0x2C, &r[0x2C..CC1101_NREGS]);
        self.write_burst(0x3E, pa);
        self.set_rf_switch(sw0);
        self.strobe(SFTX); // (in IDLE only: before the calibration)
        self.strobe(SCAL);
        self.wait_state(MARC_IDLE, Duration::from_millis(5))
    }

    pub fn enter_tx(&self) -> bool {
        self.strobe(STX);
        self.wait_state(MARC_TX, Duration::from_millis(5))
    }

    /// Carrier off at once (TX or RX to IDLE).
    pub fn idle(&self) {
        self.strobe(SIDLE);
        self.wait_state(MARC_IDLE, Duration::from_millis(5));
    }

    /// Idle, then power down (registers kept; GDO0 low).
    pub fn sleep(&self) {
        self.strobe(SIDLE);
        self.wait_state(MARC_IDLE, Duration::from_millis(5));
        self.strobe(SPWD);
    }

    /// RSSI in dBm (datasheet: value/2 - offset, 74 dB for these presets).
    pub fn rssi_dbm(&self) -> f64 {
        let raw = self.status_reg(0x34) as i8 as f64;
        raw / 2.0 - 74.0
    }
}

impl Drop for Cc1101 {
    fn drop(&mut self) {
        self.sleep();
        if self.rf_sw0.take().is_some() {
            release_as_input(GPIO_RF_SW0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antenna_path_matches_flipper_bands() {
        assert_eq!(antenna_path(315_000_000), (false, 0x6F));
        assert_eq!(antenna_path(433_920_000), (true, 0x2F));
        assert_eq!(antenna_path(868_350_000), (true, 0x6F));
        assert_eq!(antenna_path(915_000_000), (true, 0x6F));
    }

    #[test]
    fn a_bus_read_says_which_line_is_stuck() {
        let errno = |n| Err(io::Error::from_raw_os_error(n));
        assert_eq!(classify(&Ok(0x19)), Ok(()));
        assert_eq!(classify(&Ok(0x00)), Err(BusFault::Sda));
        assert_eq!(classify(&Ok(0xFF)), Err(BusFault::Scl));
        assert_eq!(classify(&errno(libc::ETIMEDOUT)), Err(BusFault::Scl));
        assert_eq!(classify(&errno(libc::EREMOTEIO)), Err(BusFault::Scl));
    }

    #[test]
    fn the_rail_is_left_alone_while_another_app_has_the_cap() {
        let path = std::env::temp_dir().join(format!("cz-unleashed-lock-{}", std::process::id()));
        assert!(CapLock::take_at(&path).is_some(), "no lock file: free");
        fs::write(&path, "").unwrap();
        let other = CapLock::take_at(&path).unwrap();
        assert!(CapLock::take_at(&path).is_none());
        drop(other);
        assert!(CapLock::take_at(&path).is_some());
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_stopped_owner_does_not_use_the_cap_and_a_running_one_does() {
        let path = std::env::temp_dir().join(format!("cz-unleashed-owner-{}", std::process::id()));
        let mut app = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = app.id() as i32;
        fs::write(&path, format!(r#"{{"pid":{pid},"app":"cz-nfc","ts":1}}"#)).unwrap();
        assert!(owner_runs(&path));
        // SAFETY: the child of this test.
        unsafe { libc::kill(pid, libc::SIGSTOP) };
        let t0 = Instant::now();
        while owner_runs(&path) && t0.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!owner_runs(&path));
        app.kill().unwrap();
        app.wait().unwrap();
        fs::write(&path, "").unwrap();
        assert!(owner_runs(&path), "not known who");
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn one_radio_that_gets_the_cap_does_not_end_the_wait_of_the_other() {
        HELD.set(true);
        assert_eq!(absent(), "HELD");
        thread::spawn(|| assert!(!HELD.get())).join().unwrap();
        assert!(HELD.replace(false));
    }

    #[test]
    fn a_header_that_was_given_up_is_not_powered_again() {
        *header() = Header::NoCap;
        assert!(!power_up(&mut None));
        assert_eq!(absent(), "NONE");
        *header() = Header::Fault(BusFault::Sda);
        assert!(!power_up(&mut None) && !bus_ok(&mut None) && !header_on_usb_hub());
        assert_eq!(absent(), "SDA");
        *header() = Header::Untouched;
    }

    #[test]
    fn bands_and_async_mode() {
        assert!(in_cc1101_band(315_000_000) && in_cc1101_band(433_920_000));
        assert!(in_cc1101_band(868_350_000) && in_cc1101_band(915_000_000));
        assert!(!in_cc1101_band(370_000_000) && !in_cc1101_band(2_400_000_000));
        let mut r = [0u8; CC1101_NREGS];
        r[REG_PKTCTRL0] = 0x32; // the Flipper presets'
        assert!(is_async_serial(&r));
        r[REG_PKTCTRL0] = 0x05; // packet mode, variable length, CRC
        assert!(!is_async_serial(&r));
    }
}
