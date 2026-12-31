use std::io;
use std::os::unix::io::RawFd;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::io::{GpioLine, GpioV2LineEvent, LineMode, Spi};
use crate::nfc_trace::{Action, Lost, Rest, Trace};
use crate::passive_enabled;
use crate::pins::{GPIO_NFC_IRQ, SPI_CAP_PRIMARY, SPI_NFC};
use crate::probe::lora1262_expander_present;
use crate::sysfs::{ensure_nfc_spidev, CapSession};

const SPI_HZ: u32 = 5_000_000;

const REG_IO_CONF1: u8 = 0x00;
const REG_OP_CONTROL: u8 = 0x02;
const REG_MODE: u8 = 0x03;
const REG_BIT_RATE: u8 = 0x04;
const REG_ISO14443A: u8 = 0x05;
const REG_PASSIVE_TARGET: u8 = 0x08;
const REG_AUX: u8 = 0x0A;
const REG_RX_CONF1: u8 = 0x0B;
const REG_MASK_RX_TIMER: u8 = 0x0F;
const REG_NRT1: u8 = 0x10;
const REG_TIMER_EMV: u8 = 0x12;
const REG_IRQ_MASK_MAIN: u8 = 0x16;
const REG_IRQ_MAIN: u8 = 0x1A;
const REG_FIFO_STATUS1: u8 = 0x1E;
#[cfg(test)]
const REG_FIFO_STATUS2: u8 = 0x1F;
const REG_PASSIVE_TARGET_STATE: u8 = 0x21;
const REG_NUM_TX1: u8 = 0x22;
const REG_ANT_TUNE1: u8 = 0x26;
const REG_TX_DRIVER: u8 = 0x28;
const REG_PT_MOD: u8 = 0x29;
const REG_EXT_FIELD_ON: u8 = 0x2A;
const REG_EXT_FIELD_OFF: u8 = 0x2B;
const REG_AUX_DISPLAY: u8 = 0x31;
const REG_IC_IDENTITY: u8 = 0x3F;

const REGB_EMD_SUPPRESSION: u8 = 0x05;
const REGB_CORR_CONF1: u8 = 0x0C;
const REGB_FIELD_ON_GT: u8 = 0x15;
const REGB_AUX_MOD: u8 = 0x28;
const REGB_RES_AM_MOD: u8 = 0x2A;
const REGB_OVERSHOOT1: u8 = 0x30;

const CMD_SET_DEFAULT: u8 = 0xC1;
const CMD_STOP_ALL: u8 = 0xC2;
const CMD_TRANSMIT_WITH_CRC: u8 = 0xC4;
const CMD_TRANSMIT_WITHOUT_CRC: u8 = 0xC5;
const CMD_TRANSMIT_REQA: u8 = 0xC6;
const CMD_TRANSMIT_WUPA: u8 = 0xC7;
const CMD_INITIAL_FIELD_ON: u8 = 0xC8;
const CMD_GOTO_SENSE: u8 = 0xCD;
const CMD_GOTO_SLEEP: u8 = 0xCE;
const CMD_UNMASK_RECEIVE_DATA: u8 = 0xD1;
const CMD_RESET_RX_GAIN: u8 = 0xD5;
const CMD_ADJUST_REGULATORS: u8 = 0xD6;
const CMD_CLEAR_FIFO: u8 = 0xDB;
const CMD_SPACE_B: u8 = 0xFB;
const CMD_TEST_ACCESS: u8 = 0xFC;

const OP_READ: u8 = 0x40;
const OP_FIFO_LOAD: u8 = 0x80;
const OP_FIFO_READ: u8 = 0x9F;
const OP_PT_A_LOAD: u8 = 0xA0;
const OP_PT_F_LOAD: u8 = 0xA8;

const OP_EN: u8 = 0x80;
const OP_RX_EN: u8 = 0x40;
const OP_TX_EN: u8 = 0x08;
const OP_WU: u8 = 0x04;
const OP_EN_FD_MASK: u8 = 0x03;
const OP_EN_FD_CA: u8 = 0x01;
const OP_EN_FD_AUTO: u8 = 0x03;

const MODE_INIT_A: u8 = 0x08;
const MODE_INIT_B: u8 = 0x10;
const MODE_INIT_F: u8 = 0x18;
const MODE_INIT_V: u8 = 0x30;
const MODE_TARGET_A: u8 = 0x88;
const MODE_TARGET_F: u8 = 0x98;

const PT_LISTEN: u8 = 0x5C;
const PT_D_106_AC_A: u8 = 0x01;
const PT_STATE_OFF: u8 = 0x00;
const PT_STATE_ACTIVE: u8 = 0x05;
/// Set when the card was woken up from sleep.
const PT_STATE_STAR: u8 = 0x08;
const AUX_NFC_ID_MASK: u8 = 0x30;
const AUX_NFC_ID_7: u8 = 0x10;
const AUX_MOD_LM: u8 = 0x30;
const AUX_DISPLAY_EFD_O: u8 = 0x40;
const AUX_DISPLAY_OSC_OK: u8 = 0x10;
const AUX_DIS_CORR: u8 = 0x04;
const AUX_NO_CRC_RX: u8 = 0x80;
const ISO14443A_NO_TX_PAR: u8 = 0x80;
const ISO14443A_NO_RX_PAR: u8 = 0x40;
const ISO14443A_ANTCL: u8 = 0x01;
const TIMER_NRT_STEP_4096: u8 = 0x01;
const TIMER_NRT_EMV: u8 = 0x02;

const I_OSC: u32 = 0x8000_0000;
#[cfg(test)]
const I_RXS: u32 = 0x2000_0000;
const I_RXE: u32 = 0x1000_0000;
const I_TXE: u32 = 0x0800_0000;
const I_NRE: u32 = 0x0040_0000;
const I_EON: u32 = 0x0010_0000;
const I_EOF: u32 = 0x0008_0000;
const I_CAC: u32 = 0x0004_0000;
const I_CAT: u32 = 0x0002_0000;
const I_CRC: u32 = 0x0000_8000;
const I_PAR: u32 = 0x0000_4000;
const I_ERR2: u32 = 0x0000_2000;
const I_ERR1: u32 = 0x0000_1000;
const I_WU_A: u32 = 0x0000_0001;
const I_WU_A_X: u32 = 0x0000_0002;
const I_WU_F: u32 = 0x0000_0010;
const I_RX_BAD: u32 = I_CRC | I_PAR | I_ERR1 | I_ERR2;
const I_SELECTED: u32 = I_WU_A | I_WU_A_X;

const FIFO_LEN: usize = 512;
/// The whole memory of an NTAG216 in one answer.
const MAX_TARGET_TX: usize = 924;
/// The time of one byte and its parity bit at 106 kbit/s.
const BYTE_US: u64 = 85;

/// How often an emulated card looks whether Passive is on, while no reader waits for it.
const PASSIVE_EVERY: Duration = Duration::from_millis(200);
/// And when a reader never leaves it a moment.
const PASSIVE_AT_LATEST: Duration = Duration::from_secs(1);

const FC_HZ: u64 = 13_560_000;
const FSC_TABLE: [usize; 9] = [16, 24, 32, 40, 48, 64, 96, 128, 256];

#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Pn532Status {
    #[default]
    Ok = 0x00,
    Timeout = 0x01,
    Crc = 0x02,
    Parity = 0x03,
    Framing = 0x05,
    InvalidParam = 0x10,
    MfAuth = 0x14,
    OpNotAllowed = 0x26,
    InvalidCmd = 0x27,
    TargetReleased = 0x29,
}

impl Pn532Status {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Timeout => "TIMEOUT",
            Self::Crc => "CRC",
            Self::Parity => "PARITY",
            Self::Framing => "FRAMING",
            Self::InvalidParam => "PARAM",
            Self::MfAuth => "MFAUTH",
            Self::OpNotAllowed => "DENIED",
            Self::InvalidCmd => "INVCMD",
            Self::TargetReleased => "RELEASED",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NfcProtocol {
    NfcA,
    NfcB,
    NfcF,
    NfcV,
}

impl NfcProtocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::NfcA => "NFC-A",
            Self::NfcB => "NFC-B",
            Self::NfcF => "NFC-F",
            Self::NfcV => "NFC-V",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::NfcA => "[NFC-A]",
            Self::NfcB => "[NFC-B]",
            Self::NfcF => "[NFC-F]",
            Self::NfcV => "[NFC-V]",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NdefRecord {
    pub kind: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_payload: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MfcBlock {
    pub data: [u8; 16],
    /// Bit `i` (0..16) is 1 when `data[i]` was read or authenticated, 0 when unknown (`??`).
    pub known_mask: u16,
}

impl MfcBlock {
    pub const UNKNOWN: Self = Self {
        data: [0u8; 16],
        known_mask: 0,
    };

    pub const fn known(data: [u8; 16]) -> Self {
        Self {
            data,
            known_mask: 0xFFFF,
        }
    }

    pub const fn is_fully_known(&self) -> bool {
        self.known_mask == 0xFFFF
    }

    pub const fn is_any_known(&self) -> bool {
        self.known_mask != 0
    }

    pub fn format_hex(&self) -> String {
        let mut out = String::with_capacity(47);
        for i in 0..16 {
            if i > 0 {
                out.push(' ');
            }
            if (self.known_mask & (1u16 << i)) != 0 {
                use std::fmt::Write as _;
                let _ = write!(out, "{:02X}", self.data[i]);
            } else {
                out.push_str("??");
            }
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NfcTag {
    pub protocol: NfcProtocol,
    pub card_type: String,
    pub uid: Vec<u8>,
    pub atqa: Option<[u8; 2]>,
    pub sak: Option<u8>,
    pub pupi: Option<[u8; 4]>,
    pub app_data: Option<[u8; 4]>,
    pub prot_info: Option<[u8; 3]>,
    pub idm: Option<[u8; 8]>,
    pub pmm: Option<[u8; 8]>,
    pub dsfid: Option<u8>,
    pub pages: Vec<[u8; 4]>,
    pub pages_total: usize,
    /// The numbers of `pages` that the dump does not have. They hold zeros.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages_missing: Vec<usize>,
    pub ndef: Vec<NdefRecord>,
    pub source_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counter: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ats: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ndef_raw: Vec<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mfc_blocks: Vec<MfcBlock>,
    #[serde(default)]
    pub sectors_read: usize,
    #[serde(default)]
    pub sectors_total: usize,
}

impl Default for NfcTag {
    fn default() -> Self {
        Self {
            protocol: NfcProtocol::NfcA,
            card_type: String::new(),
            uid: Vec::new(),
            atqa: None,
            sak: None,
            pupi: None,
            app_data: None,
            prot_info: None,
            idm: None,
            pmm: None,
            dsfid: None,
            pages: Vec::new(),
            pages_total: 0,
            pages_missing: Vec::new(),
            ndef: Vec::new(),
            source_file: None,
            security: None,
            signature: None,
            counter: None,
            ats: None,
            ndef_raw: Vec::new(),
            mfc_blocks: Vec::new(),
            sectors_read: 0,
            sectors_total: 0,
        }
    }
}

impl NfcTag {
    pub fn uid_hex(&self) -> String {
        format_hex_spaced(&self.uid)
    }

    pub fn uid_compact(&self) -> String {
        self.uid.iter().map(|b| format!("{b:02X}")).collect()
    }

    pub fn pages_read(&self) -> usize {
        self.pages.len().saturating_sub(self.pages_missing.len())
    }

    pub fn emulatable(&self) -> bool {
        match self.protocol {
            NfcProtocol::NfcA => matches!(self.uid.len(), 4 | 7),
            NfcProtocol::NfcF => self.idm.is_some(),
            NfcProtocol::NfcB | NfcProtocol::NfcV => false,
        }
    }
}

pub fn format_hex_spaced(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// NXP AN10833 SAK/ATQA classification rules, refined with GET_VERSION for NTAG21x / Ultralight EV1.
pub fn classify_nfc_a(atqa: [u8; 2], sak: u8, get_version: Option<&[u8]>) -> String {
    match sak {
        0x00 => {
            if let Some(ver) = get_version {
                if ver.len() >= 7 {
                    return match (ver[2], ver[4], ver[6]) {
                        (0x03, _, 0x0B) => "Ultralight EV1 (11)".into(),
                        (0x03, _, 0x0E) => "Ultralight EV1 (21)".into(),
                        (0x04, 0x01, 0x0B) => "NTAG210".into(),
                        (0x04, 0x01, 0x0E) => "NTAG212".into(),
                        (_, _, 0x0F) => "NTAG213".into(),
                        (_, _, 0x11) => "NTAG215".into(),
                        (_, _, 0x13) => "NTAG216".into(),
                        _ => "MIFARE Ultralight / NTAG".into(),
                    };
                }
            }
            "MIFARE Ultralight / NTAG".into()
        }
        0x08 => "MIFARE Classic 1K".into(),
        0x09 => "MIFARE Mini".into(),
        0x18 => "MIFARE Classic 4K".into(),
        0x20 => {
            if atqa == [0x44, 0x03] {
                "MIFARE DESFire".into()
            } else {
                "ISO14443-4 Smartcard".into()
            }
        }
        0x28 | 0x38 => "MIFARE Classic + ISO-4".into(),
        0x88 => "Infineon MIFARE 1K".into(),
        _ => format!("ISO14443-3A (SAK 0x{sak:02X})"),
    }
}

pub fn ntag_page_count(get_version: Option<&[u8]>) -> usize {
    if let Some(ver) = get_version {
        if ver.len() >= 7 {
            return match (ver[2], ver[6]) {
                (0x03 | 0x04, 0x0B) => 20,
                (0x03 | 0x04, 0x0E) => 41,
                (_, 0x0F) => 45,
                (_, 0x11) => 135,
                (_, 0x13) => 231,
                _ => 45,
            };
        }
    }
    45
}

const URI_PREFIXES: &[&str] = &[
    "",
    "http://www.",
    "https://www.",
    "http://",
    "https://",
    "tel:",
    "mailto:",
    "ftp://anonymous:anonymous@",
    "ftp://ftp.",
    "ftps://",
    "sftp://",
    "smb://",
    "nfs://",
    "ftp://",
    "dav://",
    "news:",
    "telnet://",
    "imap:",
    "rtsp://",
    "urn:",
    "pop:",
    "sip:",
    "sips:",
    "tftp:",
    "btspp://",
    "btl2cap://",
    "btgoep://",
    "tcpobex://",
    "irdaobex://",
    "file://",
    "urn:epc:id:",
    "urn:epc:tag:",
    "urn:epc:pat:",
    "urn:epc:raw:",
    "urn:epc:",
    "urn:nfc:",
];

pub fn extract_ndef_from_tlv_stream(mem: &[u8]) -> Vec<u8> {
    let mut raw = Vec::new();
    let mut i = 0;
    while i < mem.len() {
        let tlv_type = mem[i];
        i += 1;
        match tlv_type {
            0x00 => continue,
            0xFE => break,
            0x03 => {
                if i >= mem.len() {
                    break;
                }
                let len = if mem[i] == 0xFF {
                    if i + 2 >= mem.len() {
                        break;
                    }
                    let v = ((mem[i + 1] as usize) << 8) | (mem[i + 2] as usize);
                    i += 3;
                    v
                } else {
                    let v = mem[i] as usize;
                    i += 1;
                    v
                };
                if i + len > mem.len() {
                    break;
                }
                if raw.is_empty() && len > 0 {
                    raw.extend_from_slice(&mem[i..i + len]);
                }
                i += len;
            }
            _ => {
                if i >= mem.len() {
                    break;
                }
                let skip = if mem[i] == 0xFF {
                    if i + 2 >= mem.len() {
                        break;
                    }
                    let v = ((mem[i + 1] as usize) << 8) | (mem[i + 2] as usize);
                    i += 3;
                    v
                } else {
                    let v = mem[i] as usize;
                    i += 1;
                    v
                };
                i = i.saturating_add(skip);
            }
        }
    }
    raw
}

pub fn extract_ndef_from_pages(pages: &[[u8; 4]]) -> Vec<u8> {
    if pages.len() <= 4 {
        return Vec::new();
    }
    let mut mem = Vec::with_capacity((pages.len() - 4) * 4);
    for page in &pages[4..] {
        mem.extend_from_slice(page);
    }
    extract_ndef_from_tlv_stream(&mem)
}

pub fn parse_ndef_records(msg: &[u8]) -> Vec<NdefRecord> {
    let mut out = Vec::new();
    parse_ndef_message(msg, &mut out);
    out
}

pub fn parse_ndef_from_pages(pages: &[[u8; 4]]) -> Vec<NdefRecord> {
    if pages.len() <= 4 {
        return Vec::new();
    }
    let mut mem = Vec::with_capacity((pages.len() - 4) * 4);
    for page in &pages[4..] {
        mem.extend_from_slice(page);
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < mem.len() {
        let tlv_type = mem[i];
        i += 1;
        match tlv_type {
            0x00 => continue,
            0xFE => break,
            0x03 => {
                if i >= mem.len() {
                    break;
                }
                let len = if mem[i] == 0xFF {
                    if i + 2 >= mem.len() {
                        break;
                    }
                    let v = ((mem[i + 1] as usize) << 8) | (mem[i + 2] as usize);
                    i += 3;
                    v
                } else {
                    let v = mem[i] as usize;
                    i += 1;
                    v
                };
                if i + len > mem.len() {
                    break;
                }
                parse_ndef_message(&mem[i..i + len], &mut out);
                i += len;
            }
            _ => {
                if i >= mem.len() {
                    break;
                }
                let skip = if mem[i] == 0xFF {
                    if i + 2 >= mem.len() {
                        break;
                    }
                    let v = ((mem[i + 1] as usize) << 8) | (mem[i + 2] as usize);
                    i += 3;
                    v
                } else {
                    let v = mem[i] as usize;
                    i += 1;
                    v
                };
                i = i.saturating_add(skip);
            }
        }
    }
    out
}

fn parse_ndef_message(msg: &[u8], out: &mut Vec<NdefRecord>) {
    parse_ndef_message_depth(msg, out, 0);
}

fn parse_ndef_message_depth(msg: &[u8], out: &mut Vec<NdefRecord>, depth: u8) {
    let mut pos = 0;
    while pos < msg.len() {
        let hdr = msg[pos];
        pos += 1;
        let me = (hdr & 0x40) != 0;
        let sr = (hdr & 0x10) != 0;
        let il = (hdr & 0x08) != 0;
        let tnf = hdr & 0x07;

        if pos >= msg.len() {
            break;
        }
        let type_len = msg[pos] as usize;
        pos += 1;

        let payload_len = if sr {
            if pos >= msg.len() {
                break;
            }
            let v = msg[pos] as usize;
            pos += 1;
            v
        } else {
            if pos + 4 > msg.len() {
                break;
            }
            let v =
                u32::from_be_bytes([msg[pos], msg[pos + 1], msg[pos + 2], msg[pos + 3]]) as usize;
            pos += 4;
            v
        };

        let id_len = if il {
            if pos >= msg.len() {
                break;
            }
            let v = msg[pos] as usize;
            pos += 1;
            v
        } else {
            0
        };

        if pos + type_len + id_len + payload_len > msg.len() {
            break;
        }
        let rec_type = &msg[pos..pos + type_len];
        pos += type_len + id_len;
        let payload = &msg[pos..pos + payload_len];
        pos += payload_len;

        match tnf {
            0x01 if rec_type == b"U" && !payload.is_empty() => {
                let prefix = URI_PREFIXES.get(payload[0] as usize).copied().unwrap_or("");
                let rest = String::from_utf8_lossy(&payload[1..]);
                out.push(NdefRecord {
                    kind: "URI".into(),
                    summary: format!("{prefix}{rest}"),
                    qr_payload: None,
                });
            }
            0x01 if rec_type == b"T" && !payload.is_empty() => {
                let lang_len = (payload[0] & 0x3F) as usize;
                let text_start = (1 + lang_len).min(payload.len());
                let text = String::from_utf8_lossy(&payload[text_start..]).into_owned();
                out.push(NdefRecord {
                    kind: "Text".into(),
                    summary: text,
                    qr_payload: None,
                });
            }
            0x01 if rec_type == b"Sp" && !payload.is_empty() && depth < 2 => {
                let before = out.len();
                parse_ndef_message_depth(payload, out, depth + 1);
                if out.len() == before {
                    out.push(NdefRecord {
                        kind: "SmartPoster".into(),
                        summary: format!("Smart Poster ({}B)", payload.len()),
                        qr_payload: None,
                    });
                }
            }
            0x02 => {
                if rec_type.eq_ignore_ascii_case(b"application/vnd.wfa.wsc") {
                    if let Some(wsc) = crate::nfc_deep::decode_wsc_wifi(payload) {
                        out.push(wsc);
                    } else {
                        out.push(NdefRecord {
                            kind: "MIME".into(),
                            summary: format!(
                                "{} ({}B)",
                                String::from_utf8_lossy(rec_type),
                                payload.len()
                            ),
                            qr_payload: None,
                        });
                    }
                } else {
                    out.push(NdefRecord {
                        kind: "MIME".into(),
                        summary: format!(
                            "{} ({}B)",
                            String::from_utf8_lossy(rec_type),
                            payload.len()
                        ),
                        qr_payload: None,
                    });
                }
            }
            0x04 => {
                out.push(NdefRecord {
                    kind: "Ext".into(),
                    summary: format!("{} ({}B)", String::from_utf8_lossy(rec_type), payload.len()),
                    qr_payload: None,
                });
            }
            _ => {}
        }
        if me {
            break;
        }
    }
}

/// ISO/IEC 14443-3 Type A CRC_A (`[lo, hi]`, initial `0x6363`).
pub fn crc_a(data: &[u8]) -> [u8; 2] {
    let mut w: u16 = 0x6363;
    for &b in data {
        let mut x = b ^ (w as u8);
        x ^= x << 4;
        let x16 = u16::from(x);
        w = (w >> 8) ^ (x16 << 8) ^ (x16 << 3) ^ (x16 >> 4);
    }
    [w as u8, (w >> 8) as u8]
}

/// The chip checks the CRC of a frame but leaves it in the FIFO (DS12484, 2.2.13). It is dropped
/// only where it is, so that a frame without one stays whole.
fn drop_crc_a(frame: &mut Vec<u8>) {
    if let Some((payload, crc)) = frame.split_last_chunk::<2>() {
        if crc_a(payload) == *crc {
            frame.truncate(frame.len() - 2);
        }
    }
}

pub fn fsc_from_code(code: u8) -> usize {
    FSC_TABLE.get(usize::from(code)).copied().unwrap_or(256)
}

pub fn fwt_us_from_fwi(fwi: u8) -> u64 {
    let shift = fwi.min(14);
    ((302u64 << shift) + 15_000).clamp(25_000, 5_000_000)
}

/// Extracts `(fsc, fwt_us)` from an ISO/IEC 14443-4 ATS (`[TL, T0, ...]`).
pub fn parse_ats_params(ats: &[u8]) -> (usize, u64) {
    if ats.len() < 2 {
        return (32, fwt_us_from_fwi(4));
    }
    let t0 = ats[1];
    let fsc = fsc_from_code(t0 & 0x0F);
    let mut idx = 2usize;
    if t0 & 0x10 != 0 {
        idx += 1;
    }
    let fwi = if t0 & 0x20 != 0 && idx < ats.len() {
        (ats[idx] >> 4) & 0x0F
    } else {
        4
    };
    (fsc, fwt_us_from_fwi(fwi))
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IsoDepState {
    pub block_num: u8,
    pub fsc: usize,
    pub fwt_us: u64,
    pub cid: u8,
}

impl Default for IsoDepState {
    fn default() -> Self {
        Self {
            block_num: 0,
            fsc: 32,
            fwt_us: fwt_us_from_fwi(4),
            cid: 0,
        }
    }
}

/// Raw 106 kbps NFC-A initiator frame parameters for `InCommunicateThru` and bit-level protocols.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawNfcAFrame<'a> {
    pub data: &'a [u8],
    pub tx_bits: usize,
    pub tx_crc: bool,
    pub rx_crc: bool,
    pub raw_parity: bool,
    pub nrt_us: u64,
}

/// Returns `1` when `byte` needs a `1` odd-parity bit (even number of set bits), else `0`.
pub fn odd_parity_bit(byte: u8) -> u8 {
    (byte.count_ones() as u8 & 1) ^ 1
}

/// Packs LSB-first data bits and one parity bit per full byte into an air bitstream.
pub fn air_pack_bits(data: &[u8], data_bits: usize, parity: &[u8]) -> (Vec<u8>, usize) {
    let full = data_bits / 8;
    let rem = data_bits % 8;
    let total_bits = full * 9 + rem;
    let mut air = vec![0u8; total_bits.div_ceil(8)];
    let mut pos = 0usize;
    let mut put = |bit: u8| {
        if bit & 1 != 0 {
            air[pos / 8] |= 1 << (pos % 8);
        }
        pos += 1;
    };
    for (i, &byte) in data.iter().enumerate().take(full) {
        for b in 0..8 {
            put((byte >> b) & 1);
        }
        let p = parity
            .get(i)
            .copied()
            .unwrap_or_else(|| odd_parity_bit(byte));
        put(p);
    }
    if rem > 0 {
        let last = data.get(full).copied().unwrap_or(0);
        for b in 0..rem {
            put((last >> b) & 1);
        }
    }
    (air, total_bits)
}

/// Unpacks an LSB-first air bitstream (8 data bits + 1 parity bit per full byte) into
/// `(data_bytes, data_bits, parity_bytes_one_per_full_byte)`.
pub fn air_unpack_bits(air: &[u8], air_bits: usize) -> (Vec<u8>, usize, Vec<u8>) {
    let get = |idx: usize| -> u8 { (air.get(idx / 8).copied().unwrap_or(0) >> (idx % 8)) & 1 };
    let full = air_bits / 9;
    let rem = (air_bits % 9).min(8);
    let data_bits = full * 8 + rem;
    let mut data = vec![0u8; data_bits.div_ceil(8)];
    let mut parity = Vec::with_capacity(full);
    for (i, slot) in data.iter_mut().enumerate().take(full) {
        let mut bval = 0u8;
        for b in 0..8 {
            bval |= get(i * 9 + b) << b;
        }
        *slot = bval;
        parity.push(get(i * 9 + 8));
    }
    if rem > 0 {
        let mut bval = 0u8;
        for b in 0..rem {
            bval |= get(full * 9 + b) << b;
        }
        data[full] = bval;
    }
    (data, data_bits, parity)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedNfcA {
    pub atqa: [u8; 2],
    pub sak: u8,
    pub uid: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedNfcB {
    pub atqb: [u8; 12],
    pub attrib_res: Vec<u8>,
    pub isodep: IsoDepState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedNfcF {
    pub baud_424: bool,
    pub sensf_res: Vec<u8>,
    pub idm: [u8; 8],
    pub pmm: [u8; 8],
}

/// ISO/IEC 14443-4 half-duplex T=CL APDU exchange with TX/RX I-block chaining,
/// `S(WTX)` waiting-time extensions, and `R(NAK)` retransmission.
pub fn isodep_exchange<F>(
    state: &mut IsoDepState,
    apdu: &[u8],
    mut tx_rx: F,
) -> Result<Vec<u8>, Pn532Status>
where
    F: FnMut(&[u8], u64) -> Result<Vec<u8>, Pn532Status>,
{
    let has_cid = state.cid != 0;
    let hdr_overhead = if has_cid { 4 } else { 3 };
    let max_inf = state.fsc.saturating_sub(hdr_overhead).max(1);
    let total_chunks = if apdu.is_empty() {
        1
    } else {
        apdu.len().div_ceil(max_inf)
    };
    let mut rx_apdu = Vec::new();

    for chunk_idx in 0..total_chunks {
        let more_tx = chunk_idx + 1 < total_chunks;
        let slice = if apdu.is_empty() {
            &[][..]
        } else {
            let start = chunk_idx * max_inf;
            let end = (start + max_inf).min(apdu.len());
            &apdu[start..end]
        };
        let pcb = 0x02
            | (state.block_num & 1)
            | if has_cid { 0x08 } else { 0x00 }
            | if more_tx { 0x10 } else { 0x00 };
        let mut i_block = Vec::with_capacity(2 + slice.len());
        i_block.push(pcb);
        if has_cid {
            i_block.push(state.cid & 0x0F);
        }
        i_block.extend_from_slice(slice);

        let rx = send_tcl_step(state, &i_block, &mut tx_rx)?;
        if rx.is_empty() {
            return Err(Pn532Status::Framing);
        }
        let rx_pcb = rx[0];
        if more_tx {
            // Expect R(ACK) matching current PCD block number, then toggle (PCD Rule B).
            if (rx_pcb & 0xF6) != 0xA2 || (rx_pcb & 1) != (state.block_num & 1) {
                return Err(Pn532Status::Framing);
            }
            state.block_num ^= 1;
            continue;
        }

        // Final TX chunk: expect an I-block (possibly RX-chained by the PICC).
        let mut cur_rx = rx;
        for _ in 0..64 {
            let c_pcb = cur_rx[0];
            if (c_pcb & 0xE2) != 0x02 || (c_pcb & 1) != (state.block_num & 1) {
                return Err(Pn532Status::Framing);
            }
            // Toggle PCD block number before any subsequent R(ACK) or next APDU (PCD Rule B).
            state.block_num ^= 1;
            let hdr_len = 1 + usize::from(c_pcb & 0x08 != 0) + usize::from(c_pcb & 0x04 != 0);
            if cur_rx.len() < hdr_len {
                return Err(Pn532Status::Framing);
            }
            rx_apdu.extend_from_slice(&cur_rx[hdr_len..]);
            if (c_pcb & 0x10) == 0 {
                return Ok(rx_apdu);
            }
            let r_ack: &[u8] = if has_cid {
                &[0xAA | (state.block_num & 1), state.cid & 0x0F]
            } else {
                &[0xA2 | (state.block_num & 1)]
            };
            cur_rx = send_tcl_step(state, r_ack, &mut tx_rx)?;
            if cur_rx.is_empty() {
                return Err(Pn532Status::Framing);
            }
        }
        return Err(Pn532Status::Framing);
    }

    Ok(rx_apdu)
}

fn send_tcl_step<F>(
    state: &IsoDepState,
    initial_tx: &[u8],
    tx_rx: &mut F,
) -> Result<Vec<u8>, Pn532Status>
where
    F: FnMut(&[u8], u64) -> Result<Vec<u8>, Pn532Status>,
{
    let mut tx = initial_tx.to_vec();
    let mut timeout_us = state.fwt_us;
    let mut nak_retries = 0u8;
    let mut wtx_count = 0u8;

    loop {
        match tx_rx(&tx, timeout_us) {
            Ok(rx) if !rx.is_empty() => {
                // S(WTX): 1111_0010 (0xF2) or with CID (0xFA)
                if (rx[0] & 0xF7) == 0xF2 {
                    let wtx_idx = 1 + usize::from(rx[0] & 0x08 != 0);
                    let Some(&raw_wtxm) = rx.get(wtx_idx) else {
                        return Err(Pn532Status::Framing);
                    };
                    wtx_count += 1;
                    if wtx_count > 32 {
                        return Err(Pn532Status::Timeout);
                    }
                    let wtxm = (raw_wtxm & 0x3F).max(1);
                    timeout_us = state.fwt_us.saturating_mul(u64::from(wtxm)).min(5_000_000);
                    tx = if rx[0] & 0x08 != 0 && rx.len() >= 3 {
                        vec![0xFA, rx[1], raw_wtxm & 0x3F]
                    } else {
                        vec![0xF2, raw_wtxm & 0x3F]
                    };
                    continue;
                }
                return Ok(rx);
            }
            Ok(_) => return Err(Pn532Status::Framing),
            Err(err @ (Pn532Status::Timeout | Pn532Status::Crc | Pn532Status::Parity)) => {
                if nak_retries >= 2 {
                    return Err(err);
                }
                nak_retries += 1;
                timeout_us = state.fwt_us;
                tx = if state.cid != 0 {
                    vec![0xBA | (state.block_num & 1), state.cid & 0x0F]
                } else {
                    vec![0xB2 | (state.block_num & 1)]
                };
            }
            Err(other) => return Err(other),
        }
    }
}

/// Event observed while operating as a passive 106 kbps ISO 14443-4A target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetEvent {
    Idle,
    Activated,
    RxFrame(Vec<u8>),
    BadFrame,
    /// REQA or WUPA while the card is selected. The reader starts again.
    Called,
    FieldLost,
}

pub trait NfcBackend {
    /// Whether the chip still answers. It does not when the Cap has lost its 5V.
    fn answers(&mut self) -> bool {
        true
    }
    /// Optional pollable interrupt descriptor for waking target/initiator waits without latency.
    fn irq_fd(&self) -> Option<RawFd> {
        None
    }
    fn set_field(&mut self, on: bool) -> bool;
    fn field_active(&self) -> bool;
    fn power_down(&mut self);
    fn select_nfc_a(
        &mut self,
        use_wupa: bool,
        cascaded_uid: Option<&[u8]>,
        reset_if_active: bool,
    ) -> Option<SelectedNfcA>;
    fn select_nfc_b(&mut self, afi: u8) -> Option<SelectedNfcB>;
    fn select_nfc_f(&mut self, baud_424: bool, payload: &[u8]) -> Option<SelectedNfcF>;
    fn halt_nfc_a(&mut self);
    fn rats(&mut self) -> Result<(Vec<u8>, IsoDepState), Pn532Status>;
    fn type2_transceive(&mut self, cmd: &[u8]) -> Result<Vec<u8>, Pn532Status>;
    fn raw_crc_a_transceive(&mut self, cmd: &[u8], nrt_us: u64) -> Result<Vec<u8>, Pn532Status>;
    fn raw_nfc_a_bits_transceive(
        &mut self,
        req: RawNfcAFrame<'_>,
    ) -> Result<(Vec<u8>, u8), Pn532Status>;
    fn raw_nfc_b_transceive(&mut self, cmd: &[u8], nrt_us: u64) -> Result<Vec<u8>, Pn532Status>;
    fn raw_nfc_f_transceive(
        &mut self,
        baud_424: bool,
        cmd: &[u8],
        nrt_us: u64,
    ) -> Result<Vec<u8>, Pn532Status>;

    /// `id7` for the memory of a 7-byte UID.
    fn target_start_a(&mut self, _id7: bool, _pt: &[u8; 15]) -> bool {
        false
    }
    /// Whether the card is still there for a reader. Passive ends it.
    fn target_listening(&self) -> bool {
        true
    }
    fn target_poll(&mut self) -> TargetEvent {
        TargetEvent::FieldLost
    }
    fn target_tx_crc_a(&mut self, _payload: &[u8]) -> bool {
        false
    }
    /// Sends the low half of `nibble`: the ACK or the NACK of a Type 2 tag.
    fn target_tx_bits4(&mut self, _nibble: u8) -> bool {
        false
    }
    fn target_unmask_rx(&mut self) {}
    /// The reader sent `HLTA`. Unlike `target_sleep`, this never stops a wake-up that the chip
    /// has already begun to answer.
    fn target_note_halted(&mut self) {}
    fn target_sense(&mut self) {}
    fn target_sleep(&mut self) {}
    fn target_stop(&mut self) {}

    fn isodep_transceive(
        &mut self,
        protocol: NfcProtocol,
        state: &mut IsoDepState,
        apdu: &[u8],
    ) -> Result<Vec<u8>, Pn532Status> {
        isodep_exchange(state, apdu, |frame, timeout_us| match protocol {
            NfcProtocol::NfcA => self.raw_crc_a_transceive(frame, timeout_us),
            NfcProtocol::NfcB => self.raw_nfc_b_transceive(frame, timeout_us),
            _ => Err(Pn532Status::OpNotAllowed),
        })
    }

    fn isodep_presence(
        &mut self,
        protocol: NfcProtocol,
        state: &IsoDepState,
    ) -> Result<(), Pn532Status> {
        let r_nak: &[u8] = if state.cid != 0 {
            &[0xBA | (state.block_num & 1), state.cid & 0x0F]
        } else {
            &[0xB2 | (state.block_num & 1)]
        };
        let resp = match protocol {
            NfcProtocol::NfcA => self.raw_crc_a_transceive(r_nak, state.fwt_us)?,
            NfcProtocol::NfcB => self.raw_nfc_b_transceive(r_nak, state.fwt_us)?,
            _ => return Err(Pn532Status::OpNotAllowed),
        };
        if resp.first().is_some_and(|&b| (b & 0xF6) == 0xA2) {
            Ok(())
        } else {
            Err(Pn532Status::Framing)
        }
    }

    fn isodep_deselect(&mut self, protocol: NfcProtocol) {
        self.isodep_deselect_cid(protocol, 0);
    }

    fn isodep_deselect_cid(&mut self, protocol: NfcProtocol, cid: u8) {
        let s_deselect: &[u8] = if cid != 0 {
            &[0xCA, cid & 0x0F]
        } else {
            &[0xC2]
        };
        match protocol {
            NfcProtocol::NfcA => {
                let _ = self.raw_crc_a_transceive(s_deselect, 10_000);
            }
            NfcProtocol::NfcB => {
                let _ = self.raw_nfc_b_transceive(s_deselect, 10_000);
            }
            _ => {}
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ListenStatus {
    pub field_present: bool,
    pub activated: bool,
    pub field_changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum NfcARx {
    Ack,
    Data(Vec<u8>),
}

fn nrt_value(us: u64) -> (u16, bool) {
    let fc = us * FC_HZ / 1_000_000 + 1;
    if fc.div_ceil(64) <= 0xFFFF {
        (fc.div_ceil(64).max(1) as u16, false)
    } else {
        (fc.div_ceil(4096).min(0xFFFF) as u16, true)
    }
}

/// When the last of the taken edges was, by `CLOCK_MONOTONIC`.
fn drain_events(line: &mut GpioLine, ms: i32) -> Option<u64> {
    let mut last = None;
    let mut ev = Vec::<GpioV2LineEvent>::new();
    let mut wait = ms;
    loop {
        let mut p = libc::pollfd {
            fd: line.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `p` is a valid stack `pollfd`.
        if unsafe { libc::poll(&mut p, 1, wait) } <= 0 || p.revents & libc::POLLIN == 0 {
            return last;
        }
        ev.clear();
        if !matches!(line.read_events(&mut ev), Ok(n) if n > 0) {
            return last;
        }
        last = ev.last().map(|e| e.timestamp_ns);
        wait = 0;
    }
}

fn probe_cc1101_on_spi(spi: &Spi) -> bool {
    let mut nop = [0x3D];
    let _ = spi.xfer(&mut nop);
    thread::sleep(Duration::from_micros(300));
    let mut part = [0xF0, 0x00];
    let mut ver = [0xF1, 0x00];
    let _ = spi.xfer(&mut part);
    let _ = spi.xfer(&mut ver);
    part[1] == 0x00 && ver[1] != 0x00 && ver[1] != 0xFF
}

/// Lock the Cap, turn its 5V on, and start the NFC chip once the CC1101 shows that it is
/// the CC1101 + NFC Cap and not a LoRa one.
pub fn open_st25_session(app_name: &str) -> Result<(CapSession, St25), String> {
    let mut session = CapSession::acquire_for(app_name, "cc1101-nfc").map_err(|e| e.to_string())?;
    if session.usb_mux_otg() {
        return Err("USB-C Mux is set to OTG; set Host in Settings -> Hardware".into());
    }
    session.enable_ext_5v(true).map_err(|e| e.to_string())?;
    let nfc_node = Path::new(SPI_NFC).exists();
    if !nfc_node && lora1262_expander_present() {
        return Err("Cap LoRa-1262 attached (expected Cap CC1101 + NFC)".into());
    }
    session.power_off_at_end();
    if !nfc_node {
        // The node takes GPIO22, which a LoRa Cap needs, so the CC1101 is asked first.
        let spi = Spi::open(SPI_CAP_PRIMARY, 0, 4_000_000)
            .map_err(|e| format!("spidev0.1 open failed: {e}"))?;
        let mut found = probe_cc1101_on_spi(&spi);
        if !found && session.assert_power_en().map_err(|e| e.to_string())? {
            found = probe_cc1101_on_spi(&spi);
        }
        if !found {
            return Err("no CC1101+NFC Cap detected on spidev0.1".into());
        }
        if !ensure_nfc_spidev()? {
            return Err("spidev0.2 unavailable".into());
        }
    }
    let mut st25 = match St25::open() {
        Err(_) if session.assert_power_en().map_err(|e| e.to_string())? => St25::open(),
        opened => opened,
    }
    .map_err(|e| e.to_string())?;
    st25.init().map_err(|e| e.to_string())?;
    Ok((session, st25))
}

enum Bus {
    Spi(Spi),
    #[cfg(test)]
    Sim(std::rc::Rc<std::cell::RefCell<target_tests::SimChip>>),
}

pub struct St25 {
    bus: Bus,
    irq: Option<GpioLine>,
    pending: u32,
    pub identity: u8,
    field: bool,
    halted_in_field: bool,
    mode: u8,
    listening: bool,
    was_active: bool,
    passive_checked: Instant,
    trace: Option<Trace>,
}

/// The bytes in the FIFO, and the bits of the last one when it is not whole.
fn fifo_count(status: [u8; 2]) -> (usize, usize) {
    let bytes = usize::from(status[0]) | (usize::from(status[1] & 0xC0) << 2);
    (bytes, usize::from((status[1] >> 1) & 7))
}

impl St25 {
    fn on(bus: Bus) -> Self {
        Self {
            bus,
            irq: None,
            pending: 0,
            identity: 0,
            field: false,
            halted_in_field: false,
            mode: 0,
            listening: false,
            was_active: false,
            passive_checked: Instant::now(),
            trace: None,
        }
    }

    pub fn open() -> io::Result<Self> {
        let mut c = Self::on(Bus::Spi(Spi::open(SPI_NFC, 1, SPI_HZ)?));
        for _ in 0..5 {
            c.identity = c.rd(REG_IC_IDENTITY);
            if c.identity & 0xF8 == 0x28 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        if c.identity & 0xF8 != 0x28 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no ST25R3916 answers (id=0x{:02x})", c.identity),
            ));
        }
        c.irq = GpioLine::request(GPIO_NFC_IRQ, LineMode::InputRising, "cz-nfc-irq").ok();
        Ok(c)
    }

    fn xfer(&self, b: &mut [u8]) {
        match &self.bus {
            Bus::Spi(spi) => {
                let _ = spi.xfer(b);
            }
            #[cfg(test)]
            Bus::Sim(chip) => chip.borrow_mut().xfer(b),
        }
    }

    fn rd(&self, reg: u8) -> u8 {
        let mut b = [OP_READ | (reg & 0x3F), 0];
        self.xfer(&mut b);
        b[1]
    }

    fn rd_n(&self, reg: u8, out: &mut [u8]) {
        let mut b = vec![0u8; out.len() + 1];
        b[0] = OP_READ | (reg & 0x3F);
        self.xfer(&mut b);
        out.copy_from_slice(&b[1..]);
    }

    fn wr(&self, reg: u8, v: u8) {
        self.xfer(&mut [reg & 0x3F, v]);
    }

    fn wr_n(&self, reg: u8, v: &[u8]) {
        let mut b = Vec::with_capacity(v.len() + 1);
        b.push(reg & 0x3F);
        b.extend_from_slice(v);
        self.xfer(&mut b);
    }

    fn wr_b(&self, reg: u8, v: u8) {
        self.xfer(&mut [CMD_SPACE_B, reg & 0x3F, v]);
    }

    fn rd_b(&self, reg: u8) -> u8 {
        let mut b = [CMD_SPACE_B, OP_READ | (reg & 0x3F), 0];
        self.xfer(&mut b);
        b[2]
    }

    fn cmd(&self, c: u8) {
        self.xfer(&mut [c]);
    }

    fn modify(&self, reg: u8, set: u8, clear: u8) {
        let cur = self.rd(reg);
        let new = (cur & !clear) | set;
        if new != cur {
            self.wr(reg, new);
        }
    }

    fn read_irqs(&self) -> u32 {
        let mut m = [0u8; 4];
        self.rd_n(REG_IRQ_MAIN, &mut m);
        (m[0] as u32) << 24 | (m[1] as u32) << 16 | (m[2] as u32) << 8 | m[3] as u32
    }

    fn clear_irqs(&mut self) {
        self.pending = 0;
        let _ = self.read_irqs();
        if let Some(l) = self.irq.as_mut() {
            drain_events(l, 0);
        }
    }

    fn wait_irq(&mut self, mask: u32, timeout: Duration) -> u32 {
        let t0 = Instant::now();
        loop {
            self.pending |= self.read_irqs();
            let hit = self.pending & mask;
            if hit != 0 {
                self.pending &= !hit;
                if self.pending == 0 {
                    if let Some(l) = self.irq.as_mut() {
                        drain_events(l, 0);
                    }
                }
                return hit;
            }
            let left = timeout.saturating_sub(t0.elapsed());
            if left.is_zero() {
                return 0;
            }
            if self.listening && self.irq.is_some() && self.irq_is_up() {
                continue;
            }
            let slice = left.min(Duration::from_millis(2));
            match self.irq.as_mut() {
                Some(l) => {
                    drain_events(l, slice.as_millis().max(1) as i32);
                }
                None => thread::sleep(slice.min(Duration::from_micros(500))),
            }
        }
    }

    /// The register values are for the level-shifted SPI bus and the 5V supply of this device.
    pub fn init(&mut self) -> io::Result<()> {
        self.cmd(CMD_STOP_ALL);
        self.modify(REG_OP_CONTROL, 0, OP_TX_EN | OP_RX_EN);
        thread::sleep(Duration::from_millis(2));
        self.cmd(CMD_SET_DEFAULT);
        self.xfer(&mut [CMD_TEST_ACCESS, 0x04, 0x10]);
        self.wr_n(REG_IO_CONF1, &[0x07, 0x24 | 0x08 | 0x10]);
        self.wr(REG_TX_DRIVER, 0xD0);
        self.wr_b(REGB_RES_AM_MOD, 0x80);
        self.wr_b(REGB_RES_AM_MOD, 0x00);
        self.wr(REG_EXT_FIELD_ON, 0x13);
        self.wr(REG_EXT_FIELD_OFF, 0x02);
        self.modify(REG_PASSIVE_TARGET, 0x50, 0xF0);
        self.wr(REG_PT_MOD, 0x5F);
        self.wr_b(REGB_EMD_SUPPRESSION, 0x40);
        self.wr_n(REG_ANT_TUNE1, &[0x82, 0x82]);
        self.cmd(CMD_CLEAR_FIFO);

        self.wr_n(REG_IRQ_MASK_MAIN, &[0x7F, 0xFF, 0xFF, 0xFF]);
        self.clear_irqs();
        self.modify(REG_OP_CONTROL, OP_EN, 0);
        self.wait_irq(I_OSC, Duration::from_millis(50));
        let t0 = Instant::now();
        while self.rd(REG_AUX_DISPLAY) & AUX_DISPLAY_OSC_OK == 0 {
            if t0.elapsed() > Duration::from_millis(20) {
                return Err(io::Error::other("ST25R3916 oscillator not stable"));
            }
            thread::sleep(Duration::from_millis(1));
        }
        self.wr_n(REG_IRQ_MASK_MAIN, &[0, 0, 0, 0]);
        self.cmd(CMD_ADJUST_REGULATORS);
        thread::sleep(Duration::from_millis(5));
        self.clear_irqs();
        self.field = false;
        self.halted_in_field = false;
        self.mode = 0;
        self.listening = false;
        Ok(())
    }

    pub fn field_active(&self) -> bool {
        self.field
    }

    pub fn field_on(&mut self) -> bool {
        if passive_enabled() {
            self.field_off();
            return false;
        }
        self.cmd(CMD_STOP_ALL);
        self.modify(
            REG_OP_CONTROL,
            OP_EN_FD_CA,
            OP_TX_EN | OP_RX_EN | OP_WU | OP_EN_FD_MASK,
        );
        self.wr_b(REGB_FIELD_ON_GT, 33);
        self.clear_irqs();
        self.cmd(CMD_INITIAL_FIELD_ON);
        let hit = self.wait_irq(I_CAT | I_CAC, Duration::from_millis(20));
        if hit & I_CAC != 0 || hit & I_CAT == 0 {
            self.field_off();
            return false;
        }
        self.modify(REG_OP_CONTROL, OP_RX_EN, OP_WU);
        self.field = self.rd(REG_OP_CONTROL) & OP_TX_EN != 0;
        self.halted_in_field = false;
        self.field
    }

    pub fn ensure_field_on(&mut self) -> bool {
        if passive_enabled() {
            self.field_off();
            return false;
        }
        if self.field {
            true
        } else {
            self.field_on()
        }
    }

    pub fn field_off(&mut self) {
        self.cmd(CMD_STOP_ALL);
        self.modify(REG_OP_CONTROL, 0, OP_TX_EN | OP_RX_EN);
        self.field = false;
        self.halted_in_field = false;
    }

    pub fn power_down(&mut self) {
        if self.listening {
            self.listen_stop();
        }
        self.cmd(CMD_STOP_ALL);
        self.wr(REG_ISO14443A, 0x00);
        self.modify(REG_AUX, 0, AUX_NFC_ID_MASK | AUX_NO_CRC_RX);
        self.modify(REG_PASSIVE_TARGET, 0x50, 0xF0 | PT_D_106_AC_A);
        self.wr(REG_OP_CONTROL, 0);
        self.wr_n(REG_IRQ_MASK_MAIN, &[0xFF, 0xFF, 0xFF, 0xFF]);
        self.field = false;
        self.halted_in_field = false;
        self.mode = 0;
        self.listening = false;
        self.was_active = false;
    }

    pub fn external_field_detected(&self) -> bool {
        self.rd(REG_AUX_DISPLAY) & AUX_DISPLAY_EFD_O != 0
    }

    fn set_nrt(&mut self, us: u64) {
        let (nrt, slow) = nrt_value(us);
        self.modify(
            REG_TIMER_EMV,
            if slow { TIMER_NRT_STEP_4096 } else { 0 },
            TIMER_NRT_EMV | if slow { 0 } else { TIMER_NRT_STEP_4096 },
        );
        self.wr_n(REG_NRT1, &nrt.to_be_bytes());
    }

    /// The chip takes a new count only for a read that starts at 0x1C to 0x1F. A read that starts
    /// before that and goes on to here gets the count of the last one, so this one is always apart
    /// from the interrupts. The datasheet does not say so.
    fn fifo_status(&self) -> [u8; 2] {
        let mut st = [0u8; 2];
        self.rd_n(REG_FIFO_STATUS1, &mut st);
        st
    }

    fn fifo_fill(&self) -> (usize, usize) {
        fifo_count(self.fifo_status())
    }

    fn load_fifo(&self, bytes: &[u8]) {
        let mut load = Vec::with_capacity(bytes.len() + 1);
        load.push(OP_FIFO_LOAD);
        load.extend_from_slice(bytes);
        self.xfer(&mut load);
    }

    fn read_fifo_bytes(&self, bytes: usize) -> Vec<u8> {
        let mut rd = vec![0u8; bytes + 1];
        rd[0] = OP_FIFO_READ;
        self.xfer(&mut rd);
        rd.remove(0);
        rd
    }

    fn read_fifo_with_bits(&self) -> Option<(Vec<u8>, usize)> {
        let (bytes, last_bits) = self.fifo_fill();
        (bytes > 0).then(|| (self.read_fifo_bytes(bytes), last_bits))
    }

    fn read_fifo(&self) -> Option<Vec<u8>> {
        self.read_fifo_with_bits().map(|(rd, _)| rd)
    }

    fn load_and_send_bits(&mut self, tx: &[u8], nbits: usize, with_crc: bool, nrt_us: u64) -> u32 {
        self.cmd(CMD_STOP_ALL);
        self.cmd(CMD_RESET_RX_GAIN);
        self.set_nrt(nrt_us);
        self.clear_irqs();
        self.cmd(CMD_CLEAR_FIFO);
        let byte_len = nbits.div_ceil(8);
        if byte_len > 0 {
            self.load_fifo(&tx[..byte_len]);
            let num = ((nbits / 8) as u16) << 3 | (nbits % 8) as u16;
            self.wr_n(REG_NUM_TX1, &num.to_be_bytes());
        }
        self.cmd(if with_crc {
            CMD_TRANSMIT_WITH_CRC
        } else {
            CMD_TRANSMIT_WITHOUT_CRC
        });
        let tx_us = (byte_len as u64).saturating_mul(90);
        self.wait_irq(
            I_RXE | I_NRE,
            Duration::from_micros(nrt_us + tx_us + 25_000),
        )
    }

    fn load_and_send(&mut self, tx: &[u8], with_crc: bool, nrt_us: u64) -> u32 {
        self.load_and_send_bits(tx, tx.len() * 8, with_crc, nrt_us)
    }

    fn transceive(&mut self, tx: &[u8], with_crc: bool, nrt_us: u64) -> Option<Vec<u8>> {
        let hit = self.load_and_send(tx, with_crc, nrt_us);
        if hit & I_RXE == 0 {
            return None;
        }
        self.read_fifo()
    }

    /// The chip adds the CRC of the request but leaves the one of the answer in the FIFO: a
    /// Type 2 ACK is 4 bits and has no CRC that the chip could check.
    fn transceive_nfc_a_frame(&mut self, tx: &[u8], nrt_us: u64) -> Result<NfcARx, Pn532Status> {
        if passive_enabled() {
            self.field_off();
            return Err(Pn532Status::OpNotAllowed);
        }
        if self.mode != MODE_INIT_A {
            self.configure_nfc_a();
        }
        if !self.ensure_field_on() {
            return Err(Pn532Status::Timeout);
        }
        self.wr(REG_ISO14443A, 0x00);
        self.modify(REG_AUX, AUX_NO_CRC_RX, 0);
        let hit = self.load_and_send(tx, true, nrt_us);
        let errs = self.pending | self.read_irqs();
        self.pending = 0;
        if hit & I_RXE == 0 {
            return Err(Pn532Status::Timeout);
        }
        let Some((rd, last_bits)) = self.read_fifo_with_bits() else {
            return Err(Pn532Status::Timeout);
        };
        if rd.len() == 1 && last_bits == 4 {
            return if rd[0] & 0x0F == 0x0A {
                Ok(NfcARx::Ack)
            } else {
                Err(Pn532Status::Framing)
            };
        }
        if last_bits != 0 || rd.len() < 2 {
            return Err(Pn532Status::Framing);
        }
        if errs & I_PAR != 0 {
            return Err(Pn532Status::Parity);
        }
        if errs & (I_ERR1 | I_ERR2) != 0 {
            return Err(Pn532Status::Framing);
        }
        let (payload, rx_crc) = rd.split_at(rd.len() - 2);
        if crc_a(payload) != [rx_crc[0], rx_crc[1]] {
            return Err(Pn532Status::Crc);
        }
        Ok(NfcARx::Data(payload.to_vec()))
    }

    fn configure_nfc_a(&mut self) {
        if self.listening {
            self.listen_stop();
        }
        self.cmd(CMD_STOP_ALL);
        self.modify(REG_OP_CONTROL, 0, OP_WU);
        self.wr(REG_MODE, MODE_INIT_A);
        self.wr(REG_BIT_RATE, 0x00);
        self.wr(REG_ISO14443A, 0x00);
        self.modify(REG_AUX, 0, AUX_DIS_CORR | AUX_NO_CRC_RX);
        self.xfer(&mut [CMD_SPACE_B, REGB_OVERSHOOT1, 0x40, 0x03, 0x40, 0x03]);
        self.xfer(&mut [CMD_SPACE_B, REGB_CORR_CONF1, 0x47, 0x00]);
        self.wr_n(REG_RX_CONF1, &[0x08, 0x2D, 0xD8, 0x22]);
        self.cmd(CMD_RESET_RX_GAIN);
        self.mode = MODE_INIT_A;
    }

    fn configure_nfc_b(&mut self) {
        if self.listening {
            self.listen_stop();
        }
        self.cmd(CMD_STOP_ALL);
        self.wr(REG_MODE, MODE_INIT_B);
        self.wr(REG_BIT_RATE, 0x00);
        self.modify(REG_AUX, 0, AUX_NO_CRC_RX);
        self.cmd(CMD_RESET_RX_GAIN);
        self.mode = MODE_INIT_B;
    }

    fn configure_nfc_f(&mut self, baud_424: bool) {
        if self.listening {
            self.listen_stop();
        }
        self.cmd(CMD_STOP_ALL);
        self.wr(REG_MODE, MODE_INIT_F);
        self.wr(REG_BIT_RATE, if baud_424 { 0x22 } else { 0x11 });
        self.modify(REG_AUX, 0, AUX_NO_CRC_RX);
        self.cmd(CMD_RESET_RX_GAIN);
        self.mode = if baud_424 {
            MODE_INIT_F | 1
        } else {
            MODE_INIT_F
        };
    }

    fn request_atqa(&mut self, use_wupa: bool) -> Option<[u8; 2]> {
        self.wr(REG_ISO14443A, 0x00);
        self.modify(REG_AUX, 0, AUX_NO_CRC_RX);
        self.set_nrt(5_000);
        self.clear_irqs();
        self.cmd(CMD_CLEAR_FIFO);
        self.cmd(if use_wupa {
            CMD_TRANSMIT_WUPA
        } else {
            CMD_TRANSMIT_REQA
        });
        let hit = self.wait_irq(I_RXE | I_NRE, Duration::from_millis(25));
        let raw = (hit & I_RXE != 0).then(|| self.read_fifo()).flatten()?;
        (raw.len() >= 2).then(|| [raw[0], raw[1]])
    }

    fn select_nfc_a_once(
        &mut self,
        use_wupa: bool,
        allow_wupa_fallback: bool,
        cascaded_uid: Option<&[u8]>,
    ) -> Option<SelectedNfcA> {
        let mut atqa = self.request_atqa(use_wupa);
        if atqa.is_none() && !use_wupa && allow_wupa_fallback {
            atqa = self.request_atqa(true);
        }
        let atqa = atqa?;
        if use_wupa {
            self.halted_in_field = false;
        }

        let direct_cascade = cascaded_uid.filter(|c| matches!(c.len(), 4 | 8 | 12));
        let mut uid = Vec::new();
        let mut sak = 0u8;

        for (lvl, &sel) in [0x93u8, 0x95u8, 0x97u8].iter().enumerate() {
            let cl_bytes: [u8; 4] = if let Some(req) = direct_cascade {
                let start = lvl * 4;
                if start + 4 > req.len() {
                    return None;
                }
                [req[start], req[start + 1], req[start + 2], req[start + 3]]
            } else {
                self.wr(REG_ISO14443A, ISO14443A_ANTCL);
                self.modify(REG_AUX, AUX_NO_CRC_RX, 0);
                let anticol = self.transceive(&[sel, 0x20], false, 5_000);
                self.wr(REG_ISO14443A, 0x00);
                self.modify(REG_AUX, 0, AUX_NO_CRC_RX);
                let anticol = anticol?;
                if anticol.len() < 5 {
                    return None;
                }
                let bcc = anticol[0] ^ anticol[1] ^ anticol[2] ^ anticol[3];
                if bcc != anticol[4] {
                    return None;
                }
                [anticol[0], anticol[1], anticol[2], anticol[3]]
            };

            let bcc = cl_bytes[0] ^ cl_bytes[1] ^ cl_bytes[2] ^ cl_bytes[3];
            self.wr(REG_ISO14443A, 0x00);
            self.modify(REG_AUX, 0, AUX_NO_CRC_RX);
            let select_cmd = [
                sel,
                0x70,
                cl_bytes[0],
                cl_bytes[1],
                cl_bytes[2],
                cl_bytes[3],
                bcc,
            ];
            let sel_resp = self.transceive(&select_cmd, true, 5_000)?;
            if sel_resp.is_empty() {
                return None;
            }
            sak = sel_resp[0];
            if cl_bytes[0] == 0x88 {
                uid.extend_from_slice(&cl_bytes[1..4]);
            } else {
                uid.extend_from_slice(&cl_bytes[0..4]);
            }
            if (sak & 0x04) == 0 {
                break;
            }
        }

        if let Some(req) = cascaded_uid {
            if direct_cascade.is_none() && uid != req {
                let _ = self.transceive(&[0x50, 0x00], true, 2_000);
                self.halted_in_field = true;
                return None;
            }
        }

        Some(SelectedNfcA { atqa, sak, uid })
    }

    pub fn poll_nfc_a(&mut self) -> Option<NfcTag> {
        crate::nfc_deep::poll_nfc_a_on(self)
    }

    pub fn poll_nfc_b(&mut self) -> Option<NfcTag> {
        self.poll_nfc_b_with_progress(&|| false, &mut |_| {})
    }

    fn poll_nfc_b_with_progress<A, F>(&mut self, abort: &A, on_event: &mut F) -> Option<NfcTag>
    where
        A: Fn() -> bool,
        F: FnMut(crate::nfc_deep::ReadEvent),
    {
        if let Some(tag) = crate::nfc_deep::poll_nfc_b_isodep_with_progress(self, abort, on_event) {
            return Some(tag);
        }
        if abort() || passive_enabled() {
            self.field_off();
            return None;
        }
        self.configure_nfc_b();
        if !self.field_on() {
            return None;
        }
        let resp = self.transceive(&[0x05, 0x00, 0x00], true, 10_000);
        self.field_off();
        let data = resp?;
        if data.len() < 12 || data[0] != 0x50 {
            return None;
        }
        let pupi = [data[1], data[2], data[3], data[4]];
        let app_data = [data[5], data[6], data[7], data[8]];
        let prot_info = [data[9], data[10], data[11]];
        Some(NfcTag {
            protocol: NfcProtocol::NfcB,
            card_type: "ISO14443-B".into(),
            uid: pupi.to_vec(),
            pupi: Some(pupi),
            app_data: Some(app_data),
            prot_info: Some(prot_info),
            ..Default::default()
        })
    }

    pub fn poll_nfc_f(&mut self) -> Option<NfcTag> {
        self.configure_nfc_f(false);
        if !self.field_on() {
            return None;
        }
        // SENSF_REQ: len=6, cmd=0x00, SC=0xFFFF, RC=0x01, TSN=0x00
        let resp = self.transceive(&[0x06, 0x00, 0xFF, 0xFF, 0x01, 0x00], true, 15_000);
        self.field_off();
        let data = resp?;
        if data.len() < 18 || data[1] != 0x01 {
            return None;
        }
        let idm: [u8; 8] = data[2..10].try_into().ok()?;
        let pmm: [u8; 8] = data[10..18].try_into().ok()?;
        Some(NfcTag {
            protocol: NfcProtocol::NfcF,
            card_type: "FeliCa".into(),
            uid: idm.to_vec(),
            idm: Some(idm),
            pmm: Some(pmm),
            ..Default::default()
        })
    }

    pub fn poll_nfc_v(&mut self) -> Option<NfcTag> {
        if self.listening {
            self.listen_stop();
        }
        self.cmd(CMD_STOP_ALL);
        self.wr(REG_MODE, MODE_INIT_V);
        self.wr(REG_BIT_RATE, 0x00);
        self.modify(REG_AUX, 0, AUX_NO_CRC_RX);
        self.cmd(CMD_RESET_RX_GAIN);
        self.mode = MODE_INIT_V;
        if !self.field_on() {
            return None;
        }
        // ISO15693 single-slot Inventory
        let resp = self.transceive(&[0x26, 0x01, 0x00], true, 20_000);
        self.field_off();
        let data = resp?;
        if data.len() < 10 {
            return None;
        }
        let dsfid = data[1];
        let mut uid = data[2..10].to_vec();
        uid.reverse();
        Some(NfcTag {
            protocol: NfcProtocol::NfcV,
            card_type: "ISO15693".into(),
            uid,
            dsfid: Some(dsfid),
            ..Default::default()
        })
    }

    pub fn poll_all(&mut self) -> Vec<NfcTag> {
        let mut found = Vec::new();
        if let Some(t) = self.poll_nfc_a() {
            found.push(t);
        }
        if let Some(t) = self.poll_nfc_b() {
            found.push(t);
        }
        if let Some(t) = self.poll_nfc_f() {
            found.push(t);
        }
        if let Some(t) = self.poll_nfc_v() {
            found.push(t);
        }
        found
    }

    pub fn poll_first_with_progress<A, F>(
        &mut self,
        abort: &A,
        on_event: &mut F,
    ) -> Option<NfcTag>
    where
        A: Fn() -> bool,
        F: FnMut(crate::nfc_deep::ReadEvent),
    {
        self.poll_first_with_keys(&[], abort, on_event)
    }

    pub fn poll_first_with_keys<A, F>(
        &mut self,
        user_keys: &[[u8; 6]],
        abort: &A,
        on_event: &mut F,
    ) -> Option<NfcTag>
    where
        A: Fn() -> bool,
        F: FnMut(crate::nfc_deep::ReadEvent),
    {
        if abort() || passive_enabled() {
            self.field_off();
            return None;
        }
        if let Some(t) =
            crate::nfc_deep::poll_nfc_a_with_keys(self, user_keys, abort, on_event)
        {
            return Some(t);
        }
        if abort() || passive_enabled() {
            self.field_off();
            return None;
        }
        if let Some(t) = self.poll_nfc_b_with_progress(abort, on_event) {
            return Some(t);
        }
        if abort() || passive_enabled() {
            self.field_off();
            return None;
        }
        if let Some(t) = self.poll_nfc_f() {
            return Some(t);
        }
        if abort() || passive_enabled() {
            self.field_off();
            return None;
        }
        self.poll_nfc_v()
    }

    pub fn listen_start_a(&mut self, id7: bool, pt: &[u8; 15]) -> bool {
        self.cmd(CMD_STOP_ALL);
        self.field = false;
        self.mode = MODE_TARGET_A;
        self.wr(REG_OP_CONTROL, OP_EN | OP_RX_EN | OP_EN_FD_AUTO);
        self.wr(REG_MODE, MODE_TARGET_A);
        self.wr(REG_BIT_RATE, 0x00);
        self.wr(REG_ISO14443A, 0x00);
        self.wr(REG_PASSIVE_TARGET, PT_LISTEN);
        self.wr(REG_PT_MOD, 0x0F);
        let aux_mod = self.rd_b(REGB_AUX_MOD);
        self.wr_b(REGB_AUX_MOD, aux_mod | AUX_MOD_LM);
        self.wr(REG_MASK_RX_TIMER, 0x02);
        self.modify(
            REG_AUX,
            if id7 { AUX_NFC_ID_7 } else { 0 },
            AUX_NFC_ID_MASK | AUX_NO_CRC_RX,
        );
        self.wr_n(REG_RX_CONF1, &[0x08, 0x2D, 0x00, 0x00]);
        self.xfer(&mut [CMD_SPACE_B, REGB_CORR_CONF1, 0x51, 0x00]);
        let mut load = [0u8; 16];
        load[0] = OP_PT_A_LOAD;
        load[1..].copy_from_slice(pt);
        self.xfer(&mut load);
        self.wr_n(REG_IRQ_MASK_MAIN, &[!0x10, !0x18, !0xF0, !0x13]);
        self.clear_irqs();
        self.cmd(CMD_GOTO_SENSE);
        self.listening = true;
        self.was_active = false;
        self.external_field_detected()
    }

    pub fn listen_start_f(&mut self, pt_f: &[u8; 21]) -> bool {
        self.cmd(CMD_STOP_ALL);
        self.field = false;
        self.mode = MODE_TARGET_F;
        self.wr(REG_OP_CONTROL, OP_EN | OP_RX_EN | OP_EN_FD_AUTO);
        self.wr(REG_MODE, MODE_TARGET_F);
        self.wr(REG_BIT_RATE, 0x11);
        self.wr(REG_PASSIVE_TARGET, PT_LISTEN);
        self.wr(REG_PT_MOD, 0x0F);
        let aux_mod = self.rd_b(REGB_AUX_MOD);
        self.wr_b(REGB_AUX_MOD, aux_mod | AUX_MOD_LM);
        let mut load = [0u8; 22];
        load[0] = OP_PT_F_LOAD;
        load[1..].copy_from_slice(pt_f);
        self.xfer(&mut load);
        self.wr_n(REG_IRQ_MASK_MAIN, &[!0x10, !0x18, !0xF0, !0x13]);
        self.clear_irqs();
        self.cmd(CMD_GOTO_SENSE);
        self.listening = true;
        self.was_active = false;
        self.external_field_detected()
    }

    pub fn poll_listen_status(&mut self) -> ListenStatus {
        if !self.listening {
            return ListenStatus::default();
        }
        if let Some(l) = self.irq.as_mut() {
            drain_events(l, 0);
        }
        let irqs = self.pending | self.read_irqs();
        self.pending = 0;
        let field_present =
            self.external_field_detected() || (irqs & I_EON != 0 && irqs & I_EOF == 0);
        let activated = irqs & (I_WU_A | I_WU_A_X | I_WU_F) != 0;
        if activated {
            self.was_active = true;
        }
        if self.was_active && !field_present {
            self.was_active = false;
            self.cmd(CMD_GOTO_SENSE);
        }
        ListenStatus {
            field_present,
            activated,
            field_changed: (irqs & (I_EON | I_EOF)) != 0,
        }
    }

    pub fn listen_stop(&mut self) {
        self.cmd(CMD_STOP_ALL);
        self.wr(REG_ISO14443A, 0x00);
        self.modify(REG_AUX, 0, AUX_NFC_ID_MASK | AUX_NO_CRC_RX);
        self.modify(REG_PASSIVE_TARGET, 0x50, 0xF0 | PT_D_106_AC_A);
        self.wr_n(REG_IRQ_MASK_MAIN, &[0xFF, 0xFF, 0xFF, 0xFF]);
        self.clear_irqs();
        self.listening = false;
        self.was_active = false;
        self.mode = 0;
    }

    pub fn irq_fd(&self) -> Option<RawFd> {
        self.irq.as_ref().map(GpioLine::fd)
    }

    fn target_state(&self) -> u8 {
        self.rd(REG_PASSIVE_TARGET_STATE) & 0x0F
    }

    /// Whether the chip has an interrupt that nobody has read. True when the line cannot tell.
    fn irq_is_up(&self) -> bool {
        self.irq.as_ref().is_none_or(|l| l.get().unwrap_or(true))
    }

    /// Passive is in a file, and a reader waits only 4.4 ms for an answer. So the file is not
    /// read for each frame.
    fn passive_since(&mut self, every: Duration) -> bool {
        if self.passive_checked.elapsed() < every {
            return false;
        }
        self.passive_checked = Instant::now();
        passive_enabled()
    }

    /// The field detector can report a short dip too. Only a card without power is not selected
    /// any more.
    fn field_is_gone(&self) -> bool {
        !self.external_field_detected() || self.target_state() == PT_STATE_OFF
    }

    fn note(&mut self, action: Action) {
        if let Some(trace) = &mut self.trace {
            trace.action(action);
        }
    }

    fn note_lost(&mut self, why: Lost) {
        if let Some(trace) = &mut self.trace {
            trace.lost(why);
        }
    }

    /// Puts frames in the FIFO and takes them out like `target_poll` does.
    pub fn check_fifo(&mut self) -> Result<(), String> {
        for frame in [&[0x30, 0x00, 0x02, 0xA8][..], &[0x60, 0xF8, 0x32], &[0x5A; 300]] {
            self.cmd(CMD_CLEAR_FIFO);
            self.load_fifo(frame);
            self.read_irqs();
            let (got, last_bits) = self.read_frame();
            if got != frame || last_bits != 0 {
                let len = got.len();
                return Err(format!("the FIFO got {} bytes and gave back {len}", frame.len()));
            }
        }
        self.cmd(CMD_CLEAR_FIFO);
        Ok(())
    }

    pub fn start_trace(&mut self) {
        self.trace = Some(Trace::default());
    }

    pub fn take_trace(&mut self) -> Option<Trace> {
        self.trace.take()
    }

    fn target_tx(&mut self, payload: &[u8], bits: usize, command: u8) -> bool {
        if !self.listening || !(1..=MAX_TARGET_TX).contains(&payload.len()) {
            return false;
        }
        if self.irq_is_up() {
            self.pending |= self.read_irqs();
        }
        // A reader that has sent or selected again does not wait for this answer any more.
        if self.pending & (I_RXE | I_SELECTED) != 0
            || self.pending & I_EOF != 0 && self.field_is_gone()
        {
            self.note(Action::NotSent);
            return false;
        }
        let (first, rest) = payload.split_at(payload.len().min(FIFO_LEN));
        let mut load = [0u8; FIFO_LEN + 1];
        load[0] = OP_FIFO_LOAD;
        load[1..=first.len()].copy_from_slice(first);
        // Whole bytes from bit 3 on, and below them the bits of the last part of a byte.
        let [high, low] = (bits as u16).to_be_bytes();
        self.cmd(CMD_CLEAR_FIFO);
        self.xfer(&mut load[..=first.len()]);
        self.wr_n(REG_NUM_TX1, &[high, low]);
        // An end that was not read yet is not the end of this answer.
        self.pending &= !I_TXE;
        self.cmd(command);
        if let Some(trace) = &mut self.trace {
            trace.answer_starts(payload.len());
        }
        let limit = Duration::from_micros((payload.len() as u64).saturating_mul(95) + 12_000);
        let started = Instant::now();
        if !self.feed_fifo(rest) {
            self.cmd(CMD_STOP_ALL);
            self.cmd(CMD_CLEAR_FIFO);
            return false;
        }
        loop {
            // Only these two are taken. The next command of the reader can be in the same read,
            // and it stays in `pending` for `target_poll`.
            let hit = self.wait_irq(I_TXE | I_EOF, limit.saturating_sub(started.elapsed()));
            self.pending |= hit & I_EOF;
            if hit & I_TXE != 0 {
                if let Some(trace) = &mut self.trace {
                    trace.answer_ended();
                }
                return true;
            }
            if hit == 0 || self.field_is_gone() {
                return false;
            }
            self.pending &= !I_EOF;
        }
    }

    /// Fills up the FIFO while it is being sent. False when it did not get emptier.
    fn feed_fifo(&mut self, mut rest: &[u8]) -> bool {
        const PART: usize = 128;
        while !rest.is_empty() {
            let want = rest.len().min(PART);
            let started = Instant::now();
            while FIFO_LEN - self.fifo_fill().0.min(FIFO_LEN) < want {
                if started.elapsed() > Duration::from_micros(4 * PART as u64 * BYTE_US) {
                    return false;
                }
                thread::sleep(Duration::from_millis(1));
            }
            let (part, left) = rest.split_at(want);
            self.load_fifo(part);
            rest = left;
        }
        true
    }

    /// What the reader sent, with its CRC, and the bits of the last byte when it is not whole.
    fn read_frame(&mut self) -> (Vec<u8>, usize) {
        let status = self.fifo_status();
        let (bytes, last_bits) = fifo_count(status);
        let frame = if bytes == 0 { Vec::new() } else { self.read_fifo_bytes(bytes) };
        if let Some(trace) = &mut self.trace {
            trace.frame(&frame, status);
        }
        (frame, last_bits)
    }

    fn target_goto(&mut self, sleep: bool) {
        // The four bits of an ACK or NACK would stay for the answers after this one.
        self.wr_n(REG_NUM_TX1, &[0, 0]);
        self.cmd(CMD_STOP_ALL);
        self.cmd(if sleep { CMD_GOTO_SLEEP } else { CMD_GOTO_SENSE });
        self.was_active = false;
        self.pending &= I_EOF;
        if let Some(trace) = &mut self.trace {
            trace.rest(if sleep { Rest::Halt } else { Rest::Idle });
        }
    }
}

impl NfcBackend for St25 {
    fn answers(&mut self) -> bool {
        (0..2).any(|_| self.rd(REG_IC_IDENTITY) & 0xF8 == 0x28)
    }

    fn irq_fd(&self) -> Option<RawFd> {
        St25::irq_fd(self)
    }

    fn set_field(&mut self, on: bool) -> bool {
        if on {
            self.ensure_field_on()
        } else {
            self.field_off();
            true
        }
    }

    fn field_active(&self) -> bool {
        self.field
    }

    fn power_down(&mut self) {
        St25::power_down(self);
    }

    fn select_nfc_a(
        &mut self,
        use_wupa: bool,
        cascaded_uid: Option<&[u8]>,
        reset_if_active: bool,
    ) -> Option<SelectedNfcA> {
        if passive_enabled() {
            self.field_off();
            return None;
        }
        let was_cold = !self.field;
        self.configure_nfc_a();
        if reset_if_active && self.field {
            // A card that is selected ignores REQA and WUPA until HLTA or a new field.
            self.halt_nfc_a();
        }
        if !self.ensure_field_on() {
            return None;
        }
        let allow_wupa_fallback = was_cold && !self.halted_in_field;
        if let Some(sel) = self.select_nfc_a_once(use_wupa, allow_wupa_fallback, cascaded_uid) {
            return Some(sel);
        }
        if reset_if_active {
            self.field_off();
            thread::sleep(Duration::from_millis(6));
            if self.field_on() {
                return self.select_nfc_a_once(true, true, cascaded_uid);
            }
        }
        None
    }

    fn select_nfc_b(&mut self, afi: u8) -> Option<SelectedNfcB> {
        if passive_enabled() {
            self.field_off();
            return None;
        }
        self.configure_nfc_b();
        if !self.ensure_field_on() {
            return None;
        }
        let resp = self
            .transceive(&[0x05, afi, 0x00], true, 12_000)
            .or_else(|| self.transceive(&[0x05, afi, 0x08], true, 12_000))?;
        if resp.len() < 12 || resp[0] != 0x50 {
            return None;
        }
        let mut atqb = [0u8; 12];
        atqb.copy_from_slice(&resp[..12]);
        let pupi = &atqb[1..5];
        let prot = &atqb[9..12];
        let fsc = fsc_from_code((prot[1] >> 4) & 0x0F);
        let fwt_us = fwt_us_from_fwi((prot[2] >> 4) & 0x0F);
        let iso4_flag = if (prot[1] & 0x01) != 0 { 0x01 } else { 0x00 };
        // Assign CID = 1 when the PICC advertises CID support in ATQB FO bit 0, matching PN532 Tg=1.
        let cid = if (prot[2] & 0x01) != 0 { 0x01 } else { 0x00 };
        let attrib_cmd = [
            0x1D, pupi[0], pupi[1], pupi[2], pupi[3], 0x00, 0x08, iso4_flag, cid,
        ];
        let attrib_res = self.transceive(&attrib_cmd, true, fwt_us)?;
        Some(SelectedNfcB {
            atqb,
            attrib_res,
            isodep: IsoDepState {
                block_num: 0,
                fsc,
                fwt_us,
                cid,
            },
        })
    }

    fn select_nfc_f(&mut self, baud_424: bool, payload: &[u8]) -> Option<SelectedNfcF> {
        if passive_enabled() {
            self.field_off();
            return None;
        }
        let req_body = if payload.len() >= 5 {
            &payload[..5]
        } else {
            &[0x00, 0xFF, 0xFF, 0x01, 0x00][..]
        };
        let mut req = Vec::with_capacity(1 + req_body.len());
        req.push((1 + req_body.len()) as u8);
        req.extend_from_slice(req_body);

        self.configure_nfc_f(baud_424);
        if !self.ensure_field_on() {
            return None;
        }
        let data = self.transceive(&req, true, 15_000)?;
        if data.len() < 18 || data[1] != 0x01 {
            return None;
        }
        let idm: [u8; 8] = data[2..10].try_into().ok()?;
        let pmm: [u8; 8] = data[10..18].try_into().ok()?;
        Some(SelectedNfcF {
            baud_424,
            sensf_res: data,
            idm,
            pmm,
        })
    }

    fn halt_nfc_a(&mut self) {
        if self.field && self.mode == MODE_INIT_A {
            self.wr(REG_ISO14443A, 0x00);
            self.modify(REG_AUX, 0, AUX_NO_CRC_RX);
            let _ = self.transceive(&[0x50, 0x00], true, 2_000);
            self.halted_in_field = true;
        }
    }

    fn rats(&mut self) -> Result<(Vec<u8>, IsoDepState), Pn532Status> {
        // FSDI = 8 (256-byte PCD buffer), CID = 0.
        match self.transceive_nfc_a_frame(&[0xE0, 0x80], 15_000)? {
            NfcARx::Data(ats) if !ats.is_empty() => {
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
            _ => Err(Pn532Status::Framing),
        }
    }

    fn type2_transceive(&mut self, cmd: &[u8]) -> Result<Vec<u8>, Pn532Status> {
        let Some(&op) = cmd.first() else {
            return Err(Pn532Status::InvalidCmd);
        };
        match (op, cmd.len()) {
            // READ, READ_CNT, READ_SIG
            (0x30 | 0x39 | 0x3C, 2) => match self.transceive_nfc_a_frame(cmd, 10_000)? {
                NfcARx::Data(d) => Ok(d),
                NfcARx::Ack => Err(Pn532Status::Framing),
            },
            // FAST_READ
            (0x3A, 3) => match self.transceive_nfc_a_frame(cmd, 25_000)? {
                NfcARx::Data(d) => Ok(d),
                NfcARx::Ack => Err(Pn532Status::Framing),
            },
            // GET_VERSION. A longer 0x60 is a MIFARE Classic authentication.
            (0x60, 1) => match self.transceive_nfc_a_frame(cmd, 10_000)? {
                NfcARx::Data(d) => Ok(d),
                NfcARx::Ack => Err(Pn532Status::Framing),
            },
            // PWD_AUTH
            (0x1B, 5) => match self.transceive_nfc_a_frame(cmd, 10_000)? {
                NfcARx::Data(d) => Ok(d),
                NfcARx::Ack => Err(Pn532Status::Framing),
            },
            // WRITE
            (0xA2, 6) => match self.transceive_nfc_a_frame(cmd, 15_000)? {
                NfcARx::Ack => Ok(Vec::new()),
                NfcARx::Data(_) => Err(Pn532Status::Framing),
            },
            // COMPATIBILITY_WRITE, from nfc-mfultralight: the card acknowledges both halves.
            (0xA0, 18) => {
                match self.transceive_nfc_a_frame(&cmd[..2], 10_000)? {
                    NfcARx::Ack => {}
                    NfcARx::Data(_) => return Err(Pn532Status::Framing),
                }
                match self.transceive_nfc_a_frame(&cmd[2..18], 15_000)? {
                    NfcARx::Ack => Ok(Vec::new()),
                    NfcARx::Data(_) => Err(Pn532Status::Framing),
                }
            }
            // Also MIFARE Classic, as the chip has no Crypto1.
            _ => Err(Pn532Status::OpNotAllowed),
        }
    }

    fn raw_crc_a_transceive(&mut self, cmd: &[u8], nrt_us: u64) -> Result<Vec<u8>, Pn532Status> {
        let res = match self.transceive_nfc_a_frame(cmd, nrt_us) {
            Ok(NfcARx::Data(d)) => Ok(d),
            Ok(NfcARx::Ack) => Ok(Vec::new()),
            Err(e) => Err(e),
        };
        if cmd == [0x50, 0x00] {
            self.halted_in_field = true;
        }
        res
    }

    fn raw_nfc_a_bits_transceive(
        &mut self,
        req: RawNfcAFrame<'_>,
    ) -> Result<(Vec<u8>, u8), Pn532Status> {
        if passive_enabled() {
            self.field_off();
            return Err(Pn532Status::OpNotAllowed);
        }
        if req.tx_bits == 0 || req.tx_bits > 512 * 8 || req.data.len() < req.tx_bits.div_ceil(8) {
            return Err(Pn532Status::InvalidCmd);
        }
        if self.mode != MODE_INIT_A {
            self.configure_nfc_a();
        }
        if !self.ensure_field_on() {
            return Err(Pn532Status::Timeout);
        }

        let is_reqa =
            !req.raw_parity && !req.tx_crc && req.tx_bits == 7 && (req.data[0] & 0x7F) == 0x26;
        let is_wupa =
            !req.raw_parity && !req.tx_crc && req.tx_bits == 7 && (req.data[0] & 0x7F) == 0x52;
        let is_antcl = !req.raw_parity
            && !req.tx_crc
            && req.tx_bits == 16
            && matches!(req.data.first(), Some(0x93 | 0x95 | 0x97))
            && req.data.get(1) == Some(&0x20);

        let hit = if is_reqa || is_wupa {
            self.wr(REG_ISO14443A, 0x00);
            self.modify(REG_AUX, AUX_NO_CRC_RX, 0);
            self.set_nrt(req.nrt_us);
            self.clear_irqs();
            self.cmd(CMD_CLEAR_FIFO);
            self.cmd(if is_wupa {
                CMD_TRANSMIT_WUPA
            } else {
                CMD_TRANSMIT_REQA
            });
            self.wait_irq(I_RXE | I_NRE, Duration::from_micros(req.nrt_us + 25_000))
        } else {
            let iso_reg = if req.raw_parity {
                ISO14443A_NO_TX_PAR | ISO14443A_NO_RX_PAR
            } else if is_antcl {
                ISO14443A_ANTCL
            } else {
                0x00
            };
            self.wr(REG_ISO14443A, iso_reg);
            self.modify(REG_AUX, AUX_NO_CRC_RX, 0);
            let with_crc = req.tx_crc && !req.raw_parity && req.tx_bits.is_multiple_of(8);
            self.load_and_send_bits(req.data, req.tx_bits, with_crc, req.nrt_us)
        };

        let errs = self.pending | self.read_irqs();
        self.pending = 0;
        // Always restore standard framing registers before returning.
        self.wr(REG_ISO14443A, 0x00);
        self.modify(REG_AUX, 0, AUX_NO_CRC_RX);

        if is_wupa {
            self.halted_in_field = false;
        } else if !req.raw_parity
            && ((req.tx_crc && req.tx_bits == 16 && req.data.starts_with(&[0x50, 0x00]))
                || (!req.tx_crc
                    && req.tx_bits == 32
                    && req.data.starts_with(&[0x50, 0x00, 0x57, 0xCD])))
        {
            self.halted_in_field = true;
        }

        if hit & I_RXE == 0 {
            return Err(Pn532Status::Timeout);
        }
        let Some((mut rd, last_bits)) = self.read_fifo_with_bits() else {
            return Err(Pn532Status::Timeout);
        };
        if last_bits != 0 {
            if let Some(last) = rd.last_mut() {
                *last &= (1u8 << last_bits) - 1;
            }
        }

        if req.raw_parity {
            return Ok((rd, (last_bits & 7) as u8));
        }

        if rd.len() == 1 && last_bits == 4 {
            let nibble = rd[0] & 0x0F;
            return if req.rx_crc {
                if nibble == 0x0A {
                    Ok((Vec::new(), 0))
                } else {
                    Err(Pn532Status::Framing)
                }
            } else {
                Ok((vec![nibble], 4))
            };
        }

        if errs & I_PAR != 0 {
            return Err(Pn532Status::Parity);
        }
        if errs & (I_ERR1 | I_ERR2) != 0 {
            return Err(Pn532Status::Framing);
        }

        if !req.rx_crc {
            return Ok((rd, (last_bits & 7) as u8));
        }

        if last_bits != 0 || rd.len() < 2 {
            return Err(Pn532Status::Framing);
        }
        let (payload, rx_crc) = rd.split_at(rd.len() - 2);
        if crc_a(payload) != [rx_crc[0], rx_crc[1]] {
            return Err(Pn532Status::Crc);
        }
        Ok((payload.to_vec(), 0))
    }

    fn raw_nfc_b_transceive(&mut self, cmd: &[u8], nrt_us: u64) -> Result<Vec<u8>, Pn532Status> {
        if passive_enabled() {
            self.field_off();
            return Err(Pn532Status::OpNotAllowed);
        }
        if self.mode != MODE_INIT_B {
            self.configure_nfc_b();
        }
        if !self.ensure_field_on() {
            return Err(Pn532Status::Timeout);
        }
        self.transceive(cmd, true, nrt_us)
            .ok_or(Pn532Status::Timeout)
    }

    fn raw_nfc_f_transceive(
        &mut self,
        baud_424: bool,
        cmd: &[u8],
        nrt_us: u64,
    ) -> Result<Vec<u8>, Pn532Status> {
        if passive_enabled() {
            self.field_off();
            return Err(Pn532Status::OpNotAllowed);
        }
        let want_mode = if baud_424 {
            MODE_INIT_F | 1
        } else {
            MODE_INIT_F
        };
        if self.mode != want_mode {
            self.configure_nfc_f(baud_424);
        }
        if !self.ensure_field_on() {
            return Err(Pn532Status::Timeout);
        }
        self.transceive(cmd, true, nrt_us)
            .ok_or(Pn532Status::Timeout)
    }

    fn target_start_a(&mut self, id7: bool, pt: &[u8; 15]) -> bool {
        if passive_enabled() {
            self.listen_stop();
            return false;
        }
        self.cmd(CMD_STOP_ALL);
        self.field = false;
        self.halted_in_field = false;
        self.mode = MODE_TARGET_A;
        self.wr(REG_OP_CONTROL, OP_EN | OP_RX_EN | OP_EN_FD_AUTO);
        self.wr(REG_MODE, MODE_TARGET_A);
        self.wr(REG_BIT_RATE, 0x00);
        self.wr(REG_ISO14443A, 0x00);
        self.wr(REG_PASSIVE_TARGET, PT_LISTEN);
        self.wr(REG_PT_MOD, 0x0F);
        let aux_mod = self.rd_b(REGB_AUX_MOD);
        self.wr_b(REGB_AUX_MOD, aux_mod | AUX_MOD_LM);
        self.wr(REG_MASK_RX_TIMER, 0x02);
        self.modify(
            REG_AUX,
            if id7 { AUX_NFC_ID_7 } else { 0 },
            AUX_NFC_ID_MASK | AUX_NO_CRC_RX,
        );
        self.wr_n(REG_RX_CONF1, &[0x08, 0x2D, 0x00, 0x00]);
        self.xfer(&mut [CMD_SPACE_B, REGB_CORR_CONF1, 0x51, 0x00]);
        let mut load = [0u8; 16];
        load[0] = OP_PT_A_LOAD;
        load[1..].copy_from_slice(pt);
        self.xfer(&mut load);
        // Unmask RXE + TXE, EON + EOF, CRC/PAR/ERR1/ERR2, and WU_A/WU_A_X.
        self.wr_n(REG_IRQ_MASK_MAIN, &[!0x18, !0x18, !0xF0, !0x03]);
        self.clear_irqs();
        self.cmd(CMD_GOTO_SENSE);
        self.listening = true;
        self.was_active = false;
        self.passive_checked = Instant::now();
        true
    }

    fn target_listening(&self) -> bool {
        self.listening
    }

    fn target_poll(&mut self) -> TargetEvent {
        if !self.listening || self.passive_since(PASSIVE_AT_LATEST) {
            self.listen_stop();
            return TargetEvent::FieldLost;
        }
        let edge = self.irq.as_mut().and_then(|l| drain_events(l, 0));
        let mut now = self.read_irqs();
        // The line stays high when the next interrupt comes while the last one is read. Then
        // there is no edge that ends a wait.
        if now == 0 && self.pending == 0 && self.irq.is_some() && self.irq_is_up() {
            now = self.read_irqs();
        }
        let irqs = std::mem::take(&mut self.pending) | now;
        if irqs == 0 {
            if self.passive_since(PASSIVE_EVERY) {
                self.listen_stop();
                return TargetEvent::FieldLost;
            }
            return TargetEvent::Idle;
        }
        if let Some(trace) = &mut self.trace {
            trace.interrupt(edge, irqs);
        }

        if irqs & I_SELECTED != 0 {
            // No register is written here: the first command can come 86 us after the SAK, and
            // a new setting in the middle of it would lose it.
            self.was_active = true;
            // Preserve any coalesced RXE/EOF/error bits for the immediate next poll. Errors
            // without a frame are from calls of other card types before the selection.
            self.pending = irqs & !(I_SELECTED | I_EON);
            if (irqs & I_RXE) == 0 {
                self.pending &= !I_RX_BAD;
            }
            self.note(Action::Selected);
            return TargetEvent::Activated;
        }

        let field_gone = irqs & I_EOF != 0 && self.field_is_gone();
        if irqs & I_RXE == 0 || field_gone || !self.was_active {
            // Nobody waits for an answer now, so there is time to look what is in the FIFO.
            if irqs & I_RXE != 0 && self.trace.is_some() {
                self.read_frame();
                self.note_lost(if field_gone { Lost::FieldGone } else { Lost::NotSelected });
            }
            if field_gone {
                self.was_active = false;
                self.note(Action::FieldLost);
                return TargetEvent::FieldLost;
            }
            return TargetEvent::Idle;
        }

        let (mut frame, last_bits) = self.read_frame();
        // A call has no CRC, and the chip can count that as an error.
        if last_bits == 7 && matches!(frame[..], [0x26 | 0x52]) && irqs & I_ERR1 == 0 {
            self.cmd(CMD_UNMASK_RECEIVE_DATA);
            self.note(Action::Called);
            return TargetEvent::Called;
        }
        let why = if frame.is_empty() {
            Lost::Empty
        } else if irqs & I_ERR1 != 0 {
            Lost::Framing
        } else if irqs & I_PAR != 0 {
            Lost::Parity
        } else if last_bits != 0 {
            Lost::PartOfAByte
        } else if irqs & (I_CRC | I_ERR2) != 0 {
            Lost::Crc
        } else {
            drop_crc_a(&mut frame);
            if !frame.is_empty() {
                return TargetEvent::RxFrame(frame);
            }
            Lost::Crc
        };
        self.cmd(CMD_UNMASK_RECEIVE_DATA);
        self.note_lost(why);
        if why == Lost::Empty {
            return TargetEvent::Idle;
        }
        self.note(Action::BadFrame);
        TargetEvent::BadFrame
    }

    fn target_tx_crc_a(&mut self, payload: &[u8]) -> bool {
        self.target_tx(payload, payload.len() * 8, CMD_TRANSMIT_WITH_CRC)
    }

    fn target_tx_bits4(&mut self, nibble: u8) -> bool {
        self.target_tx(&[nibble & 0x0F], 4, CMD_TRANSMIT_WITHOUT_CRC)
    }

    fn target_unmask_rx(&mut self) {
        // A frame that is in already gets read first, and after a selection the receiver is on.
        if self.listening && self.pending & (I_RXE | I_SELECTED) == 0 {
            self.cmd(CMD_UNMASK_RECEIVE_DATA);
        }
    }

    fn target_note_halted(&mut self) {
        if !self.listening {
            return;
        }
        self.was_active = false;
        self.pending |= self.read_irqs();
        if self.pending & I_SELECTED != 0 {
            return;
        }
        // The chip leaves HLTA to us (DS12484, 4.2.14). Its state tells whether it is selected
        // still, and without the command it would not answer the next wake-up.
        if self.target_state() & !PT_STATE_STAR == PT_STATE_ACTIVE {
            self.cmd(CMD_GOTO_SLEEP);
            if let Some(trace) = &mut self.trace {
                trace.rest(Rest::Halt);
            }
        }
        self.cmd(CMD_CLEAR_FIFO);
        self.cmd(CMD_UNMASK_RECEIVE_DATA);
    }

    fn target_sense(&mut self) {
        if self.listening {
            self.target_goto(false);
        }
    }

    fn target_sleep(&mut self) {
        if self.listening {
            self.target_goto(true);
        }
    }

    fn target_stop(&mut self) {
        self.listen_stop();
    }
}

impl Drop for St25 {
    fn drop(&mut self) {
        self.power_down();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_a_matches_iso14443_standard_vectors() {
        assert_eq!(crc_a(&[0x50, 0x00]), [0x57, 0xCD]);
        assert_eq!(crc_a(&[0x30, 0x00]), [0x02, 0xA8]);
        assert_eq!(crc_a(&[0x60]), [0xF8, 0x32]);
    }

    #[test]
    fn ats_parser_extracts_fsc_and_fwt() {
        // From a DESFire EV1: FSCI 5 is 64 bytes, FWI 8
        let (fsc, fwt) = parse_ats_params(&[0x06, 0x75, 0x77, 0x81, 0x02, 0x80]);
        assert_eq!(fsc, 64);
        assert_eq!(fwt, (302u64 << 8) + 15_000);
    }

    #[test]
    fn isodep_tcl_handles_tx_rx_chaining_wtx_and_nak_retry() {
        let mut state = IsoDepState {
            block_num: 0,
            fsc: 10, // 7 bytes of the APDU in each block
            fwt_us: 30_000,
            cid: 0,
        };
        let mut step = 0usize;
        let resp = isodep_exchange(&mut state, &[1, 2, 3, 4, 5, 6, 7, 8, 9], |tx, _t| {
            step += 1;
            match step {
                1 => {
                    // I(0), more to come
                    assert_eq!(tx, &[0x12, 1, 2, 3, 4, 5, 6, 7]);
                    Ok(vec![0xA2]) // R(ACK)(0)
                }
                2 => {
                    // I(1), the last one
                    assert_eq!(tx, &[0x03, 8, 9]);
                    Err(Pn532Status::Crc)
                }
                3 => {
                    // R(NAK)(1). The card asks for more time with S(WTX).
                    assert_eq!(tx, &[0xB3]);
                    Ok(vec![0xF2, 0x03])
                }
                4 => {
                    // The answer comes in two blocks.
                    assert_eq!(tx, &[0xF2, 0x03]);
                    Ok(vec![0x13, 0xAA, 0xBB])
                }
                5 => {
                    // R(ACK)(0)
                    assert_eq!(tx, &[0xA2]);
                    Ok(vec![0x02, 0x90, 0x00])
                }
                _ => unreachable!(),
            }
        })
        .unwrap();
        assert_eq!(resp, vec![0xAA, 0xBB, 0x90, 0x00]);
        assert_eq!(state.block_num, 1);
    }

    #[test]
    fn classifies_an10833_and_ntag_versions() {
        assert_eq!(
            classify_nfc_a([0x04, 0x00], 0x08, None),
            "MIFARE Classic 1K"
        );
        assert_eq!(
            classify_nfc_a([0x02, 0x00], 0x18, None),
            "MIFARE Classic 4K"
        );
        assert_eq!(classify_nfc_a([0x44, 0x03], 0x20, None), "MIFARE DESFire");
        assert_eq!(
            classify_nfc_a(
                [0x44, 0x00],
                0x00,
                Some(&[0x00, 0x04, 0x04, 0x02, 0x01, 0x00, 0x11, 0x03])
            ),
            "NTAG215"
        );
        assert_eq!(
            ntag_page_count(Some(&[0x00, 0x04, 0x04, 0x02, 0x01, 0x00, 0x11, 0x03])),
            135
        );
    }

    #[test]
    fn parses_ndef_uri_and_text_from_pages() {
        let mut pages = vec![[0u8; 4]; 4];
        let mut user = vec![0x03, 0x0D, 0xD1, 0x01, 0x09, b'U', 0x04];
        user.extend_from_slice(b"kali.org");
        user.push(0xFE);
        while !user.len().is_multiple_of(4) {
            user.push(0x00);
        }
        for &chunk in user.as_chunks::<4>().0 {
            pages.push(chunk);
        }
        let recs = parse_ndef_from_pages(&pages);
        assert_eq!(
            recs,
            vec![NdefRecord {
                kind: "URI".into(),
                summary: "https://kali.org".into(),
                qr_payload: None,
            }]
        );

        let sp_raw: [u8; 33] = [
            0xD1, 0x02, 0x1C, b'S', b'p', 0x91, 0x01, 0x09, b'T', 0x02, b'e', b'n', b'L', b'i',
            b'b', b'n', b'f', b'c', 0x51, 0x01, 0x0B, b'U', 0x03, b'l', b'i', b'b', b'n', b'f',
            b'c', b'.', b'o', b'r', b'g',
        ];
        assert_eq!(
            parse_ndef_records(&sp_raw),
            vec![
                NdefRecord {
                    kind: "Text".into(),
                    summary: "Libnfc".into(),
                    qr_payload: None,
                },
                NdefRecord {
                    kind: "URI".into(),
                    summary: "http://libnfc.org".into(),
                    qr_payload: None,
                },
            ]
        );
    }
}

/// The passive target mode against a chip that behaves as DS12484 describes it.
#[cfg(test)]
pub(crate) mod target_tests {
    use super::*;
    use crate::ENV_LOCK;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    /// What a reader does next. It waits for an answer to each frame but HLTA, and then it goes on
    /// at once: the driver never gets to see the end of an answer alone.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum Reader {
        Selects,
        Sends(Vec<u8>),
        /// With an error that a disturbed field makes.
        SendsBadly(Vec<u8>),
        /// WUPA in 7 bits, while the card is selected.
        Calls,
    }

    const IDLE: u8 = 0x01;
    const HALT: u8 = 0x09;
    const ACTIVE: u8 = 0x05;
    const ACTIVE_STAR: u8 = 0x0D;

    pub struct SimChip {
        regs: [u8; 64],
        regs_b: [u8; 64],
        fifo: Vec<u8>,
        last_bits: u8,
        irqs: u32,
        state: u8,
        masked: bool,
        /// What the reader still waits for, and how much of it the chip has sent.
        sending: Option<(usize, bool)>,
        sent: Vec<u8>,
        answers: Vec<Vec<u8>>,
        commands: Vec<u8>,
        writes: Vec<u8>,
        overrun: bool,
        keeps_crc: bool,
        /// The count of the FIFO at the last read that started at 0x1C to 0x1F. The real chip
        /// (identity 2A) gives this one to a read that starts before and goes on to the count.
        count: [u8; 2],
        broken_count: bool,
        script: VecDeque<Reader>,
        waits: bool,
        /// How often the end of an answer and the next command came in one read.
        pub(crate) together: usize,
        pub(crate) transfers: usize,
        /// The field goes away for a moment while the next answer is sent.
        dip: bool,
        /// Stops while the reader was not at its end.
        pub(crate) stops: usize,
    }

    impl std::fmt::Debug for SimChip {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let Self { state, masked, irqs, waits, .. } = self;
            write!(f, "state {state:x}, masked {masked}, irqs {irqs:08x}, waits {waits}, ")?;
            write!(f, "next {:?}", self.script.front())
        }
    }

    impl SimChip {
        fn new() -> Self {
            Self {
                regs: [0; 64],
                regs_b: [0; 64],
                fifo: Vec::new(),
                last_bits: 0,
                irqs: 0,
                state: 0,
                masked: false,
                sending: None,
                sent: Vec::new(),
                answers: Vec::new(),
                commands: Vec::new(),
                writes: Vec::new(),
                overrun: false,
                keeps_crc: true,
                count: [0; 2],
                broken_count: false,
                script: VecDeque::new(),
                waits: false,
                together: 0,
                transfers: 0,
                dip: false,
                stops: 0,
            }
        }

        pub(crate) fn play(&mut self, script: impl IntoIterator<Item = Reader>) {
            self.script.extend(script);
            self.read_on();
        }

        pub(crate) fn finished(&self) -> bool {
            self.script.is_empty() && !self.waits && self.irqs == 0
        }

        pub(crate) fn take_answers(&mut self) -> Vec<Vec<u8>> {
            std::mem::take(&mut self.answers)
        }


        /// All that the reader can do before it has to wait.
        fn read_on(&mut self) {
            while !self.waits {
                match self.script.front().cloned() {
                    Some(Reader::Selects) if self.select() => {}
                    Some(Reader::Sends(frame)) if self.selected() => {
                        self.send(&frame);
                        self.waits = frame != [0x50, 0x00];
                    }
                    Some(Reader::SendsBadly(frame)) if self.selected() => {
                        self.send(&frame);
                        self.irqs |= I_CRC;
                        self.script.pop_front();
                        return;
                    }
                    Some(Reader::Calls) if self.selected() => {
                        self.call();
                        self.script.pop_front();
                        return;
                    }
                    _ => return,
                }
                self.script.pop_front();
            }
        }

        fn selected(&self) -> bool {
            matches!(self.state, ACTIVE | ACTIVE_STAR) && !self.masked
        }

        fn call(&mut self) {
            self.send(&[]);
            self.fifo = vec![0x52];
            self.last_bits = 7;
            self.irqs |= I_CRC;
        }

        fn load(&mut self, bytes: &[u8]) {
            self.fifo.extend_from_slice(bytes);
            self.overrun |= self.fifo.len() > FIFO_LEN;
        }

        /// Every transfer lets some of the answer go out.
        fn air(&mut self) {
            let Some((total, crc)) = self.sending else {
                return;
            };
            if std::mem::take(&mut self.dip) {
                self.irqs |= I_EOF | I_EON;
                return;
            }
            let n = self.fifo.len().min(40).min(total - self.sent.len());
            self.sent.extend(self.fifo.drain(..n));
            if self.sent.len() == total {
                let mut answer = std::mem::take(&mut self.sent);
                if crc {
                    answer.extend(crc_a(&answer.clone()));
                }
                self.answers.push(answer);
                self.sending = None;
                self.masked = false;
                self.irqs |= I_TXE;
                self.waits = false;
                self.read_on();
            }
        }

        pub fn xfer(&mut self, b: &mut [u8]) {
            self.air();
            self.transfers += 1;
            match b[0] {
                CMD_SPACE_B if b[1] & OP_READ != 0 => b[2] = self.regs_b[usize::from(b[1] & 0x3F)],
                CMD_SPACE_B => {
                    let from = usize::from(b[1] & 0x3F);
                    self.regs_b[from..from + b.len() - 2].copy_from_slice(&b[2..]);
                }
                CMD_TEST_ACCESS | OP_PT_A_LOAD => {}
                OP_FIFO_LOAD => self.load(&b[1..]),
                OP_FIFO_READ => {
                    let n = b.len() - 1;
                    b[1..].copy_from_slice(&self.fifo[..n]);
                    self.fifo.drain(..n);
                }
                c if c & 0xC0 == 0xC0 => self.command(c),
                op if op & OP_READ != 0 => {
                    let from = op & 0x3F;
                    if from == REG_IRQ_MAIN {
                        // A selection takes some milliseconds, so it is never there before this.
                        self.read_on();
                    }
                    if self.broken_count {
                        self.count = [0; 2];
                    } else if (0x1C..=REG_FIFO_STATUS2).contains(&from) {
                        let len = self.fifo.len();
                        self.count = [len as u8, ((len >> 2) as u8 & 0xC0) | self.last_bits << 1];
                    }
                    for (reg, out) in (from..).zip(b[1..].iter_mut()) {
                        *out = self.read(reg);
                    }
                    if from == REG_IRQ_MAIN {
                        self.together += usize::from(self.irqs & (I_TXE | I_RXE) == I_TXE | I_RXE);
                        self.irqs = 0;
                    }
                }
                reg => {
                    let from = usize::from(reg);
                    self.regs[from..from + b.len() - 1].copy_from_slice(&b[1..]);
                    self.writes.push(reg);
                }
            }
        }

        fn read(&self, reg: u8) -> u8 {
            match reg {
                REG_IRQ_MAIN..REG_FIFO_STATUS1 => {
                    self.irqs.to_be_bytes()[usize::from(reg - REG_IRQ_MAIN)]
                }
                REG_FIFO_STATUS1 => self.count[0],
                REG_FIFO_STATUS2 => self.count[1],
                REG_PASSIVE_TARGET_STATE => self.state,
                REG_AUX_DISPLAY => AUX_DISPLAY_EFD_O,
                _ => self.regs[usize::from(reg)],
            }
        }

        fn command(&mut self, c: u8) {
            self.commands.push(c);
            self.stops += usize::from(c == CMD_STOP_ALL && (self.waits || !self.script.is_empty()));
            match c {
                CMD_GOTO_SENSE => self.state = IDLE,
                CMD_GOTO_SLEEP => self.state = HALT,
                CMD_CLEAR_FIFO | CMD_STOP_ALL => {
                    self.fifo.clear();
                    self.last_bits = 0;
                    // The datasheet says both for Clear FIFO. The real chip keeps them.
                    if c == CMD_STOP_ALL {
                        self.irqs = 0;
                    }
                }
                CMD_UNMASK_RECEIVE_DATA => self.masked = false,
                CMD_TRANSMIT_WITH_CRC | CMD_TRANSMIT_WITHOUT_CRC => {
                    let at = usize::from(REG_NUM_TX1);
                    let bits = usize::from(u16::from_be_bytes([self.regs[at], self.regs[at + 1]]));
                    self.sending = Some((bits.div_ceil(8), c == CMD_TRANSMIT_WITH_CRC));
                }
                _ => {}
            }
        }

        /// WUPA and SELECT. Only a card that waits for a call answers.
        fn select(&mut self) -> bool {
            let armed = self.regs[usize::from(REG_PASSIVE_TARGET)] & PT_D_106_AC_A == 0;
            match self.state {
                IDLE if armed => {
                    self.state = ACTIVE;
                    self.irqs |= I_WU_A;
                }
                HALT if armed => {
                    self.state = ACTIVE_STAR;
                    self.irqs |= I_WU_A_X;
                }
                _ => return false,
            }
            self.masked = false;
            true
        }

        fn send(&mut self, frame: &[u8]) {
            assert!(!self.masked, "the receiver is still off");
            self.masked = true;
            // A new reception starts with an empty FIFO.
            self.fifo = frame.to_vec();
            self.last_bits = 0;
            if self.keeps_crc {
                self.fifo.extend(crc_a(frame));
            }
            self.irqs |= I_RXE;
        }
    }

    pub(crate) fn on_sim() -> (Rc<RefCell<SimChip>>, St25) {
        let chip = Rc::new(RefCell::new(SimChip::new()));
        let st25 = St25::on(Bus::Sim(Rc::clone(&chip)));
        (chip, st25)
    }

    fn listening() -> (Rc<RefCell<SimChip>>, St25) {
        let (chip, mut st25) = on_sim();
        assert!(st25.target_start_a(true, &[0; 15]));
        let mut c = chip.borrow_mut();
        c.commands.clear();
        c.writes.clear();
        drop(c);
        (chip, st25)
    }

    fn quiet() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn a_reader_selects_twice_and_reads_without_a_register_write_in_between() {
        let _g = quiet();
        for keeps_crc in [true, false] {
            let (chip, mut st25) = listening();
            chip.borrow_mut().keeps_crc = keeps_crc;
            assert!(chip.borrow_mut().select());
            // The first command is there before the driver looks at the selection.
            chip.borrow_mut().send(&[0x50, 0x00]);
            assert_eq!(st25.target_poll(), TargetEvent::Activated);
            assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x50, 0x00]));
            assert!(chip.borrow().writes.is_empty(), "nothing may change after the SAK");
            assert_eq!(chip.borrow().regs[usize::from(REG_AUX)] & AUX_NO_CRC_RX, 0);

            st25.target_note_halted();
            assert_eq!(chip.borrow().state, HALT);
            assert!(!chip.borrow().commands.contains(&CMD_STOP_ALL));
            assert!(chip.borrow_mut().select(), "the second pass comes at once");
            assert_eq!(st25.target_poll(), TargetEvent::Activated);

            for (ask, answer) in [
                (&[0x60][..], &[0, 4, 4, 2, 1, 0, 0x11, 3][..]),
                (&[0x30, 0], &[7; 16]),
            ] {
                chip.borrow_mut().send(ask);
                assert_eq!(st25.target_poll(), TargetEvent::RxFrame(ask.to_vec()));
                assert!(st25.target_tx_crc_a(answer));
                let got = chip.borrow_mut().answers.pop().unwrap();
                assert_eq!(got, [answer, &crc_a(answer)].concat());
            }
        }
    }

    #[test]
    fn a_wake_up_during_hlta_is_not_stopped() {
        let _g = quiet();
        let (chip, mut st25) = listening();
        chip.borrow_mut().select();
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        chip.borrow_mut().send(&[0x50, 0x00]);
        assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x50, 0x00]));
        // As if the chip had gone to sleep by itself and had answered the next call.
        chip.borrow_mut().state = HALT;
        assert!(chip.borrow_mut().select());
        chip.borrow_mut().commands.clear();
        st25.target_note_halted();
        assert!(chip.borrow().commands.is_empty());
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        chip.borrow_mut().fifo.clear();
        chip.borrow_mut().send(&[0x60]);
        assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x60]));
    }

    #[test]
    fn a_frame_with_an_error_is_refused_and_the_receiver_goes_on() {
        let _g = quiet();
        assert_eq!(I_CRC >> 8, 0x80, "bit 7 of the error register");
        let (chip, mut st25) = listening();
        chip.borrow_mut().select();
        // Errors of a call for another card type, before the selection.
        chip.borrow_mut().irqs |= I_CRC | I_PAR;
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        for bad in [I_CRC, I_PAR, I_ERR1, I_ERR2] {
            chip.borrow_mut().send(&[0x60]);
            chip.borrow_mut().irqs |= bad;
            assert_eq!(st25.target_poll(), TargetEvent::BadFrame, "{bad:08x}");
            assert!(!chip.borrow().masked);
        }
        chip.borrow_mut().call();
        assert_eq!(st25.target_poll(), TargetEvent::Called, "a WUPA is no command");
        chip.borrow_mut().send(&[]);
        assert_eq!(st25.target_poll(), TargetEvent::BadFrame);
        chip.borrow_mut().send(&[0x60]);
        assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x60]));
    }

    #[test]
    fn four_bits_do_not_stay_after_a_reset() {
        let _g = quiet();
        let (chip, mut st25) = listening();
        chip.borrow_mut().select();
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        chip.borrow_mut().send(&[0x1A, 0x00]);
        assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x1A, 0x00]));
        assert!(st25.target_tx_bits4(0));
        let nbtx = usize::from(REG_NUM_TX1);
        assert_eq!(chip.borrow().regs[nbtx..nbtx + 2], [0, 4]);
        st25.target_sense();
        assert_eq!(chip.borrow().regs[nbtx..nbtx + 2], [0, 0]);
        assert!(chip.borrow_mut().select());
    }

    #[test]
    fn the_first_command_after_the_selection_gets_its_answer() {
        let _g = quiet();
        let (chip, mut st25) = listening();
        st25.start_trace();
        assert!(chip.borrow_mut().select());
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        // The end of the SAK, 0.2 ms later.
        chip.borrow_mut().irqs |= I_RXS | I_TXE;
        assert_eq!(st25.target_poll(), TargetEvent::Idle);
        for frame in [vec![0x60], vec![0x30, 0x00]] {
            chip.borrow_mut().send(&frame);
            chip.borrow_mut().irqs |= I_RXS;
            assert_eq!(st25.target_poll(), TargetEvent::RxFrame(frame));
            assert!(st25.target_tx_crc_a(&[1; 8]));
        }
        assert_eq!(chip.borrow().answers.len(), 2);
        // What the real chip does: the count in a long read is the one of the read before.
        chip.borrow_mut().send(&[0x60]);
        let mut both = [0; 6];
        st25.rd_n(REG_IRQ_MAIN, &mut both);
        assert_eq!((both[4], st25.fifo_fill().0), (4, 3));
    }

    #[test]
    fn the_fifo_check_sees_a_wrong_count() {
        let _g = quiet();
        let (chip, mut st25) = on_sim();
        assert_eq!(st25.check_fifo(), Ok(()));
        chip.borrow_mut().last_bits = 0;
        chip.borrow_mut().broken_count = true;
        let text = st25.check_fifo().unwrap_err();
        assert_eq!(text, "the FIFO got 4 bytes and gave back 0");
    }

    #[test]
    fn a_trace_says_why_a_frame_was_not_used() {
        let _g = quiet();
        let (chip, mut st25) = listening();
        st25.start_trace();
        let mut lost = |frame: &[u8], irqs: u32, last_bits: u8| {
            {
                let mut c = chip.borrow_mut();
                c.masked = false;
                c.send(frame);
                (c.irqs, c.last_bits) = (irqs | I_RXS | I_RXE, last_bits);
            }
            let event = st25.target_poll();
            let trace = st25.trace.as_ref().unwrap();
            (event, trace.events().last().unwrap().lost, trace.to_string())
        };
        let (event, why, text) = lost(&[0x30, 0], 0, 0);
        assert_eq!((event, why), (TargetEvent::Idle, Some(Lost::NotSelected)));
        assert!(text.contains("  4 00 drop: not selected [30 00 02 A8]"), "{text}");

        lost(&[], I_WU_A, 0);
        lost(&[], 0, 0);
        for (irqs, bits, why, says) in [
            (I_CRC, 0, Lost::Crc, "00 drop: crc [30 00 02 A8]"),
            (I_PAR, 0, Lost::Parity, "00 drop: parity [30 00 02 A8]"),
            (I_ERR1, 0, Lost::Framing, "00 drop: framing [30 00 02 A8]"),
            (0, 3, Lost::PartOfAByte, "06 drop: part of a byte [30 00 02 A8]"),
        ] {
            let (event, got, text) = lost(&[0x30, 0], irqs, bits);
            assert_eq!((event, got), (TargetEvent::BadFrame, Some(why)));
            assert!(text.contains(says), "{text}");
        }
        chip.borrow_mut().keeps_crc = false;
        let mut empty = |irqs| {
            let mut c = chip.borrow_mut();
            (c.masked, c.fifo, c.last_bits) = (false, Vec::new(), 0);
            c.irqs = I_RXE | irqs;
            drop(c);
            st25.target_poll();
            st25.trace.as_ref().unwrap().to_string()
        };
        assert!(empty(0).contains("  0 00 drop: empty s1=00 s2=00"));
        chip.borrow_mut().state = PT_STATE_OFF;
        assert!(empty(I_EOF).contains("  0 00 drop: field gone []"));
    }

    #[test]
    fn a_command_that_comes_with_the_end_of_an_answer_is_not_lost() {
        let _g = quiet();
        let (chip, mut st25) = listening();
        let read = |page: u8| Reader::Sends(vec![0x30, page]);
        chip.borrow_mut().play([Reader::Selects, read(0), read(4), read(8)]);
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        for page in [0, 4, 8] {
            assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x30, page]));
            let before = chip.borrow().transfers;
            assert!(st25.target_tx_crc_a(&[page; 16]));
            assert!(chip.borrow().transfers - before <= 8, "the reader waits");
        }
        assert_eq!(chip.borrow().together, 2);
        assert_eq!(st25.target_poll(), TargetEvent::Idle);
    }

    #[test]
    fn a_reader_that_selects_again_does_not_get_the_old_answer() {
        let _g = quiet();
        let (chip, mut st25) = listening();
        chip.borrow_mut().play([Reader::Selects, Reader::Sends(vec![0x60])]);
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x60]));
        // The field went away for a moment, and the chip has answered the next call.
        chip.borrow_mut().state = IDLE;
        assert!(chip.borrow_mut().select());
        chip.borrow_mut().commands.clear();
        assert!(!st25.target_tx_crc_a(&[1; 8]));
        st25.target_unmask_rx();
        assert!(chip.borrow().commands.is_empty(), "the receiver is on already");
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
    }

    #[test]
    fn a_dip_of_the_field_does_not_end_an_answer_but_a_lost_field_does() {
        let _g = quiet();
        let (chip, mut st25) = listening();
        chip.borrow_mut().play([Reader::Selects, Reader::Sends(vec![0x30, 0])]);
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x30, 0]));
        chip.borrow_mut().dip = true;
        assert!(st25.target_tx_crc_a(&[7; 16]));
        assert!(!chip.borrow().dip);
        assert_eq!(st25.target_poll(), TargetEvent::Idle);
        chip.borrow_mut().irqs |= I_EOF;
        chip.borrow_mut().state = PT_STATE_OFF;
        assert_eq!(st25.target_poll(), TargetEvent::FieldLost);
    }

    #[test]
    fn passive_ends_the_card_soon_but_is_not_looked_up_for_each_frame() {
        let _g = quiet();
        let (chip, mut st25) = listening();
        std::env::set_var("CZ_STEALTH", "passive");
        chip.borrow_mut().play([Reader::Selects, Reader::Sends(vec![0x60])]);
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x60]));
        assert!(st25.target_tx_crc_a(&[1; 8]), "the reader waits");
        assert_eq!(st25.target_poll(), TargetEvent::Idle);
        st25.passive_checked -= Duration::from_millis(250);
        assert_eq!(st25.target_poll(), TargetEvent::FieldLost);
        assert!(!st25.target_listening() && !st25.target_tx_crc_a(&[1; 8]));
        assert!(!st25.target_start_a(true, &[0; 15]));
        std::env::remove_var("CZ_STEALTH");
    }

    #[test]
    fn a_trace_tells_what_was_said() {
        let _g = quiet();
        let (chip, mut st25) = listening();
        st25.start_trace();
        chip.borrow_mut().play([
            Reader::Selects,
            Reader::Sends(vec![0x60]),
            Reader::Sends(vec![0x39, 0x00]),
            Reader::Selects,
            Reader::Sends(vec![0x50, 0x00]),
        ]);
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x60]));
        assert!(st25.target_tx_crc_a(&[1; 8]));
        assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x39, 0x00]));
        assert!(st25.target_tx_bits4(0));
        st25.target_sense();
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x50, 0x00]));
        st25.target_note_halted();
        let trace = st25.take_trace().unwrap();
        let said: Vec<_> =
            trace.events().map(|e| (e.rx[0], e.tx_len, e.action, e.rest)).collect();
        let want = [
            (0x00, 0, Action::Selected, Rest::Stays),
            (0x60, 8, Action::Sent, Rest::Stays),
            (0x39, 1, Action::Sent, Rest::Idle),
            (0x00, 0, Action::Selected, Rest::Stays),
            (0x50, 0, Action::None, Rest::Halt),
        ];
        assert_eq!(said, want);
        assert!(st25.take_trace().is_none());
    }

    #[test]
    fn an_answer_longer_than_the_fifo_is_filled_up_on_the_way() {
        let _g = quiet();
        let (chip, mut st25) = listening();
        chip.borrow_mut().select();
        assert_eq!(st25.target_poll(), TargetEvent::Activated);
        for len in [510, 512, 540, MAX_TARGET_TX] {
            let memory: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            chip.borrow_mut().send(&[0x3A, 0x00, 0x86]);
            assert_eq!(st25.target_poll(), TargetEvent::RxFrame(vec![0x3A, 0x00, 0x86]));
            assert!(st25.target_tx_crc_a(&memory), "{len}");
            let got = chip.borrow_mut().answers.pop().unwrap();
            assert_eq!(got[..len], memory);
            assert!(!chip.borrow().overrun, "{len}");
        }
        assert!(!st25.target_tx_crc_a(&[0; MAX_TARGET_TX + 1]));
    }
}
