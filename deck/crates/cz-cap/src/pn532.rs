use std::collections::{BTreeMap, VecDeque};
use std::ffi::{CStr, CString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::passive_enabled;
use crate::st25::{
    air_pack_bits, air_unpack_bits, classify_nfc_a, crc_a, odd_parity_bit, parse_ats_params,
    IsoDepState, NfcBackend, NfcProtocol, Pn532Status, RawNfcAFrame, SelectedNfcA, SelectedNfcB,
    SelectedNfcF,
};

pub const DEFAULT_PTY_PATH: &str = "/run/cz-nfc/pn532";

/// Set by `libnfc`'s `uart_open()` in `termios.c_iflag` to claim the port for itself.
/// Linux on arm64 keeps this high bit, so a client that is killed leaves the port claimed.
pub const CCLAIMED: libc::tcflag_t = 0x8000_0000;

pub const PN532_ACK: [u8; 6] = [0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00];
pub const PN532_NACK: [u8; 6] = [0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00];
pub const PN532_ERROR_PAYLOAD: [u8; 1] = [0x7F];
pub const PN532_ERROR_FRAME: [u8; 8] = [0x00, 0x00, 0xFF, 0x01, 0xFF, 0x7F, 0x81, 0x00];

const PARAM_AUTO_ATR_RES: u8 = 0x04;
const PARAM_AUTO_RATS: u8 = 0x10;
const DEFAULT_RETRY_TIMEOUT_US: u64 = 102_400;

const CIU_TX_MODE: u16 = 0x6302;
const CIU_RX_MODE: u16 = 0x6303;
const CIU_TX_AUTO: u16 = 0x6305;
const CIU_MIF_NFC: u16 = 0x630C;
const CIU_MANUAL_RCV: u16 = 0x630D;
const CIU_COMMAND: u16 = 0x6331;
const CIU_STATUS2: u16 = 0x6338;
const CIU_FIFO_LEVEL: u16 = 0x633A;
const CIU_CONTROL: u16 = 0x633C;
const CIU_BIT_FRAMING: u16 = 0x633D;

/// Outcome of an interruptible wait slice inside `serve_loop`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WaitOutcome {
    Ready,
    Aborted,
}

fn pn532_timeout_us(code: u8) -> u64 {
    if code == 0 {
        0
    } else {
        100u64 << u32::from(code.min(16) - 1)
    }
}

pub fn default_pty_path() -> PathBuf {
    std::env::var_os("CZ_NFC_PTY_PATH")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_PTY_PATH))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BridgeSnapshot {
    pub pty_path: String,
    pub field_active: bool,
    pub frames: u64,
    pub active_tag: Option<String>,
}

#[derive(Clone, Default)]
pub struct BridgeTelemetry {
    inner: Arc<Mutex<BridgeSnapshot>>,
}

impl BridgeTelemetry {
    pub fn new(pty_path: &Path) -> Self {
        Self {
            inner: Arc::new(Mutex::new(BridgeSnapshot {
                pty_path: pty_path.display().to_string(),
                field_active: false,
                frames: 0,
                active_tag: None,
            })),
        }
    }

    pub fn snapshot(&self) -> BridgeSnapshot {
        self.inner.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn update(&self, field_active: bool, frames: u64, tag: Option<String>) {
        if let Ok(mut g) = self.inner.lock() {
            g.field_active = field_active;
            g.frames = frames;
            if tag.is_some() {
                g.active_tag = tag;
            }
        }
    }

    pub fn set_field(&self, field_active: bool) {
        if let Ok(mut g) = self.inner.lock() {
            g.field_active = field_active;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HsuEvent {
    Ack,
    Nack,
    Command { cmd: u8, args: Vec<u8> },
}

#[derive(Default)]
pub struct HsuParser {
    buf: Vec<u8>,
}

impl HsuParser {
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<HsuEvent> {
        self.buf.extend_from_slice(bytes);
        if self.buf.len() > 4096 {
            let drain = self.buf.len() - 1024;
            self.buf.drain(..drain);
        }
        let mut events = Vec::new();
        while let Some(ev) = self.next_event() {
            events.push(ev);
        }
        events
    }

    fn next_event(&mut self) -> Option<HsuEvent> {
        loop {
            let sync = self.buf.windows(2).position(|w| w == [0x00, 0xFF])?;
            if sync > 1 {
                self.buf.drain(..sync - 1);
                continue;
            }
            let base = sync;
            if self.buf.len() < base + 4 {
                return None;
            }
            let len = self.buf[base + 2];
            let lcs = self.buf[base + 3];

            if len == 0x00 && lcs == 0xFF {
                let end = (base + 5).min(self.buf.len());
                let consume = if self.buf.get(base + 4) == Some(&0x00) {
                    base + 5
                } else {
                    end
                };
                self.buf.drain(..consume);
                return Some(HsuEvent::Ack);
            }
            if len == 0xFF && lcs == 0x00 {
                let end = (base + 5).min(self.buf.len());
                let consume = if self.buf.get(base + 4) == Some(&0x00) {
                    base + 5
                } else {
                    end
                };
                self.buf.drain(..consume);
                return Some(HsuEvent::Nack);
            }

            let (hdr_len, payload_len) = if len == 0xFF && lcs == 0xFF {
                if self.buf.len() < base + 7 {
                    return None;
                }
                let lenm = self.buf[base + 4];
                let lenl = self.buf[base + 5];
                let lcs_ext = self.buf[base + 6];
                if lenm.wrapping_add(lenl).wrapping_add(lcs_ext) != 0 {
                    self.buf.drain(..base + 2);
                    continue;
                }
                let plen = ((lenm as usize) << 8) | (lenl as usize);
                if plen == 0 || plen > 512 {
                    self.buf.drain(..base + 2);
                    continue;
                }
                (7usize, plen)
            } else {
                if len == 0 || len.wrapping_add(lcs) != 0 {
                    self.buf.drain(..base + 2);
                    continue;
                }
                (4usize, len as usize)
            };

            let frame_end = base + hdr_len + payload_len + 1;
            if self.buf.len() < frame_end {
                return None;
            }
            let payload = &self.buf[base + hdr_len..base + hdr_len + payload_len];
            let dcs = self.buf[base + hdr_len + payload_len];
            let sum = payload
                .iter()
                .fold(0u8, |acc, &b| acc.wrapping_add(b))
                .wrapping_add(dcs);
            if sum != 0 || payload[0] != 0xD4 || payload.len() < 2 {
                self.buf.drain(..base + 2);
                continue;
            }
            let cmd = payload[1];
            let args = payload[2..].to_vec();
            let consume = if self.buf.get(frame_end) == Some(&0x00) {
                frame_end + 1
            } else {
                frame_end
            };
            self.buf.drain(..consume);
            return Some(HsuEvent::Command { cmd, args });
        }
    }
}

pub fn encode_pn532_frame(payload: &[u8]) -> Vec<u8> {
    let sum = payload.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    let dcs = (!sum).wrapping_add(1);
    if payload.len() <= 254 {
        let len = payload.len() as u8;
        let lcs = (!len).wrapping_add(1);
        let mut out = Vec::with_capacity(payload.len() + 7);
        out.extend_from_slice(&[0x00, 0x00, 0xFF, len, lcs]);
        out.extend_from_slice(payload);
        out.extend_from_slice(&[dcs, 0x00]);
        out
    } else {
        let lenm = ((payload.len() >> 8) & 0xFF) as u8;
        let lenl = (payload.len() & 0xFF) as u8;
        let lcs = (!lenm.wrapping_add(lenl)).wrapping_add(1);
        let mut out = Vec::with_capacity(payload.len() + 10);
        out.extend_from_slice(&[0x00, 0x00, 0xFF, 0xFF, 0xFF, lenm, lenl, lcs]);
        out.extend_from_slice(payload);
        out.extend_from_slice(&[dcs, 0x00]);
        out
    }
}

#[derive(Clone, Debug)]
enum ActiveTarget {
    NfcA {
        info: SelectedNfcA,
        isodep: Option<IsoDepState>,
    },
    NfcB {
        info: SelectedNfcB,
    },
    NfcF {
        info: SelectedNfcF,
    },
}

impl ActiveTarget {
    fn summary(&self) -> String {
        match self {
            Self::NfcA { info, isodep } => {
                let kind = if isodep.is_some() {
                    "ISO-DEP (4A)".to_string()
                } else {
                    classify_nfc_a(info.atqa, info.sak, None)
                };
                format!("{kind} {}", fmt_colon(&info.uid))
            }
            Self::NfcB { info } => format!("ISO14443-B {}", fmt_colon(&info.atqb[1..5])),
            Self::NfcF { info } => format!("FeliCa {}", fmt_colon(&info.idm)),
        }
    }
}

fn fmt_colon(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

pub struct Pn532Engine<B: NfcBackend> {
    pub backend: B,
    params: u8,
    last_err: u8,
    max_passive_retries: u8,
    retry_timeout_us: u64,
    ciu_regs: BTreeMap<u16, u8>,
    active_target: Option<ActiveTarget>,
    last_tag_summary: Option<String>,
    frames: u64,
}

impl<B: NfcBackend> Pn532Engine<B> {
    pub fn new(backend: B) -> Self {
        let mut engine = Self {
            backend,
            params: PARAM_AUTO_ATR_RES | PARAM_AUTO_RATS,
            last_err: 0,
            max_passive_retries: 0xFF,
            retry_timeout_us: DEFAULT_RETRY_TIMEOUT_US,
            ciu_regs: BTreeMap::new(),
            active_target: None,
            last_tag_summary: None,
            frames: 0,
        };
        engine.reset_ciu_defaults();
        engine
    }

    fn reset_ciu_defaults(&mut self) {
        self.ciu_regs.clear();
        self.ciu_regs.insert(CIU_TX_MODE, 0x80);
        self.ciu_regs.insert(CIU_RX_MODE, 0x80);
        self.ciu_regs.insert(CIU_TX_AUTO, 0x00);
        self.ciu_regs.insert(CIU_MIF_NFC, 0x62);
        self.ciu_regs.insert(CIU_MANUAL_RCV, 0x00);
        self.ciu_regs.insert(CIU_COMMAND, 0x00);
        self.ciu_regs.insert(CIU_STATUS2, 0x00);
        self.ciu_regs.insert(CIU_FIFO_LEVEL, 0x00);
        self.ciu_regs.insert(CIU_CONTROL, 0x10);
        self.ciu_regs.insert(CIU_BIT_FRAMING, 0x00);
    }

    fn clear_target_framing_state(&mut self) {
        self.ciu_regs.insert(CIU_MANUAL_RCV, 0x00);
        self.ciu_regs.insert(CIU_BIT_FRAMING, 0x00);
        self.ciu_regs.insert(CIU_CONTROL, 0x10);
        let st2 = self.reg(CIU_STATUS2) & !0x08;
        self.ciu_regs.insert(CIU_STATUS2, st2);
    }

    fn reg(&self, addr: u16) -> u8 {
        self.ciu_regs.get(&addr).copied().unwrap_or(0x00)
    }

    pub fn field_active(&self) -> bool {
        self.backend.field_active()
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn last_tag_summary(&self) -> Option<String> {
        self.last_tag_summary.clone()
    }

    pub fn on_client_disconnect(&mut self) {
        self.active_target = None;
        self.reset_ciu_defaults();
        self.params = PARAM_AUTO_ATR_RES | PARAM_AUTO_RATS;
        self.max_passive_retries = 0xFF;
        self.retry_timeout_us = DEFAULT_RETRY_TIMEOUT_US;
        self.backend.set_field(false);
    }

    pub fn chip_answers(&mut self) -> bool {
        self.backend.answers()
    }

    pub fn enforce_passive(&mut self) {
        if self.backend.field_active() && passive_enabled() {
            self.active_target = None;
            self.clear_target_framing_state();
            self.backend.set_field(false);
        }
    }

    fn status_reply(&mut self, resp_cmd: u8, st: Pn532Status) -> Vec<u8> {
        self.last_err = st as u8;
        vec![0xD5, resp_cmd, st as u8]
    }

    fn error_frame_reply(&mut self, st: Pn532Status) -> Vec<u8> {
        self.last_err = st as u8;
        PN532_ERROR_PAYLOAD.to_vec()
    }

    pub fn handle_command(&mut self, cmd: u8, args: &[u8]) -> Vec<u8> {
        // Direct unit-test entrypoint without an external PTY abort channel.
        let mut nonblocking = |_dur: Duration| WaitOutcome::Ready;
        self.handle_command_inner(cmd, args, false, &mut nonblocking)
            .unwrap_or_else(|| self.error_frame_reply(Pn532Status::Timeout))
    }

    pub fn handle_command_with_wait<F>(
        &mut self,
        cmd: u8,
        args: &[u8],
        wait_fn: &mut F,
    ) -> Option<Vec<u8>>
    where
        F: FnMut(Duration) -> WaitOutcome,
    {
        self.handle_command_inner(cmd, args, true, wait_fn)
    }

    fn handle_command_inner<F>(
        &mut self,
        cmd: u8,
        args: &[u8],
        allow_blocking_poll: bool,
        wait_fn: &mut F,
    ) -> Option<Vec<u8>>
    where
        F: FnMut(Duration) -> WaitOutcome,
    {
        self.frames = self.frames.saturating_add(1);
        self.enforce_passive();
        let resp_cmd = cmd.wrapping_add(1);

        let reply = match cmd {
            // Diagnose
            0x00 => {
                let Some(&test_no) = args.first() else {
                    return Some(self.status_reply(resp_cmd, Pn532Status::InvalidCmd));
                };
                match test_no {
                    // Communication line test: an echo
                    0x00 => {
                        let mut out = Vec::with_capacity(2 + args.len());
                        out.extend_from_slice(&[0xD5, resp_cmd]);
                        out.extend_from_slice(args);
                        out
                    }
                    // ROM and RAM test
                    0x01 | 0x02 => vec![0xD5, resp_cmd, 0x00],
                    // Is the ISO14443-4 card still there?
                    0x06 => {
                        let st = match &self.active_target {
                            Some(ActiveTarget::NfcA {
                                isodep: Some(iso), ..
                            }) => self
                                .backend
                                .isodep_presence(NfcProtocol::NfcA, iso)
                                .err()
                                .unwrap_or(Pn532Status::Ok),
                            Some(ActiveTarget::NfcB { info }) => self
                                .backend
                                .isodep_presence(NfcProtocol::NfcB, &info.isodep)
                                .err()
                                .unwrap_or(Pn532Status::Ok),
                            Some(ActiveTarget::NfcA { info, isodep: None }) => {
                                match self.backend.select_nfc_a(
                                    true,
                                    Some(&cascade_uid(&info.uid)),
                                    true,
                                ) {
                                    Some(_) => Pn532Status::Ok,
                                    None => Pn532Status::Timeout,
                                }
                            }
                            _ => Pn532Status::Timeout,
                        };
                        self.status_reply(resp_cmd, st)
                    }
                    _ => self.status_reply(resp_cmd, Pn532Status::InvalidCmd),
                }
            }
            // GetFirmwareVersion: PN532 v1.6, ISO14443A + ISO14443B + ISO18092
            0x02 => vec![0xD5, resp_cmd, 0x32, 0x01, 0x06, 0x07],
            // GetGeneralStatus
            0x04 => {
                let field = u8::from(self.backend.field_active());
                match &self.active_target {
                    Some(ActiveTarget::NfcA { .. }) => {
                        vec![
                            0xD5,
                            resp_cmd,
                            self.last_err,
                            field,
                            0x01,
                            0x01,
                            0x00,
                            0x00,
                            0x00,
                            0x80,
                        ]
                    }
                    Some(ActiveTarget::NfcB { .. }) => {
                        vec![
                            0xD5,
                            resp_cmd,
                            self.last_err,
                            field,
                            0x01,
                            0x01,
                            0x00,
                            0x00,
                            0x03,
                            0x80,
                        ]
                    }
                    Some(ActiveTarget::NfcF { info }) => {
                        let br = if info.baud_424 { 0x02 } else { 0x01 };
                        vec![
                            0xD5,
                            resp_cmd,
                            self.last_err,
                            field,
                            0x01,
                            0x01,
                            br,
                            br,
                            0x10,
                            0x80,
                        ]
                    }
                    None => vec![0xD5, resp_cmd, self.last_err, field, 0x00, 0x80],
                }
            }
            // ReadRegister (no status byte in PN532 reply; malformed length returns Error Frame)
            0x06 => {
                if args.is_empty() || !args.len().is_multiple_of(2) {
                    return Some(self.error_frame_reply(Pn532Status::InvalidCmd));
                }
                let mut out = Vec::with_capacity(2 + args.len() / 2);
                out.extend_from_slice(&[0xD5, resp_cmd]);
                for pair in args.chunks_exact(2) {
                    let addr = u16::from_be_bytes([pair[0], pair[1]]);
                    out.push(self.reg(addr));
                }
                out
            }
            // WriteRegister (no status byte in PN532 reply; malformed length returns Error Frame)
            0x08 => {
                if args.is_empty() || !args.len().is_multiple_of(3) {
                    return Some(self.error_frame_reply(Pn532Status::InvalidCmd));
                }
                for trip in args.chunks_exact(3) {
                    let addr = u16::from_be_bytes([trip[0], trip[1]]);
                    self.ciu_regs.insert(addr, trip[2]);
                }
                vec![0xD5, resp_cmd]
            }
            // ReadGPIO / WriteGPIO
            0x0C => vec![0xD5, resp_cmd, 0x00, 0x00, 0x00],
            0x0E => vec![0xD5, resp_cmd],
            // SetSerialBaudRate: virtual PTY ignores UART baud rate changes
            0x10 => {
                if args.first().is_some_and(|&br| br > 0x08) {
                    self.status_reply(resp_cmd, Pn532Status::InvalidParam)
                } else {
                    self.status_reply(resp_cmd, Pn532Status::Ok)
                }
            }
            // SetParameters
            0x12 => {
                if let Some(&flags) = args.first() {
                    self.params = flags;
                }
                vec![0xD5, resp_cmd]
            }
            // SAMConfiguration
            0x14 => vec![0xD5, resp_cmd],
            // PowerDown
            0x16 => {
                self.active_target = None;
                self.clear_target_framing_state();
                self.backend.set_field(false);
                self.status_reply(resp_cmd, Pn532Status::Ok)
            }
            // RFConfiguration
            0x32 => {
                match args.first().copied() {
                    Some(0x01) => {
                        let on = args.get(1).copied().unwrap_or(0) & 0x01 != 0;
                        if !on {
                            self.active_target = None;
                            self.clear_target_framing_state();
                        }
                        self.backend.set_field(on);
                    }
                    Some(0x02) => {
                        if let Some(&retry_code) = args.get(3) {
                            self.retry_timeout_us = pn532_timeout_us(retry_code);
                        }
                    }
                    Some(0x05) => {
                        if let Some(&passive_retries) = args.get(3) {
                            self.max_passive_retries = passive_retries;
                        }
                    }
                    _ => {}
                }
                vec![0xD5, resp_cmd]
            }
            // InDataExchange
            0x40 => self.handle_in_data_exchange(resp_cmd, args),
            // InCommunicateThru
            0x42 => self.handle_in_communicate_thru(resp_cmd, args),
            // InDeselect
            0x44 => {
                match self.active_target.take() {
                    Some(ActiveTarget::NfcA {
                        isodep: Some(iso), ..
                    }) => {
                        self.backend.isodep_deselect_cid(NfcProtocol::NfcA, iso.cid);
                        self.backend.halt_nfc_a();
                    }
                    Some(ActiveTarget::NfcA { isodep: None, .. }) => {
                        self.backend.halt_nfc_a();
                    }
                    Some(ActiveTarget::NfcB { info }) => {
                        self.backend
                            .isodep_deselect_cid(NfcProtocol::NfcB, info.isodep.cid);
                    }
                    _ => {}
                }
                self.clear_target_framing_state();
                self.status_reply(resp_cmd, Pn532Status::Ok)
            }
            // InListPassiveTarget
            0x4A => {
                return self.handle_in_list_passive_target(
                    resp_cmd,
                    args,
                    allow_blocking_poll,
                    wait_fn,
                );
            }
            // InRelease
            0x52 => {
                self.active_target = None;
                self.clear_target_framing_state();
                self.backend.set_field(false);
                self.status_reply(resp_cmd, Pn532Status::Ok)
            }
            // InSelect
            0x54 => {
                let tg = args.first().copied().unwrap_or(0);
                if tg == 1 && self.active_target.is_some() {
                    self.status_reply(resp_cmd, Pn532Status::Ok)
                } else {
                    self.status_reply(resp_cmd, Pn532Status::InvalidCmd)
                }
            }
            // RFRegulationTest, TgGetTargetStatus (while inactive), TgInitAsTarget:
            // these commands have no status byte in PN532 replies, so reject with Error Frame.
            0x58 | 0x8A | 0x8C => self.error_frame_reply(Pn532Status::InvalidCmd),
            // InAutoPoll
            0x60 => {
                return self.handle_in_autopoll(resp_cmd, args, allow_blocking_poll, wait_fn);
            }
            // Status-bearing unsupported commands (InJumpForPSL, InPSL, InATR, InJumpForDEP, TgGetData, etc.)
            _ => self.status_reply(resp_cmd, Pn532Status::InvalidCmd),
        };
        Some(reply)
    }

    fn poll_passive_target_once(&mut self, resp_cmd: u8, br_ty: u8, init_data: &[u8]) -> Vec<u8> {
        match br_ty {
            // 106 kbps ISO/IEC 14443 Type A
            0x00 => {
                let prev = self.active_target.take();
                if let Some(ActiveTarget::NfcA {
                    isodep: Some(iso), ..
                }) = &prev
                {
                    self.backend.isodep_deselect_cid(NfcProtocol::NfcA, iso.cid);
                }
                let use_wupa = !init_data.is_empty();
                let cascaded = (!init_data.is_empty()).then_some(init_data);
                let Some(sel) = self
                    .backend
                    .select_nfc_a(use_wupa, cascaded, prev.is_some())
                else {
                    return vec![0xD5, resp_cmd, 0x00];
                };

                // Real PN532 silicon sets framing registers when selecting a target, and libnfc reads them back.
                self.ciu_regs.insert(CIU_TX_MODE, 0x80);
                self.ciu_regs.insert(CIU_RX_MODE, 0x80);
                self.clear_target_framing_state();

                // The PN532 gives SENS_RES in the opposite byte order of the ATQA on air.
                let mut out = Vec::with_capacity(16 + sel.uid.len());
                out.extend_from_slice(&[
                    0xD5,
                    resp_cmd,
                    0x01,
                    0x01,
                    sel.atqa[1],
                    sel.atqa[0],
                    sel.sak,
                    sel.uid.len() as u8,
                ]);
                out.extend_from_slice(&sel.uid);

                let mut isodep = None;
                if (self.params & PARAM_AUTO_RATS) != 0 && (sel.sak & 0x20) != 0 {
                    if let Ok((mut ats, iso)) = self.backend.rats() {
                        if !ats.is_empty() {
                            ats[0] = ats.len() as u8;
                            out.extend_from_slice(&ats);
                        }
                        isodep = Some(iso);
                    }
                }

                let active = ActiveTarget::NfcA { info: sel, isodep };
                self.last_tag_summary = Some(active.summary());
                self.active_target = Some(active);
                out
            }
            // 212 / 424 kbps FeliCa
            0x01 | 0x02 => {
                self.active_target = None;
                let baud_424 = br_ty == 0x02;
                let Some(sel) = self.backend.select_nfc_f(baud_424, init_data) else {
                    return vec![0xD5, resp_cmd, 0x00];
                };
                let mode_byte = if baud_424 { 0xA2 } else { 0x92 };
                self.ciu_regs.insert(CIU_TX_MODE, mode_byte);
                self.ciu_regs.insert(CIU_RX_MODE, mode_byte);
                self.clear_target_framing_state();
                let mut out = Vec::with_capacity(4 + sel.sensf_res.len());
                out.extend_from_slice(&[0xD5, resp_cmd, 0x01, 0x01]);
                out.extend_from_slice(&sel.sensf_res);
                let active = ActiveTarget::NfcF { info: sel };
                self.last_tag_summary = Some(active.summary());
                self.active_target = Some(active);
                out
            }
            // 106 kbps ISO/IEC 14443-3B + ATTRIB
            0x03 => {
                self.active_target = None;
                let afi = init_data.first().copied().unwrap_or(0x00);
                let Some(sel) = self.backend.select_nfc_b(afi) else {
                    return vec![0xD5, resp_cmd, 0x00];
                };
                self.ciu_regs.insert(CIU_TX_MODE, 0x83);
                self.ciu_regs.insert(CIU_RX_MODE, 0x83);
                self.clear_target_framing_state();
                let mut out = Vec::with_capacity(17 + sel.attrib_res.len());
                out.extend_from_slice(&[0xD5, resp_cmd, 0x01, 0x01]);
                out.extend_from_slice(&sel.atqb);
                out.push(sel.attrib_res.len() as u8);
                out.extend_from_slice(&sel.attrib_res);
                let active = ActiveTarget::NfcB { info: sel };
                self.last_tag_summary = Some(active.summary());
                self.active_target = Some(active);
                out
            }
            // nfc-list also asks for Jewel (0x04), and expects "no target" rather than an error.
            _ => vec![0xD5, resp_cmd, 0x00],
        }
    }

    fn handle_in_list_passive_target<F>(
        &mut self,
        resp_cmd: u8,
        args: &[u8],
        allow_blocking_poll: bool,
        wait_fn: &mut F,
    ) -> Option<Vec<u8>>
    where
        F: FnMut(Duration) -> WaitOutcome,
    {
        if args.len() < 2 || args[0] == 0 {
            return Some(vec![0xD5, resp_cmd, 0x00]);
        }
        let br_ty = args[1];
        let init_data = &args[2..];
        if br_ty > 0x03 {
            return Some(vec![0xD5, resp_cmd, 0x00]);
        }

        let first = self.poll_passive_target_once(resp_cmd, br_ty, init_data);
        if first.get(2) == Some(&0x01)
            || self.max_passive_retries == 0
            || !allow_blocking_poll
            || passive_enabled()
        {
            return Some(first);
        }

        // Keep NP_INFINITE_SELECT=false (MxRtyPassiveActivation <= 2) fast for multi-modulation
        // scans like nfc-list, while giving default / explicit multi-retry callers an abortable
        // window bounded well inside libnfc's 300 ms UART select() timeout.
        let (max_extra_tries, slice_wait, budget) = if self.max_passive_retries <= 2 {
            (
                usize::from(self.max_passive_retries),
                Duration::from_millis(2),
                Duration::from_millis(15),
            )
        } else {
            let budget_us = if self.retry_timeout_us == 0 {
                25_000
            } else {
                self.retry_timeout_us.clamp(25_000, 200_000)
            };
            let tries = if self.max_passive_retries == 0xFF {
                16usize
            } else {
                usize::from(self.max_passive_retries)
            };
            (
                tries,
                Duration::from_millis(20),
                Duration::from_micros(budget_us),
            )
        };

        let started = Instant::now();
        for _ in 0..max_extra_tries {
            let elapsed = started.elapsed();
            if elapsed >= budget || passive_enabled() {
                break;
            }
            let wait = slice_wait.min(budget - elapsed);
            if wait_fn(wait) == WaitOutcome::Aborted {
                self.enforce_passive();
                return None;
            }
            self.enforce_passive();
            if passive_enabled() {
                break;
            }
            let res = self.poll_passive_target_once(resp_cmd, br_ty, init_data);
            if res.get(2) == Some(&0x01) {
                return Some(res);
            }
        }
        Some(vec![0xD5, resp_cmd, 0x00])
    }

    fn handle_in_autopoll<F>(
        &mut self,
        resp_cmd: u8,
        args: &[u8],
        allow_blocking_poll: bool,
        wait_fn: &mut F,
    ) -> Option<Vec<u8>>
    where
        F: FnMut(Duration) -> WaitOutcome,
    {
        if args.len() < 3 || args[0] == 0 {
            return Some(vec![0xD5, resp_cmd, 0x00]);
        }
        let raw_poll_nr = args[0];
        let infinite = raw_poll_nr == 0xFF && allow_blocking_poll;
        let max_rounds: usize = if raw_poll_nr == 0xFF {
            4
        } else if allow_blocking_poll {
            usize::from(raw_poll_nr)
        } else {
            usize::from(raw_poll_nr.min(4))
        };
        let period_ms = u64::from(args[1].min(0x0F)) * 150;
        let types = &args[2..];

        let mut round = 0usize;
        loop {
            if passive_enabled() {
                self.enforce_passive();
                return Some(vec![0xD5, resp_cmd, 0x00]);
            }
            for &ptt in types {
                // Skip active/passive DEP target types (0x40..0x82); only passive card types 0x00..0x3F apply.
                if (ptt & 0xC0) != 0 {
                    continue;
                }
                let br_ty = match ptt & 0x0F {
                    0x00 => Some(0x00u8),
                    0x01 => Some(0x01u8),
                    0x02 => Some(0x02u8),
                    0x03 => Some(0x03u8),
                    _ => None,
                };
                let Some(br) = br_ty else {
                    continue;
                };
                let listed = self.poll_passive_target_once(0x4B, br, &[]);
                if listed.get(2) == Some(&0x01) && listed.len() > 3 {
                    let tdata = &listed[3..];
                    // If PTT_ISO14443_4A_106 (0x20) matched a non-ISO-4 tag and PTT_MIFARE (0x10)
                    // is also in the requested list, report PTT_MIFARE to match PN532 behavior.
                    let reported_ptt = if ptt == 0x20
                        && matches!(
                            &self.active_target,
                            Some(ActiveTarget::NfcA { info, .. }) if (info.sak & 0x20) == 0
                        )
                        && types.contains(&0x10)
                    {
                        0x10
                    } else {
                        ptt
                    };
                    let mut out = Vec::with_capacity(5 + tdata.len());
                    out.extend_from_slice(&[0xD5, resp_cmd, 0x01, reported_ptt, tdata.len() as u8]);
                    out.extend_from_slice(tdata);
                    return Some(out);
                }
            }

            round = round.saturating_add(1);
            if !infinite && round >= max_rounds {
                break;
            }
            if !allow_blocking_poll {
                continue;
            }
            let mut rem = Duration::from_millis(period_ms.max(20));
            while !rem.is_zero() {
                let slice = rem.min(Duration::from_millis(50));
                if wait_fn(slice) == WaitOutcome::Aborted {
                    self.enforce_passive();
                    return None;
                }
                if passive_enabled() {
                    self.enforce_passive();
                    return Some(vec![0xD5, resp_cmd, 0x00]);
                }
                rem = rem.saturating_sub(slice);
            }
        }
        Some(vec![0xD5, resp_cmd, 0x00])
    }

    fn handle_in_data_exchange(&mut self, resp_cmd: u8, args: &[u8]) -> Vec<u8> {
        let Some((&tg, payload)) = args.split_first() else {
            return self.status_reply(resp_cmd, Pn532Status::InvalidCmd);
        };
        if (tg & 0x3F) != 1 {
            return self.status_reply(resp_cmd, Pn532Status::InvalidCmd);
        }

        let res = match &mut self.active_target {
            Some(ActiveTarget::NfcA {
                isodep: Some(iso), ..
            }) => self
                .backend
                .isodep_transceive(NfcProtocol::NfcA, iso, payload),
            Some(ActiveTarget::NfcA { info, isodep: None }) => {
                let res = self.backend.type2_transceive(payload);
                if payload == [0x60] {
                    if let Ok(ver) = &res {
                        let kind = classify_nfc_a(info.atqa, info.sak, Some(ver));
                        self.last_tag_summary = Some(format!("{kind} {}", fmt_colon(&info.uid)));
                    }
                }
                res
            }
            Some(ActiveTarget::NfcB { info }) => {
                self.backend
                    .isodep_transceive(NfcProtocol::NfcB, &mut info.isodep, payload)
            }
            Some(ActiveTarget::NfcF { info }) => {
                self.backend
                    .raw_nfc_f_transceive(info.baud_424, payload, 25_000)
            }
            None => Err(Pn532Status::TargetReleased),
        };

        match res {
            Ok(data) => {
                self.last_err = 0;
                let mut out = Vec::with_capacity(3 + data.len());
                out.extend_from_slice(&[0xD5, resp_cmd, 0x00]);
                out.extend_from_slice(&data);
                out
            }
            Err(st) => self.status_reply(resp_cmd, st),
        }
    }

    fn handle_in_communicate_thru(&mut self, resp_cmd: u8, args: &[u8]) -> Vec<u8> {
        // nfc-list looks for Thinfilm NFC Barcodes with an empty frame.
        if args.is_empty() {
            return self.status_reply(resp_cmd, Pn532Status::Timeout);
        }

        let manual_rcv = self.reg(CIU_MANUAL_RCV);
        let bit_framing = self.reg(CIU_BIT_FRAMING);
        let raw_parity = (manual_rcv & 0x10) != 0;
        let tx_last_bits = bit_framing & 0x07;

        let tx_mode = self.reg(CIU_TX_MODE);
        let rx_mode = self.reg(CIU_RX_MODE);
        let tx_crc = (tx_mode & 0x80) != 0;
        let rx_crc = (rx_mode & 0x80) != 0;
        let framing = tx_mode & 0x03;

        match framing {
            // ISO14443A 106 kbps (supports hardware CRC, CRC-less, sub-byte 7-bit, and raw 9-bit parity)
            0x00 => {
                if (tx_mode & 0x70) != 0 {
                    return self.status_reply(resp_cmd, Pn532Status::OpNotAllowed);
                }
                if tx_crc && !raw_parity && tx_last_bits != 0 {
                    return self.status_reply(resp_cmd, Pn532Status::OpNotAllowed);
                }
                let tx_bits = if tx_last_bits == 0 {
                    args.len() * 8
                } else {
                    (args.len() - 1) * 8 + usize::from(tx_last_bits)
                };
                let is_hlta = !raw_parity
                    && ((tx_crc && tx_bits == 16 && args == [0x50, 0x00])
                        || (!tx_crc && tx_bits == 32 && args == [0x50, 0x00, 0x57, 0xCD]));
                let default_nrt = match &self.active_target {
                    Some(ActiveTarget::NfcA {
                        isodep: Some(iso), ..
                    }) => iso.fwt_us.max(30_000),
                    _ => 30_000,
                };
                let nrt_us = if tx_bits < 8 || is_hlta {
                    3_000
                } else {
                    default_nrt
                };

                let req = RawNfcAFrame {
                    data: args,
                    tx_bits,
                    tx_crc: tx_crc && !raw_parity,
                    rx_crc: rx_crc && !raw_parity,
                    raw_parity,
                    nrt_us,
                };
                match self.backend.raw_nfc_a_bits_transceive(req) {
                    Ok((data, rx_last_bits)) => {
                        let ctrl = (self.reg(CIU_CONTROL) & !0x07) | (rx_last_bits & 0x07);
                        self.ciu_regs.insert(CIU_CONTROL, ctrl);

                        // Track manual RATS (0xE0) so subsequent ISO-DEP commands know FSC/FWT/CID.
                        let is_rats = !raw_parity
                            && args.first() == Some(&0xE0)
                            && ((tx_crc && args.len() == 2)
                                || (!tx_crc
                                    && args.len() == 4
                                    && crc_a(&args[..2]) == [args[2], args[3]]));
                        let rats_cid = is_rats.then(|| args[1] & 0x0F);
                        if let Some(cid) = rats_cid {
                            let ats_slice = if rx_crc {
                                &data[..]
                            } else if data.len() >= 2 {
                                &data[..data.len() - 2]
                            } else {
                                &[]
                            };
                            if !ats_slice.is_empty() {
                                if let Some(ActiveTarget::NfcA { isodep, .. }) =
                                    &mut self.active_target
                                {
                                    let (fsc, fwt_us) = parse_ats_params(ats_slice);
                                    *isodep = Some(IsoDepState {
                                        block_num: 0,
                                        fsc,
                                        fwt_us,
                                        cid,
                                    });
                                }
                            }
                        }

                        self.last_err = 0;
                        let mut out = Vec::with_capacity(3 + data.len());
                        out.extend_from_slice(&[0xD5, resp_cmd, 0x00]);
                        out.extend_from_slice(&data);
                        out
                    }
                    Err(st) => {
                        let ctrl = self.reg(CIU_CONTROL) & !0x07;
                        self.ciu_regs.insert(CIU_CONTROL, ctrl);
                        self.status_reply(resp_cmd, st)
                    }
                }
            }
            // FeliCa 212 / 424 kbps
            0x02 => {
                if raw_parity || tx_last_bits != 0 || !tx_crc || !rx_crc {
                    return self.status_reply(resp_cmd, Pn532Status::OpNotAllowed);
                }
                let baud_424 = ((tx_mode >> 4) & 0x07) == 0x02;
                match self.backend.raw_nfc_f_transceive(baud_424, args, 25_000) {
                    Ok(data) => {
                        self.last_err = 0;
                        let mut out = Vec::with_capacity(3 + data.len());
                        out.extend_from_slice(&[0xD5, resp_cmd, 0x00]);
                        out.extend_from_slice(&data);
                        out
                    }
                    Err(st) => self.status_reply(resp_cmd, st),
                }
            }
            // ISO14443B (no air parity bits exist in Type-B framing, so CIU_MANUAL_RCV is ignored).
            0x03 => {
                if tx_last_bits != 0 {
                    return self.status_reply(resp_cmd, Pn532Status::OpNotAllowed);
                }
                if !tx_crc || !rx_crc {
                    return self.status_reply(resp_cmd, Pn532Status::Timeout);
                }
                // libnfc pn53x_ISO14443B_4_is_present hardcodes R(NAK) with CID=1 ([0xBA, 0x01]).
                // Translate to CID=0 ([0xB2]) only when the active Type-B target does not use CID.
                let fallback_no_cid = [args[0] & !0x08];
                let wire_args: &[u8] = if args.len() == 2
                    && (args[0] & 0xFE) == 0xBA
                    && args[1] == 0x01
                    && matches!(
                        &self.active_target,
                        Some(ActiveTarget::NfcB { info }) if info.isodep.cid == 0
                    ) {
                    &fallback_no_cid
                } else {
                    args
                };
                match self.backend.raw_nfc_b_transceive(wire_args, 20_000) {
                    Ok(data) => {
                        self.last_err = 0;
                        let mut out = Vec::with_capacity(3 + data.len());
                        out.extend_from_slice(&[0xD5, resp_cmd, 0x00]);
                        out.extend_from_slice(&data);
                        out
                    }
                    Err(st) => self.status_reply(resp_cmd, st),
                }
            }
            _ => self.status_reply(resp_cmd, Pn532Status::OpNotAllowed),
        }
    }
}

pub fn cascade_uid(uid: &[u8]) -> Vec<u8> {
    match uid.len() {
        7 => {
            let mut out = Vec::with_capacity(8);
            out.push(0x88);
            out.extend_from_slice(&uid[..3]);
            out.extend_from_slice(&uid[3..]);
            out
        }
        10 => {
            let mut out = Vec::with_capacity(12);
            out.push(0x88);
            out.extend_from_slice(&uid[..3]);
            out.push(0x88);
            out.extend_from_slice(&uid[3..6]);
            out.extend_from_slice(&uid[6..]);
            out
        }
        _ => uid.to_vec(),
    }
}

#[derive(Clone, Debug)]
pub struct MockNfcBackend {
    pub field: bool,
    pub halted: bool,
    pub random_uid: bool,
    pub random_uid_seq: u8,
    pub magic_step1: bool,
    pub magic_unlocked: bool,
    pub nfc_a: Option<SelectedNfcA>,
    pub ntag_version: [u8; 8],
    pub pages: Vec<[u8; 4]>,
    pub ats: Option<Vec<u8>>,
    pub nfc_b: Option<SelectedNfcB>,
    pub nfc_f: Option<SelectedNfcF>,
    pub apdu_reply: Vec<u8>,
    pub answers: bool,
}

impl Default for MockNfcBackend {
    fn default() -> Self {
        let mut pages = vec![[0u8; 4]; 135];
        pages[0] = [0x04, 0xA1, 0xB2, 0x3C];
        pages[1] = [0xC3, 0xD4, 0xE5, 0xF6];
        pages[2] = [0x11, 0x48, 0x00, 0x00];
        pages[3] = [0xE1, 0x10, 0x3E, 0x00];
        let mut user = vec![0x03, 0x0D, 0xD1, 0x01, 0x09, b'U', 0x04];
        user.extend_from_slice(b"kali.org");
        user.push(0xFE);
        while !user.len().is_multiple_of(4) {
            user.push(0x00);
        }
        for (idx, &chunk) in user.as_chunks::<4>().0.iter().enumerate() {
            pages[4 + idx] = chunk;
        }
        Self {
            field: false,
            halted: false,
            random_uid: false,
            random_uid_seq: 0,
            magic_step1: false,
            magic_unlocked: false,
            nfc_a: Some(SelectedNfcA {
                atqa: [0x44, 0x00],
                sak: 0x00,
                uid: vec![0x04, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6],
            }),
            ntag_version: [0x00, 0x04, 0x04, 0x02, 0x01, 0x00, 0x11, 0x03],
            pages,
            ats: None,
            nfc_b: None,
            nfc_f: None,
            apdu_reply: vec![0x90, 0x00],
            answers: true,
        }
    }
}

impl MockNfcBackend {
    fn cl_slice_for_uid(uid: &[u8], sel: u8) -> Option<[u8; 4]> {
        match (sel, uid.len()) {
            (0x93, 4) => Some([uid[0], uid[1], uid[2], uid[3]]),
            (0x93, 7 | 10) => Some([0x88, uid[0], uid[1], uid[2]]),
            (0x95, 7) => Some([uid[3], uid[4], uid[5], uid[6]]),
            (0x95, 10) => Some([0x88, uid[3], uid[4], uid[5]]),
            (0x97, 10) => Some([uid[6], uid[7], uid[8], uid[9]]),
            _ => None,
        }
    }
}

impl NfcBackend for MockNfcBackend {
    fn answers(&mut self) -> bool {
        self.answers
    }

    fn set_field(&mut self, on: bool) -> bool {
        if on && passive_enabled() {
            self.field = false;
            self.halted = false;
            self.magic_step1 = false;
            self.magic_unlocked = false;
            return false;
        }
        if !on || !self.field {
            self.halted = false;
            self.magic_step1 = false;
            self.magic_unlocked = false;
        }
        self.field = on;
        true
    }

    fn field_active(&self) -> bool {
        self.field
    }

    fn power_down(&mut self) {
        self.field = false;
        self.halted = false;
        self.magic_step1 = false;
        self.magic_unlocked = false;
    }

    fn select_nfc_a(
        &mut self,
        use_wupa: bool,
        cascaded_uid: Option<&[u8]>,
        reset_if_active: bool,
    ) -> Option<SelectedNfcA> {
        let was_cold = !self.field;
        if !self.set_field(true) {
            return None;
        }
        if reset_if_active {
            self.halted = false;
        }
        if self.halted && !use_wupa && !was_cold {
            return None;
        }
        self.halted = false;
        if self.random_uid {
            self.random_uid_seq = self.random_uid_seq.wrapping_add(1);
            if let Some(a) = &mut self.nfc_a {
                a.uid = vec![0x08, 0x11, 0x22, self.random_uid_seq];
            }
        }
        let sel = self.nfc_a.clone()?;
        if let Some(req) = cascaded_uid {
            if req != cascade_uid(&sel.uid) && req != sel.uid {
                return None;
            }
        }
        Some(sel)
    }

    fn select_nfc_b(&mut self, _afi: u8) -> Option<SelectedNfcB> {
        if !self.set_field(true) {
            return None;
        }
        self.nfc_b.clone()
    }

    fn select_nfc_f(&mut self, baud_424: bool, _payload: &[u8]) -> Option<SelectedNfcF> {
        if !self.set_field(true) {
            return None;
        }
        self.nfc_f.clone().filter(|f| f.baud_424 == baud_424)
    }

    fn halt_nfc_a(&mut self) {
        if self.field {
            self.halted = true;
            self.magic_step1 = false;
            self.magic_unlocked = false;
        }
    }

    fn rats(&mut self) -> Result<(Vec<u8>, IsoDepState), Pn532Status> {
        let Some(ats) = self.ats.clone() else {
            return Err(Pn532Status::Timeout);
        };
        let (fsc, fwt_us) = parse_ats_params(&ats);
        Ok((
            ats,
            IsoDepState {
                block_num: 0,
                fsc,
                fwt_us,
                cid: 0,
            },
        ))
    }

    fn type2_transceive(&mut self, cmd: &[u8]) -> Result<Vec<u8>, Pn532Status> {
        let Some(&op) = cmd.first() else {
            return Err(Pn532Status::InvalidCmd);
        };
        match (op, cmd.len()) {
            (0x60, 1) => Ok(self.ntag_version.to_vec()),
            (0x30, 2) => {
                let start = usize::from(cmd[1]);
                if start >= self.pages.len() {
                    return Err(Pn532Status::Framing);
                }
                let mut out = Vec::with_capacity(16);
                for off in 0..4 {
                    let p = self.pages[(start + off) % self.pages.len()];
                    out.extend_from_slice(&p);
                }
                Ok(out)
            }
            (0x3A, 3) => {
                let s = usize::from(cmd[1]);
                let e = usize::from(cmd[2]);
                if s > e || e >= self.pages.len() {
                    return Err(Pn532Status::Framing);
                }
                let mut out = Vec::with_capacity((e - s + 1) * 4);
                for p in &self.pages[s..=e] {
                    out.extend_from_slice(p);
                }
                Ok(out)
            }
            (0xA2, 6) => {
                let page = usize::from(cmd[1]);
                if page < 4 || page >= self.pages.len() {
                    return Err(Pn532Status::Framing);
                }
                self.pages[page] = [cmd[2], cmd[3], cmd[4], cmd[5]];
                Ok(Vec::new())
            }
            (0xA0, 18) => {
                let page = usize::from(cmd[1]);
                if page < 4 || page >= self.pages.len() {
                    return Err(Pn532Status::Framing);
                }
                self.pages[page] = [cmd[2], cmd[3], cmd[4], cmd[5]];
                Ok(Vec::new())
            }
            _ => Err(Pn532Status::OpNotAllowed),
        }
    }

    fn raw_crc_a_transceive(&mut self, cmd: &[u8], _nrt_us: u64) -> Result<Vec<u8>, Pn532Status> {
        if cmd == [0x50, 0x00] {
            self.halt_nfc_a();
            return Err(Pn532Status::Timeout);
        }
        if cmd == [0xC2] || (cmd.len() == 2 && cmd[0] == 0xCA) {
            return Err(Pn532Status::Timeout);
        }
        if cmd.len() == 2 && cmd[0] == 0xE0 {
            return self.ats.clone().ok_or(Pn532Status::Timeout);
        }
        if cmd == [0x60] {
            return Ok(self.ntag_version.to_vec());
        }
        if self.ats.is_some() {
            if let Some(&pcb) = cmd.first() {
                if (pcb & 0xF6) == 0xB2 {
                    return Ok(vec![0xA2 | ((pcb & 1) ^ 1)]);
                }
                if (pcb & 0xE2) == 0x02 {
                    let mut r = Vec::with_capacity(1 + self.apdu_reply.len());
                    r.push(0x02 | (pcb & 1));
                    r.extend_from_slice(&self.apdu_reply);
                    return Ok(r);
                }
            }
        }
        self.type2_transceive(cmd)
    }

    fn raw_nfc_a_bits_transceive(
        &mut self,
        req: RawNfcAFrame<'_>,
    ) -> Result<(Vec<u8>, u8), Pn532Status> {
        if !self.set_field(true) {
            return Err(Pn532Status::OpNotAllowed);
        }
        let Some(card) = self.nfc_a.clone() else {
            return Err(Pn532Status::Timeout);
        };

        let (plain_bytes, plain_bits, tx_par) = if req.raw_parity {
            air_unpack_bits(req.data, req.tx_bits)
        } else {
            (req.data.to_vec(), req.tx_bits, Vec::new())
        };

        let finish = |resp: Vec<u8>, resp_bits: usize, add_crc: bool| -> (Vec<u8>, u8) {
            let mut body = resp;
            let mut bits = resp_bits;
            if add_crc && bits.is_multiple_of(8) && bits >= 8 {
                body.extend_from_slice(&crc_a(&body));
                bits += 16;
            }
            if req.raw_parity {
                let par: Vec<u8> = body
                    .iter()
                    .take(bits / 8)
                    .map(|&b| odd_parity_bit(b))
                    .collect();
                let (air, air_bits) = air_pack_bits(&body, bits, &par);
                (air, (air_bits % 8) as u8)
            } else if req.rx_crc && bits >= 24 && bits.is_multiple_of(8) {
                body.truncate(body.len() - 2);
                (body, 0)
            } else {
                (body, (bits % 8) as u8)
            }
        };

        if req.raw_parity {
            for (i, &b) in plain_bytes.iter().take(plain_bits / 8).enumerate() {
                if tx_par.get(i).copied() != Some(odd_parity_bit(b)) {
                    return Err(Pn532Status::Timeout);
                }
            }
        }

        // 7-bit short frames: REQA (0x26), WUPA (0x52), Gen1a magic unlock step 1 (0x40), wipe (0x41)
        if plain_bits == 7 {
            return match plain_bytes[0] & 0x7F {
                0x26 => {
                    if self.halted {
                        Err(Pn532Status::Timeout)
                    } else {
                        Ok(finish(card.atqa.to_vec(), 16, false))
                    }
                }
                0x52 => {
                    self.halted = false;
                    Ok(finish(card.atqa.to_vec(), 16, false))
                }
                0x40 => {
                    self.halted = false;
                    self.magic_step1 = true;
                    Ok(finish(vec![0x0A], 4, false))
                }
                0x41 => Ok(finish(vec![0x0A], 4, false)),
                _ => Err(Pn532Status::Timeout),
            };
        }

        if plain_bits % 8 != 0 {
            return Err(Pn532Status::Timeout);
        }
        let byte_len = plain_bits / 8;
        let frame = &plain_bytes[..byte_len];

        // Gen1a magic unlock step 2: 0x43 (1 byte, no CRC)
        if !req.tx_crc && frame == [0x43] && self.magic_step1 {
            self.magic_step1 = false;
            self.magic_unlocked = true;
            return Ok(finish(vec![0x0A], 4, false));
        }

        // Anticollision CL1/CL2/CL3: [0x93|0x95|0x97, 0x20] (no CRC)
        if !req.tx_crc && frame.len() == 2 && frame[1] == 0x20 {
            let Some(cl) = Self::cl_slice_for_uid(&card.uid, frame[0]) else {
                return Err(Pn532Status::Timeout);
            };
            let bcc = cl[0] ^ cl[1] ^ cl[2] ^ cl[3];
            return Ok(finish(vec![cl[0], cl[1], cl[2], cl[3], bcc], 40, false));
        }

        // Strip trailing CRC_A if caller transmitted with tx_crc == false.
        let cmd_body: &[u8] = if req.tx_crc {
            frame
        } else {
            if frame.len() < 3 {
                return Err(Pn532Status::Timeout);
            }
            let (body, tail) = frame.split_at(frame.len() - 2);
            if crc_a(body) != [tail[0], tail[1]] {
                return Err(Pn532Status::Crc);
            }
            body
        };

        // SELECT CL1/CL2/CL3: [0x93|0x95|0x97, 0x70, cl0..3, bcc]
        if cmd_body.len() == 7 && matches!(cmd_body[0], 0x93 | 0x95 | 0x97) && cmd_body[1] == 0x70 {
            let Some(cl) = Self::cl_slice_for_uid(&card.uid, cmd_body[0]) else {
                return Err(Pn532Status::Timeout);
            };
            let bcc = cl[0] ^ cl[1] ^ cl[2] ^ cl[3];
            if cmd_body[2..6] != cl || cmd_body[6] != bcc {
                return Err(Pn532Status::Timeout);
            }
            let more = matches!((cmd_body[0], card.uid.len()), (0x93, 7 | 10) | (0x95, 10));
            let sak = if more { 0x04 } else { card.sak };
            return Ok(finish(vec![sak], 8, true));
        }

        // Magic Gen1a two-step block write: [0xA0, block] -> 4-bit ACK, then 16 bytes -> 4-bit ACK
        if self.magic_unlocked && cmd_body.len() == 2 && cmd_body[0] == 0xA0 {
            return Ok(finish(vec![0x0A], 4, false));
        }
        if self.magic_unlocked && cmd_body.len() == 16 {
            for p in 0..4 {
                if p < self.pages.len() {
                    self.pages[p].copy_from_slice(&cmd_body[p * 4..(p + 1) * 4]);
                }
            }
            return Ok(finish(vec![0x0A], 4, false));
        }

        // Delegate remaining CRC-framed commands (HLTA, RATS, GET_VERSION, READ, WRITE, ISO-DEP)
        match self.raw_crc_a_transceive(cmd_body, req.nrt_us) {
            Ok(data) if data.is_empty() => {
                if req.rx_crc && !req.raw_parity {
                    Ok((Vec::new(), 0))
                } else {
                    Ok(finish(vec![0x0A], 4, false))
                }
            }
            Ok(data) => {
                let bits = data.len() * 8;
                Ok(finish(data, bits, true))
            }
            Err(Pn532Status::OpNotAllowed | Pn532Status::Framing) => {
                // NACK (0x00) on unsupported/out-of-range Type-2 command
                if req.rx_crc && !req.raw_parity {
                    Err(Pn532Status::Framing)
                } else {
                    Ok(finish(vec![0x00], 4, false))
                }
            }
            Err(e) => Err(e),
        }
    }

    fn raw_nfc_b_transceive(&mut self, cmd: &[u8], _nrt_us: u64) -> Result<Vec<u8>, Pn532Status> {
        let Some(b) = &self.nfc_b else {
            return Err(Pn532Status::Timeout);
        };
        if let Some(&pcb) = cmd.first() {
            let has_cid = (pcb & 0x08) != 0;
            let req_cid = if has_cid {
                let Some(&c) = cmd.get(1) else {
                    return Err(Pn532Status::Framing);
                };
                c & 0x0F
            } else {
                0
            };
            // Reject frames addressed to a mismatched CID when the PICC was assigned a CID.
            if req_cid != b.isodep.cid {
                return Err(Pn532Status::Timeout);
            }
            if (pcb & 0xF6) == 0xB2 {
                return if has_cid {
                    Ok(vec![0xAA | ((pcb & 1) ^ 1), req_cid])
                } else {
                    Ok(vec![0xA2 | ((pcb & 1) ^ 1)])
                };
            }
            if (pcb & 0xE2) == 0x02 {
                let mut r = Vec::with_capacity(2 + self.apdu_reply.len());
                if has_cid {
                    r.push(0x0A | (pcb & 1));
                    r.push(req_cid);
                } else {
                    r.push(0x02 | (pcb & 1));
                }
                r.extend_from_slice(&self.apdu_reply);
                return Ok(r);
            }
        }
        Err(Pn532Status::Timeout)
    }

    fn raw_nfc_f_transceive(
        &mut self,
        baud_424: bool,
        cmd: &[u8],
        _nrt_us: u64,
    ) -> Result<Vec<u8>, Pn532Status> {
        let Some(f) = &self.nfc_f else {
            return Err(Pn532Status::Timeout);
        };
        if f.baud_424 != baud_424 || cmd.len() < 2 {
            return Err(Pn532Status::Timeout);
        }
        let mut resp = vec![0x0C, cmd[1].wrapping_add(1)];
        resp.extend_from_slice(&f.idm);
        resp.extend_from_slice(&[0x00, 0x00]);
        resp[0] = resp.len() as u8;
        Ok(resp)
    }
}

static SIGNAL_WRITE_FD: AtomicI32 = AtomicI32::new(-1);
static SIGNAL_CAUGHT: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_bridge_signal(sig: libc::c_int) {
    SIGNAL_CAUGHT.store(sig, Ordering::Release);
    let fd = SIGNAL_WRITE_FD.load(Ordering::Acquire);
    if fd >= 0 {
        let b = [b'!'];
        // SAFETY: `write` on a valid non-blocking pipe fd is async-signal-safe.
        unsafe {
            let _ = libc::write(fd, b.as_ptr().cast(), 1);
        }
    }
}

pub struct SignalPipe {
    read_fd: OwnedFd,
    _write_fd: OwnedFd,
    prev: [(libc::c_int, libc::sigaction); 3],
}

impl SignalPipe {
    pub fn install() -> io::Result<Self> {
        let mut fds = [0i32; 2];
        // SAFETY: `pipe2` initializes both descriptors with non-blocking + close-on-exec flags.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: new descriptors that nothing else owns.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        SIGNAL_CAUGHT.store(0, Ordering::Release);
        SIGNAL_WRITE_FD.store(write_fd.as_raw_fd(), Ordering::Release);

        let mut prev: [(libc::c_int, libc::sigaction); 3] = unsafe { std::mem::zeroed() };
        // SAFETY: the handler makes only async-signal-safe calls, and `old` outlives the call.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_bridge_signal as *const () as usize;
            sa.sa_flags = 0;
            libc::sigemptyset(&mut sa.sa_mask);
            for (slot, sig) in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP]
                .into_iter()
                .enumerate()
            {
                let mut old: libc::sigaction = std::mem::zeroed();
                libc::sigaction(sig, &sa, &mut old);
                prev[slot] = (sig, old);
            }
        }
        Ok(Self {
            read_fd,
            _write_fd: write_fd,
            prev,
        })
    }

    pub fn read_fd(&self) -> RawFd {
        self.read_fd.as_raw_fd()
    }

    pub fn wake(&self) {
        let b = [b'w'];
        // SAFETY: `self._write_fd` is a valid non-blocking pipe descriptor.
        unsafe {
            let _ = libc::write(self._write_fd.as_raw_fd(), b.as_ptr().cast(), 1);
        }
    }

    pub fn caught(&self) -> Option<i32> {
        let s = SIGNAL_CAUGHT.load(Ordering::Acquire);
        (s != 0).then_some(s)
    }
}

impl Drop for SignalPipe {
    fn drop(&mut self) {
        SIGNAL_WRITE_FD.store(-1, Ordering::Release);
        // SAFETY: the actions that `install` got from the kernel.
        unsafe {
            for (sig, old) in &self.prev {
                libc::sigaction(*sig, old, std::ptr::null_mut());
            }
        }
    }
}

fn configure_raw_slave_fd(fd: RawFd, reset_full: bool) {
    // TCSANOW, because the others would drop bytes that a client has just sent.
    // SAFETY: `fd` is open, and `tio` outlives the calls.
    unsafe {
        let mut tio: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut tio) != 0 {
            return;
        }
        if reset_full {
            libc::cfmakeraw(&mut tio);
            tio.c_iflag = libc::IGNPAR;
            tio.c_oflag = 0;
            tio.c_cflag = libc::CS8 | libc::CLOCAL | libc::CREAD;
            tio.c_lflag = 0;
            tio.c_cc[libc::VMIN] = 0;
            tio.c_cc[libc::VTIME] = 0;
            libc::cfsetispeed(&mut tio, libc::B115200);
            libc::cfsetospeed(&mut tio, libc::B115200);
            let _ = libc::tcsetattr(fd, libc::TCSANOW, &tio);
        } else if (tio.c_iflag & CCLAIMED) != 0 {
            tio.c_iflag &= !CCLAIMED;
            let _ = libc::tcsetattr(fd, libc::TCSANOW, &tio);
        }
    }
}

fn open_guard_slave(slave_cstr: &CStr, reset_full: bool) -> io::Result<OwnedFd> {
    // SAFETY: `slave_cstr` is a valid NUL-terminated `/dev/pts/N` path.
    let fd = unsafe {
        libc::open(
            slave_cstr.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by `open`.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    configure_raw_slave_fd(owned.as_raw_fd(), reset_full);
    Ok(owned)
}

fn write_all_nonblocking(fd: RawFd, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        // SAFETY: `data` points to valid memory of `data.len()` bytes.
        let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if n > 0 {
            data = &data[n as usize..];
            continue;
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if err.kind() == io::ErrorKind::WouldBlock {
            let mut p = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: `p` is a valid stack `pollfd`.
            if unsafe { libc::poll(&mut p, 1, 50) } <= 0
                || (p.revents & (libc::POLLERR | libc::POLLHUP)) != 0
            {
                return Ok(());
            }
            continue;
        }
        return Err(err);
    }
    Ok(())
}

/// How often the bridge asks the chip whether it is still there.
const HEALTH: Duration = Duration::from_secs(1);

pub struct Pn532Pty {
    master: OwnedFd,
    guard_slave: Option<OwnedFd>,
    slave_cstr: CString,
    slave_path: PathBuf,
    link_path: PathBuf,
}

impl Pn532Pty {
    pub fn bind(link_path: &Path) -> io::Result<Self> {
        if let Some(parent) = link_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        // `posix_openpt` takes no other flags, so `fcntl` sets the rest below.
        // SAFETY: the flags go by value.
        let raw_master = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
        if raw_master < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_master` is uniquely owned.
        let master = unsafe { OwnedFd::from_raw_fd(raw_master) };
        // SAFETY: `master` is open.
        unsafe {
            let fd = master.as_raw_fd();
            let fd_flags = libc::fcntl(fd, libc::F_GETFD);
            if fd_flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC);
            }
            let fl_flags = libc::fcntl(fd, libc::F_GETFL);
            if fl_flags >= 0 {
                libc::fcntl(fd, libc::F_SETFL, fl_flags | libc::O_NONBLOCK);
            }
            if libc::grantpt(fd) != 0 || libc::unlockpt(fd) != 0 {
                return Err(io::Error::last_os_error());
            }
        }

        let mut pts_buf = [0u8; 256];
        // SAFETY: `ptsname_r` writes a NUL-terminated path into `pts_buf`.
        let rc = unsafe {
            libc::ptsname_r(
                master.as_raw_fd(),
                pts_buf.as_mut_ptr().cast(),
                pts_buf.len(),
            )
        };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        let nul = pts_buf
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| io::Error::other("unterminated ptsname"))?;
        let slave_cstr =
            CString::new(&pts_buf[..nul]).map_err(|_| io::Error::other("invalid ptsname"))?;
        let slave_path = PathBuf::from(std::ffi::OsStr::from_bytes(slave_cstr.as_bytes()));
        let guard_slave = Some(open_guard_slave(&slave_cstr, true)?);

        let tmp_link = link_path.with_extension(format!("tmp.{}", std::process::id()));
        let _ = fs::remove_file(&tmp_link);
        symlink(&slave_path, &tmp_link)?;
        if fs::rename(&tmp_link, link_path).is_err() {
            let _ = fs::remove_file(link_path);
            fs::rename(&tmp_link, link_path)?;
        }

        Ok(Self {
            master,
            guard_slave,
            slave_cstr,
            slave_path,
            link_path: link_path.to_path_buf(),
        })
    }

    pub fn link_path(&self) -> &Path {
        &self.link_path
    }

    pub fn slave_path(&self) -> &Path {
        &self.slave_path
    }

    pub fn scrub_cclaimed(&mut self) {
        if let Some(ref sfd) = self.guard_slave {
            configure_raw_slave_fd(sfd.as_raw_fd(), false);
        } else if let Ok(sfd) = open_guard_slave(&self.slave_cstr, false) {
            self.guard_slave = Some(sfd);
        }
    }

    /// Answers clients until `stop`. An error is a chip that no longer answers, or a PTY fault.
    pub fn serve_loop<B: NfcBackend>(
        &mut self,
        engine: &mut Pn532Engine<B>,
        telemetry: &BridgeTelemetry,
        stop: &AtomicBool,
        wake_fd: Option<RawFd>,
        idle_timeout: Option<Duration>,
    ) -> io::Result<()> {
        let mut parser = HsuParser::default();
        let mut pending_events = VecDeque::<HsuEvent>::new();
        let mut last_response = Vec::<u8>::new();
        let mut last_activity = Instant::now();
        let mut last_health = Instant::now();
        let mut result = Ok(());
        let mut guard_claimed_ticks = 0u8;
        let mut rx_buf = [0u8; 512];

        telemetry.update(
            engine.field_active(),
            engine.frames(),
            engine.last_tag_summary(),
        );

        while !stop.load(Ordering::Acquire) {
            engine.enforce_passive();
            telemetry.set_field(engine.field_active());

            if let Some(limit) = idle_timeout {
                if !limit.is_zero() && last_activity.elapsed() >= limit {
                    break;
                }
            }

            if last_health.elapsed() >= HEALTH {
                last_health = Instant::now();
                if !engine.chip_answers() {
                    result = Err(io::Error::other("the NFC chip does not answer"));
                    break;
                }
            }

            let mut revents = 0i16;
            let mut saw_bytes = false;

            if pending_events.is_empty() {
                let mut pfds = [
                    libc::pollfd {
                        fd: self.master.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake_fd.unwrap_or(-1),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let nfds: libc::nfds_t = if wake_fd.is_some() { 2 } else { 1 };
                // SAFETY: `pfds` has `nfds` valid stack entries.
                let ready = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, 100) };
                if ready < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }

                if wake_fd.is_some() && (pfds[1].revents & libc::POLLIN) != 0 {
                    break;
                }

                revents = pfds[0].revents;
                if (revents & libc::POLLIN) != 0 {
                    loop {
                        // SAFETY: `rx_buf` is a 512-byte stack array.
                        let n = unsafe {
                            libc::read(
                                self.master.as_raw_fd(),
                                rx_buf.as_mut_ptr().cast(),
                                rx_buf.len(),
                            )
                        };
                        if n <= 0 {
                            break;
                        }
                        saw_bytes = true;
                        guard_claimed_ticks = 0;
                        // Then the client has the only slave fd, and its exit is a POLLHUP here.
                        self.guard_slave = None;
                        last_activity = Instant::now();
                        pending_events.extend(parser.push(&rx_buf[..n as usize]));
                    }
                }
            }

            let mut client_hup = false;
            while let Some(ev) = pending_events.pop_front() {
                match ev {
                    HsuEvent::Ack => {}
                    HsuEvent::Nack => {
                        if !last_response.is_empty() {
                            let _ = write_all_nonblocking(self.master.as_raw_fd(), &last_response);
                        }
                    }
                    HsuEvent::Command { cmd, args } => {
                        let _ = write_all_nonblocking(self.master.as_raw_fd(), &PN532_ACK);
                        let master_fd = self.master.as_raw_fd();
                        let mut wait_slice = |dur: Duration| -> WaitOutcome {
                            if stop.load(Ordering::Acquire) {
                                return WaitOutcome::Aborted;
                            }
                            let mut w_pfds = [
                                libc::pollfd {
                                    fd: master_fd,
                                    events: libc::POLLIN,
                                    revents: 0,
                                },
                                libc::pollfd {
                                    fd: wake_fd.unwrap_or(-1),
                                    events: libc::POLLIN,
                                    revents: 0,
                                },
                            ];
                            let w_nfds: libc::nfds_t = if wake_fd.is_some() { 2 } else { 1 };
                            let ms = dur.as_millis().min(i32::MAX as u128) as i32;
                            // SAFETY: `w_pfds` has `w_nfds` valid stack entries.
                            let rc = unsafe { libc::poll(w_pfds.as_mut_ptr(), w_nfds, ms) };
                            if rc < 0 {
                                let err = io::Error::last_os_error();
                                return if err.kind() == io::ErrorKind::Interrupted {
                                    WaitOutcome::Ready
                                } else {
                                    WaitOutcome::Aborted
                                };
                            }
                            if wake_fd.is_some() && (w_pfds[1].revents & libc::POLLIN) != 0 {
                                stop.store(true, Ordering::Release);
                                return WaitOutcome::Aborted;
                            }
                            let m_rev = w_pfds[0].revents;
                            if (m_rev & libc::POLLIN) != 0 {
                                loop {
                                    // SAFETY: `rx_buf` is a 512-byte stack array.
                                    let n = unsafe {
                                        libc::read(
                                            master_fd,
                                            rx_buf.as_mut_ptr().cast(),
                                            rx_buf.len(),
                                        )
                                    };
                                    if n <= 0 {
                                        break;
                                    }
                                    last_activity = Instant::now();
                                    pending_events.extend(parser.push(&rx_buf[..n as usize]));
                                }
                                if matches!(pending_events.front(), Some(HsuEvent::Ack)) {
                                    pending_events.pop_front();
                                    return WaitOutcome::Aborted;
                                }
                                if matches!(pending_events.front(), Some(HsuEvent::Command { .. }))
                                {
                                    return WaitOutcome::Aborted;
                                }
                            }
                            if (m_rev & libc::POLLHUP) != 0 {
                                client_hup = true;
                                return WaitOutcome::Aborted;
                            }
                            WaitOutcome::Ready
                        };

                        if let Some(payload) =
                            engine.handle_command_with_wait(cmd, &args, &mut wait_slice)
                        {
                            last_response = encode_pn532_frame(&payload);
                            let _ = write_all_nonblocking(self.master.as_raw_fd(), &last_response);
                        }
                        telemetry.update(
                            engine.field_active(),
                            engine.frames(),
                            engine.last_tag_summary(),
                        );
                        if client_hup || stop.load(Ordering::Acquire) {
                            break;
                        }
                    }
                }
            }

            if client_hup || (revents & libc::POLLHUP) != 0 {
                // A new slave fd ends the POLLHUP. The next client may already be connected, so
                // CCLAIMED is cleared without a flush.
                if let Ok(sfd) = open_guard_slave(&self.slave_cstr, false) {
                    self.guard_slave = Some(sfd);
                }
                parser.clear();
                pending_events.clear();
                last_response.clear();
                guard_claimed_ticks = 0;
                engine.on_client_disconnect();
                telemetry.set_field(false);
                continue;
            }

            // A client can be killed after it sets CCLAIMED and before its first byte. The guard
            // is still open then, so there is no POLLHUP.
            if !saw_bytes {
                if let Some(ref sfd) = self.guard_slave {
                    // SAFETY: `sfd` is a valid slave PTY descriptor.
                    let claimed = unsafe {
                        let mut tio: libc::termios = std::mem::zeroed();
                        libc::tcgetattr(sfd.as_raw_fd(), &mut tio) == 0
                            && (tio.c_iflag & CCLAIMED) != 0
                    };
                    if claimed {
                        guard_claimed_ticks = guard_claimed_ticks.saturating_add(1);
                        if guard_claimed_ticks >= 3 {
                            configure_raw_slave_fd(sfd.as_raw_fd(), false);
                            guard_claimed_ticks = 0;
                        }
                    } else {
                        guard_claimed_ticks = 0;
                    }
                }
            }
        }

        engine.on_client_disconnect();
        telemetry.set_field(false);
        self.scrub_cclaimed();
        result
    }
}

impl Drop for Pn532Pty {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.link_path);
        self.scrub_cclaimed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::thread;

    #[test]
    fn hsu_parser_handles_wakeup_preamble_ack_and_commands() {
        let mut p = HsuParser::default();
        let mut wire = vec![0x55, 0x55, 0x00, 0x00, 0x00, 0x00];
        wire.extend_from_slice(&PN532_ACK);
        wire.extend_from_slice(&encode_pn532_frame(&[0xD4, 0x02]));
        wire.extend_from_slice(&encode_pn532_frame(&[
            0xD4, 0x00, 0x00, b'k', b'a', b'l', b'i',
        ]));

        let evs = p.push(&wire);
        assert_eq!(
            evs,
            vec![
                HsuEvent::Ack,
                HsuEvent::Command {
                    cmd: 0x02,
                    args: vec![]
                },
                HsuEvent::Command {
                    cmd: 0x00,
                    args: vec![0x00, b'k', b'a', b'l', b'i']
                },
            ]
        );
    }

    #[test]
    fn pn532_engine_supports_type2_read_write_version_and_big_endian_atqa() {
        let mut eng = Pn532Engine::new(MockNfcBackend::default());

        // GetFirmwareVersion
        assert_eq!(
            eng.handle_command(0x02, &[]),
            vec![0xD5, 0x03, 0x32, 0x01, 0x06, 0x07]
        );
        // Diagnose, as libnfc does it when it connects
        assert_eq!(
            eng.handle_command(0x00, &[0x00, b'l', b'i', b'b', b'n', b'f', b'c']),
            vec![0xD5, 0x01, 0x00, b'l', b'i', b'b', b'n', b'f', b'c']
        );

        let list = eng.handle_command(0x4A, &[0x01, 0x00]);
        assert_eq!(
            list,
            vec![
                0xD5, 0x4B, 0x01, 0x01, 0x00, 0x44, 0x00, 0x07, 0x04, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5,
                0xF6
            ]
        );
        assert!(eng.field_active());

        // libfreefare selects a tag again by its UID with the cascade bytes.
        let cascaded = cascade_uid(&[0x04, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6]);
        let mut sel_args = vec![0x01, 0x00];
        sel_args.extend_from_slice(&cascaded);
        assert_eq!(eng.handle_command(0x4A, &sel_args), list);

        // GET_VERSION
        let ver = eng.handle_command(0x40, &[0x01, 0x60]);
        assert_eq!(&ver[..3], &[0xD5, 0x41, 0x00]);
        assert_eq!(&ver[3..], &[0x00, 0x04, 0x04, 0x02, 0x01, 0x00, 0x11, 0x03]);

        // The same with a CRC made by the client, as nfc-mfultralight does it
        eng.handle_command(0x08, &[0x63, 0x02, 0x00, 0x63, 0x03, 0x00]);
        let crc = crc_a(&[0x60]);
        let raw_ver = eng.handle_command(0x42, &[0x60, crc[0], crc[1]]);
        assert_eq!(&raw_ver[..3], &[0xD5, 0x43, 0x00]);
        assert_eq!(raw_ver.len(), 3 + 8 + 2);
        eng.handle_command(0x08, &[0x63, 0x02, 0x80, 0x63, 0x03, 0x80]);

        // WRITE, COMPATIBILITY_WRITE and READ
        assert_eq!(
            eng.handle_command(0x40, &[0x01, 0xA2, 10, 0xDE, 0xAD, 0xBE, 0xEF]),
            vec![0xD5, 0x41, 0x00]
        );
        let mut compat = vec![0x01, 0xA0, 11, 0xCA, 0xFE, 0xBA, 0xBE];
        compat.resize(19, 0x00);
        assert_eq!(eng.handle_command(0x40, &compat), vec![0xD5, 0x41, 0x00]);

        let rd = eng.handle_command(0x40, &[0x01, 0x30, 10]);
        assert_eq!(&rd[..3], &[0xD5, 0x41, 0x00]);
        assert_eq!(
            &rd[3..11],
            &[0xDE, 0xAD, 0xBE, 0xEF, 0xCA, 0xFE, 0xBA, 0xBE]
        );
    }

    #[test]
    fn pn532_engine_supports_auto_rats_isodep_type_b_and_felica() {
        let mock = MockNfcBackend {
            nfc_a: Some(SelectedNfcA {
                atqa: [0x44, 0x03],
                sak: 0x20,
                uid: vec![0x04, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66],
            }),
            ats: Some(vec![0x06, 0x75, 0x77, 0x81, 0x02, 0x80]),
            apdu_reply: vec![0x91, 0x00],
            nfc_b: Some(SelectedNfcB {
                atqb: [
                    0x50, 0xAA, 0xBB, 0xCC, 0xDD, 0x00, 0x00, 0x00, 0x00, 0x80, 0x81, 0x71,
                ],
                attrib_res: vec![0x00],
                isodep: IsoDepState::default(),
            }),
            nfc_f: Some(SelectedNfcF {
                baud_424: false,
                sensf_res: vec![
                    0x12, 0x01, 0x01, 0x2E, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x00, 0x11, 0x22,
                    0x33, 0x44, 0x55, 0x66, 0x77,
                ],
                idm: [0x01, 0x2E, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF],
                pmm: [0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77],
            }),
            ..Default::default()
        };

        let mut eng = Pn532Engine::new(mock);

        // The ATS comes after the UID.
        let list_a = eng.handle_command(0x4A, &[0x01, 0x00]);
        assert_eq!(
            &list_a[list_a.len() - 6..],
            &[0x06, 0x75, 0x77, 0x81, 0x02, 0x80]
        );
        assert_eq!(
            eng.handle_command(0x40, &[0x01, 0x90, 0x60, 0x00, 0x00, 0x00]),
            vec![0xD5, 0x41, 0x00, 0x91, 0x00]
        );
        assert_eq!(eng.handle_command(0x00, &[0x06]), vec![0xD5, 0x01, 0x00]);

        let list_b = eng.handle_command(0x4A, &[0x01, 0x03, 0x00]);
        assert_eq!(&list_b[..5], &[0xD5, 0x4B, 0x01, 0x01, 0x50]);
        assert_eq!(
            eng.handle_command(0x40, &[0x01, 0x00, 0xA4, 0x04, 0x00]),
            vec![0xD5, 0x41, 0x00, 0x91, 0x00]
        );

        let list_f = eng.handle_command(0x4A, &[0x01, 0x01, 0x00, 0xFF, 0xFF, 0x01, 0x00]);
        assert_eq!(&list_f[..6], &[0xD5, 0x4B, 0x01, 0x01, 0x12, 0x01]);
    }

    #[test]
    fn pn532_engine_supports_short_frames_raw_parity_error_frames_and_poll_fixes() {
        let mut eng = Pn532Engine::new(MockNfcBackend::default());

        // Error frame encoding matches 8-byte PN532 Application-Level Error Frame.
        assert_eq!(encode_pn532_frame(&PN532_ERROR_PAYLOAD), PN532_ERROR_FRAME);
        // No-status-byte rejected commands emit Error Frame payload [0x7F], while status-bearing
        // rejected commands keep [0xD5, cmd+1, 0x27].
        assert_eq!(eng.handle_command(0x8C, &[0x00]), vec![0x7F]);
        assert_eq!(eng.handle_command(0x8A, &[]), vec![0x7F]);
        assert_eq!(eng.handle_command(0x58, &[0x00]), vec![0x7F]);
        assert_eq!(eng.handle_command(0x06, &[0x63]), vec![0x7F]);
        assert_eq!(eng.handle_command(0x08, &[0x63, 0x02]), vec![0x7F]);
        assert_eq!(
            eng.handle_command(0x56, &[0x00, 0x01, 0x00]),
            vec![0xD5, 0x57, Pn532Status::InvalidCmd as u8]
        );
        // SetSerialBaudRate (0x10) stub for Python nfcpy
        assert_eq!(eng.handle_command(0x10, &[0x04]), vec![0xD5, 0x11, 0x00]);

        // Verify corrected CIU register addresses: CIU_MIF_NFC (0x630C)=0x62, CIU_CONTROL (0x633C)=0x10
        assert_eq!(
            eng.handle_command(0x06, &[0x63, 0x0C, 0x63, 0x3C, 0x63, 0x38, 0x63, 0x31]),
            vec![0xD5, 0x07, 0x62, 0x10, 0x00, 0x00]
        );

        eng.handle_command(0x4A, &[0x01, 0x00]);

        // Gen1a magic card unlock: 7 bits of 0x40 -> 4-bit ACK (0x0A, RxLastBits=4), then 0x43 -> 4-bit ACK
        eng.handle_command(
            0x08,
            &[0x63, 0x02, 0x00, 0x63, 0x03, 0x00, 0x63, 0x3D, 0x07],
        );
        assert_eq!(
            eng.handle_command(0x42, &[0x40]),
            vec![0xD5, 0x43, 0x00, 0x0A]
        );
        assert_eq!(
            eng.handle_command(0x06, &[0x63, 0x3C]),
            vec![0xD5, 0x07, 0x14]
        );
        eng.handle_command(0x08, &[0x63, 0x3D, 0x00]);
        assert_eq!(
            eng.handle_command(0x42, &[0x43]),
            vec![0xD5, 0x43, 0x00, 0x0A]
        );

        // 4-bit NACK handling: rx_crc=false returns raw nibble (RxLastBits=4), while rx_crc=true
        // retains Pn532Status::Framing for libfreefare Ultralight-C [0x1A, 0x00] probing.
        eng.handle_command(
            0x08,
            &[
                0x63, 0x02, 0x80, 0x63, 0x03, 0x00, 0x63, 0x0D, 0x00, 0x63, 0x3D, 0x00,
            ],
        );
        assert_eq!(
            eng.handle_command(0x42, &[0x1A, 0x00]),
            vec![0xD5, 0x43, 0x00, 0x00]
        );
        assert_eq!(
            eng.handle_command(0x06, &[0x63, 0x3C]),
            vec![0xD5, 0x07, 0x14]
        );
        eng.handle_command(0x08, &[0x63, 0x03, 0x80]);
        assert_eq!(
            eng.handle_command(0x42, &[0x1A, 0x00]),
            vec![0xD5, 0x43, Pn532Status::Framing as u8]
        );

        // Raw 9-bit parity stream (CIU_MANUAL_RCV = 0x10): GET_VERSION [0x60, crc0, crc1]
        let crc = crc_a(&[0x60]);
        let req_bytes = [0x60, crc[0], crc[1]];
        let req_par = req_bytes.map(odd_parity_bit);
        let (air_tx, air_tx_bits) = air_pack_bits(&req_bytes, 24, &req_par);
        eng.handle_command(
            0x08,
            &[0x63, 0x0D, 0x10, 0x63, 0x3D, (air_tx_bits % 8) as u8],
        );
        let raw_par_resp = eng.handle_command(0x42, &air_tx);
        assert_eq!(&raw_par_resp[..3], &[0xD5, 0x43, 0x00]);
        let rx_last = eng.handle_command(0x06, &[0x63, 0x3C])[2] & 0x07;
        let rx_air_bits =
            (raw_par_resp[3..].len() - usize::from(rx_last != 0)) * 8 + usize::from(rx_last);
        let (unpacked, unpacked_bits, _) = air_unpack_bits(&raw_par_resp[3..], rx_air_bits);
        assert_eq!(unpacked_bits, 80);
        assert_eq!(
            &unpacked[..8],
            &[0x00, 0x04, 0x04, 0x02, 0x01, 0x00, 0x11, 0x03]
        );

        // Type-B iClass probe (CIU_TxMode=0x03, CIU_RxMode=0x0B, CIU_ManualRCV=0x10) returns Timeout, not OpNotAllowed.
        eng.handle_command(
            0x08,
            &[
                0x63, 0x02, 0x03, 0x63, 0x03, 0x0B, 0x63, 0x0D, 0x10, 0x63, 0x3D, 0x00,
            ],
        );
        assert_eq!(
            eng.handle_command(0x42, &[0x0C]),
            vec![0xD5, 0x43, Pn532Status::Timeout as u8]
        );

        // Random-UID phone / DESFire EV1 does not wake up again after InDeselect when polled with REQA.
        let mut rand_eng = Pn532Engine::new(MockNfcBackend {
            random_uid: true,
            ..Default::default()
        });
        let first = rand_eng.handle_command(0x4A, &[0x01, 0x00]);
        assert_eq!(first[2], 0x01);
        rand_eng.handle_command(0x44, &[0x00]);
        let second = rand_eng.handle_command(0x4A, &[0x01, 0x00]);
        assert_eq!(second, vec![0xD5, 0x4B, 0x00]);

        // Type-B presence check ([0xBA, 0x01]) succeeds for both CID=1 and CID=0 Type-B targets.
        for cid in [1u8, 0u8] {
            let mut b_eng = Pn532Engine::new(MockNfcBackend {
                nfc_b: Some(SelectedNfcB {
                    atqb: [0x50, 1, 2, 3, 4, 0, 0, 0, 0, 0x80, 0x81, 0x70 | cid],
                    attrib_res: vec![cid],
                    isodep: IsoDepState {
                        cid,
                        ..Default::default()
                    },
                }),
                ..Default::default()
            });
            assert_eq!(b_eng.handle_command(0x4A, &[0x01, 0x03, 0x00])[2], 0x01);
            assert_eq!(b_eng.handle_command(0x42, &[0xBA, 0x01])[2], 0x00);
        }

        // Bounded abortable RFConfiguration(0x05) and InAutoPoll(0x60)
        let mut empty_eng = Pn532Engine::new(MockNfcBackend {
            nfc_a: None,
            ..Default::default()
        });
        empty_eng.handle_command(0x32, &[0x05, 0x00, 0x01, 0x00]);
        let mut slices = 0usize;
        assert_eq!(
            empty_eng.handle_command_with_wait(0x4A, &[0x01, 0x00], &mut |_| {
                slices += 1;
                WaitOutcome::Ready
            }),
            Some(vec![0xD5, 0x4B, 0x00])
        );
        assert_eq!(slices, 0, "MxRtyPassiveActivation=0 must be single-shot");
        empty_eng.handle_command(0x32, &[0x05, 0x00, 0x01, 0x02]);
        assert_eq!(
            empty_eng.handle_command_with_wait(0x4A, &[0x01, 0x00], &mut |_| {
                slices += 1;
                WaitOutcome::Ready
            }),
            Some(vec![0xD5, 0x4B, 0x00])
        );
        assert_eq!(slices, 2);
        assert_eq!(
            empty_eng.handle_command_with_wait(0x4A, &[0x01, 0x00], &mut |_| WaitOutcome::Aborted),
            None
        );

        // InAutoPoll skips DEP types (ptt & 0xC0 != 0), honors PollNr, and aborts cleanly on ACK.
        let mut poll_waits = 0usize;
        assert_eq!(
            empty_eng.handle_command_with_wait(0x60, &[0x02, 0x01, 0x40, 0x80, 0x10], &mut |_| {
                poll_waits += 1;
                WaitOutcome::Ready
            },),
            Some(vec![0xD5, 0x61, 0x00])
        );
        assert!(poll_waits >= 1);
        assert_eq!(
            empty_eng.handle_command_with_wait(
                0x60,
                &[0xFF, 0x01, 0x10],
                &mut |_| WaitOutcome::Aborted,
            ),
            None
        );
        let mut dep_only_eng = Pn532Engine::new(MockNfcBackend::default());
        assert_eq!(
            dep_only_eng.handle_command(0x60, &[0x01, 0x01, 0x40, 0x80]),
            vec![0xD5, 0x61, 0x00]
        );

        // Barcode and Jewel searches of nfc-list
        assert_eq!(
            eng.handle_command(0x42, &[]),
            vec![0xD5, 0x43, Pn532Status::Timeout as u8]
        );
        assert_eq!(
            eng.handle_command(0x4A, &[0x01, 0x04]),
            vec![0xD5, 0x4B, 0x00]
        );
    }

    #[test]
    fn the_bridge_ends_with_an_error_when_the_chip_is_gone() {
        let link = std::env::temp_dir().join(format!("cz-pn532-gone-{}", std::process::id()));
        let mut pty = Pn532Pty::bind(&link).unwrap();
        let mut eng = Pn532Engine::new(MockNfcBackend {
            answers: false,
            field: true,
            ..Default::default()
        });
        let started = Instant::now();
        let end = pty.serve_loop(
            &mut eng,
            &BridgeTelemetry::new(&link),
            &AtomicBool::new(false),
            None,
            Some(Duration::from_secs(10)),
        );
        assert!(end.unwrap_err().to_string().contains("does not answer"));
        assert!(started.elapsed() < HEALTH * 3);
        assert!(!eng.field_active());
        drop(pty);
        assert!(fs::symlink_metadata(&link).is_err());
    }

    #[test]
    fn pty_bridge_clears_cclaimed_immediately_on_abrupt_client_exit() {
        let dir = std::env::temp_dir().join(format!("cz-pn532-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let link = dir.join("pn532");

        let mut pty = Pn532Pty::bind(&link).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let telem = BridgeTelemetry::new(&link);
        let telem_bg = telem.clone();

        let handle = thread::spawn(move || {
            let mut eng = Pn532Engine::new(MockNfcBackend::default());
            pty.serve_loop(&mut eng, &telem_bg, &stop_bg, None, None)
                .unwrap();
        });

        // A client that claims the port as libnfc does, and is killed before it gives it back
        {
            let client = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&link)
                .unwrap();
            unsafe {
                let mut tio: libc::termios = std::mem::zeroed();
                assert_eq!(libc::tcgetattr(client.as_raw_fd(), &mut tio), 0);
                assert_eq!(
                    tio.c_iflag & CCLAIMED,
                    0,
                    "fresh PTY must not have CCLAIMED"
                );
                tio.c_iflag |= CCLAIMED;
                assert_eq!(libc::tcsetattr(client.as_raw_fd(), libc::TCSANOW, &tio), 0);
            }
            let mut f = client;
            f.write_all(&[0x55, 0x55, 0x00, 0x00]).unwrap();
            f.write_all(&encode_pn532_frame(&[0xD4, 0x4A, 0x01, 0x00]))
                .unwrap();
            let mut rx = [0u8; 64];
            let mut got = Vec::new();
            let t0 = Instant::now();
            while got.len() < 6 + 22 && t0.elapsed() < Duration::from_secs(1) {
                if let Ok(n) = f.read(&mut rx) {
                    if n > 0 {
                        got.extend_from_slice(&rx[..n]);
                    }
                }
            }
            assert!(got.starts_with(&PN532_ACK));
        }

        let t0 = Instant::now();
        loop {
            let client2 = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&link)
                .unwrap();
            let claimed = unsafe {
                let mut tio: libc::termios = std::mem::zeroed();
                assert_eq!(libc::tcgetattr(client2.as_raw_fd(), &mut tio), 0);
                (tio.c_iflag & CCLAIMED) != 0
            };
            if !claimed && !telem.snapshot().field_active {
                let mut f2 = client2;
                f2.write_all(&encode_pn532_frame(&[0xD4, 0x02])).unwrap();
                let mut rx = [0u8; 64];
                let mut got = Vec::new();
                let t1 = Instant::now();
                while got.len() < 6 + 13 && t1.elapsed() < Duration::from_secs(1) {
                    if let Ok(n) = f2.read(&mut rx) {
                        if n > 0 {
                            got.extend_from_slice(&rx[..n]);
                        }
                    }
                }
                assert_eq!(&got[..6], &PN532_ACK);
                assert_eq!(
                    &got[6..],
                    &encode_pn532_frame(&[0xD5, 0x03, 0x32, 0x01, 0x06, 0x07])
                );
                break;
            }
            drop(client2);
            assert!(
                t0.elapsed() < Duration::from_millis(150),
                "CCLAIMED remained set after abrupt client close"
            );
            thread::sleep(Duration::from_millis(5));
        }

        stop.store(true, Ordering::Release);
        handle.join().unwrap();
        assert!(!link.exists(), "PTY symlink must be removed on drop");
        let _ = fs::remove_dir_all(&dir);
    }
}
