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

use crate::mfc::{suc_n, MfcCipher};
use crate::mfc_codec::{
    decode_mfc_access_bits, mfc_block_to_sector, mfc_is_trailer_block, mfc_sector_range, MfcSize,
};
use crate::passive_enabled;
use crate::picc::{build_ats, is_pps_106k, PiccSession, TgInitParams};
use crate::st25::{
    air_pack_bits, air_unpack_bits, crc_a, fsc_from_code, odd_parity_bit, parse_ats_params,
    IsoDepState, NfcBackend, NfcProtocol, Pn532Status, RawNfcAFrame, SelectedNfcA, SelectedNfcB,
    SelectedNfcF, TargetEvent,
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

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum BridgeRfState {
    #[default]
    Stopped,
    Idle,
    Active,
    Emulating,
}

impl BridgeRfState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stopped => "Stopped",
            Self::Idle => "Idle",
            Self::Active => "Active",
            Self::Emulating => "Emulating",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BridgeNotice {
    MfocPrngUnsupported,
    Layer3EmulationUnsupported,
    NfcDepUnsupported,
}

impl BridgeNotice {
    pub const fn message(self) -> &'static str {
        match self {
            Self::MfocPrngUnsupported => {
                "Auth failed; mfoc/mfcuk PRNG timing unsupported on ST25R3916"
            }
            Self::Layer3EmulationUnsupported => {
                "Layer-3 UID/Tag2 emulation unsupported (Type 4A only)"
            }
            Self::NfcDepUnsupported => "NFC-DEP P2P unsupported",
        }
    }

    pub const fn ui_lines(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::MfocPrngUnsupported => (
                "Auth failed; mfoc/mfcuk PRNG",
                Some("timing unsupported on ST25R3916"),
            ),
            Self::Layer3EmulationUnsupported => (
                "Layer-3 UID/Tag2 emulation",
                Some("unsupported (Type 4A only)"),
            ),
            Self::NfcDepUnsupported => ("NFC-DEP P2P unsupported", None),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BridgeTargetKind {
    Type2,
    UltralightEv1_11,
    UltralightEv1_21,
    Ntag210,
    Ntag212,
    Ntag213,
    Ntag215,
    Ntag216,
    MifareMini,
    MifareClassic1K,
    MifareClassic4K,
    MifareClassicIso4,
    InfineonClassic1K,
    MifareDesfire,
    IsoDep4A,
    Iso14443_3A,
    Iso14443B,
    Felica212,
    Felica424,
    Picc4A,
}

impl BridgeTargetKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Type2 => "Ultralight/NTAG",
            Self::UltralightEv1_11 => "Ultralight EV1 (11)",
            Self::UltralightEv1_21 => "Ultralight EV1 (21)",
            Self::Ntag210 => "NTAG210",
            Self::Ntag212 => "NTAG212",
            Self::Ntag213 => "NTAG213",
            Self::Ntag215 => "NTAG215",
            Self::Ntag216 => "NTAG216",
            Self::MifareMini => "MIFARE Mini",
            Self::MifareClassic1K => "MIFARE Classic 1K",
            Self::MifareClassic4K => "MIFARE Classic 4K",
            Self::MifareClassicIso4 => "Classic + ISO-4",
            Self::InfineonClassic1K => "Infineon MIFARE 1K",
            Self::MifareDesfire => "MIFARE DESFire",
            Self::IsoDep4A => "ISO-DEP (4A)",
            Self::Iso14443_3A => "ISO14443-3A",
            Self::Iso14443B => "ISO14443-B",
            Self::Felica212 => "FeliCa 212",
            Self::Felica424 => "FeliCa 424",
            Self::Picc4A => "PICC (4A)",
        }
    }

    pub fn classify_a(
        atqa: [u8; 2],
        sak: u8,
        get_version: Option<&[u8]>,
        isodep_active: bool,
    ) -> Self {
        if sak == 0x00 {
            if let Some(ver) = get_version {
                if ver.len() >= 7 {
                    return match (ver[2], ver[4], ver[6]) {
                        (0x03, _, 0x0B) => Self::UltralightEv1_11,
                        (0x03, _, 0x0E) => Self::UltralightEv1_21,
                        (0x04, 0x01, 0x0B) => Self::Ntag210,
                        (0x04, 0x01, 0x0E) => Self::Ntag212,
                        (_, _, 0x0F) => Self::Ntag213,
                        (_, _, 0x11) => Self::Ntag215,
                        (_, _, 0x13) => Self::Ntag216,
                        _ => Self::Type2,
                    };
                }
            }
            return Self::Type2;
        }
        if isodep_active {
            return if atqa == [0x44, 0x03] {
                Self::MifareDesfire
            } else {
                Self::IsoDep4A
            };
        }
        match sak {
            0x08 => Self::MifareClassic1K,
            0x09 => Self::MifareMini,
            0x18 => Self::MifareClassic4K,
            0x20 if atqa == [0x44, 0x03] => Self::MifareDesfire,
            0x20 => Self::IsoDep4A,
            0x28 | 0x38 => Self::MifareClassicIso4,
            0x88 => Self::InfineonClassic1K,
            _ => Self::Iso14443_3A,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BridgeTarget {
    pub kind: BridgeTargetKind,
    pub uid: [u8; 10],
    pub uid_len: u8,
    pub atqa: Option<[u8; 2]>,
    pub sak: Option<u8>,
}

impl BridgeTarget {
    pub fn from_slice(
        kind: BridgeTargetKind,
        raw_uid: &[u8],
        atqa: Option<[u8; 2]>,
        sak: Option<u8>,
    ) -> Self {
        let mut uid = [0u8; 10];
        let n = raw_uid.len().min(10);
        uid[..n].copy_from_slice(&raw_uid[..n]);
        Self {
            kind,
            uid,
            uid_len: n as u8,
            atqa,
            sak,
        }
    }

    pub fn uid_slice(&self) -> &[u8] {
        &self.uid[..usize::from(self.uid_len.min(10))]
    }

    pub fn uid_colon(&self) -> String {
        fmt_colon(self.uid_slice())
    }

    pub fn summary(&self) -> String {
        format!("{} {}", self.kind.label(), self.uid_colon())
    }

    pub fn atqa_sak_summary(&self) -> Option<String> {
        match (self.atqa, self.sak) {
            (Some(a), Some(s)) => Some(format!("{:02X} {:02X} / 0x{s:02X}", a[0], a[1])),
            (None, Some(s)) => Some(format!("- / 0x{s:02X}")),
            _ => None,
        }
    }
}

pub const fn pn532_opcode_name(cmd: u8) -> &'static str {
    match cmd {
        0x00 => "Diagnose",
        0x02 => "GetFwVer",
        0x04 => "GetStatus",
        0x06 => "ReadReg",
        0x08 => "WriteReg",
        0x0C => "ReadGPIO",
        0x0E => "WriteGPIO",
        0x10 => "SetBaud",
        0x12 => "SetParams",
        0x14 => "SAMConfig",
        0x16 => "PowerDown",
        0x32 => "RFConfig",
        0x40 => "InDataExch",
        0x42 => "InCommThru",
        0x44 => "InDeselect",
        0x46 => "InJumpPSL",
        0x4A => "InListPass",
        0x4E => "InPSL",
        0x50 => "InATR",
        0x52 => "InRelease",
        0x54 => "InSelect",
        0x56 => "InJumpDEP",
        0x58 => "RFRegTest",
        0x60 => "InAutoPoll",
        0x86 => "TgGetData",
        0x88 => "TgGetInit",
        0x8A => "TgStatus",
        0x8C => "TgInitTgt",
        0x8E => "TgSetData",
        0x90 => "TgRespInit",
        0x92 => "TgSetGenB",
        0x94 => "TgSetMeta",
        _ => "Unknown",
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct BridgeState {
    pub client_connected: bool,
    pub rf_state: BridgeRfState,
    pub active_target: Option<BridgeTarget>,
    pub host_rx: u64,
    pub host_tx: u64,
    pub rf_frames: u64,
    pub last_opcode: Option<u8>,
    pub last_status: Pn532Status,
    pub unsupported_notice: Option<BridgeNotice>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BridgeEvent {
    ClientConnected,
    ClientDisconnected {
        host_rx: u64,
        host_tx: u64,
        rf_frames: u64,
    },
    TargetActive {
        target: BridgeTarget,
        emulating: bool,
    },
    TargetReleased,
    Notice(BridgeNotice),
}

const BRIDGE_EVENT_CAP: usize = 16;

#[derive(Copy, Clone)]
struct TelemetryCore {
    state: BridgeState,
    track_events: bool,
    events: [Option<BridgeEvent>; BRIDGE_EVENT_CAP],
    ev_head: u8,
    ev_len: u8,
}

impl Default for TelemetryCore {
    fn default() -> Self {
        Self {
            state: BridgeState::default(),
            track_events: false,
            events: [None; BRIDGE_EVENT_CAP],
            ev_head: 0,
            ev_len: 0,
        }
    }
}

impl TelemetryCore {
    fn push_event(&mut self, ev: BridgeEvent) {
        let cap = BRIDGE_EVENT_CAP as u8;
        if self.ev_len < cap {
            let idx = usize::from((self.ev_head + self.ev_len) % cap);
            self.events[idx] = Some(ev);
            self.ev_len += 1;
        } else {
            let idx = usize::from(self.ev_head);
            self.events[idx] = Some(ev);
            self.ev_head = (self.ev_head + 1) % cap;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BridgeSnapshot {
    pub pty_path: String,
    pub state: BridgeState,
    pub field_active: bool,
    pub frames: u64,
    pub active_tag: Option<String>,
}

#[derive(Clone)]
pub struct BridgeTelemetry {
    pty_path: Arc<str>,
    core: Arc<Mutex<TelemetryCore>>,
}

impl Default for BridgeTelemetry {
    fn default() -> Self {
        Self::new(Path::new(DEFAULT_PTY_PATH))
    }
}

impl BridgeTelemetry {
    pub fn new(pty_path: &Path) -> Self {
        Self {
            pty_path: Arc::from(pty_path.display().to_string()),
            core: Arc::new(Mutex::new(TelemetryCore::default())),
        }
    }

    pub fn new_with_events(pty_path: &Path) -> Self {
        let core = TelemetryCore {
            track_events: true,
            ..Default::default()
        };
        Self {
            pty_path: Arc::from(pty_path.display().to_string()),
            core: Arc::new(Mutex::new(core)),
        }
    }

    pub fn state(&self) -> BridgeState {
        self.core.lock().map(|g| g.state).unwrap_or_default()
    }

    pub fn snapshot(&self) -> BridgeSnapshot {
        let st = self.state();
        BridgeSnapshot {
            pty_path: self.pty_path.as_ref().to_string(),
            state: st,
            field_active: matches!(st.rf_state, BridgeRfState::Active | BridgeRfState::Emulating),
            frames: st.host_rx,
            active_tag: st.active_target.map(|t| t.summary()),
        }
    }

    pub fn publish(&self, next: BridgeState) {
        if let Ok(mut g) = self.core.lock() {
            if g.track_events {
                let prev = g.state;
                if !prev.client_connected && next.client_connected {
                    g.push_event(BridgeEvent::ClientConnected);
                }
                if next.active_target != prev.active_target {
                    match next.active_target {
                        Some(target) => g.push_event(BridgeEvent::TargetActive {
                            target,
                            emulating: next.rf_state == BridgeRfState::Emulating,
                        }),
                        None if prev.active_target.is_some() => {
                            g.push_event(BridgeEvent::TargetReleased);
                        }
                        None => {}
                    }
                }
                if next.unsupported_notice != prev.unsupported_notice {
                    if let Some(notice) = next.unsupported_notice {
                        g.push_event(BridgeEvent::Notice(notice));
                    }
                }
                if prev.client_connected && !next.client_connected {
                    g.push_event(BridgeEvent::ClientDisconnected {
                        host_rx: next.host_rx,
                        host_tx: next.host_tx,
                        rf_frames: next.rf_frames,
                    });
                }
            }
            g.state = next;
        }
    }

    pub fn drain_events(&self, out: &mut [Option<BridgeEvent>; BRIDGE_EVENT_CAP]) -> usize {
        let Ok(mut g) = self.core.lock() else {
            return 0;
        };
        let n = usize::from(g.ev_len);
        let cap = BRIDGE_EVENT_CAP as u8;
        for (i, slot) in out.iter_mut().enumerate().take(n) {
            let idx = usize::from((g.ev_head + i as u8) % cap);
            *slot = g.events[idx].take();
        }
        g.ev_head = 0;
        g.ev_len = 0;
        n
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
        refined_kind: Option<BridgeTargetKind>,
    },
    NfcB {
        info: SelectedNfcB,
    },
    NfcF {
        info: SelectedNfcF,
    },
}

impl ActiveTarget {
    fn bridge_target(&self) -> BridgeTarget {
        match self {
            Self::NfcA {
                info,
                isodep,
                refined_kind,
            } => {
                let kind = refined_kind.unwrap_or_else(|| {
                    BridgeTargetKind::classify_a(info.atqa, info.sak, None, isodep.is_some())
                });
                BridgeTarget::from_slice(kind, &info.uid, Some(info.atqa), Some(info.sak))
            }
            Self::NfcB { info } => {
                BridgeTarget::from_slice(BridgeTargetKind::Iso14443B, &info.atqb[1..5], None, None)
            }
            Self::NfcF { info } => {
                let kind = if info.baud_424 {
                    BridgeTargetKind::Felica424
                } else {
                    BridgeTargetKind::Felica212
                };
                BridgeTarget::from_slice(kind, &info.idm, None, None)
            }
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
    picc: Option<PiccSession>,
    picc_target: Option<BridgeTarget>,
    picc_listening: bool,
    mfc_cipher: Option<MfcCipher>,
    mfc_nonce_seq: u32,
    mfc_auth_failed: bool,
    mfc_fail_streak: u8,
    last_seen_target: Option<BridgeTarget>,
    host_rx: u64,
    host_tx: u64,
    rf_frames: u64,
    last_opcode: Option<u8>,
    last_status: Pn532Status,
    unsupported_notice: Option<BridgeNotice>,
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
            picc: None,
            picc_target: None,
            picc_listening: false,
            mfc_cipher: None,
            mfc_nonce_seq: 0x5A3C_96E1,
            mfc_auth_failed: false,
            mfc_fail_streak: 0,
            last_seen_target: None,
            host_rx: 0,
            host_tx: 0,
            rf_frames: 0,
            last_opcode: None,
            last_status: Pn532Status::Ok,
            unsupported_notice: None,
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
        self.mfc_cipher = None;
        self.ciu_regs.insert(CIU_MANUAL_RCV, 0x00);
        self.ciu_regs.insert(CIU_BIT_FRAMING, 0x00);
        self.ciu_regs.insert(CIU_CONTROL, 0x10);
        let st2 = self.reg(CIU_STATUS2) & !0x08;
        self.ciu_regs.insert(CIU_STATUS2, st2);
    }

    fn set_mfc_session(&mut self, cipher: Option<MfcCipher>) {
        self.mfc_cipher = cipher;
        let st2 = if self.mfc_cipher.is_some() {
            self.reg(CIU_STATUS2) | 0x08
        } else {
            self.reg(CIU_STATUS2) & !0x08
        };
        self.ciu_regs.insert(CIU_STATUS2, st2);
    }

    fn next_reader_nonce(&mut self) -> [u8; 4] {
        // Simple xorshift32 reader challenge generator (nonzero seed).
        let mut x = self.mfc_nonce_seq;
        if x == 0 {
            x = 0x5A3C_96E1;
        }
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.mfc_nonce_seq = x;
        x.to_le_bytes()
    }

    fn reg(&self, addr: u16) -> u8 {
        self.ciu_regs.get(&addr).copied().unwrap_or(0x00)
    }

    pub fn field_active(&self) -> bool {
        self.backend.field_active()
    }

    pub fn frames(&self) -> u64 {
        self.host_rx
    }

    pub fn last_tag_summary(&self) -> Option<String> {
        self.last_seen_target.map(|t| t.summary())
    }

    pub fn bridge_state(&self, client_connected: bool) -> BridgeState {
        let emulating = self.picc_listening || self.picc_active();
        let rf_state = if emulating {
            BridgeRfState::Emulating
        } else if self.backend.field_active() {
            BridgeRfState::Active
        } else {
            BridgeRfState::Idle
        };
        let active_target = if emulating {
            self.picc_target
        } else {
            self.active_target.as_ref().map(ActiveTarget::bridge_target)
        };
        BridgeState {
            client_connected,
            rf_state,
            active_target,
            host_rx: self.host_rx,
            host_tx: self.host_tx,
            rf_frames: self.rf_frames,
            last_opcode: self.last_opcode,
            last_status: self.last_status,
            unsupported_notice: self.unsupported_notice,
        }
    }

    fn bump_rf(&mut self) {
        self.rf_frames = self.rf_frames.saturating_add(1);
    }

    pub fn picc_active(&self) -> bool {
        self.picc.as_ref().is_some_and(|p| !p.released)
    }

    fn abort_picc_listen(&mut self) {
        let was_active = self.picc_listening || self.picc.is_some();
        self.picc_listening = false;
        self.picc_target = None;
        self.picc = None;
        if was_active {
            self.backend.target_stop();
        }
    }

    pub fn stop_picc_target(&mut self) {
        self.abort_picc_listen();
    }

    pub fn next_poll_timeout_ms(&self) -> i32 {
        self.picc
            .as_ref()
            .and_then(PiccSession::next_keepalive_timeout_ms)
            .unwrap_or(100)
    }

    pub fn service_picc_keepalive(&mut self) {
        if let Some(picc) = &mut self.picc {
            picc.service_keepalive(&mut self.backend);
        }
        if self.picc.as_ref().is_some_and(|p| p.released) {
            self.abort_picc_listen();
        }
    }

    pub fn on_client_disconnect(&mut self) {
        self.stop_picc_target();
        self.active_target = None;
        self.mfc_cipher = None;
        self.mfc_auth_failed = false;
        self.mfc_fail_streak = 0;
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
        if passive_enabled() {
            if self.picc_listening || self.picc.is_some() {
                self.stop_picc_target();
            } else {
                self.backend.target_stop();
            }
            if self.backend.field_active() || self.active_target.is_some() {
                self.active_target = None;
                self.clear_target_framing_state();
                self.backend.set_field(false);
            }
        }
    }

    fn status_reply(&mut self, resp_cmd: u8, st: Pn532Status) -> Vec<u8> {
        self.last_err = st as u8;
        self.last_status = st;
        vec![0xD5, resp_cmd, st as u8]
    }

    fn error_frame_reply(&mut self, st: Pn532Status) -> Vec<u8> {
        self.last_err = st as u8;
        self.last_status = st;
        PN532_ERROR_PAYLOAD.to_vec()
    }

    pub fn handle_command(&mut self, cmd: u8, args: &[u8]) -> Vec<u8> {
        // Direct unit-test entrypoint without an external PTY abort channel.
        let mut nonblocking = |_dur: Duration| WaitOutcome::Ready;
        if let Some(reply) = self.handle_command_inner(cmd, args, false, None, &mut nonblocking) {
            self.host_tx = self.host_tx.saturating_add(1);
            reply
        } else {
            self.host_tx = self.host_tx.saturating_add(1);
            self.error_frame_reply(Pn532Status::Timeout)
        }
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
        let out = self.handle_command_inner(cmd, args, true, None, wait_fn);
        if out.is_some() {
            self.host_tx = self.host_tx.saturating_add(1);
        }
        out
    }

    fn handle_command_tracked<F>(
        &mut self,
        cmd: u8,
        args: &[u8],
        live_telem: Option<(&BridgeTelemetry, bool)>,
        wait_fn: &mut F,
    ) -> Option<Vec<u8>>
    where
        F: FnMut(Duration) -> WaitOutcome,
    {
        let out = self.handle_command_inner(cmd, args, true, live_telem, wait_fn);
        if out.is_some() {
            self.host_tx = self.host_tx.saturating_add(1);
        }
        out
    }

    fn handle_command_inner<F>(
        &mut self,
        cmd: u8,
        args: &[u8],
        allow_blocking_poll: bool,
        live_telem: Option<(&BridgeTelemetry, bool)>,
        wait_fn: &mut F,
    ) -> Option<Vec<u8>>
    where
        F: FnMut(Duration) -> WaitOutcome,
    {
        self.host_rx = self.host_rx.saturating_add(1);
        self.last_opcode = Some(cmd);
        self.last_status = Pn532Status::Ok;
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
                            }) => {
                                let iso_copy = *iso;
                                self.bump_rf();
                                self.backend
                                    .isodep_presence(NfcProtocol::NfcA, &iso_copy)
                                    .err()
                                    .unwrap_or(Pn532Status::Ok)
                            }
                            Some(ActiveTarget::NfcB { info }) => {
                                let iso_copy = info.isodep;
                                self.bump_rf();
                                self.backend
                                    .isodep_presence(NfcProtocol::NfcB, &iso_copy)
                                    .err()
                                    .unwrap_or(Pn532Status::Ok)
                            }
                            Some(ActiveTarget::NfcA { info, isodep: None, .. }) => {
                                let casc = cascade_uid(&info.uid);
                                self.bump_rf();
                                match self.backend.select_nfc_a(true, Some(&casc), true) {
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
                    let val = trip[2];
                    if addr == CIU_STATUS2 && (val & 0x08) == 0 {
                        self.mfc_cipher = None;
                    }
                    self.ciu_regs.insert(addr, val);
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
                self.stop_picc_target();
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
                            self.stop_picc_target();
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
                        self.bump_rf();
                        self.backend.isodep_deselect_cid(NfcProtocol::NfcA, iso.cid);
                        self.bump_rf();
                        self.backend.halt_nfc_a();
                    }
                    Some(ActiveTarget::NfcA { isodep: None, .. }) => {
                        self.bump_rf();
                        self.backend.halt_nfc_a();
                    }
                    Some(ActiveTarget::NfcB { info }) => {
                        self.bump_rf();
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
                self.stop_picc_target();
                return self.handle_in_list_passive_target(
                    resp_cmd,
                    args,
                    allow_blocking_poll,
                    wait_fn,
                );
            }
            // InRelease
            0x52 => {
                self.stop_picc_target();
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
            // RFRegulationTest has no status byte in PN532 replies, so reject with Error Frame.
            0x58 => self.error_frame_reply(Pn532Status::InvalidCmd),
            // InAutoPoll
            0x60 => {
                self.stop_picc_target();
                return self.handle_in_autopoll(resp_cmd, args, allow_blocking_poll, wait_fn);
            }
            // TgGetData
            0x86 => {
                return self.handle_tg_get_data(resp_cmd, allow_blocking_poll, wait_fn);
            }
            // TgGetTargetStatus (no status byte in PN532 reply; reject when no target is active)
            0x8A => match &self.picc {
                Some(p) if !p.released => vec![0xD5, resp_cmd, 0x01, 0x00],
                Some(_) => vec![0xD5, resp_cmd, 0x00, 0x00],
                None => self.error_frame_reply(Pn532Status::InvalidCmd),
            },
            // TgInitAsTarget
            0x8C => {
                return self.handle_tg_init_as_target(
                    resp_cmd,
                    args,
                    allow_blocking_poll,
                    live_telem,
                    wait_fn,
                );
            }
            // TgSetData / TgSetMetaData
            0x8E | 0x94 => {
                return self.handle_tg_set_data(resp_cmd, args, allow_blocking_poll, wait_fn);
            }
            // TgGetInitiatorCommand and TgResponseToInitiator
            0x88 | 0x90 => {
                self.unsupported_notice = Some(BridgeNotice::Layer3EmulationUnsupported);
                self.status_reply(resp_cmd, Pn532Status::InvalidCmd)
            }
            // InJumpForPSL, InPSL, InATR, InJumpForDEP and TgSetGeneralBytes
            0x46 | 0x4E | 0x50 | 0x56 | 0x92 => {
                self.unsupported_notice = Some(BridgeNotice::NfcDepUnsupported);
                self.status_reply(resp_cmd, Pn532Status::InvalidCmd)
            }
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
                    self.bump_rf();
                    self.backend.isodep_deselect_cid(NfcProtocol::NfcA, iso.cid);
                }
                let use_wupa = !init_data.is_empty() || std::mem::take(&mut self.mfc_auth_failed);
                let cascaded = (!init_data.is_empty()).then_some(init_data);
                self.bump_rf();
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
                    self.bump_rf();
                    if let Ok((mut ats, iso)) = self.backend.rats() {
                        if !ats.is_empty() {
                            ats[0] = ats.len() as u8;
                            out.extend_from_slice(&ats);
                        }
                        isodep = Some(iso);
                    }
                }

                let active = ActiveTarget::NfcA {
                    info: sel,
                    isodep,
                    refined_kind: None,
                };
                self.last_seen_target = Some(active.bridge_target());
                self.active_target = Some(active);
                out
            }
            // 212 / 424 kbps FeliCa
            0x01 | 0x02 => {
                self.active_target = None;
                let baud_424 = br_ty == 0x02;
                self.bump_rf();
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
                self.last_seen_target = Some(active.bridge_target());
                self.active_target = Some(active);
                out
            }
            // 106 kbps ISO/IEC 14443-3B + ATTRIB
            0x03 => {
                self.active_target = None;
                let afi = init_data.first().copied().unwrap_or(0x00);
                self.bump_rf();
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
                self.last_seen_target = Some(active.bridge_target());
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

    fn handle_tg_init_as_target<F>(
        &mut self,
        resp_cmd: u8,
        args: &[u8],
        allow_blocking_poll: bool,
        live_telem: Option<(&BridgeTelemetry, bool)>,
        wait_fn: &mut F,
    ) -> Option<Vec<u8>>
    where
        F: FnMut(Duration) -> WaitOutcome,
    {
        self.stop_picc_target();
        self.active_target = None;
        self.clear_target_framing_state();

        if passive_enabled() {
            self.enforce_passive();
            return Some(self.error_frame_reply(Pn532Status::OpNotAllowed));
        }

        if args.first().is_some_and(|&mode| (mode & 0x02) != 0) {
            self.unsupported_notice = Some(BridgeNotice::NfcDepUnsupported);
            return Some(self.error_frame_reply(Pn532Status::InvalidCmd));
        }

        let Some(init) = TgInitParams::parse_iso14443_4a(args, self.params) else {
            self.unsupported_notice = Some(BridgeNotice::Layer3EmulationUnsupported);
            return Some(self.error_frame_reply(Pn532Status::InvalidCmd));
        };

        let pt = init.build_pt_memory();
        if !self.backend.target_start_a(false, &pt) {
            self.backend.target_stop();
            return Some(self.error_frame_reply(Pn532Status::OpNotAllowed));
        }
        if self.unsupported_notice == Some(BridgeNotice::Layer3EmulationUnsupported) {
            self.unsupported_notice = None;
        }
        let tgt = BridgeTarget::from_slice(
            BridgeTargetKind::Picc4A,
            &init.uid(),
            Some(init.atqa),
            Some(init.sak),
        );
        self.picc_target = Some(tgt);
        self.picc_listening = true;
        self.last_seen_target = Some(tgt);
        if let Some((telem, connected)) = live_telem {
            telem.publish(self.bridge_state(connected));
        }

        let mut nonblocking_guard = 0usize;
        loop {
            if passive_enabled() {
                self.abort_picc_listen();
                return Some(self.error_frame_reply(Pn532Status::OpNotAllowed));
            }
            match self.backend.target_poll() {
                TargetEvent::Activated | TargetEvent::BadFrame | TargetEvent::Called => continue,
                TargetEvent::FieldLost => {
                    // Brief phone field-detect bursts drop before RATS; return to SENSE and keep listening.
                    self.backend.target_sense();
                    if !allow_blocking_poll {
                        self.abort_picc_listen();
                        return Some(self.error_frame_reply(Pn532Status::Timeout));
                    }
                }
                TargetEvent::RxFrame(frame) => {
                    self.bump_rf();
                    if frame == [0x50, 0x00] {
                        self.backend.target_note_halted();
                        continue;
                    }
                    if frame.len() == 2 && frame[0] == 0xE0 {
                        let pcd_fsd = fsc_from_code((frame[1] >> 4) & 0x0F);
                        let cid = frame[1] & 0x0F;
                        let ats = build_ats(&init.tk, pcd_fsd);
                        self.bump_rf();
                        if !self.backend.target_tx_crc_a(&ats) {
                            self.backend.target_sense();
                            continue;
                        }

                        // Handle optional immediate 106 kbps PPS right after ATS, while preserving
                        // any early first I-block if the reader skips PPS.
                        let mut prefetched = None;
                        let mut saw_pps = false;
                        let pps_window = if allow_blocking_poll {
                            Duration::from_millis(4)
                        } else {
                            Duration::ZERO
                        };
                        let t_ats = Instant::now();
                        loop {
                            match self.backend.target_poll() {
                                TargetEvent::RxFrame(next) => {
                                    self.bump_rf();
                                    if is_pps_106k(&next, cid) {
                                        self.bump_rf();
                                        let _ = self.backend.target_tx_crc_a(&[next[0]]);
                                        saw_pps = true;
                                    } else {
                                        prefetched = Some(next);
                                    }
                                    break;
                                }
                                TargetEvent::FieldLost => {
                                    self.backend.target_sense();
                                    prefetched = Some(Vec::new());
                                    break;
                                }
                                TargetEvent::Activated | TargetEvent::BadFrame | TargetEvent::Called => continue,
                                TargetEvent::Idle => {
                                    if t_ats.elapsed() >= pps_window {
                                        break;
                                    }
                                    if wait_fn(Duration::from_millis(2)) == WaitOutcome::Aborted {
                                        self.abort_picc_listen();
                                        return None;
                                    }
                                }
                            }
                        }
                        if prefetched.as_ref().is_some_and(Vec::is_empty) {
                            // Field dropped immediately after ATS; continue waiting for full activation.
                            continue;
                        }

                        self.picc = Some(PiccSession::from_rats(&frame, prefetched, saw_pps));
                        self.picc_listening = false;
                        self.last_err = 0;
                        let mut out = Vec::with_capacity(3 + frame.len());
                        out.extend_from_slice(&[0xD5, resp_cmd, 0x08]);
                        out.extend_from_slice(&frame);
                        return Some(out);
                    }
                    self.backend.target_unmask_rx();
                }
                TargetEvent::Idle => {
                    if !allow_blocking_poll {
                        nonblocking_guard += 1;
                        if nonblocking_guard > 4 {
                            self.abort_picc_listen();
                            return Some(self.error_frame_reply(Pn532Status::Timeout));
                        }
                        continue;
                    }
                    if wait_fn(Duration::from_millis(25)) == WaitOutcome::Aborted {
                        self.abort_picc_listen();
                        return None;
                    }
                }
            }
        }
    }

    fn handle_tg_get_data<F>(
        &mut self,
        resp_cmd: u8,
        allow_blocking_poll: bool,
        wait_fn: &mut F,
    ) -> Option<Vec<u8>>
    where
        F: FnMut(Duration) -> WaitOutcome,
    {
        if passive_enabled() {
            self.enforce_passive();
            return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
        }
        if self.picc.as_ref().is_none_or(|p| p.released) {
            self.stop_picc_target();
            return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
        }

        if let Some(frame) = self.picc.as_mut().and_then(|p| p.prefetched_frame.take()) {
            let outcome = self
                .picc
                .as_mut()
                .and_then(|p| p.on_pcd_frame(&mut self.backend, frame));
            if let Some(res) = outcome {
                return match res {
                    Ok(apdu) => {
                        self.last_err = 0;
                        let mut out = Vec::with_capacity(3 + apdu.len());
                        out.extend_from_slice(&[0xD5, resp_cmd, 0x00]);
                        out.extend_from_slice(&apdu);
                        Some(out)
                    }
                    Err(st) => {
                        self.stop_picc_target();
                        Some(self.status_reply(resp_cmd, st))
                    }
                };
            }
        }

        let mut nonblocking_spins = 0usize;
        loop {
            if passive_enabled() {
                self.enforce_passive();
                return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
            }
            match self.backend.target_poll() {
                TargetEvent::FieldLost => {
                    self.stop_picc_target();
                    return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
                }
                TargetEvent::Activated | TargetEvent::BadFrame | TargetEvent::Called => continue,
                TargetEvent::RxFrame(frame) => {
                    self.bump_rf();
                    let outcome = self
                        .picc
                        .as_mut()
                        .and_then(|p| p.on_pcd_frame(&mut self.backend, frame));
                    if let Some(res) = outcome {
                        return match res {
                            Ok(apdu) => {
                                self.last_err = 0;
                                let mut out = Vec::with_capacity(3 + apdu.len());
                                out.extend_from_slice(&[0xD5, resp_cmd, 0x00]);
                                out.extend_from_slice(&apdu);
                                Some(out)
                            }
                            Err(st) => {
                                self.stop_picc_target();
                                Some(self.status_reply(resp_cmd, st))
                            }
                        };
                    }
                }
                TargetEvent::Idle => {
                    if !allow_blocking_poll {
                        nonblocking_spins += 1;
                        if nonblocking_spins > 8 {
                            self.stop_picc_target();
                            return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
                        }
                        continue;
                    }
                    if wait_fn(Duration::from_millis(25)) == WaitOutcome::Aborted {
                        self.stop_picc_target();
                        return None;
                    }
                }
            }
        }
    }

    fn handle_tg_set_data<F>(
        &mut self,
        resp_cmd: u8,
        args: &[u8],
        allow_blocking_poll: bool,
        wait_fn: &mut F,
    ) -> Option<Vec<u8>>
    where
        F: FnMut(Duration) -> WaitOutcome,
    {
        if passive_enabled() {
            self.enforce_passive();
            return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
        }
        let Some(mut picc) = self.picc.take() else {
            self.abort_picc_listen();
            return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
        };
        if picc.released {
            self.abort_picc_listen();
            return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
        }

        // If an autonomous S(WTX) was sent just before 0x8E arrived, wait for the PCD's S(WTX)
        // confirmation before transmitting our I-block so half-duplex turns never collide.
        if picc.awaiting_wtx_ack {
            let t0 = Instant::now();
            while picc.awaiting_wtx_ack && t0.elapsed() < Duration::from_millis(80) {
                if passive_enabled() {
                    self.abort_picc_listen();
                    return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
                }
                match self.backend.target_poll() {
                    TargetEvent::RxFrame(frame)
                        if !frame.is_empty() && (frame[0] & 0xF7) == 0xF2 =>
                    {
                        self.bump_rf();
                        picc.awaiting_wtx_ack = false;
                        break;
                    }
                    TargetEvent::RxFrame(frame)
                        if !frame.is_empty() && (frame[0] & 0xF7) == 0xC2 =>
                    {
                        self.bump_rf();
                        let resp = if (frame[0] & 0x08) != 0 {
                            vec![0xCA, picc.cid & 0x0F]
                        } else {
                            vec![0xC2]
                        };
                        self.bump_rf();
                        let _ = self.backend.target_tx_crc_a(&resp);
                        self.backend.target_sleep();
                        self.abort_picc_listen();
                        return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
                    }
                    TargetEvent::RxFrame(_) => {
                        self.bump_rf();
                        self.backend.target_unmask_rx();
                    }
                    TargetEvent::FieldLost => {
                        self.abort_picc_listen();
                        return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
                    }
                    TargetEvent::Activated | TargetEvent::BadFrame | TargetEvent::Called => {}
                    TargetEvent::Idle => {
                        if !allow_blocking_poll {
                            break;
                        }
                        if wait_fn(Duration::from_millis(5)) == WaitOutcome::Aborted {
                            self.abort_picc_listen();
                            return None;
                        }
                    }
                }
            }
        }

        let max_inf = picc.max_inf_len();
        let total_chunks = if args.is_empty() {
            1
        } else {
            args.len().div_ceil(max_inf)
        };
        let mut bn = picc.reply_bn & 1;

        for chunk_idx in 0..total_chunks {
            let more = chunk_idx + 1 < total_chunks;
            let slice = if args.is_empty() {
                &[][..]
            } else {
                let start = chunk_idx * max_inf;
                let end = (start + max_inf).min(args.len());
                &args[start..end]
            };
            let frame = picc.build_iblock_chunk(bn, slice, more);
            self.bump_rf();
            if !self.backend.target_tx_crc_a(&frame) {
                self.abort_picc_listen();
                return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
            }
            picc.last_tx = Some((bn, frame.clone()));

            if !more {
                picc.expected_pcd_bn = (bn ^ 1) & 1;
                picc.awaiting_host_tx = false;
                picc.awaiting_wtx_ack = false;
                self.picc = Some(picc);
                return Some(self.status_reply(resp_cmd, Pn532Status::Ok));
            }

            // Wait for PCD R(ACK) acknowledging our chained PICC I-block (PCD toggles BN first).
            let mut retries = 0u8;
            let t_wait = Instant::now();
            loop {
                if passive_enabled() || t_wait.elapsed() > Duration::from_millis(500) {
                    self.abort_picc_listen();
                    return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
                }
                match self.backend.target_poll() {
                    TargetEvent::FieldLost => {
                        self.abort_picc_listen();
                        return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
                    }
                    TargetEvent::Activated | TargetEvent::BadFrame | TargetEvent::Called => {}
                    TargetEvent::RxFrame(rx) => {
                        self.bump_rf();
                        let Some(&r_pcb) = rx.first() else {
                            self.backend.target_unmask_rx();
                            continue;
                        };
                        if (r_pcb & 0xF7) == 0xC2 {
                            let resp = if (r_pcb & 0x08) != 0 {
                                vec![0xCA, picc.cid & 0x0F]
                            } else {
                                vec![0xC2]
                            };
                            self.bump_rf();
                            let _ = self.backend.target_tx_crc_a(&resp);
                            self.backend.target_sleep();
                            self.abort_picc_listen();
                            return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
                        }
                        if (r_pcb & 0xF6) == 0xA2 {
                            if (r_pcb & 1) == ((bn ^ 1) & 1) {
                                bn ^= 1;
                                break;
                            }
                            if retries < 3 {
                                self.bump_rf();
                                if self.backend.target_tx_crc_a(&frame) {
                                    retries += 1;
                                    continue;
                                }
                            }
                        } else if (r_pcb & 0xF6) == 0xB2 && (r_pcb & 1) == bn && retries < 3 {
                            self.bump_rf();
                            if self.backend.target_tx_crc_a(&frame) {
                                retries += 1;
                                continue;
                            }
                        }
                        self.backend.target_unmask_rx();
                    }
                    TargetEvent::Idle => {
                        if !allow_blocking_poll {
                            self.abort_picc_listen();
                            return Some(self.status_reply(resp_cmd, Pn532Status::TargetReleased));
                        }
                        if wait_fn(Duration::from_millis(10)) == WaitOutcome::Aborted {
                            self.abort_picc_listen();
                            return None;
                        }
                    }
                }
            }
        }

        self.picc = Some(picc);
        Some(self.status_reply(resp_cmd, Pn532Status::Ok))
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
        if !types.is_empty() && types.iter().all(|&ptt| (ptt & 0xC0) != 0) {
            self.unsupported_notice = Some(BridgeNotice::NfcDepUnsupported);
            return Some(vec![0xD5, resp_cmd, 0x00]);
        }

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

    fn fail_mfc_auth(&mut self) -> Pn532Status {
        self.set_mfc_session(None);
        self.active_target = None;
        self.mfc_auth_failed = true;
        self.mfc_fail_streak = self.mfc_fail_streak.saturating_add(1);
        if self.mfc_fail_streak >= 2 {
            self.unsupported_notice = Some(BridgeNotice::MfocPrngUnsupported);
        }
        Pn532Status::MfAuth
    }

    fn handle_mfc_auth(&mut self, payload: &[u8]) -> Result<Vec<u8>, Pn532Status> {
        if payload.len() != 12 {
            return Err(Pn532Status::InvalidParam);
        }
        let cmd = payload[0];
        let block = payload[1];
        let key: [u8; 6] = payload[2..8].try_into().unwrap();
        let uid: [u8; 4] = payload[8..12].try_into().unwrap();

        let mut next_cipher = MfcCipher::new(key);
        let nt: [u8; 4] = if let Some(mut active) = self.mfc_cipher.take() {
            // Nested sector-to-sector authentication without dropping RF field.
            let crc = crc_a(&[cmd, block]);
            let (tx_air, tx_bits) = active.encrypt_bytes(&[cmd, block, crc[0], crc[1]]);
            self.bump_rf();
            let Ok((rx_air, rx_last)) = self.backend.raw_nfc_a_bits_transceive(RawNfcAFrame {
                data: &tx_air,
                tx_bits,
                tx_crc: false,
                rx_crc: false,
                raw_parity: true,
                nrt_us: 12_000,
            }) else {
                return Err(self.fail_mfc_auth());
            };
            let rx_bits = if rx_last == 0 {
                rx_air.len() * 8
            } else {
                rx_air.len().saturating_sub(1) * 8 + usize::from(rx_last)
            };
            let Some(decrypted_nt) = next_cipher.decrypt_nested_nt(uid, &rx_air, rx_bits) else {
                return Err(self.fail_mfc_auth());
            };
            decrypted_nt
        } else {
            // Unauthenticated initial handshake: [0x60|0x61, block] + CRC_A -> 4-byte plaintext nT.
            self.bump_rf();
            let Ok((rx_nt, rx_last)) = self.backend.raw_nfc_a_bits_transceive(RawNfcAFrame {
                data: &[cmd, block],
                tx_bits: 16,
                tx_crc: true,
                rx_crc: false,
                raw_parity: false,
                nrt_us: 12_000,
            }) else {
                return Err(self.fail_mfc_auth());
            };
            if rx_nt.len() != 4 || rx_last != 0 {
                return Err(self.fail_mfc_auth());
            }
            let plain_nt: [u8; 4] = [rx_nt[0], rx_nt[1], rx_nt[2], rx_nt[3]];
            next_cipher.init_uid_nt(uid, plain_nt);
            plain_nt
        };

        let nr = self.next_reader_nonce();
        let (tx_auth, tx_auth_bits) = next_cipher.build_reader_auth(nt, nr);
        self.bump_rf();
        let Ok((rx_at, rx_at_last)) = self.backend.raw_nfc_a_bits_transceive(RawNfcAFrame {
            data: &tx_auth,
            tx_bits: tx_auth_bits,
            tx_crc: false,
            rx_crc: false,
            raw_parity: true,
            nrt_us: 15_000,
        }) else {
            return Err(self.fail_mfc_auth());
        };
        let rx_at_bits = if rx_at_last == 0 {
            rx_at.len() * 8
        } else {
            rx_at.len().saturating_sub(1) * 8 + usize::from(rx_at_last)
        };
        let Some(at_vec) = next_cipher.decrypt_bytes(&rx_at, rx_at_bits, 4, 0) else {
            return Err(self.fail_mfc_auth());
        };
        if at_vec.as_slice() != suc_n(nt, 96) {
            return Err(self.fail_mfc_auth());
        }

        self.mfc_auth_failed = false;
        self.mfc_fail_streak = 0;
        if self.unsupported_notice == Some(BridgeNotice::MfocPrngUnsupported) {
            self.unsupported_notice = None;
        }
        self.set_mfc_session(Some(next_cipher));
        Ok(Vec::new())
    }

    fn mfc_send_encrypted_expect_ack(
        &mut self,
        plain_with_crc: &[u8],
        nrt_us: u64,
    ) -> Result<(), Pn532Status> {
        let Some(cipher) = &mut self.mfc_cipher else {
            return Err(Pn532Status::OpNotAllowed);
        };
        let (tx_air, tx_bits) = cipher.encrypt_bytes(plain_with_crc);
        self.rf_frames = self.rf_frames.saturating_add(1);
        let (rx_air, rx_last) = self
            .backend
            .raw_nfc_a_bits_transceive(RawNfcAFrame {
                data: &tx_air,
                tx_bits,
                tx_crc: false,
                rx_crc: false,
                raw_parity: true,
                nrt_us,
            })
            .inspect_err(|_| {
                self.set_mfc_session(None);
                self.active_target = None;
            })?;
        let rx_bits = if rx_last == 0 {
            rx_air.len() * 8
        } else {
            rx_air.len().saturating_sub(1) * 8 + usize::from(rx_last)
        };
        let Some(cipher) = &mut self.mfc_cipher else {
            return Err(Pn532Status::OpNotAllowed);
        };
        let Some(ack) = cipher.decrypt_nibble(&rx_air, rx_bits) else {
            self.set_mfc_session(None);
            self.active_target = None;
            return Err(Pn532Status::Framing);
        };
        if ack != 0x0A {
            self.set_mfc_session(None);
            self.active_target = None;
            return Err(Pn532Status::OpNotAllowed);
        }
        Ok(())
    }

    fn handle_mfc_authenticated_cmd(&mut self, payload: &[u8]) -> Result<Vec<u8>, Pn532Status> {
        let Some(&op) = payload.first() else {
            return Err(Pn532Status::InvalidCmd);
        };
        match (op, payload.len()) {
            // Nested authentication (Key A or Key B)
            (0x60 | 0x61, 12) => self.handle_mfc_auth(payload),
            // MC_READ: 36-bit encrypted [0x30, block, crc0, crc1] -> 162-bit encrypted [data0..15, crc0, crc1]
            (0x30, 2) => {
                let crc = crc_a(payload);
                let cmd_crc = [0x30, payload[1], crc[0], crc[1]];
                let Some(cipher) = &mut self.mfc_cipher else {
                    return Err(Pn532Status::OpNotAllowed);
                };
                let (tx_air, tx_bits) = cipher.encrypt_bytes(&cmd_crc);
                self.rf_frames = self.rf_frames.saturating_add(1);
                let (rx_air, rx_last) = self
                    .backend
                    .raw_nfc_a_bits_transceive(RawNfcAFrame {
                        data: &tx_air,
                        tx_bits,
                        tx_crc: false,
                        rx_crc: false,
                        raw_parity: true,
                        nrt_us: 15_000,
                    })
                    .inspect_err(|_| {
                        self.set_mfc_session(None);
                        self.active_target = None;
                    })?;
                let rx_bits = if rx_last == 0 {
                    rx_air.len() * 8
                } else {
                    rx_air.len().saturating_sub(1) * 8 + usize::from(rx_last)
                };
                let Some(cipher) = &mut self.mfc_cipher else {
                    return Err(Pn532Status::OpNotAllowed);
                };
                if rx_bits == 4 {
                    let _ = cipher.decrypt_nibble(&rx_air, 4);
                    self.set_mfc_session(None);
                    self.active_target = None;
                    return Err(Pn532Status::OpNotAllowed);
                }
                let Some(plain) = cipher.decrypt_bytes(&rx_air, rx_bits, 18, 0) else {
                    self.set_mfc_session(None);
                    self.active_target = None;
                    return Err(Pn532Status::Parity);
                };
                if crc_a(&plain[..16]) != [plain[16], plain[17]] {
                    self.set_mfc_session(None);
                    self.active_target = None;
                    return Err(Pn532Status::Crc);
                }
                Ok(plain[..16].to_vec())
            }
            // MC_WRITE: Phase 1 [0xA0, block, crc] -> 4-bit ACK, Phase 2 [data0..15, crc] -> 4-bit ACK
            (0xA0, 18) => {
                let c1 = crc_a(&payload[..2]);
                self.mfc_send_encrypted_expect_ack(&[0xA0, payload[1], c1[0], c1[1]], 15_000)?;
                let mut frame2 = [0u8; 18];
                frame2[..16].copy_from_slice(&payload[2..18]);
                let c2 = crc_a(&payload[2..18]);
                frame2[16] = c2[0];
                frame2[17] = c2[1];
                self.mfc_send_encrypted_expect_ack(&frame2, 25_000)?;
                Ok(Vec::new())
            }
            // MC_DECREMENT (0xC0) / MC_INCREMENT (0xC1) / MC_RESTORE (0xC2):
            // Phase 1 [cmd, block, crc] -> 4-bit ACK; Phase 2 [val0..3, crc] (54 bits) -> silent timeout on success, NACK on error.
            (0xC0..=0xC2, 6) => {
                let c1 = crc_a(&payload[..2]);
                self.mfc_send_encrypted_expect_ack(&[op, payload[1], c1[0], c1[1]], 15_000)?;
                let c2 = crc_a(&payload[2..6]);
                let val_crc = [payload[2], payload[3], payload[4], payload[5], c2[0], c2[1]];
                let Some(cipher) = &mut self.mfc_cipher else {
                    return Err(Pn532Status::OpNotAllowed);
                };
                let (tx_air, tx_bits) = cipher.encrypt_bytes(&val_crc);
                self.rf_frames = self.rf_frames.saturating_add(1);
                match self.backend.raw_nfc_a_bits_transceive(RawNfcAFrame {
                    data: &tx_air,
                    tx_bits,
                    tx_crc: false,
                    rx_crc: false,
                    raw_parity: true,
                    nrt_us: 8_000,
                }) {
                    Err(Pn532Status::Timeout) => Ok(Vec::new()),
                    Ok((rx_air, rx_last)) => {
                        let rx_bits = if rx_last == 0 {
                            rx_air.len() * 8
                        } else {
                            rx_air.len().saturating_sub(1) * 8 + usize::from(rx_last)
                        };
                        if let Some(c) = &mut self.mfc_cipher {
                            if c.decrypt_nibble(&rx_air, rx_bits) == Some(0x0A) {
                                return Ok(Vec::new());
                            }
                        }
                        self.set_mfc_session(None);
                        self.active_target = None;
                        Err(Pn532Status::OpNotAllowed)
                    }
                    Err(e) => {
                        self.set_mfc_session(None);
                        self.active_target = None;
                        Err(e)
                    }
                }
            }
            // MC_TRANSFER: [0xB0, block, crc] -> 4-bit ACK
            (0xB0, 2) => {
                let c1 = crc_a(payload);
                self.mfc_send_encrypted_expect_ack(&[0xB0, payload[1], c1[0], c1[1]], 20_000)?;
                Ok(Vec::new())
            }
            // Encrypted HLTA
            (0x50, 2) if payload[1] == 0x00 => {
                let c1 = crc_a(payload);
                if let Some(cipher) = &mut self.mfc_cipher {
                    let (tx_air, tx_bits) = cipher.encrypt_bytes(&[0x50, 0x00, c1[0], c1[1]]);
                    self.rf_frames = self.rf_frames.saturating_add(1);
                    let _ = self.backend.raw_nfc_a_bits_transceive(RawNfcAFrame {
                        data: &tx_air,
                        tx_bits,
                        tx_crc: false,
                        rx_crc: false,
                        raw_parity: true,
                        nrt_us: 3_000,
                    });
                }
                self.set_mfc_session(None);
                self.active_target = None;
                Ok(Vec::new())
            }
            _ => Err(Pn532Status::InvalidParam),
        }
    }

    fn handle_in_data_exchange(&mut self, resp_cmd: u8, args: &[u8]) -> Vec<u8> {
        let Some((&tg, payload)) = args.split_first() else {
            return self.status_reply(resp_cmd, Pn532Status::InvalidCmd);
        };
        if (tg & 0x3F) != 1 {
            return self.status_reply(resp_cmd, Pn532Status::InvalidCmd);
        }

        if matches!(self.active_target, Some(ActiveTarget::NfcA { .. })) {
            if self.mfc_cipher.is_some() {
                return match self.handle_mfc_authenticated_cmd(payload) {
                    Ok(data) => {
                        self.last_err = 0;
                        let mut out = Vec::with_capacity(3 + data.len());
                        out.extend_from_slice(&[0xD5, resp_cmd, 0x00]);
                        out.extend_from_slice(&data);
                        out
                    }
                    Err(st) => self.status_reply(resp_cmd, st),
                };
            }
            if matches!(payload.first(), Some(0x60 | 0x61)) && payload.len() != 1 {
                return match self.handle_mfc_auth(payload) {
                    Ok(data) => {
                        self.last_err = 0;
                        let mut out = Vec::with_capacity(3 + data.len());
                        out.extend_from_slice(&[0xD5, resp_cmd, 0x00]);
                        out.extend_from_slice(&data);
                        out
                    }
                    Err(st) => self.status_reply(resp_cmd, st),
                };
            }
        }

        let res = match &mut self.active_target {
            Some(ActiveTarget::NfcA {
                isodep: Some(iso), ..
            }) => {
                self.rf_frames = self.rf_frames.saturating_add(1);
                self.backend
                    .isodep_transceive(NfcProtocol::NfcA, iso, payload)
            }
            Some(ActiveTarget::NfcA {
                info,
                isodep: None,
                refined_kind,
            }) => {
                self.rf_frames = self.rf_frames.saturating_add(1);
                let res = self.backend.type2_transceive(payload);
                if payload == [0x60] {
                    if let Ok(ver) = &res {
                        let kind = BridgeTargetKind::classify_a(info.atqa, info.sak, Some(ver), false);
                        *refined_kind = Some(kind);
                        self.last_seen_target = Some(BridgeTarget::from_slice(
                            kind,
                            &info.uid,
                            Some(info.atqa),
                            Some(info.sak),
                        ));
                    }
                }
                res
            }
            Some(ActiveTarget::NfcB { info }) => {
                self.rf_frames = self.rf_frames.saturating_add(1);
                self.backend
                    .isodep_transceive(NfcProtocol::NfcB, &mut info.isodep, payload)
            }
            Some(ActiveTarget::NfcF { info }) => {
                self.rf_frames = self.rf_frames.saturating_add(1);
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
                let raw_parity_probe = raw_parity && self.mfc_cipher.is_none();
                if raw_parity_probe && !tx_bits.is_multiple_of(9) {
                    self.unsupported_notice = Some(BridgeNotice::MfocPrngUnsupported);
                }
                self.bump_rf();
                match self.backend.raw_nfc_a_bits_transceive(req) {
                    Ok((data, rx_last_bits)) => {
                        let ctrl = (self.reg(CIU_CONTROL) & !0x07) | (rx_last_bits & 0x07);
                        self.ciu_regs.insert(CIU_CONTROL, ctrl);

                        // Refine Type 2 subtype if GET_VERSION (0x60) ran via InCommunicateThru.
                        let is_get_ver = !raw_parity
                            && ((tx_crc && args == [0x60])
                                || (!tx_crc
                                    && args.len() == 3
                                    && args[0] == 0x60
                                    && crc_a(&[0x60]) == [args[1], args[2]]));
                        if is_get_ver && data.len() >= 8 {
                            if let Some(ActiveTarget::NfcA {
                                info,
                                isodep: None,
                                refined_kind,
                            }) = &mut self.active_target
                            {
                                let kind = BridgeTargetKind::classify_a(
                                    info.atqa,
                                    info.sak,
                                    Some(&data[..8]),
                                    false,
                                );
                                *refined_kind = Some(kind);
                                self.last_seen_target = Some(BridgeTarget::from_slice(
                                    kind,
                                    &info.uid,
                                    Some(info.atqa),
                                    Some(info.sak),
                                ));
                            }
                        }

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
                        if raw_parity_probe {
                            self.unsupported_notice = Some(BridgeNotice::MfocPrngUnsupported);
                        }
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
                self.bump_rf();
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
                self.bump_rf();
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MfcCardPhase {
    Idle,
    AwaitReaderAuth {
        sector: usize,
        is_key_b: bool,
        nt: [u8; 4],
        cipher: MfcCipher,
    },
    Authenticated {
        sector: usize,
        is_key_b: bool,
        cipher: MfcCipher,
    },
    PendingWrite {
        sector: usize,
        is_key_b: bool,
        block: u8,
        cipher: MfcCipher,
    },
    PendingValue {
        sector: usize,
        is_key_b: bool,
        op: u8,
        block: u8,
        cipher: MfcCipher,
    },
}

/// Deterministic virtual MIFARE Classic card speaking real 9-bit encrypted parity Crypto1 frames.
#[derive(Clone, Debug)]
pub struct VirtualMfcCard {
    pub blocks: Vec<[u8; 16]>,
    pub transfer_reg: i32,
    nt_seed: [u8; 4],
    phase: MfcCardPhase,
}

impl VirtualMfcCard {
    pub fn new_with_size(size: MfcSize, uid: &[u8]) -> Self {
        let mut blocks = vec![[0u8; 16]; size.blocks()];
        if uid.len() == 7 {
            blocks[0][..7].copy_from_slice(uid);
            blocks[0][7] = size.default_sak();
            blocks[0][8..10].copy_from_slice(&[0x44, 0x00]);
        } else {
            let u4 = Self::auth_uid(uid);
            let bcc = u4[0] ^ u4[1] ^ u4[2] ^ u4[3];
            blocks[0][..4].copy_from_slice(&u4);
            blocks[0][4] = bcc;
            blocks[0][5] = size.default_sak();
            blocks[0][6..8].copy_from_slice(&size.default_atqa());
        }
        for s in 0..size.sectors() {
            let (first, count) = mfc_sector_range(s);
            let tr = &mut blocks[first + count - 1];
            tr[..6].copy_from_slice(&[0xFF; 6]);
            tr[6..10].copy_from_slice(&[0xFF, 0x07, 0x80, 0x69]);
            tr[10..16].copy_from_slice(&[0xFF; 6]);
        }
        Self {
            blocks,
            transfer_reg: 0,
            nt_seed: [0x42, 0x97, 0xC0, 0xA4],
            phase: MfcCardPhase::Idle,
        }
    }

    pub fn new_mini(uid: &[u8]) -> Self {
        Self::new_with_size(MfcSize::Mini, uid)
    }

    pub fn new_1k(uid: &[u8]) -> Self {
        Self::new_with_size(MfcSize::Classic1K, uid)
    }

    pub fn new_4k(uid: &[u8]) -> Self {
        Self::new_with_size(MfcSize::Classic4K, uid)
    }

    pub fn set_sector_keys(&mut self, sector: usize, key_a: [u8; 6], key_b: [u8; 6]) {
        let (first, count) = mfc_sector_range(sector);
        let idx = first + count - 1;
        if let Some(tr) = self.blocks.get_mut(idx) {
            tr[..6].copy_from_slice(&key_a);
            tr[10..16].copy_from_slice(&key_b);
        }
    }

    pub fn set_sector_trailer(
        &mut self,
        sector: usize,
        key_a: [u8; 6],
        access: [u8; 3],
        gpb: u8,
        key_b: [u8; 6],
    ) {
        let (first, count) = mfc_sector_range(sector);
        let idx = first + count - 1;
        if let Some(tr) = self.blocks.get_mut(idx) {
            tr[..6].copy_from_slice(&key_a);
            tr[6..9].copy_from_slice(&access);
            tr[9] = gpb;
            tr[10..16].copy_from_slice(&key_b);
        }
    }

    pub fn format_value_block(val: i32, addr: u8) -> [u8; 16] {
        let v = val.to_le_bytes();
        let nv = [!v[0], !v[1], !v[2], !v[3]];
        [
            v[0], v[1], v[2], v[3], nv[0], nv[1], nv[2], nv[3], v[0], v[1], v[2], v[3], addr,
            !addr, addr, !addr,
        ]
    }

    pub fn decode_value_block(blk: &[u8; 16]) -> Option<(i32, u8)> {
        for i in 0..4 {
            if blk[i] != blk[8 + i] || (blk[i] ^ blk[4 + i]) != 0xFF {
                return None;
            }
        }
        if blk[12] != blk[14] || blk[13] != blk[15] || (blk[12] ^ blk[13]) != 0xFF {
            return None;
        }
        Some((
            i32::from_le_bytes([blk[0], blk[1], blk[2], blk[3]]),
            blk[12],
        ))
    }

    pub fn reset_session(&mut self) {
        self.phase = MfcCardPhase::Idle;
    }

    pub fn in_crypto_session(&self) -> bool {
        !matches!(self.phase, MfcCardPhase::Idle)
    }

    fn auth_uid(uid: &[u8]) -> [u8; 4] {
        if uid.len() >= 4 {
            let s = uid.len() - 4;
            [uid[s], uid[s + 1], uid[s + 2], uid[s + 3]]
        } else {
            [0; 4]
        }
    }

    fn next_nt(&mut self) -> [u8; 4] {
        let nt = self.nt_seed;
        self.nt_seed = suc_n(self.nt_seed, 17);
        nt
    }

    fn sector_key(&self, block: u8, is_key_b: bool) -> Option<(usize, [u8; 6])> {
        let blk = usize::from(block);
        if blk >= self.blocks.len() {
            return None;
        }
        let (sec, _, cnt) = mfc_block_to_sector(blk);
        let (first, _) = mfc_sector_range(sec);
        let tr = self.blocks.get(first + cnt - 1)?;
        let slice = if is_key_b { &tr[10..16] } else { &tr[0..6] };
        Some((sec, slice.try_into().ok()?))
    }

    fn sector_access(&self, sector: usize) -> Option<crate::mfc_codec::DecodedAccessBits> {
        let (first, count) = mfc_sector_range(sector);
        let tr = self.blocks.get(first + count - 1)?;
        decode_mfc_access_bits([tr[6], tr[7], tr[8], tr[9]]).ok()
    }

    fn can_read_block(&self, sector: usize, idx: usize, is_key_b: bool) -> bool {
        let (blk_sec, off, cnt) = mfc_block_to_sector(idx);
        if idx >= self.blocks.len() || blk_sec != sector {
            return false;
        }
        let Some(acc) = self.sector_access(sector) else {
            return false;
        };
        if off + 1 == cnt {
            true
        } else {
            acc.data_perm_for_offset(off, cnt)
                .is_some_and(|p| p.read.allows(is_key_b))
        }
    }

    fn can_write_block(&self, sector: usize, idx: usize, is_key_b: bool) -> bool {
        let (blk_sec, off, cnt) = mfc_block_to_sector(idx);
        if idx == 0 || idx >= self.blocks.len() || blk_sec != sector {
            return false;
        }
        let Some(acc) = self.sector_access(sector) else {
            return false;
        };
        if off + 1 == cnt {
            acc.trailer.key_a_write.allows(is_key_b)
                || acc.trailer.access_write.allows(is_key_b)
                || acc.trailer.key_b_write.allows(is_key_b)
        } else {
            acc.data_perm_for_offset(off, cnt)
                .is_some_and(|p| p.write.allows(is_key_b))
        }
    }

    fn handle_raw_frame(
        &mut self,
        uid: &[u8],
        req: &RawNfcAFrame<'_>,
        halted: &mut bool,
    ) -> Result<(Vec<u8>, u8), Pn532Status> {
        let uid4 = Self::auth_uid(uid);
        match self.phase {
            MfcCardPhase::Idle => {
                // Unauthenticated initial MC_AUTH_A / MC_AUTH_B ([0x60|0x61, block])
                if req.raw_parity {
                    return Err(Pn532Status::Timeout);
                }
                let body: &[u8] = if req.tx_crc {
                    if req.tx_bits != 16 {
                        return Err(Pn532Status::Timeout);
                    }
                    &req.data[..2]
                } else {
                    if req.tx_bits != 32 || req.data.len() < 4 {
                        return Err(Pn532Status::Timeout);
                    }
                    if crc_a(&req.data[..2]) != [req.data[2], req.data[3]] {
                        return Err(Pn532Status::Crc);
                    }
                    &req.data[..2]
                };
                if !matches!(body[0], 0x60 | 0x61) {
                    return Err(Pn532Status::Timeout);
                }
                let is_key_b = body[0] == 0x61;
                let Some((sector, key)) = self.sector_key(body[1], is_key_b) else {
                    *halted = true;
                    return Err(Pn532Status::Timeout);
                };
                let nt = self.next_nt();
                let mut cipher = MfcCipher::new(key);
                cipher.init_uid_nt(uid4, nt);
                self.phase = MfcCardPhase::AwaitReaderAuth {
                    sector,
                    is_key_b,
                    nt,
                    cipher,
                };
                Ok((nt.to_vec(), 0))
            }
            MfcCardPhase::AwaitReaderAuth {
                sector,
                is_key_b,
                nt,
                mut cipher,
            } => {
                if !req.raw_parity || req.tx_bits != 72 {
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Err(Pn532Status::Timeout);
                }
                let Some((_nr, ar)) = cipher.accept_reader_auth(req.data, req.tx_bits) else {
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Err(Pn532Status::Timeout);
                };
                if ar != suc_n(nt, 64) {
                    // Valid parity but wrong key answer: reply with 4-bit encrypted NACK 0x05 and halt.
                    let (nack, _) = cipher.encrypt_nibble(0x05);
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Ok((nack.to_vec(), 4));
                }
                let (at_air, _) = cipher.encrypt_bytes(&suc_n(nt, 96));
                self.phase = MfcCardPhase::Authenticated {
                    sector,
                    is_key_b,
                    cipher,
                };
                Ok((at_air, 4))
            }
            MfcCardPhase::PendingWrite {
                sector,
                is_key_b,
                block,
                mut cipher,
            } => {
                if !req.raw_parity || req.tx_bits != 162 {
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Err(Pn532Status::Timeout);
                }
                let Some(plain) = cipher.decrypt_bytes(req.data, 162, 18, 0) else {
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Err(Pn532Status::Timeout);
                };
                let idx = usize::from(block);
                if crc_a(&plain[..16]) != [plain[16], plain[17]]
                    || !self.can_write_block(sector, idx, is_key_b)
                {
                    let (nack, _) = cipher.encrypt_nibble(0x04);
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Ok((nack.to_vec(), 4));
                }
                if mfc_is_trailer_block(idx) {
                    if let Some(acc) = self.sector_access(sector) {
                        let mut cur = self.blocks[idx];
                        if acc.trailer.key_a_write.allows(is_key_b) {
                            cur[..6].copy_from_slice(&plain[..6]);
                        }
                        if acc.trailer.access_write.allows(is_key_b) {
                            cur[6..10].copy_from_slice(&plain[6..10]);
                        } else {
                            cur[9] = plain[9];
                        }
                        if acc.trailer.key_b_write.allows(is_key_b) {
                            cur[10..16].copy_from_slice(&plain[10..16]);
                        }
                        self.blocks[idx] = cur;
                    }
                } else {
                    self.blocks[idx].copy_from_slice(&plain[..16]);
                }
                let (ack, _) = cipher.encrypt_nibble(0x0A);
                self.phase = MfcCardPhase::Authenticated {
                    sector,
                    is_key_b,
                    cipher,
                };
                Ok((ack.to_vec(), 4))
            }
            MfcCardPhase::PendingValue {
                sector,
                is_key_b,
                op,
                block,
                mut cipher,
            } => {
                if !req.raw_parity || req.tx_bits != 54 {
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Err(Pn532Status::Timeout);
                }
                let Some(plain) = cipher.decrypt_bytes(req.data, 54, 6, 0) else {
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Err(Pn532Status::Timeout);
                };
                if crc_a(&plain[..4]) != [plain[4], plain[5]] {
                    let (nack, _) = cipher.encrypt_nibble(0x04);
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Ok((nack.to_vec(), 4));
                }
                let delta = i32::from_le_bytes([plain[0], plain[1], plain[2], plain[3]]);
                let Some((cur, _)) = Self::decode_value_block(&self.blocks[usize::from(block)])
                else {
                    let (nack, _) = cipher.encrypt_nibble(0x04);
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Ok((nack.to_vec(), 4));
                };
                if op != 0xC2 && delta < 0 {
                    let (nack, _) = cipher.encrypt_nibble(0x04);
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Ok((nack.to_vec(), 4));
                }
                self.transfer_reg = match op {
                    0xC1 => cur.wrapping_add(delta),
                    0xC0 => cur.wrapping_sub(delta),
                    _ => cur,
                };
                self.phase = MfcCardPhase::Authenticated {
                    sector,
                    is_key_b,
                    cipher,
                };
                // MIFARE Classic Phase 2 of Increment/Decrement/Restore sends no ACK on success.
                Err(Pn532Status::Timeout)
            }
            MfcCardPhase::Authenticated {
                sector,
                is_key_b,
                mut cipher,
            } => {
                if !req.raw_parity || req.tx_bits != 36 {
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Err(Pn532Status::Timeout);
                }
                let Some(cmd) = cipher.decrypt_bytes(req.data, 36, 4, 0) else {
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Err(Pn532Status::Timeout);
                };
                if crc_a(&cmd[..2]) != [cmd[2], cmd[3]] {
                    self.phase = MfcCardPhase::Idle;
                    *halted = true;
                    return Err(Pn532Status::Timeout);
                }
                let op = cmd[0];
                let blk = cmd[1];
                match op {
                    0x60 | 0x61 => {
                        let next_key_b = op == 0x61;
                        let Some((next_sec, key)) = self.sector_key(blk, next_key_b) else {
                            self.phase = MfcCardPhase::Idle;
                            *halted = true;
                            return Err(Pn532Status::Timeout);
                        };
                        let nt = self.next_nt();
                        let mut next_cipher = MfcCipher::new(key);
                        let (enc_nt, _) = next_cipher.encrypt_nested_nt(uid4, nt);
                        self.phase = MfcCardPhase::AwaitReaderAuth {
                            sector: next_sec,
                            is_key_b: next_key_b,
                            nt,
                            cipher: next_cipher,
                        };
                        Ok((enc_nt.to_vec(), 4))
                    }
                    0x30 => {
                        let idx = usize::from(blk);
                        if !self.can_read_block(sector, idx, is_key_b) {
                            let (nack, _) = cipher.encrypt_nibble(0x04);
                            self.phase = MfcCardPhase::Idle;
                            *halted = true;
                            return Ok((nack.to_vec(), 4));
                        }
                        let mut data = self.blocks[idx];
                        if mfc_is_trailer_block(idx) {
                            data[..6].fill(0x00);
                            let key_b_readable = self
                                .sector_access(sector)
                                .is_some_and(|acc| acc.trailer.key_b_read.allows(is_key_b));
                            if !key_b_readable {
                                data[10..16].fill(0x00);
                            }
                        }
                        let crc = crc_a(&data);
                        let mut resp = [0u8; 18];
                        resp[..16].copy_from_slice(&data);
                        resp[16] = crc[0];
                        resp[17] = crc[1];
                        let (air, _) = cipher.encrypt_bytes(&resp);
                        self.phase = MfcCardPhase::Authenticated {
                            sector,
                            is_key_b,
                            cipher,
                        };
                        Ok((air, 2))
                    }
                    0xA0 => {
                        let idx = usize::from(blk);
                        if !self.can_write_block(sector, idx, is_key_b) {
                            let (nack, _) = cipher.encrypt_nibble(0x04);
                            self.phase = MfcCardPhase::Idle;
                            *halted = true;
                            return Ok((nack.to_vec(), 4));
                        }
                        let (ack, _) = cipher.encrypt_nibble(0x0A);
                        self.phase = MfcCardPhase::PendingWrite {
                            sector,
                            is_key_b,
                            block: blk,
                            cipher,
                        };
                        Ok((ack.to_vec(), 4))
                    }
                    0xC0..=0xC2 => {
                        let idx = usize::from(blk);
                        let (blk_sec, _, _) = mfc_block_to_sector(idx);
                        if idx >= self.blocks.len()
                            || blk_sec != sector
                            || Self::decode_value_block(&self.blocks[idx]).is_none()
                        {
                            let (nack, _) = cipher.encrypt_nibble(0x04);
                            self.phase = MfcCardPhase::Idle;
                            *halted = true;
                            return Ok((nack.to_vec(), 4));
                        }
                        let (ack, _) = cipher.encrypt_nibble(0x0A);
                        self.phase = MfcCardPhase::PendingValue {
                            sector,
                            is_key_b,
                            op,
                            block: blk,
                            cipher,
                        };
                        Ok((ack.to_vec(), 4))
                    }
                    0xB0 => {
                        let idx = usize::from(blk);
                        let (blk_sec, _, _) = mfc_block_to_sector(idx);
                        if idx >= self.blocks.len()
                            || blk == 0
                            || blk_sec != sector
                            || mfc_is_trailer_block(idx)
                        {
                            let (nack, _) = cipher.encrypt_nibble(0x04);
                            self.phase = MfcCardPhase::Idle;
                            *halted = true;
                            return Ok((nack.to_vec(), 4));
                        }
                        let addr = Self::decode_value_block(&self.blocks[idx])
                            .map(|(_, a)| a)
                            .unwrap_or(blk);
                        self.blocks[idx] = Self::format_value_block(self.transfer_reg, addr);
                        let (ack, _) = cipher.encrypt_nibble(0x0A);
                        self.phase = MfcCardPhase::Authenticated {
                            sector,
                            is_key_b,
                            cipher,
                        };
                        Ok((ack.to_vec(), 4))
                    }
                    0x50 if blk == 0x00 => {
                        self.phase = MfcCardPhase::Idle;
                        *halted = true;
                        Err(Pn532Status::Timeout)
                    }
                    _ => {
                        let (nack, _) = cipher.encrypt_nibble(0x04);
                        self.phase = MfcCardPhase::Idle;
                        *halted = true;
                        Ok((nack.to_vec(), 4))
                    }
                }
            }
        }
    }
}

/// Shared virtual external-reader channel for testing `TgInitAsTarget`, `TgGetData`, `TgSetData`,
/// and `irq_fd` multiplexing over a real PTY without physical hardware.
#[derive(Debug, Default)]
pub struct MockTargetState {
    pub listening: bool,
    pub sleeping: bool,
    /// How often the chip was stopped and put into a state by command.
    pub resets: usize,
    pub unmasked: usize,
    /// The next answers do not go out.
    pub refuse_tx: usize,
    pub pt_memory: Option<[u8; 15]>,
    pub rx_queue: VecDeque<TargetEvent>,
    pub tx_frames: VecDeque<Vec<u8>>,
}

#[derive(Clone, Debug)]
pub struct MockTargetChannel {
    pub state: Arc<Mutex<MockTargetState>>,
    irq_pipe: Option<Arc<(OwnedFd, OwnedFd)>>,
}

impl Default for MockTargetChannel {
    fn default() -> Self {
        Self::new(false)
    }
}

impl MockTargetChannel {
    pub fn new(with_irq_pipe: bool) -> Self {
        let irq_pipe = if with_irq_pipe {
            let mut fds = [0i32; 2];
            // SAFETY: `pipe2` initializes both descriptors with non-blocking + close-on-exec flags.
            if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } == 0 {
                // SAFETY: freshly created descriptors.
                let r = unsafe { OwnedFd::from_raw_fd(fds[0]) };
                let w = unsafe { OwnedFd::from_raw_fd(fds[1]) };
                Some(Arc::new((r, w)))
            } else {
                None
            }
        } else {
            None
        };
        Self {
            state: Arc::new(Mutex::new(MockTargetState::default())),
            irq_pipe,
        }
    }

    pub fn push_event(&self, ev: TargetEvent) {
        if let Ok(mut st) = self.state.lock() {
            st.rx_queue.push_back(ev);
        }
        if let Some(pipe) = &self.irq_pipe {
            let b = [1u8];
            // SAFETY: `pipe.1` is an open non-blocking write end.
            unsafe {
                let _ = libc::write(pipe.1.as_raw_fd(), b.as_ptr().cast(), 1);
            }
        }
    }

    pub fn pop_tx(&self) -> Option<Vec<u8>> {
        self.state.lock().ok()?.tx_frames.pop_front()
    }

    pub fn wait_tx(&self, timeout: Duration) -> Option<Vec<u8>> {
        let t0 = Instant::now();
        loop {
            if let Some(f) = self.pop_tx() {
                return Some(f);
            }
            if t0.elapsed() >= timeout {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn is_listening(&self) -> bool {
        self.state.lock().map(|s| s.listening).unwrap_or(false)
    }

    /// Drives a complete NFC Forum Type 4 Tag reader tap against this virtual target channel,
    /// reading the emulated NDEF message via ISO 14443-4A T=CL and ending with `S(DESELECT)`.
    pub fn drive_forum_tag4_reader(&self, stop: &AtomicBool) -> Result<Vec<u8>, String> {
        use crate::st25::isodep_exchange;

        let t0 = Instant::now();
        while !self.is_listening() {
            if stop.load(Ordering::Acquire) || t0.elapsed() > Duration::from_secs(3) {
                return Err("timed out waiting for target_start_a".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        self.push_event(TargetEvent::Activated);
        self.push_event(TargetEvent::RxFrame(vec![0xE0, 0x81]));
        let ats = self
            .wait_tx(Duration::from_secs(1))
            .ok_or_else(|| "no ATS reply from target".to_string())?;
        let (fsc, fwt_us) = parse_ats_params(&ats);
        let mut iso = IsoDepState {
            block_num: 0,
            fsc,
            fwt_us: fwt_us.max(250_000),
            cid: 1,
        };

        let mut apdu = |cmd: &[u8]| -> Result<Vec<u8>, String> {
            isodep_exchange(&mut iso, cmd, |frame, timeout_us| {
                self.push_event(TargetEvent::RxFrame(frame.to_vec()));
                self.wait_tx(Duration::from_micros(timeout_us).max(Duration::from_millis(500)))
                    .ok_or(Pn532Status::Timeout)
            })
            .map_err(|e| format!("ISO-DEP exchange failed: {e:?}"))
        };

        let sel_aid = apdu(&[
            0x00, 0xA4, 0x04, 0x00, 0x07, 0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x01, 0x00,
        ])?;
        if sel_aid.as_slice() != [0x90, 0x00] {
            let sel_v1 = apdu(&[
                0x00, 0xA4, 0x04, 0x00, 0x07, 0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x00,
            ])?;
            if sel_v1.as_slice() != [0x90, 0x00] {
                return Err(format!("NDEF AID select rejected: {sel_aid:02X?}"));
            }
        }

        let sel_cc = apdu(&[0x00, 0xA4, 0x00, 0x0C, 0x02, 0xE1, 0x03])?;
        if sel_cc.as_slice() != [0x90, 0x00] {
            let sel_cc_v1 = apdu(&[0x00, 0xA4, 0x00, 0x00, 0x02, 0xE1, 0x03])?;
            if sel_cc_v1.as_slice() != [0x90, 0x00] {
                return Err(format!("CC select rejected: {sel_cc:02X?}"));
            }
        }
        let cc = apdu(&[0x00, 0xB0, 0x00, 0x00, 0x0F])?;
        if cc.len() < 17 || cc[cc.len() - 2..] != [0x90, 0x00] {
            return Err(format!("unexpected CC read: {cc:02X?}"));
        }
        let ndef_fid = [cc[9], cc[10]];

        let sel_ndef = apdu(&[0x00, 0xA4, 0x00, 0x0C, 0x02, ndef_fid[0], ndef_fid[1]])?;
        if sel_ndef.as_slice() != [0x90, 0x00] {
            let sel_ndef_v1 = apdu(&[0x00, 0xA4, 0x00, 0x00, 0x02, ndef_fid[0], ndef_fid[1]])?;
            if sel_ndef_v1.as_slice() != [0x90, 0x00] {
                return Err(format!("NDEF file select rejected: {sel_ndef:02X?}"));
            }
        }

        let len_res = apdu(&[0x00, 0xB0, 0x00, 0x00, 0x02])?;
        if len_res.len() < 4 || len_res[2..4] != [0x90, 0x00] {
            return Err(format!("NDEF length read failed: {len_res:02X?}"));
        }
        let nlen = usize::from(u16::from_be_bytes([len_res[0], len_res[1]]));
        let mut ndef_data = Vec::with_capacity(nlen);
        let mut off = 2usize;
        while ndef_data.len() < nlen {
            let ask = (nlen - ndef_data.len()).min(56) as u8;
            let [hi, lo] = (off as u16).to_be_bytes();
            let chunk = apdu(&[0x00, 0xB0, hi, lo, ask])?;
            if chunk.len() < 2 || chunk[chunk.len() - 2..] != [0x90, 0x00] {
                return Err(format!("NDEF body read failed: {chunk:02X?}"));
            }
            ndef_data.extend_from_slice(&chunk[..chunk.len() - 2]);
            off += usize::from(ask);
        }

        // Send S(DESELECT) with CID=1 to conclude the Type 4 session cleanly.
        self.push_event(TargetEvent::RxFrame(vec![0xCA, 0x01]));
        let _ = self.wait_tx(Duration::from_millis(500));
        Ok(ndef_data)
    }

    fn irq_fd(&self) -> Option<RawFd> {
        self.irq_pipe.as_ref().map(|p| p.0.as_raw_fd())
    }

    fn drain_pipe(&self) {
        if let Some(pipe) = &self.irq_pipe {
            let mut buf = [0u8; 64];
            loop {
                // SAFETY: `pipe.0` is an open non-blocking read end and `buf` is valid stack memory.
                let n =
                    unsafe { libc::read(pipe.0.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    break;
                }
            }
        }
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
    pub mfc: Option<VirtualMfcCard>,
    pub target: MockTargetChannel,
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
            mfc: None,
            target: MockTargetChannel::default(),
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
    pub fn classic_1k() -> Self {
        let uid = vec![0xC2, 0xA8, 0x2D, 0xF4];
        let vcard = VirtualMfcCard::new_1k(&uid);
        Self {
            nfc_a: Some(SelectedNfcA {
                atqa: [0x04, 0x00],
                sak: 0x08,
                uid,
            }),
            mfc: Some(vcard),
            ..Default::default()
        }
    }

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

    fn irq_fd(&self) -> Option<RawFd> {
        self.target.irq_fd()
    }

    fn set_field(&mut self, on: bool) -> bool {
        if on && passive_enabled() {
            self.field = false;
            self.halted = false;
            self.magic_step1 = false;
            self.magic_unlocked = false;
            if let Some(mfc) = &mut self.mfc {
                mfc.reset_session();
            }
            return false;
        }
        if !on || !self.field {
            self.halted = false;
            self.magic_step1 = false;
            self.magic_unlocked = false;
            if let Some(mfc) = &mut self.mfc {
                mfc.reset_session();
            }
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
        if let Some(mfc) = &mut self.mfc {
            mfc.reset_session();
        }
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
        if let Some(mfc) = &mut self.mfc {
            mfc.reset_session();
        }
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
            if let Some(mfc) = &mut self.mfc {
                mfc.reset_session();
            }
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

        if let Some(mfc) = &mut self.mfc {
            if self.halted
                && !(req.tx_bits == 7
                    && !req.raw_parity
                    && matches!(req.data.first().map(|b| b & 0x7F), Some(0x52 | 0x40)))
            {
                return Err(Pn532Status::Timeout);
            }
            let is_mfc_auth_start = !mfc.in_crypto_session()
                && !req.raw_parity
                && ((req.tx_crc && req.tx_bits == 16) || (!req.tx_crc && req.tx_bits == 32))
                && matches!(req.data.first(), Some(0x60 | 0x61));
            if mfc.in_crypto_session() || is_mfc_auth_start {
                return mfc.handle_raw_frame(&card.uid, &req, &mut self.halted);
            }
        }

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
            if let Some(mfc) = &mut self.mfc {
                mfc.blocks[0].copy_from_slice(cmd_body);
            }
            if let Some(a) = &mut self.nfc_a {
                if a.uid.len() == 4 {
                    a.uid.copy_from_slice(&cmd_body[..4]);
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

    fn target_start_a(&mut self, _id7: bool, pt: &[u8; 15]) -> bool {
        if passive_enabled() {
            self.target_stop();
            return false;
        }
        self.field = false;
        if let Ok(mut st) = self.target.state.lock() {
            st.listening = true;
            st.sleeping = false;
            st.pt_memory = Some(*pt);
        }
        true
    }

    fn target_poll(&mut self) -> TargetEvent {
        if passive_enabled() {
            self.target_stop();
            return TargetEvent::FieldLost;
        }
        if let Ok(mut st) = self.target.state.lock() {
            if !st.listening {
                return TargetEvent::FieldLost;
            }
            let next = st.rx_queue.pop_front().unwrap_or(TargetEvent::Idle);
            if st.rx_queue.is_empty() {
                drop(st);
                self.target.drain_pipe();
            }
            next
        } else {
            TargetEvent::FieldLost
        }
    }

    fn target_tx_crc_a(&mut self, payload: &[u8]) -> bool {
        if passive_enabled() {
            self.target_stop();
            return false;
        }
        if let Ok(mut st) = self.target.state.lock() {
            if !st.listening {
                return false;
            }
            if st.refuse_tx > 0 {
                st.refuse_tx -= 1;
                return false;
            }
            st.tx_frames.push_back(payload.to_vec());
            true
        } else {
            false
        }
    }

    fn target_tx_bits4(&mut self, nibble: u8) -> bool {
        self.target_tx_crc_a(&[nibble & 0x0F])
    }

    fn target_unmask_rx(&mut self) {
        if let Ok(mut st) = self.target.state.lock() {
            st.unmasked += 1;
        }
    }

    fn target_note_halted(&mut self) {
        if let Ok(mut st) = self.target.state.lock() {
            st.sleeping = true;
        }
    }

    fn target_sense(&mut self) {
        if let Ok(mut st) = self.target.state.lock() {
            st.sleeping = false;
            st.resets += 1;
        }
    }

    fn target_sleep(&mut self) {
        if let Ok(mut st) = self.target.state.lock() {
            st.sleeping = true;
            st.resets += 1;
        }
    }

    fn target_stop(&mut self) {
        if let Ok(mut st) = self.target.state.lock() {
            st.listening = false;
            st.sleeping = false;
        }
        self.target.drain_pipe();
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
        match fs::symlink_metadata(link_path) {
            Ok(meta) if !meta.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("refusing to overwrite non-symlink {}", link_path.display()),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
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
        let mut client_connected = false;
        let mut rx_buf = [0u8; 512];

        telemetry.publish(engine.bridge_state(false));

        while !stop.load(Ordering::Acquire) {
            engine.enforce_passive();
            engine.service_picc_keepalive();
            telemetry.publish(engine.bridge_state(client_connected));

            if engine.picc_active() {
                last_activity = Instant::now();
            }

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
                let irq_fd = if engine.picc_active() {
                    engine.backend.irq_fd()
                } else {
                    None
                };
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
                    libc::pollfd {
                        fd: irq_fd.unwrap_or(-1),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let timeout_ms = engine.next_poll_timeout_ms();
                // SAFETY: `pfds` has 3 valid stack entries (`fd = -1` entries are ignored by `poll`).
                let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 3, timeout_ms) };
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

                engine.service_picc_keepalive();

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
                        client_connected = true;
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
                            engine.host_tx = engine.host_tx.saturating_add(1);
                            let _ = write_all_nonblocking(self.master.as_raw_fd(), &last_response);
                        }
                    }
                    HsuEvent::Command { cmd, args } => {
                        client_connected = true;
                        let _ = write_all_nonblocking(self.master.as_raw_fd(), &PN532_ACK);
                        let master_fd = self.master.as_raw_fd();
                        let is_target_cmd = matches!(cmd, 0x86 | 0x8C | 0x8E | 0x94);
                        let irq_fd = if is_target_cmd {
                            engine.backend.irq_fd()
                        } else {
                            None
                        };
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
                                libc::pollfd {
                                    fd: irq_fd.unwrap_or(-1),
                                    events: libc::POLLIN,
                                    revents: 0,
                                },
                            ];
                            let ms = dur.as_millis().min(i32::MAX as u128) as i32;
                            // SAFETY: `w_pfds` has 3 valid stack entries (`fd = -1` entries are ignored by `poll`).
                            let rc = unsafe { libc::poll(w_pfds.as_mut_ptr(), 3, ms) };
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

                        let maybe_payload = engine.handle_command_tracked(
                            cmd,
                            &args,
                            Some((telemetry, client_connected)),
                            &mut wait_slice,
                        );
                        telemetry.publish(engine.bridge_state(client_connected));
                        if let Some(payload) = maybe_payload {
                            last_response = encode_pn532_frame(&payload);
                            let _ = write_all_nonblocking(self.master.as_raw_fd(), &last_response);
                        }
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
                client_connected = false;
                engine.on_client_disconnect();
                telemetry.publish(engine.bridge_state(false));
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
        let mut stopped = engine.bridge_state(false);
        stopped.rf_state = BridgeRfState::Stopped;
        telemetry.publish(stopped);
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

    #[test]
    fn pn532_engine_supports_mfc_initial_and_nested_auth_blocks_and_values() {
        // Use a 7-byte UID Classic card so CL2 4-byte UID authentication is also verified.
        let full_uid = vec![0x04, 0x11, 0x22, 0xC2, 0xA8, 0x2D, 0xF4];
        let cl2_uid = [0xC2, 0xA8, 0x2D, 0xF4];
        let key_mad_a = [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5];
        let key_ndef_a = [0xD3, 0xF7, 0xD3, 0xF7, 0xD3, 0xF7];
        let key_sec1_b = [0xB0, 0xB1, 0xB2, 0xB3, 0xB4, 0xB5];

        let mut vcard = VirtualMfcCard::new_1k(&full_uid);
        vcard.set_sector_keys(0, key_mad_a, [0xFF; 6]);
        vcard.set_sector_keys(1, key_ndef_a, key_sec1_b);
        vcard.blocks[1].copy_from_slice(b"MAD-SECTOR-0-BLK");
        vcard.blocks[4].copy_from_slice(b"NDEF-SECTOR1-BLK");
        vcard.blocks[5] = VirtualMfcCard::format_value_block(100, 5);
        vcard.blocks[6] = VirtualMfcCard::format_value_block(0, 6);

        let mut eng = Pn532Engine::new(MockNfcBackend {
            nfc_a: Some(SelectedNfcA {
                atqa: [0x44, 0x00],
                sak: 0x08,
                uid: full_uid.clone(),
            }),
            mfc: Some(vcard),
            ..Default::default()
        });

        assert_eq!(eng.handle_command(0x4A, &[0x01, 0x00])[2], 0x01);

        // Wrong key trial returns 0x14 (PN532_EMFAUTH), clears MFCrypto1On, and drops card selection.
        let mut wrong_auth = vec![0x01, 0x60, 0x01];
        wrong_auth.extend_from_slice(&[0xFF; 6]);
        wrong_auth.extend_from_slice(&cl2_uid);
        assert_eq!(
            eng.handle_command(0x40, &wrong_auth),
            vec![0xD5, 0x41, Pn532Status::MfAuth as u8]
        );
        assert_eq!(
            eng.handle_command(0x06, &[0x63, 0x38]),
            vec![0xD5, 0x07, 0x00]
        );

        // Key-trial loop re-selects the card and authenticates Sector 0 with non-palindromic MAD key A0..A5.
        assert_eq!(eng.handle_command(0x4A, &[0x01, 0x00])[2], 0x01);
        let mut auth0 = vec![0x01, 0x60, 0x01];
        auth0.extend_from_slice(&key_mad_a);
        auth0.extend_from_slice(&cl2_uid);
        assert_eq!(eng.handle_command(0x40, &auth0), vec![0xD5, 0x41, 0x00]);
        assert_eq!(
            eng.handle_command(0x06, &[0x63, 0x38]),
            vec![0xD5, 0x07, 0x08]
        );

        // Authenticated MC_READ (0x30) on block 1 and sector trailer block 3 (Key A masked to 00..00).
        let rd1 = eng.handle_command(0x40, &[0x01, 0x30, 0x01]);
        assert_eq!(&rd1[..3], &[0xD5, 0x41, 0x00]);
        assert_eq!(&rd1[3..], b"MAD-SECTOR-0-BLK");
        let rd3 = eng.handle_command(0x40, &[0x01, 0x30, 0x03]);
        assert_eq!(&rd3[3..9], &[0x00; 6]);

        // Authenticated MC_WRITE (0xA0) on block 2 and read-back verification.
        let mut wr2 = vec![0x01, 0xA0, 0x02];
        wr2.extend_from_slice(b"WRITTEN-CLASSIC!");
        assert_eq!(eng.handle_command(0x40, &wr2), vec![0xD5, 0x41, 0x00]);
        let rd2 = eng.handle_command(0x40, &[0x01, 0x30, 0x02]);
        assert_eq!(&rd2[3..], b"WRITTEN-CLASSIC!");

        // Nested sector-to-sector re-authentication without dropping RF field:
        // Sector 0 (A0..A5) -> Sector 1 Key A (D3 F7..) -> Sector 1 Key B (B0..B5).
        let mut auth1_a = vec![0x01, 0x60, 0x04];
        auth1_a.extend_from_slice(&key_ndef_a);
        auth1_a.extend_from_slice(&cl2_uid);
        assert_eq!(eng.handle_command(0x40, &auth1_a), vec![0xD5, 0x41, 0x00]);
        let rd4 = eng.handle_command(0x40, &[0x01, 0x30, 0x04]);
        assert_eq!(&rd4[3..], b"NDEF-SECTOR1-BLK");

        let mut auth1_b = vec![0x01, 0x61, 0x05];
        auth1_b.extend_from_slice(&key_sec1_b);
        auth1_b.extend_from_slice(&cl2_uid);
        assert_eq!(eng.handle_command(0x40, &auth1_b), vec![0xD5, 0x41, 0x00]);

        // Value block commands: Increment (+25) + Transfer -> 125, Decrement (-40) + Transfer -> 85,
        // Restore (from block 5) + Transfer (to block 6) -> 125.
        let mut inc = vec![0x01, 0xC1, 0x05];
        inc.extend_from_slice(&25i32.to_le_bytes());
        assert_eq!(eng.handle_command(0x40, &inc), vec![0xD5, 0x41, 0x00]);
        assert_eq!(
            eng.handle_command(0x40, &[0x01, 0xB0, 0x05]),
            vec![0xD5, 0x41, 0x00]
        );
        let blk5: [u8; 16] = eng.handle_command(0x40, &[0x01, 0x30, 0x05])[3..]
            .try_into()
            .unwrap();
        assert_eq!(VirtualMfcCard::decode_value_block(&blk5), Some((125, 5)));

        let mut dec = vec![0x01, 0xC0, 0x05];
        dec.extend_from_slice(&40i32.to_le_bytes());
        assert_eq!(eng.handle_command(0x40, &dec), vec![0xD5, 0x41, 0x00]);
        assert_eq!(
            eng.handle_command(0x40, &[0x01, 0xB0, 0x06]),
            vec![0xD5, 0x41, 0x00]
        );
        let blk6: [u8; 16] = eng.handle_command(0x40, &[0x01, 0x30, 0x06])[3..]
            .try_into()
            .unwrap();
        assert_eq!(VirtualMfcCard::decode_value_block(&blk6), Some((85, 6)));

        let mut rst = vec![0x01, 0xC2, 0x05];
        rst.extend_from_slice(&0i32.to_le_bytes());
        assert_eq!(eng.handle_command(0x40, &rst), vec![0xD5, 0x41, 0x00]);
        assert_eq!(
            eng.handle_command(0x40, &[0x01, 0xB0, 0x06]),
            vec![0xD5, 0x41, 0x00]
        );
        let blk6_restored: [u8; 16] = eng.handle_command(0x40, &[0x01, 0x30, 0x06])[3..]
            .try_into()
            .unwrap();
        assert_eq!(
            VirtualMfcCard::decode_value_block(&blk6_restored),
            Some((125, 6))
        );

        // Host clearing CIU_STATUS2 (0x6338) bit 0x08 drops the active Classic cipher session.
        eng.handle_command(0x08, &[0x63, 0x38, 0x00]);
        assert!(eng.mfc_cipher.is_none());
    }

    fn build_tg_init_args(
        mode: u8,
        atqa: [u8; 2],
        nfcid1t: [u8; 3],
        sak: u8,
        tk: &[u8],
    ) -> Vec<u8> {
        let mut args = Vec::with_capacity(38 + tk.len());
        args.push(mode);
        args.extend_from_slice(&atqa);
        args.extend_from_slice(&nfcid1t);
        args.push(sak);
        args.extend_from_slice(&[0u8; 18]); // FeliCaParams
        args.extend_from_slice(&[0u8; 10]); // NFCID3t
        args.push(0x00); // LEN_Gt
        args.push(tk.len() as u8); // LEN_Tk
        args.extend_from_slice(tk);
        args
    }

    #[test]
    fn pn532_engine_supports_picc_type4a_rats_pps_chaining_wtx_deselect_and_abort() {
        let target_chan = MockTargetChannel::new(true);
        let mut eng = Pn532Engine::new(MockNfcBackend {
            target: target_chan.clone(),
            ..Default::default()
        });

        // Reject DEP_ONLY (0x02) and Layer-3 Type-2 (SAK=0x00, mode=0x01, PARAM_ISO14443_4_PICC=0)
        // with the 8-byte Error Frame payload [0x7F].
        eng.handle_command(0x12, &[0x14]);
        let dep_args = build_tg_init_args(0x02, [0x04, 0x00], [0x12, 0x34, 0x56], 0x20, &[]);
        assert_eq!(eng.handle_command(0x8C, &dep_args), vec![0x7F]);
        let tag2_args = build_tg_init_args(0x01, [0x44, 0x00], [0x12, 0x34, 0x56], 0x00, &[]);
        assert_eq!(eng.handle_command(0x8C, &tag2_args), vec![0x7F]);

        // PN532_ACK abort mid-TgInitAsTarget stops target listening and emits None.
        let tag4_args = build_tg_init_args(0x05, [0x04, 0x00], [0x12, 0x34, 0x56], 0x20, &[0x80]);
        assert_eq!(
            eng.handle_command_with_wait(0x8C, &tag4_args, &mut |_| WaitOutcome::Aborted),
            None
        );
        assert!(!target_chan.is_listening());

        // Queue external reader activation: RATS (FSDI=2 => FSD=32 bytes, CID=1) + 106k PPS.
        eng.handle_command(0x12, &[0x34]); // fISO14443-4_PICC enabled
        target_chan.push_event(TargetEvent::Activated);
        target_chan.push_event(TargetEvent::RxFrame(vec![0xE0, 0x21]));
        target_chan.push_event(TargetEvent::RxFrame(vec![0xD1, 0x11, 0x00]));

        let init_reply = eng
            .handle_command_with_wait(0x8C, &tag4_args, &mut |_| WaitOutcome::Ready)
            .unwrap();
        assert_eq!(init_reply, vec![0xD5, 0x8D, 0x08, 0xE0, 0x21]);
        assert_eq!(
            target_chan.pop_tx(),
            Some(vec![0x06, 0x78, 0x80, 0x81, 0x02, 0x80])
        );
        assert_eq!(target_chan.pop_tx(), Some(vec![0xD1]));
        assert_eq!(eng.handle_command(0x8A, &[]), vec![0xD5, 0x8B, 0x01, 0x00]);

        // PCD -> PICC chained I-block APDU (2 chunks with CID=1):
        // Chunk 0 (chained, BN=0, CID=1): [0x1A, 0x01, 0x00, 0xA4, 0x04, 0x00] -> R(ACK) [0xAA, 0x01]
        // Chunk 1 (final, BN=1, CID=1): [0x0B, 0x01, 0x07, 0xD2, 0x76, 0x00, 0x85, 0x01, 0x01]
        target_chan.push_event(TargetEvent::RxFrame(vec![
            0x1A, 0x01, 0x00, 0xA4, 0x04, 0x00,
        ]));
        target_chan.push_event(TargetEvent::RxFrame(vec![
            0x0B, 0x01, 0x07, 0xD2, 0x76, 0x00, 0x85, 0x01, 0x01,
        ]));
        let get1 = eng
            .handle_command_with_wait(0x86, &[], &mut |_| WaitOutcome::Ready)
            .unwrap();
        assert_eq!(target_chan.pop_tx(), Some(vec![0xAA, 0x01]));
        assert_eq!(
            get1,
            vec![
                0xD5, 0x87, 0x00, 0x00, 0xA4, 0x04, 0x00, 0x07, 0xD2, 0x76, 0x00, 0x85, 0x01, 0x01
            ]
        );

        // Simulate >45 ms host delay before TgSetData (0x8E): autonomous S(WTX) must fire!
        if let Some(picc) = &mut eng.picc {
            picc.last_host_deadline_base = Instant::now() - Duration::from_millis(50);
        }
        eng.service_picc_keepalive();
        assert_eq!(target_chan.pop_tx(), Some(vec![0xFA, 0x01, 0x01]));
        // External reader confirms S(WTX)
        target_chan.push_event(TargetEvent::RxFrame(vec![0xFA, 0x01, 0x01]));

        // PICC -> PCD chained response APDU (40 bytes > FSD=32, max_inf = 32 - 4 = 28 bytes):
        // First chunk (28B, BN=1, chained -> PCB 0x1B, CID 0x01); simulate PCD R(NAK) BN=1 first
        // to verify retransmission, then PCD R(ACK) BN=0 ([0xAA, 0x01]) for second chunk (12B, BN=0 -> PCB 0x0A).
        let resp_apdu: Vec<u8> = (0u8..40).collect();
        target_chan.push_event(TargetEvent::RxFrame(vec![0xBB, 0x01]));
        target_chan.push_event(TargetEvent::RxFrame(vec![0xAA, 0x01]));
        let set1 = eng
            .handle_command_with_wait(0x8E, &resp_apdu, &mut |_| WaitOutcome::Ready)
            .unwrap();
        assert_eq!(set1, vec![0xD5, 0x8F, 0x00]);
        let tx_c0 = target_chan.pop_tx().unwrap();
        let tx_c0_retry = target_chan.pop_tx().unwrap();
        let tx_c1 = target_chan.pop_tx().unwrap();
        assert_eq!(tx_c0, tx_c0_retry);
        assert_eq!(&tx_c0[..2], &[0x1B, 0x01]);
        assert_eq!(&tx_c0[2..], &resp_apdu[..28]);
        assert_eq!(&tx_c1[..2], &[0x0A, 0x01]);
        assert_eq!(&tx_c1[2..], &resp_apdu[28..]);

        // S(DESELECT) ([0xCA, 0x01]) replies [0xCA, 0x01], stops target mode, and returns 0x29 (TargetReleased).
        target_chan.push_event(TargetEvent::RxFrame(vec![0xCA, 0x01]));
        let get_end = eng
            .handle_command_with_wait(0x86, &[], &mut |_| WaitOutcome::Ready)
            .unwrap();
        assert_eq!(target_chan.pop_tx(), Some(vec![0xCA, 0x01]));
        assert_eq!(get_end, vec![0xD5, 0x87, Pn532Status::TargetReleased as u8]);
        assert!(!target_chan.is_listening());
    }
}
