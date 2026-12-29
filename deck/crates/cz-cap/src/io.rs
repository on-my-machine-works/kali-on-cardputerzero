use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::time::{Duration, Instant};

use crate::pins::GPIOCHIP;

#[repr(C)]
#[derive(Clone, Copy, Default)]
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

const SPI_IOC_MESSAGE_0: libc::c_ulong = 0x4000_6B00;
const SPI_IOC_MESSAGE_1: libc::c_ulong = 0x4020_6B00;
const PARTS_PER_MESSAGE: usize = 6;
const SPI_IOC_WR_MODE: libc::c_ulong = 0x4001_6B01;
const SPI_IOC_WR_BITS_PER_WORD: libc::c_ulong = 0x4001_6B03;
const SPI_IOC_WR_MAX_SPEED_HZ: libc::c_ulong = 0x4004_6B04;

/// The mode of a device without a chip select.
pub(crate) const SPI_NO_CS: u8 = 0x40;

pub struct Spi {
    file: File,
    speed_hz: u32,
}

impl Spi {
    pub fn open(path: &str, mode: u8, speed_hz: u32) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let fd = file.as_raw_fd();
        let bits: u8 = 8;
        // SAFETY: pointers reference initialized stack scalars matching spidev ioctl sizes.
        unsafe {
            if libc::ioctl(fd, SPI_IOC_WR_MODE as _, &mode as *const u8) < 0
                || libc::ioctl(fd, SPI_IOC_WR_BITS_PER_WORD as _, &bits as *const u8) < 0
                || libc::ioctl(fd, SPI_IOC_WR_MAX_SPEED_HZ as _, &speed_hz as *const u32) < 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self { file, speed_hz })
    }

    /// Sends one byte, and then keeps the bus for `time`: no other device gets a message through.
    /// For `SPI_NO_CS`, so that no chip takes the byte.
    pub(crate) fn hold_bus(&self, time: Duration) -> io::Result<()> {
        let byte = 0u8;
        let tr = SpiIocTransfer {
            tx_buf: &byte as *const u8 as u64,
            len: 1,
            speed_hz: self.speed_hz,
            delay_usecs: time.as_micros() as u16,
            bits_per_word: 8,
            ..Default::default()
        };
        // SAFETY: as in `xfer`. Without `rx_buf` nothing is written.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), SPI_IOC_MESSAGE_1 as _, &tr) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn speed_hz(&self) -> u32 {
        self.speed_hz
    }

    pub fn xfer(&self, buf: &mut [u8]) -> io::Result<()> {
        let tr = SpiIocTransfer {
            tx_buf: buf.as_ptr() as u64,
            rx_buf: buf.as_mut_ptr() as u64,
            len: buf.len() as u32,
            speed_hz: self.speed_hz,
            bits_per_word: 8,
            ..Default::default()
        };
        // SAFETY: `tr` matches Linux `struct spi_ioc_transfer` (32 bytes) and `buf` outlives the call.
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), SPI_IOC_MESSAGE_1 as _, &tr) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Sends each part with its own chip select, but all of them in one message. Between two
    /// messages the LCD, which is on the same bus, can take it for 19 ms.
    pub fn send_all(&self, parts: &[&[u8]]) -> io::Result<()> {
        assert!((1..=PARTS_PER_MESSAGE).contains(&parts.len()));
        let mut tr = [SpiIocTransfer::default(); PARTS_PER_MESSAGE];
        for (i, (tr, part)) in tr.iter_mut().zip(parts).enumerate() {
            tr.tx_buf = part.as_ptr() as u64;
            tr.len = part.len() as u32;
            tr.speed_hz = self.speed_hz;
            tr.bits_per_word = 8;
            // On the last part this would leave the chip selected.
            tr.cs_change = u8::from(i + 1 < parts.len());
        }
        let size = (parts.len() * size_of::<SpiIocTransfer>()) as libc::c_ulong;
        let message = SPI_IOC_MESSAGE_0 | size << 16;
        // SAFETY: `message` names the size of the first `parts.len()` entries of `tr`, and each
        // part outlives the call. Without `rx_buf` nothing is written.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), message as _, tr.as_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct GpioV2LineAttribute {
    id: u32,
    padding: u32,
    value: u64,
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
    pub id: u32,
    pub offset: u32,
    pub seqno: u32,
    pub line_seqno: u32,
    padding: [u32; 6],
}

const _: () = assert!(std::mem::size_of::<GpioV2LineConfig>() == 272);
const _: () = assert!(std::mem::size_of::<GpioV2LineRequest>() == 592);
const _: () = assert!(std::mem::size_of::<GpioV2LineEvent>() == 48);

const GPIO_V2_GET_LINE_IOCTL: libc::c_ulong = 0xC250_B407;
const GPIO_V2_LINE_SET_CONFIG_IOCTL: libc::c_ulong = 0xC110_B40D;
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
pub const EVENTS_PER_READ: usize = 64;
pub const GPIO_EVENT_FALLING: u32 = 2;

pub struct GpioLine {
    file: File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineMode {
    Input,
    /// The pull stays after the line is given back.
    InputPullUp,
    InputPullDown,
    InputRising,
    InputBothEdges,
    Output(bool),
}

impl GpioLine {
    pub fn request(offset: u32, mode: LineMode, consumer: &str) -> io::Result<Self> {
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
            LineMode::InputRising => {
                req.config.flags = GPIO_V2_LINE_FLAG_INPUT | GPIO_V2_LINE_FLAG_EDGE_RISING;
            }
            LineMode::InputBothEdges => {
                req.config.flags = GPIO_V2_LINE_FLAG_INPUT
                    | GPIO_V2_LINE_FLAG_EDGE_RISING
                    | GPIO_V2_LINE_FLAG_EDGE_FALLING;
                // The most that the kernel gives. It cuts a larger number down to this.
                req.event_buffer_size = 1024;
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
        // SAFETY: `req` matches Linux `struct gpio_v2_line_request` (592 bytes).
        let rc = unsafe { libc::ioctl(chip.as_raw_fd(), GPIO_V2_GET_LINE_IOCTL as _, &mut req) };
        if rc < 0 || req.fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: kernel returned a new owned file descriptor on success.
        let file = unsafe { File::from_raw_fd(req.fd) };
        Ok(Self { file })
    }

    pub fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }

    pub fn get(&self) -> io::Result<bool> {
        let mut v = GpioV2LineValues { bits: 0, mask: 1 };
        // SAFETY: `v` matches `struct gpio_v2_line_values`.
        let rc = unsafe { libc::ioctl(self.fd(), GPIO_V2_LINE_GET_VALUES_IOCTL as _, &mut v) };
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
        // SAFETY: `v` matches `struct gpio_v2_line_values`.
        let rc = unsafe { libc::ioctl(self.fd(), GPIO_V2_LINE_SET_VALUES_IOCTL as _, &mut v) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Stops driving the line. It keeps this direction after the drop too.
    pub fn make_input(&self) -> io::Result<()> {
        make_input_fd(self.fd())
    }

    pub fn set_nonblocking(&self) -> io::Result<()> {
        // SAFETY: `self.fd()` is a valid open file descriptor owned by `self.file`.
        unsafe {
            let flags = libc::fcntl(self.fd(), libc::F_GETFL);
            if flags < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::fcntl(self.fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub fn poll_readable(&self, timeout_ms: i32) -> io::Result<bool> {
        let mut fds = libc::pollfd {
            fd: self.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid `pollfd`.
        let rc = unsafe { libc::poll(&mut fds, 1, timeout_ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(err);
        }
        Ok(rc > 0 && (fds.revents & libc::POLLIN) != 0)
    }

    /// For a line with edge detection. Takes the edge, so that the next call waits for another one.
    pub fn wait_for_edge(&mut self, limit: Duration) -> bool {
        let start = Instant::now();
        loop {
            let left = limit.saturating_sub(start.elapsed());
            let mut fds = libc::pollfd {
                fd: self.fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid `pollfd`.
            match unsafe { libc::poll(&mut fds, 1, left.as_millis() as i32) } {
                0 => return false,
                n if n > 0 => return self.read_events(&mut Vec::new()).is_ok_and(|n| n > 0),
                _ if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted => {
                    return false;
                }
                _ => {}
            }
        }
    }

    /// Adds up to `EVENTS_PER_READ` edges to `out`.
    pub fn read_events(&mut self, out: &mut Vec<GpioV2LineEvent>) -> io::Result<usize> {
        let mut raw = [GpioV2LineEvent::default(); EVENTS_PER_READ];
        // SAFETY: `GpioV2LineEvent` is `#[repr(C)]` plain integers with no padding invariants.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(raw.as_mut_ptr() as *mut u8, std::mem::size_of_val(&raw))
        };
        let n = self.file.read(bytes)?;
        let k = n / std::mem::size_of::<GpioV2LineEvent>();
        out.extend_from_slice(&raw[..k]);
        Ok(k)
    }
}

/// Only one ioctl, so that a signal handler may call it.
pub(crate) fn make_input_fd(fd: i32) -> io::Result<()> {
    let mut config = GpioV2LineConfig {
        flags: GPIO_V2_LINE_FLAG_INPUT,
        ..Default::default()
    };
    // SAFETY: `config` matches `struct gpio_v2_line_config` (272 bytes).
    let rc = unsafe { libc::ioctl(fd, GPIO_V2_LINE_SET_CONFIG_IOCTL as _, &mut config) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Drive low briefly and switch back to input so BCM2835/2837 pads do not stay latched high.
pub fn release_as_input(offset: u32) {
    drop(GpioLine::request(
        offset,
        LineMode::Output(false),
        "cz-cap-release-lo",
    ));
    drop(GpioLine::request(offset, LineMode::Input, "cz-cap-release"));
}

pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid mutable `timespec`.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

pub trait I2cBus {
    fn read_reg(&mut self, reg: u8) -> io::Result<u8>;
    fn write_reg(&mut self, reg: u8, val: u8) -> io::Result<()>;
}

#[repr(C)]
struct I2cMsg {
    addr: u16,
    flags: u16,
    len: u16,
    buf: *mut u8,
}

#[repr(C)]
struct I2cRdwrIoctlData {
    msgs: *mut I2cMsg,
    nmsgs: u32,
}

const _: () = assert!(std::mem::size_of::<I2cMsg>() == 16);
const _: () = assert!(std::mem::size_of::<I2cRdwrIoctlData>() == 16);

const I2C_SLAVE: libc::c_ulong = 0x0703;
const I2C_FUNCS: libc::c_ulong = 0x0705;
const I2C_SLAVE_FORCE: libc::c_ulong = 0x0706;
const I2C_RDWR: libc::c_ulong = 0x0707;
const I2C_SMBUS: libc::c_ulong = 0x0720;
const I2C_M_RD: u16 = 0x0001;

const SMBUS_WRITE: u8 = 0;
const SMBUS_READ: u8 = 1;
const SMBUS_QUICK: u32 = 0;
const SMBUS_BYTE: u32 = 1;
const SMBUS_BYTE_DATA: u32 = 2;
const FUNC_SMBUS_QUICK: libc::c_ulong = 0x0001_0000;

#[repr(C)]
struct I2cSmbusIoctlData {
    read_write: u8,
    command: u8,
    size: u32,
    data: *mut u8,
}

const _: () = assert!(std::mem::size_of::<I2cSmbusIoctlData>() == 16);

/// Single SMBus transfers, for looking at a bus without knowing its chips.
pub struct SmbusDev {
    file: File,
}

impl SmbusDev {
    pub fn open(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        Ok(Self { file })
    }

    fn set_address(&self, request: libc::c_ulong, addr: u16) -> io::Result<()> {
        // SAFETY: both requests take the address by value.
        let rc = unsafe {
            libc::ioctl(
                self.file.as_raw_fd(),
                request as _,
                libc::c_ulong::from(addr),
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Fails with `EBUSY` when a kernel driver owns the address.
    pub fn select(&self, addr: u16) -> io::Result<()> {
        self.set_address(I2C_SLAVE, addr)
    }

    /// Also takes an address that a kernel driver owns. For reads without side effects only.
    pub fn select_forced(&self, addr: u16) -> io::Result<()> {
        self.set_address(I2C_SLAVE_FORCE, addr)
    }

    /// Whether the adapter can send an address without data.
    pub fn has_quick(&self) -> bool {
        let mut funcs: libc::c_ulong = 0;
        // SAFETY: `I2C_FUNCS` writes one `unsigned long`.
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), I2C_FUNCS as _, &mut funcs) };
        rc >= 0 && funcs & FUNC_SMBUS_QUICK != 0
    }

    fn transfer(&self, read_write: u8, command: u8, size: u32) -> io::Result<u8> {
        // `union i2c_smbus_data` is 34 bytes.
        let mut data = [0u8; 34];
        let mut args = I2cSmbusIoctlData {
            read_write,
            command,
            size,
            data: data.as_mut_ptr(),
        };
        // SAFETY: `args` and `data` live for the duration of the synchronous ioctl.
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), I2C_SMBUS as _, &mut args) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(data[0])
    }

    pub fn write_quick(&self) -> io::Result<()> {
        self.transfer(SMBUS_WRITE, 0, SMBUS_QUICK).map(drop)
    }

    pub fn read_byte(&self) -> io::Result<u8> {
        self.transfer(SMBUS_READ, 0, SMBUS_BYTE)
    }

    pub fn read_byte_data(&self, reg: u8) -> io::Result<u8> {
        self.transfer(SMBUS_READ, reg, SMBUS_BYTE_DATA)
    }
}

pub struct I2cDev {
    file: File,
    addr: u16,
}

impl I2cDev {
    pub fn open(path: &str, addr: u16) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        Ok(Self { file, addr })
    }

    pub fn addr(&self) -> u16 {
        self.addr
    }
}

impl I2cBus for I2cDev {
    fn read_reg(&mut self, reg: u8) -> io::Result<u8> {
        let mut reg_buf = [reg];
        let mut val_buf = [0u8];
        let mut msgs = [
            I2cMsg {
                addr: self.addr,
                flags: 0,
                len: 1,
                buf: reg_buf.as_mut_ptr(),
            },
            I2cMsg {
                addr: self.addr,
                flags: I2C_M_RD,
                len: 1,
                buf: val_buf.as_mut_ptr(),
            },
        ];
        let mut data = I2cRdwrIoctlData {
            msgs: msgs.as_mut_ptr(),
            nmsgs: 2,
        };
        // SAFETY: `msgs` and buffers live for the duration of the synchronous `I2C_RDWR` ioctl.
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), I2C_RDWR as _, &mut data) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        if rc != 2 {
            return Err(io::Error::other(format!("short I2C read: {rc}/2 msgs")));
        }
        Ok(val_buf[0])
    }

    fn write_reg(&mut self, reg: u8, val: u8) -> io::Result<()> {
        let mut buf = [reg, val];
        let mut msgs = [I2cMsg {
            addr: self.addr,
            flags: 0,
            len: 2,
            buf: buf.as_mut_ptr(),
        }];
        let mut data = I2cRdwrIoctlData {
            msgs: msgs.as_mut_ptr(),
            nmsgs: 1,
        };
        // SAFETY: `msgs` and `buf` live for the duration of the synchronous `I2C_RDWR` ioctl.
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), I2C_RDWR as _, &mut data) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        if rc != 1 {
            return Err(io::Error::other(format!("short I2C write: {rc}/1 msgs")));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct MockI2c(BTreeMap<u8, u8>);

    impl I2cBus for MockI2c {
        fn read_reg(&mut self, reg: u8) -> io::Result<u8> {
            self.0
                .get(&reg)
                .copied()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no reg"))
        }

        fn write_reg(&mut self, reg: u8, val: u8) -> io::Result<()> {
            self.0.insert(reg, val);
            Ok(())
        }
    }

    #[test]
    fn uapi_struct_sizes_match_linux_arm64() {
        assert_eq!(std::mem::size_of::<SpiIocTransfer>(), 32);
        assert_eq!(std::mem::size_of::<GpioV2LineConfig>(), 272);
        assert_eq!(std::mem::size_of::<GpioV2LineRequest>(), 592);
        assert_eq!(std::mem::size_of::<GpioV2LineEvent>(), 48);
        assert_eq!(std::mem::size_of::<I2cMsg>(), 16);
        assert_eq!(std::mem::size_of::<I2cRdwrIoctlData>(), 16);
    }

    #[test]
    fn mock_i2c_round_trips() {
        let mut bus = MockI2c(BTreeMap::new());
        bus.write_reg(0x03, 0x55).unwrap();
        assert_eq!(bus.read_reg(0x03).unwrap(), 0x55);
    }

    #[test]
    fn nonblocking_gpio_event_drain_uses_wouldblock_and_poll() {
        use std::io::Write;
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid two-element `c_int` array.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: `pipe` returned two new file descriptors.
        let mut line = GpioLine {
            file: unsafe { File::from_raw_fd(fds[0]) },
        };
        // SAFETY: `fds[1]` is the write end of the pipe.
        let mut tx = unsafe { File::from_raw_fd(fds[1]) };

        line.set_nonblocking().unwrap();
        assert!(!line.poll_readable(0).unwrap());
        let mut out = Vec::new();
        assert_eq!(
            line.read_events(&mut out).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        let ev = GpioV2LineEvent {
            timestamp_ns: 123_456_789,
            id: GPIO_EVENT_RISING,
            offset: 15,
            seqno: 1,
            line_seqno: 1,
            padding: [0; 6],
        };
        // SAFETY: `GpioV2LineEvent` is `#[repr(C)]` plain integers.
        let raw = unsafe {
            std::slice::from_raw_parts(
                (&ev as *const GpioV2LineEvent).cast::<u8>(),
                std::mem::size_of::<GpioV2LineEvent>(),
            )
        };
        tx.write_all(raw).unwrap();
        assert!(line.poll_readable(10).unwrap());
        assert_eq!(line.read_events(&mut out).unwrap(), 1);
        assert_eq!(out[0].timestamp_ns, 123_456_789);
        assert_eq!(out[0].id, GPIO_EVENT_RISING);
    }
}
