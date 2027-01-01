use std::collections::VecDeque;

use cz_cap::emulate::{as_type4, memory_text, padded, Mode, Stats};
use cz_cap::loot::{LootDir, StorageMode};
use cz_cap::mfc_codec::{is_builtin_public_key, MfcSize};
use cz_cap::mfc_keyring::{
    format_masked_user_key, parse_user_key_input, LoadedKeyring, MAX_USER_KEYS,
};
use cz_cap::mfc_write::{MfcWriteError, MfcWriteProgress, MfcWriteReport};
use cz_cap::nfc_deep::ReadProgress;
use cz_cap::nfc_fmt::tag_to_ndef;
use cz_cap::pn532::{
    pn532_opcode_name, BridgeRfState, BridgeState, BridgeTarget, BridgeTargetKind,
};
use cz_cap::st25::Pn532Status;
use cz_cap::PreflightCheck;
use cz_hub::{Kind, Target};
use cz_kit::geometry::fit_px;
use cz_kit::keys::DeckKey;
use cz_kit::model::{Chip, Kv, Row, Softkey, Tone};
use cz_kit::nav::{ListNav, ViewStack};
use cz_kit::screen::{Body, Col, Detail, InspectPopup, Screen, Table};

use crate::an10833::{format_hex_spaced, NfcProtocol, NfcTag};
use crate::mfc_diff::{diff_mfc_dumps, inspect_mfc_diff_popup, tag_diff_label, MfcDiffReport};
use crate::mfc_inspect::{
    build_mfc_sector_rows, inspect_mfc_mad_popup, inspect_mfc_sector_popup,
    inspect_mfc_security_or_hygiene_popup, raw_block_annotation, SECTOR_KEY_W,
};
use crate::mfc_write_ui::{
    build_write_confirm_rows, format_16_byte_hex_compact, parse_16_byte_hex_input, BlockDataKind,
    MfcWriteDraft, MfcWriteExecState, MfcWriteJob, MfcWriteMode, NdefComposeKind,
};

pub const APP: &str = "cz-nfc";
pub const TITLE: &str = "NFC";
pub const MAX_LOG_LINES: usize = 200;

/// Wide enough for `Page 230`.
const RAW_KEY_W: u32 = 72;
const EMUL_ROWS: usize = 7;
const HOME_COLS: &[Col] = &[("Action", 6, 300, false)];
const SAVED_COLS: &[Col] = &[("Saved Tag", 6, 238, false)];
const KEYRING_COLS: &[Col] = &[("Known Key", 6, 244, false)];
const DIFF_PICK_COLS: &[Col] = &[("Baseline Dump", 6, 240, false)];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    Preflight,
    Home,
    ReadWait,
    TagSummary,
    Saved,
    Emulate,
    Bridge,
    Raw,
    MfcSectors,
    Keyring,
    MfcDiffPick,
    MfcDiff,
    MfcWrite,
    MfcWriteConfirm,
    Qr,
    Help,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum InputField {
    AddUserKey,
    NdefUrl,
    NdefText,
    WifiSsid,
    WifiPass,
    WriteBlockNum,
    WriteRawHex,
    WriteValueI32,
    WriteValueAddr,
}

impl InputField {
    pub fn accepts_recent_targets(self) -> bool {
        matches!(
            self,
            Self::NdefUrl | Self::NdefText | Self::WifiSsid | Self::WifiPass
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Quit,
    RetryPreflight,
    EnterDemo,
    StartPoll,
    StopPoll,
    SaveTag(NfcTag),
    ReloadVault,
    ReloadKeyring,
    AddUserKey([u8; 6]),
    DeleteUserKey(usize),
    ClearUserKeys,
    OpenInput {
        title: String,
        prompt: String,
        initial: String,
    },
    FocusInlineInput {
        prompt: String,
        initial: String,
    },
    StartWrite(MfcWriteJob),
    StopWrite,
    StartEmulate(NfcTag),
    StopEmulate,
    StartBridge,
    StopBridge,
    PushHub(Target),
}

pub fn plain_uid(tag: &NfcTag) -> String {
    tag.uid
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn is_blank_tlv_or_zeros(mem: &[u8]) -> bool {
    let mut i = 0;
    while i < mem.len() {
        match mem[i] {
            0x00 => i += 1,
            0xFE => return mem[i + 1..].iter().all(|&b| b == 0),
            // Standard Lock Control (0x01) and Memory Control (0x02) TLVs on factory NTAGs.
            0x01 | 0x02 => {
                if i + 1 >= mem.len() || mem[i + 1] != 3 || i + 5 > mem.len() {
                    return false;
                }
                i += 5;
            }
            // Empty NDEF TLV (`03 00`).
            0x03 => {
                if i + 1 >= mem.len() || mem[i + 1] != 0 {
                    return false;
                }
                i += 2;
            }
            _ => return false,
        }
    }
    true
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum UserMemory {
    HeaderOnly,
    LockedAll,
    Payload,
    PartialPayload,
    PartialUnread,
    ConfirmedBlank,
}

fn type2_expected_total(tag: &NfcTag) -> usize {
    let inferred = match tag.card_type.as_str() {
        t if t.contains("EV1 (11)") || t.contains("NTAG210") => 20,
        t if t.contains("EV1 (21)") || t.contains("NTAG212") => 41,
        t if t.contains("NTAG213") => 45,
        t if t.contains("NTAG215") => 135,
        t if t.contains("NTAG216") => 231,
        _ => 16,
    };
    tag.pages_total.max(inferred).max(tag.pages.len())
}

fn type2_expected_user_end(expected_total: usize) -> usize {
    match expected_total {
        20 => 16,
        41 => 36,
        45 => 40,
        135 => 130,
        231 => 226,
        _ => expected_total,
    }
}

fn classify_type2_memory(tag: &NfcTag) -> UserMemory {
    let expected_total = type2_expected_total(tag);
    let user_end = type2_expected_user_end(expected_total);
    let expected_user = user_end.saturating_sub(4);
    if expected_user == 0 {
        return UserMemory::HeaderOnly;
    }
    let mut read_user = 0usize;
    let mut has_payload = false;
    // The declared size determines coverage. Only captured pages need scanning.
    let mut run = Vec::new();
    for (p, page) in tag.pages.iter().enumerate().take(user_end).skip(4) {
        if !tag.pages_missing.contains(&p) {
            read_user += 1;
            run.extend_from_slice(page);
        } else if !run.is_empty() {
            if !is_blank_tlv_or_zeros(&run) {
                has_payload = true;
            }
            run.clear();
        }
    }
    if !run.is_empty() && !is_blank_tlv_or_zeros(&run) {
        has_payload = true;
    }
    if read_user == 0 {
        UserMemory::HeaderOnly
    } else if read_user < expected_user {
        if has_payload {
            UserMemory::PartialPayload
        } else {
            UserMemory::PartialUnread
        }
    } else if has_payload {
        UserMemory::Payload
    } else {
        UserMemory::ConfirmedBlank
    }
}

fn classify_mfc_memory(tag: &NfcTag) -> UserMemory {
    if tag.sectors_total > 0 && tag.sectors_read == 0 {
        return UserMemory::LockedAll;
    }
    if tag.mfc_blocks.is_empty() {
        return UserMemory::HeaderOnly;
    }
    if !tag.mfc_blocks.iter().any(|b| b.is_any_known()) {
        return UserMemory::LockedAll;
    }
    let blocks_sectors = if tag.mfc_blocks.len() >= 256 {
        40
    } else if tag.mfc_blocks.len() >= 64 {
        16
    } else {
        tag.mfc_blocks.len() / 4
    };
    let sak_sectors = tag
        .sak
        .and_then(cz_cap::nfc_deep::mfc_geometry_for_sak)
        .map_or(0, |(s, _)| s);
    let fallback_sectors = if tag.card_type.contains("Mini") { 5 } else { 16 };
    let expected_sectors = tag
        .sectors_total
        .max(blocks_sectors)
        .max(sak_sectors)
        .max(fallback_sectors);

    let mut user_blocks_total = 0usize;
    let mut user_blocks_full = 0usize;
    let mut any_user_known = false;
    let mut has_payload = false;

    // Sector 0 (and sector 16 on 4K) holds UID/MAD directory pointers rather than user payload.
    for sec in 1..expected_sectors {
        if expected_sectors > 16 && sec == 16 {
            continue;
        }
        let (first, count) = cz_cap::nfc_deep::mfc_sector_range(sec);
        let data_end = first + count - 1;
        let mut sec_full = true;
        let mut sec_bytes = Vec::with_capacity((count - 1) * 16);
        for blk_idx in first..data_end {
            user_blocks_total += 1;
            match tag.mfc_blocks.get(blk_idx) {
                Some(blk) if blk.is_fully_known() => {
                    user_blocks_full += 1;
                    any_user_known = true;
                    sec_bytes.extend_from_slice(&blk.data);
                }
                Some(blk) if blk.is_any_known() => {
                    sec_full = false;
                    any_user_known = true;
                    for i in 0..16 {
                        if (blk.known_mask & (1u16 << i)) != 0 && blk.data[i] != 0 {
                            has_payload = true;
                        }
                    }
                }
                _ => {
                    sec_full = false;
                }
            }
        }
        if !sec_bytes.is_empty() && !is_blank_tlv_or_zeros(&sec_bytes) {
            has_payload = true;
        }
        let _ = sec_full;
    }

    if !any_user_known {
        if tag.mfc_blocks.len() <= 4 && tag.sectors_total <= 1 {
            return UserMemory::HeaderOnly;
        }
        return UserMemory::PartialUnread;
    }

    let full_coverage = user_blocks_total > 0
        && user_blocks_full == user_blocks_total
        && (tag.sectors_total == 0 || tag.sectors_read >= expected_sectors);
    if full_coverage {
        if has_payload {
            UserMemory::Payload
        } else {
            UserMemory::ConfirmedBlank
        }
    } else if has_payload {
        UserMemory::PartialPayload
    } else {
        UserMemory::PartialUnread
    }
}

fn is_mifare_classic(tag: &NfcTag) -> bool {
    !tag.mfc_blocks.is_empty()
        || tag.sectors_total > 0
        || (tag.ats.is_none()
            && matches!(tag.sak, Some(0x08 | 0x09 | 0x18 | 0x28 | 0x38 | 0x88)))
}

fn is_type2_tag(tag: &NfcTag) -> bool {
    !tag.pages.is_empty() || (tag.ats.is_none() && tag.sak == Some(0x00))
}

pub fn plain_record_summary(tag: &NfcTag, record_idx: usize) -> String {
    if !tag.ndef.is_empty() {
        let rec = &tag.ndef[record_idx % tag.ndef.len()];
        if rec.kind == "URI" {
            let short = rec
                .summary
                .strip_prefix("https://www.")
                .or_else(|| rec.summary.strip_prefix("http://www."))
                .or_else(|| rec.summary.strip_prefix("https://"))
                .or_else(|| rec.summary.strip_prefix("http://"))
                .unwrap_or(&rec.summary);
            return format!("URL: {short}");
        }
        return format!("{}: {}", rec.kind, rec.summary);
    }
    match tag.protocol {
        NfcProtocol::NfcA => {
            if is_mifare_classic(tag) {
                match classify_mfc_memory(tag) {
                    UserMemory::LockedAll => "Locked (custom keys)".into(),
                    UserMemory::HeaderOnly => "UID only (0 sectors read)".into(),
                    UserMemory::PartialUnread => "Partial / locked (no NDEF)".into(),
                    UserMemory::PartialPayload => "Partial sector data (no NDEF)".into(),
                    UserMemory::Payload => "Sector data (no NDEF)".into(),
                    UserMemory::ConfirmedBlank => "No data".into(),
                }
            } else if is_type2_tag(tag) {
                match classify_type2_memory(tag) {
                    UserMemory::HeaderOnly => "Header only (no user pages)".into(),
                    UserMemory::LockedAll | UserMemory::PartialUnread => {
                        "Partial / locked (no NDEF)".into()
                    }
                    UserMemory::PartialPayload => "Partial page data (no NDEF)".into(),
                    UserMemory::Payload => "Page data (no NDEF)".into(),
                    UserMemory::ConfirmedBlank => "No data".into(),
                }
            } else if tag
                .security
                .as_deref()
                .is_some_and(|s| s.starts_with("Type 4"))
                && tag.ndef_raw.is_empty()
            {
                "No data".into()
            } else if tag.ats.is_some() {
                "No NDEF data".into()
            } else {
                "UID only (unread)".into()
            }
        }
        NfcProtocol::NfcF => "Transit / FeliCa ID card".into(),
        NfcProtocol::NfcB => {
            if tag
                .security
                .as_deref()
                .is_some_and(|s| s.starts_with("Type 4"))
                && tag.ndef_raw.is_empty()
            {
                "No data".into()
            } else {
                "ISO-B smart card ID".into()
            }
        }
        NfcProtocol::NfcV => "ISO-15693 inventory tag".into(),
    }
}

fn content_tone(tag: &NfcTag) -> Tone {
    if !tag.ndef.is_empty() {
        return Tone::Ok;
    }
    if tag.protocol == NfcProtocol::NfcA {
        let mem = if is_mifare_classic(tag) {
            Some(classify_mfc_memory(tag))
        } else if is_type2_tag(tag) {
            Some(classify_type2_memory(tag))
        } else {
            None
        };
        if let Some(m) = mem {
            return match m {
                UserMemory::ConfirmedBlank => Tone::Dim,
                UserMemory::Payload => Tone::Fg,
                UserMemory::HeaderOnly
                | UserMemory::LockedAll
                | UserMemory::PartialUnread
                | UserMemory::PartialPayload => Tone::Warn,
            };
        }
    }
    Tone::Dim
}

pub fn plain_content_summary(tag: &NfcTag) -> String {
    plain_record_summary(tag, 0)
}

pub fn tag_qr_payload(tag: &NfcTag, record_idx: usize) -> (String, String, Vec<u8>, String) {
    if !tag.ndef.is_empty() {
        let idx = record_idx % tag.ndef.len();
        let rec = &tag.ndef[idx];
        let payload = rec.qr_payload.as_deref().unwrap_or(&rec.summary);
        let heading = if tag.ndef.len() > 1 {
            format!("NDEF {} ({}/{})", rec.kind, idx + 1, tag.ndef.len())
        } else {
            format!("NDEF {} QR", rec.kind)
        };
        return (
            heading,
            rec.kind.clone(),
            payload.as_bytes().to_vec(),
            rec.summary.clone(),
        );
    }
    let compact = format!("NFC {} UID:{}", tag.card_type, plain_uid(tag));
    (
        "Tag UID QR".into(),
        tag.protocol.label().into(),
        compact.clone().into_bytes(),
        compact,
    )
}

/// What the QR code of a record shows, for the Hub. Without a record it is the UID.
pub fn tag_hub_target(tag: &NfcTag, record_idx: usize) -> Target {
    if tag.ndef.is_empty() {
        return Target::new(Kind::Serial, tag.uid_compact(), APP, &tag.card_type);
    }
    let rec = &tag.ndef[record_idx % tag.ndef.len()];
    let kind = if rec.kind == "URI" { Kind::Uri } else { Kind::Text };
    let value = rec.qr_payload.as_deref().unwrap_or(&rec.summary);
    Target::new(kind, value, APP, format!("NDEF {}", rec.kind))
}

pub fn plain_card_title(tag: &NfcTag) -> String {
    if tag.card_type.contains("Tag") || tag.card_type.contains("FeliCa") {
        tag.card_type.clone()
    } else {
        format!("{} Tag", tag.card_type)
    }
}

/// What the inspect window shows for a row of the raw view that does not have it all.
enum Whole<'a> {
    Block(usize, &'a [u8; 16], u16),
    Bytes(&'a [u8]),
    /// The memory from this page.
    Memory(usize),
    /// The message, after the text of this record.
    Ndef,
}

fn tag_security(tag: &NfcTag) -> String {
    tag.security.clone().unwrap_or_else(|| {
        if tag.pages.is_empty() {
            "UID / Header".into()
        } else {
            format!("{}/{} pages", tag.pages_read(), tag.pages_total)
        }
    })
}

/// Only for a dump with holes.
fn data_row(tag: &NfcTag) -> Option<Kv> {
    let text = memory_text(tag).filter(|_| padded(tag))?;
    Some(Kv::new("Data", text).tone(Tone::Warn))
}

pub struct Model {
    pub popup: Option<InspectPopup>,
    pub stack: ViewStack<View>,
    pub demo: bool,
    pub passive: bool,
    pub preflight: PreflightCheck,
    pub polling: bool,
    pub reading: Option<ReadProgress>,
    pub emulating: bool,
    pub bridging: bool,
    pub bridge_pty: String,
    pub bridge_state: BridgeState,
    pub reader_field: bool,
    pub activations: u32,
    pub card_reads: u32,
    pub card_writes: u32,
    pub read_tags: Vec<NfcTag>,
    pub vault_tags: Vec<NfcTag>,
    pub selected_tag: Option<NfcTag>,
    pub record_idx: usize,
    pub qr_frame_idx: usize,
    pub emul_target: Option<NfcTag>,
    /// Shows the NDEF message of a MIFARE Classic card as a Type 4 tag.
    pub emul_type4: bool,
    pub keyring: LoadedKeyring,
    pub pending_input: Option<InputField>,
    pub diff_target: Option<NfcTag>,
    pub diff_report: Option<MfcDiffReport>,
    pub writing: bool,
    pub write_draft: MfcWriteDraft,
    pub write_job: Option<MfcWriteJob>,
    pub write_exec: MfcWriteExecState,
    pub loot: Option<LootDir>,
    pub toast: String,
    pub logs: VecDeque<String>,
    pub home_nav: ListNav,
    pub read_nav: ListNav,
    pub saved_nav: ListNav,
    pub summary_nav: ListNav,
    pub emul_nav: ListNav,
    pub bridge_nav: ListNav,
    pub raw_nav: ListNav,
    pub sector_nav: ListNav,
    pub keyring_nav: ListNav,
    pub diff_pick_nav: ListNav,
    pub diff_nav: ListNav,
    pub write_nav: ListNav,
    pub write_confirm_nav: ListNav,
    pub help_nav: ListNav,
    pub pre_nav: ListNav,
}

impl Model {
    pub fn new(demo: bool, preflight: PreflightCheck, loot: Option<LootDir>) -> Self {
        let mut home_nav = ListNav::table();
        home_nav.set_len(7);
        let mut read_nav = ListNav::detail();
        read_nav.set_len(3);
        let mut pre_nav = ListNav::detail();
        pre_nav.set_len(3);
        let mut help_nav = ListNav::detail();
        help_nav.set_len(6);
        let mut bridge_nav = ListNav::detail();
        bridge_nav.set_len(7);
        let root = if preflight.ready {
            View::Home
        } else {
            View::Preflight
        };
        Self {
            popup: None,
            stack: ViewStack::new(root),
            demo,
            passive: false,
            preflight,
            polling: false,
            reading: None,
            emulating: false,
            bridging: false,
            bridge_pty: cz_cap::pn532::DEFAULT_PTY_PATH.into(),
            bridge_state: BridgeState::default(),
            reader_field: false,
            activations: 0,
            card_reads: 0,
            card_writes: 0,
            read_tags: Vec::new(),
            vault_tags: Vec::new(),
            selected_tag: None,
            record_idx: 0,
            qr_frame_idx: 0,
            emul_target: None,
            emul_type4: false,
            keyring: LoadedKeyring::default(),
            pending_input: None,
            diff_target: None,
            diff_report: None,
            writing: false,
            write_draft: MfcWriteDraft::default(),
            write_job: None,
            write_exec: MfcWriteExecState::Confirm,
            loot,
            toast: String::new(),
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            home_nav,
            read_nav,
            saved_nav: ListNav::table(),
            summary_nav: ListNav::detail(),
            emul_nav: ListNav::detail(),
            bridge_nav,
            raw_nav: ListNav::detail(),
            sector_nav: ListNav::detail(),
            keyring_nav: ListNav::table(),
            diff_pick_nav: ListNav::table(),
            diff_nav: ListNav::detail(),
            write_nav: ListNav::detail(),
            write_confirm_nav: ListNav::detail(),
            help_nav,
            pre_nav,
        }
    }

    pub fn view(&self) -> View {
        self.stack.current()
    }

    pub fn vault_locked(&self) -> bool {
        self.loot
            .as_ref()
            .is_some_and(|l| l.mode == StorageMode::TmpfsFallback)
    }

    fn storage_chip(&self) -> Chip {
        match self.loot.as_ref().map(|l| l.mode) {
            Some(StorageMode::Vault) => Chip::new(StorageMode::Vault.label(), Tone::Ok),
            Some(mode) => Chip::new(mode.label(), Tone::Dim),
            None => Chip::new("NO SAVE", Tone::Warn),
        }
    }

    fn storage_row(&self) -> Kv {
        match self.loot.as_ref().map(|l| l.mode) {
            Some(StorageMode::Vault) => {
                Kv::new("Storage", StorageMode::Vault.describe()).tone(Tone::Ok)
            }
            Some(mode) => Kv::new("Storage", mode.describe()).tone(Tone::Dim),
            None => Kv::new("Storage", "Not available").tone(Tone::Warn),
        }
    }

    pub fn push_log(&mut self, line: impl Into<String>) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(line.into());
    }

    pub fn set_preflight(&mut self, check: PreflightCheck) {
        self.preflight = check;
        if self.preflight.ready && self.stack.root() == View::Preflight {
            self.stack.replace_in_place(View::Preflight, View::Home);
        } else if !self.preflight.ready && !self.demo && self.stack.current() != View::Help {
            self.stack.reset(View::Preflight);
        }
    }

    /// Passive can come on at any time. A field or an emulation that runs then has to stop.
    pub fn set_passive(&mut self, on: bool) -> Vec<Effect> {
        self.passive = on;
        if !on || !(self.polling || self.emulating || self.bridging || self.writing) {
            return Vec::new();
        }
        self.toast = "Stopped: Passive ON".into();
        let mut eff = Vec::new();
        if std::mem::take(&mut self.polling) {
            self.reading = None;
            eff.push(Effect::StopPoll);
        }
        if std::mem::take(&mut self.emulating) {
            self.reader_field = false;
            eff.push(Effect::StopEmulate);
        }
        if std::mem::take(&mut self.bridging) {
            self.bridge_state.rf_state = BridgeRfState::Stopped;
            self.bridge_state.client_connected = false;
            self.bridge_state.active_target = None;
            eff.push(Effect::StopBridge);
        }
        if std::mem::take(&mut self.writing) {
            self.write_exec = MfcWriteExecState::Done(Err(MfcWriteError::PassiveBlocked));
            let (_, rows) = build_write_confirm_rows(self.write_job.as_ref(), &self.write_exec);
            self.write_confirm_nav.set_len(rows.len());
            eff.push(Effect::StopWrite);
        }
        eff
    }

    /// True, with a notice, when Passive forbids the RF field.
    fn blocked(&mut self) -> bool {
        if self.passive {
            self.toast = "Blocked: Passive ON".into();
        }
        self.passive
    }

    fn start_read(&mut self) -> Vec<Effect> {
        if self.blocked() {
            return Vec::new();
        }
        self.polling = true;
        self.reading = None;
        if self.stack.current() == View::TagSummary {
            self.stack
                .replace_in_place(View::TagSummary, View::ReadWait);
        } else if self.stack.current() != View::ReadWait {
            self.stack.push(View::ReadWait);
        }
        vec![Effect::StartPoll]
    }

    pub fn set_reading(&mut self, progress: Option<ReadProgress>) {
        if self.polling {
            self.reading = progress;
        } else {
            self.reading = None;
        }
    }

    pub fn note_card_lost(&mut self) {
        self.reading = None;
        if self.polling && self.stack.current() == View::ReadWait {
            self.toast = "Card moved, hold still".into();
        }
    }

    pub fn record_tag(&mut self, tag: NfcTag) {
        self.reading = None;
        let uid = plain_uid(&tag);
        self.push_log(format!("{} {uid}", tag.card_type));
        if let Some(pos) = self
            .read_tags
            .iter()
            .position(|t| t.protocol == tag.protocol && t.uid == tag.uid)
        {
            self.read_tags[pos] = tag.clone();
        } else {
            self.read_tags.insert(0, tag.clone());
            if self.read_tags.len() > 32 {
                self.read_tags.pop();
            }
        }
        if self.stack.contains(View::ReadWait) {
            self.polling = false;
            self.select_tag(tag);
            self.stack
                .replace_in_place(View::ReadWait, View::TagSummary);
        }
    }

    fn select_tag(&mut self, tag: NfcTag) {
        let extra = data_row(&tag).iter().len() + usize::from(MfcSize::detect(&tag).is_some());
        self.summary_nav.set_len(6 + extra);
        self.summary_nav.select(0);
        self.selected_tag = Some(tag);
        self.record_idx = 0;
    }

    pub fn set_vault_tags(&mut self, tags: Vec<NfcTag>) {
        self.vault_tags = tags;
        self.saved_nav.set_len(self.vault_tags.len());
    }

    pub fn set_keyring(&mut self, keyring: LoadedKeyring) {
        let len = keyring.managed_keys.len() + keyring.dict_keys.len();
        self.keyring = keyring;
        self.keyring_nav.set_len(len);
    }

    pub fn on_input_cancelled(&mut self) {
        self.pending_input = None;
    }

    pub fn pending_input_accepts_recent(&self) -> bool {
        self.pending_input
            .is_some_and(InputField::accepts_recent_targets)
    }

    pub fn on_input_accepted(&mut self, raw: String) -> Vec<Effect> {
        let Some(field) = self.pending_input.take() else {
            return Vec::new();
        };
        match field {
            InputField::AddUserKey => match parse_user_key_input(&raw) {
                Ok(key) if is_builtin_public_key(&key) => {
                    self.toast = "Already in public keys".into();
                    Vec::new()
                }
                Ok(key) if self.keyring.all_user_keys().contains(&key) => {
                    self.toast = "Key already in keyring".into();
                    Vec::new()
                }
                Ok(_) if self.keyring.managed_keys.len() >= MAX_USER_KEYS => {
                    self.toast = "Keyring full (64 max)".into();
                    Vec::new()
                }
                Ok(key) => vec![Effect::AddUserKey(key)],
                Err(msg) => {
                    self.toast = msg.into();
                    Vec::new()
                }
            },
            InputField::NdefUrl => {
                let trimmed = raw.trim();
                match cz_cap::mfc_codec::encode_ndef_uri(trimmed) {
                    Ok(_) => {
                        self.write_draft.url = trimmed.to_string();
                        self.sync_write_nav();
                    }
                    Err(msg) => self.toast = msg,
                }
                Vec::new()
            }
            InputField::NdefText => {
                match cz_cap::mfc_codec::encode_ndef_text("en", &raw) {
                    Ok(_) => {
                        self.write_draft.text = raw;
                        self.sync_write_nav();
                    }
                    Err(msg) => self.toast = msg,
                }
                Vec::new()
            }
            InputField::WifiSsid => {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.len() > 32 {
                    self.toast = "SSID must be 1..32 bytes".into();
                } else {
                    self.write_draft.wifi_ssid = trimmed.to_string();
                    self.sync_write_nav();
                }
                Vec::new()
            }
            InputField::WifiPass => {
                if raw.len() > 64 {
                    self.toast = "Wi-Fi key max 64 bytes".into();
                } else {
                    self.write_draft.wifi_pass = raw;
                    self.sync_write_nav();
                }
                Vec::new()
            }
            InputField::WriteBlockNum => {
                let max_blks = MfcWriteDraft::max_blocks_for(self.active_m1_tag());
                match raw.trim().parse::<usize>() {
                    Ok(blk) => match self.write_draft.set_block_checked(blk, max_blks) {
                        Ok(()) => self.sync_write_nav(),
                        Err(msg) => self.toast = msg,
                    },
                    Err(_) => self.toast = "Enter block number".into(),
                }
                Vec::new()
            }
            InputField::WriteRawHex => {
                match parse_16_byte_hex_input(&raw) {
                    Ok(bytes) => {
                        self.write_draft.raw_hex = bytes;
                        self.sync_write_nav();
                    }
                    Err(msg) => self.toast = msg.into(),
                }
                Vec::new()
            }
            InputField::WriteValueI32 => {
                match raw.trim().parse::<i32>() {
                    Ok(val) => {
                        self.write_draft.value_i32 = val;
                        self.sync_write_nav();
                    }
                    Err(_) => self.toast = "Enter signed 32-bit integer".into(),
                }
                Vec::new()
            }
            InputField::WriteValueAddr => {
                let s = raw.trim();
                let parsed = if let Some(hex) =
                    s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))
                {
                    u8::from_str_radix(hex, 16)
                } else {
                    s.parse::<u8>()
                };
                match parsed {
                    Ok(addr) => {
                        self.write_draft.value_addr = addr;
                        self.sync_write_nav();
                    }
                    Err(_) => self.toast = "Addr must be 0..255 (or 0xNN)".into(),
                }
                Vec::new()
            }
        }
    }

    fn toggle_help(&mut self) {
        if self.stack.current() != View::Help {
            self.help_nav.select(0);
        }
        self.stack.toggle(View::Help);
    }

    /// The rows, and the numbers of those that stand for more than their text.
    fn raw_rows(&self) -> (Vec<Kv>, Vec<(usize, Whole<'_>)>) {
        let mut items = Vec::new();
        let mut whole = Vec::new();
        if let Some(t) = &self.selected_tag {
            items.push(Kv::new("Protocol", t.protocol.label()));
            items.push(Kv::new(
                "ATQA",
                t.atqa
                    .map(|a| format_hex_spaced(&a))
                    .unwrap_or_else(|| "-".into()),
            ));
            items.push(Kv::new(
                "SAK",
                t.sak
                    .map(|s| format!("0x{s:02X}"))
                    .unwrap_or_else(|| "-".into()),
            ));
            if let Some(sec) = &t.security {
                items.push(Kv::new("Security", sec.clone()).tone(Tone::Accent));
            }
            if !t.mfc_blocks.is_empty() {
                items.push(Kv::new(
                    "Sectors",
                    format!("{}/{} readable ({} blks)", t.sectors_read, t.sectors_total, t.mfc_blocks.len()),
                ));
            } else {
                items.push(Kv::new(
                    "Pages",
                    format!("{} read / {} total", t.pages_read(), t.pages_total),
                ));
            }
            items.push(Kv::new("UID Hex", t.uid_hex()));
            if let Some(ats) = &t.ats {
                items.push(Kv::new("ATS", format_hex_spaced(ats)));
            }
            if let Some(cnt) = t.counter {
                items.push(Kv::new("Counter", cnt.to_string()));
            }
            if let Some(sig) = &t.signature {
                whole.push((items.len(), Whole::Bytes(sig)));
                items.push(Kv::new("Sig 0..15", format_hex_spaced(&sig[..sig.len().min(16)])));
                if sig.len() > 16 {
                    whole.push((items.len(), Whole::Bytes(sig)));
                    items.push(Kv::new("Sig 16..31", format_hex_spaced(&sig[16..])));
                }
            }
            for (ridx, rec) in t.ndef.iter().enumerate() {
                whole.push((items.len(), Whole::Ndef));
                items.push(
                    Kv::new(format!("NDEF {ridx:02}"), format!("{}: {}", rec.kind, rec.summary))
                        .tone(Tone::Ok),
                );
            }
            for (idx, page) in t.pages.iter().enumerate() {
                whole.push((items.len(), Whole::Memory(idx)));
                items.push(Kv::new(format!("Page {idx:03}"), format_hex_spaced(page)));
            }
            for (idx, blk) in t.mfc_blocks.iter().enumerate() {
                whole.push((items.len(), Whole::Block(idx, &blk.data, blk.known_mask)));
                items.push(Kv::new(format!("Blk {idx:03}"), blk.format_hex()));
            }
            if t.pages.is_empty() && t.mfc_blocks.is_empty() && !t.ndef_raw.is_empty() {
                for (ci, chunk) in t.ndef_raw.chunks(8).enumerate() {
                    whole.push((items.len(), Whole::Bytes(&t.ndef_raw)));
                    items.push(Kv::new(
                        format!("NDEF+{:03X}", ci * 8),
                        format_hex_spaced(chunk),
                    ));
                }
            }
        }
        for (i, line) in self.logs.iter().rev().take(6).enumerate() {
            items.push(Kv::new(format!("Log {i}"), line.clone()).tone(Tone::Dim));
        }
        (items, whole)
    }

    fn inspect_raw(&self) -> Option<InspectPopup> {
        let (items, whole) = self.raw_rows();
        let at = self.raw_nav.sel;
        let (Some((_, whole)), Some(tag)) =
            (whole.into_iter().find(|(i, _)| *i == at), &self.selected_tag)
        else {
            return InspectPopup::row(&self.raw_nav, &items);
        };
        let kv = &items[at];
        Some(match whole {
            Whole::Block(idx, data, mask) => {
                let known: [bool; 16] = std::array::from_fn(|i| mask >> i & 1 == 1);
                let popup = InspectPopup::bytes_masked(kv.key.as_str(), data, &known);
                if let Some(note) = tag
                    .mfc_blocks
                    .get(idx)
                    .and_then(|blk| raw_block_annotation(tag, idx, blk))
                {
                    popup.and_text(&note)
                } else {
                    popup
                }
            }
            Whole::Bytes(all) => {
                let name = if kv.key.starts_with("Sig") { "Signature" } else { "NDEF Message" };
                InspectPopup::bytes(format!("{name} ({} bytes)", all.len()), all)
            }
            Whole::Memory(page) => {
                let known: Vec<bool> = (0..tag.pages.len() * 4)
                    .map(|i| !tag.pages_missing.contains(&(i / 4)))
                    .collect();
                let title = format!("Page {page:03} at {:03X}", page * 4);
                let mut popup = InspectPopup::bytes_masked(title, tag.pages.as_flattened(), &known);
                popup.scroll_to(page / 2);
                popup
            }
            Whole::Ndef => InspectPopup::text(kv.key.as_str(), &format!("{}\n\n", kv.value))
                .and_bytes(&tag.ndef_raw, &[]),
        })
    }

    /// Only the two rows that can be longer than the panel. Enter shows the QR code on the others.
    fn inspect_summary(&self) -> Option<InspectPopup> {
        let tag = self.selected_tag.as_ref()?;
        match self.summary_nav.sel {
            2 => {
                let text = match tag.ndef.get(self.record_idx % tag.ndef.len().max(1)) {
                    Some(rec) => format!("{}: {}\n\n", rec.kind, rec.summary),
                    None => plain_content_summary(tag),
                };
                Some(InspectPopup::text("Content", &text).and_bytes(&tag.ndef_raw, &[]))
            }
            3 => {
                if MfcSize::detect(tag).is_some() {
                    Some(inspect_mfc_security_or_hygiene_popup("Security", tag))
                } else {
                    Some(InspectPopup::text("Security", &tag_security(tag)))
                }
            }
            _ => None,
        }
    }

    fn open_mfc_sectors(&mut self, tag: NfcTag) {
        if MfcSize::detect(&tag).is_none() {
            self.toast = "MIFARE Classic only".into();
            return;
        }
        let rows = build_mfc_sector_rows(&tag);
        self.sector_nav.set_len(rows.len());
        self.sector_nav.select(0);
        self.selected_tag = Some(tag);
        if self.stack.current() != View::MfcSectors {
            self.stack.push(View::MfcSectors);
        }
    }

    fn open_keyring(&mut self) -> Vec<Effect> {
        let len = self.keyring.managed_keys.len() + self.keyring.dict_keys.len();
        self.keyring_nav.set_len(len);
        self.keyring_nav.select(0);
        if self.stack.current() != View::Keyring {
            self.stack.push(View::Keyring);
        }
        vec![Effect::ReloadKeyring]
    }

    fn default_mfc_target(&self) -> Option<NfcTag> {
        self.selected_tag
            .as_ref()
            .filter(|t| MfcSize::detect(t).is_some() && !t.mfc_blocks.is_empty())
            .cloned()
            .or_else(|| {
                self.read_tags
                    .iter()
                    .find(|t| MfcSize::detect(t).is_some() && !t.mfc_blocks.is_empty())
                    .cloned()
            })
            .or_else(|| {
                self.vault_tags
                    .iter()
                    .find(|t| MfcSize::detect(t).is_some() && !t.mfc_blocks.is_empty())
                    .cloned()
            })
    }

    pub fn diff_candidates(&self) -> Vec<NfcTag> {
        let mut out = Vec::new();
        let target_src = self
            .diff_target
            .as_ref()
            .and_then(|t| t.source_file.as_deref());
        let total_mfc_saved = self
            .vault_tags
            .iter()
            .filter(|t| MfcSize::detect(t).is_some() && !t.mfc_blocks.is_empty())
            .count();

        for t in &self.vault_tags {
            if MfcSize::detect(t).is_none() || t.mfc_blocks.is_empty() {
                continue;
            }
            if total_mfc_saved > 1
                && target_src.is_some()
                && t.source_file.as_deref() == target_src
            {
                continue;
            }
            out.push(t.clone());
        }
        for t in &self.read_tags {
            if MfcSize::detect(t).is_some()
                && !t.mfc_blocks.is_empty()
                && target_src.is_some()
            {
                out.push(t.clone());
            }
        }
        out
    }

    fn open_diff_picker(&mut self, target: Option<NfcTag>) -> Vec<Effect> {
        let Some(tgt) = target.or_else(|| self.default_mfc_target()) else {
            self.toast = "Read or save an M1 dump first".into();
            return Vec::new();
        };
        if MfcSize::detect(&tgt).is_none() || tgt.mfc_blocks.is_empty() {
            self.toast = "Need captured M1 blocks".into();
            return Vec::new();
        }
        self.diff_target = Some(tgt);
        let cands = self.diff_candidates();
        self.diff_pick_nav.set_len(cands.len());
        self.diff_pick_nav.select(0);
        if self.stack.current() != View::MfcDiffPick {
            self.stack.push(View::MfcDiffPick);
        }
        vec![Effect::ReloadVault]
    }

    fn run_selected_diff(&mut self) {
        let cands = self.diff_candidates();
        let (Some(base), Some(target)) = (
            cands.get(self.diff_pick_nav.sel),
            self.diff_target.as_ref(),
        ) else {
            self.toast = "Save an M1 dump to compare".into();
            return;
        };
        if let Err(e) = diff_mfc_dumps(base, target).map(|rep| {
            let rows_len = rep.diffs.len().max(1) + usize::from(rep.skipped_locked_sectors > 0);
            self.diff_nav.set_len(rows_len);
            self.diff_nav.select(0);
            self.diff_report = Some(rep);
            self.stack.push(View::MfcDiff);
        }) {
            self.toast = e.to_string();
        }
    }

    fn active_m1_tag(&self) -> Option<&NfcTag> {
        self.selected_tag
            .as_ref()
            .filter(|t| MfcSize::detect(t).is_some())
    }

    fn loaded_ndef_tag(&self) -> Option<&NfcTag> {
        self.selected_tag
            .as_ref()
            .filter(|t| tag_to_ndef(t).is_ok())
            .or_else(|| self.read_tags.iter().find(|t| tag_to_ndef(t).is_ok()))
            .or_else(|| self.vault_tags.iter().find(|t| tag_to_ndef(t).is_ok()))
    }

    fn sync_write_nav(&mut self) {
        let len = self
            .write_draft
            .form_rows(self.active_m1_tag(), self.loaded_ndef_tag())
            .len();
        self.write_nav.set_len(len);
    }

    fn open_mfc_write(&mut self) -> Vec<Effect> {
        if self.blocked() {
            return Vec::new();
        }
        self.sync_write_nav();
        self.write_nav.select(0);
        if self.stack.current() != View::MfcWrite {
            self.stack.push(View::MfcWrite);
        }
        Vec::new()
    }

    fn write_row_input_field(&self, row: usize) -> Option<InputField> {
        match self.write_draft.mode {
            MfcWriteMode::FormatNdef => match (self.write_draft.ndef_kind, row) {
                (NdefComposeKind::Url, 2) => Some(InputField::NdefUrl),
                (NdefComposeKind::Text, 2) => Some(InputField::NdefText),
                (NdefComposeKind::Wifi, 2) => Some(InputField::WifiSsid),
                (NdefComposeKind::Wifi, 3) => Some(InputField::WifiPass),
                _ => None,
            },
            MfcWriteMode::WriteDataBlock => match (self.write_draft.block_kind, row) {
                (_, 1) => Some(InputField::WriteBlockNum),
                (BlockDataKind::RawHex, 3) => Some(InputField::WriteRawHex),
                (BlockDataKind::ValueBlock, 3) => Some(InputField::WriteValueI32),
                (BlockDataKind::ValueBlock, 4) => Some(InputField::WriteValueAddr),
                _ => None,
            },
        }
    }

    fn default_write_input_field(&self) -> Option<InputField> {
        self.write_row_input_field(self.write_nav.sel).or(match self.write_draft.mode {
            MfcWriteMode::FormatNdef => match self.write_draft.ndef_kind {
                NdefComposeKind::Url => Some(InputField::NdefUrl),
                NdefComposeKind::Text => Some(InputField::NdefText),
                NdefComposeKind::Wifi => Some(InputField::WifiSsid),
                NdefComposeKind::Loaded => None,
            },
            MfcWriteMode::WriteDataBlock => match self.write_draft.block_kind {
                BlockDataKind::RawHex => Some(InputField::WriteRawHex),
                BlockDataKind::ValueBlock => Some(InputField::WriteValueI32),
            },
        })
    }

    fn open_write_field_editor(&mut self, field: InputField) -> Vec<Effect> {
        self.pending_input = Some(field);
        let (title, prompt, initial) = match field {
            InputField::AddUserKey => (
                "Add Known M1 Key (12 hex)".into(),
                "Key Hex>".into(),
                String::new(),
            ),
            InputField::NdefUrl => (
                "NDEF URL Payload".into(),
                "URL>".into(),
                self.write_draft.url.clone(),
            ),
            InputField::NdefText => (
                "NDEF Plain Text".into(),
                "Text>".into(),
                self.write_draft.text.clone(),
            ),
            InputField::WifiSsid => (
                "Wi-Fi SSID (1..32 chars)".into(),
                "SSID>".into(),
                self.write_draft.wifi_ssid.clone(),
            ),
            InputField::WifiPass => (
                "Wi-Fi Key (blank = Open)".into(),
                "Key>".into(),
                self.write_draft.wifi_pass.clone(),
            ),
            InputField::WriteBlockNum => (
                "Safe M1 Data Block (no Blk 0/trailer)".into(),
                "Block>".into(),
                self.write_draft.block.to_string(),
            ),
            InputField::WriteRawHex => (
                "Block Data (32 hex digits)".into(),
                "Hex16B>".into(),
                format_16_byte_hex_compact(&self.write_draft.raw_hex),
            ),
            InputField::WriteValueI32 => (
                "MIFARE Value Block (i32)".into(),
                "Value>".into(),
                self.write_draft.value_i32.to_string(),
            ),
            InputField::WriteValueAddr => (
                "Value Block Backup Addr (0..255)".into(),
                "Addr>".into(),
                self.write_draft.value_addr.to_string(),
            ),
        };
        vec![Effect::OpenInput {
            title,
            prompt,
            initial,
        }]
    }

    fn stage_write_confirm(&mut self) -> Vec<Effect> {
        if self.blocked() {
            return Vec::new();
        }
        match self
            .write_draft
            .build_job(self.active_m1_tag(), self.loaded_ndef_tag())
        {
            Ok(job) => {
                self.writing = false;
                self.write_exec = MfcWriteExecState::Confirm;
                let (_, rows) = build_write_confirm_rows(Some(&job), &self.write_exec);
                self.write_confirm_nav.set_len(rows.len());
                self.write_confirm_nav.select(0);
                self.write_job = Some(job);
                self.stack.push(View::MfcWriteConfirm);
            }
            Err(msg) => {
                self.toast = msg;
            }
        }
        Vec::new()
    }

    fn handle_write_form_key(&mut self, key: DeckKey) -> Vec<Effect> {
        let rows = self
            .write_draft
            .form_rows(self.active_m1_tag(), self.loaded_ndef_tag());
        let target_row_idx = rows.len().saturating_sub(2);
        let sel = self.write_nav.sel;
        let max_blks = MfcWriteDraft::max_blocks_for(self.active_m1_tag());

        match key {
            DeckKey::Soft(1) => {
                self.write_draft.mode = self.write_draft.mode.toggle();
                self.sync_write_nav();
                Vec::new()
            }
            DeckKey::Soft(2) => {
                if let Some(field) = self.default_write_input_field() {
                    self.open_write_field_editor(field)
                } else {
                    Vec::new()
                }
            }
            DeckKey::Search => {
                if let Some(field) = self
                    .default_write_input_field()
                    .filter(|f| f.accepts_recent_targets())
                {
                    let mut eff = self.open_write_field_editor(field);
                    if let [Effect::OpenInput {
                        prompt, initial, ..
                    }] = &mut eff[..]
                    {
                        return vec![Effect::FocusInlineInput {
                            prompt: std::mem::take(prompt),
                            initial: std::mem::take(initial),
                        }];
                    }
                    eff
                } else {
                    Vec::new()
                }
            }
            DeckKey::Soft(3) => self.open_keyring(),
            DeckKey::Soft(4) => self.stage_write_confirm(),
            DeckKey::Left | DeckKey::Right => {
                let fwd = key == DeckKey::Right;
                if sel == 0 {
                    self.write_draft.mode = self.write_draft.mode.toggle();
                    self.sync_write_nav();
                } else if sel == target_row_idx && self.active_m1_tag().is_some() {
                    self.write_draft.lock_uid = !self.write_draft.lock_uid;
                } else {
                    match self.write_draft.mode {
                        MfcWriteMode::FormatNdef if sel == 1 => {
                            self.write_draft.ndef_kind = self.write_draft.ndef_kind.step(fwd);
                            self.sync_write_nav();
                        }
                        MfcWriteMode::WriteDataBlock if sel == 1 => {
                            self.write_draft.step_safe_block(fwd, max_blks);
                        }
                        MfcWriteMode::WriteDataBlock if sel == 2 => {
                            self.write_draft.block_kind = self.write_draft.block_kind.toggle();
                            self.sync_write_nav();
                        }
                        MfcWriteMode::WriteDataBlock
                            if self.write_draft.block_kind == BlockDataKind::ValueBlock
                                && sel == 3 =>
                        {
                            self.write_draft.value_i32 = if fwd {
                                self.write_draft.value_i32.saturating_add(1)
                            } else {
                                self.write_draft.value_i32.saturating_sub(1)
                            };
                        }
                        MfcWriteMode::WriteDataBlock
                            if self.write_draft.block_kind == BlockDataKind::ValueBlock
                                && sel == 4 =>
                        {
                            self.write_draft.value_addr = if fwd {
                                self.write_draft.value_addr.wrapping_add(1)
                            } else {
                                self.write_draft.value_addr.wrapping_sub(1)
                            };
                        }
                        _ => {}
                    }
                }
                Vec::new()
            }
            DeckKey::Enter => {
                if let Some(field) = self.write_row_input_field(sel) {
                    return self.open_write_field_editor(field);
                }
                if sel == 0 {
                    self.write_draft.mode = self.write_draft.mode.toggle();
                    self.sync_write_nav();
                } else if sel == 1 && self.write_draft.mode == MfcWriteMode::FormatNdef {
                    self.write_draft.ndef_kind = self.write_draft.ndef_kind.step(true);
                    self.sync_write_nav();
                } else if sel == 2 && self.write_draft.mode == MfcWriteMode::WriteDataBlock {
                    self.write_draft.block_kind = self.write_draft.block_kind.toggle();
                    self.sync_write_nav();
                } else if sel == target_row_idx && self.active_m1_tag().is_some() {
                    self.write_draft.lock_uid = !self.write_draft.lock_uid;
                } else {
                    self.popup = InspectPopup::row(&self.write_nav, &rows);
                }
                Vec::new()
            }
            k if self.write_nav.key(k) => Vec::new(),
            _ => Vec::new(),
        }
    }

    pub fn on_write_progress(&mut self, prog: MfcWriteProgress) {
        if self.writing {
            self.write_exec = MfcWriteExecState::Running(Some(prog));
        }
    }

    pub fn on_write_finished(&mut self, res: Result<MfcWriteReport, MfcWriteError>) {
        self.writing = false;
        match &res {
            Ok(rep) => {
                self.toast = "M1 write verified".into();
                self.push_log(format!("m1 write ok: {}", rep.summary));
            }
            Err(err) => {
                self.toast = fit_px(&err.to_string(), 144);
                self.push_log(format!("m1 write err: {err}"));
            }
        }
        self.write_exec = MfcWriteExecState::Done(res);
        let (_, rows) = build_write_confirm_rows(self.write_job.as_ref(), &self.write_exec);
        self.write_confirm_nav.set_len(rows.len());
    }

    fn open_raw(&mut self, tag: NfcTag) {
        self.selected_tag = Some(tag);
        let len = self.raw_rows().0.len();
        self.raw_nav.set_len(len);
        self.raw_nav.select(0);
        self.stack.push(View::Raw);
    }

    fn start_emulate_tag(&mut self, tag: NfcTag) -> Vec<Effect> {
        if self.blocked() {
            return Vec::new();
        }
        if !tag.emulatable() {
            self.toast = "NFC-A/F only".into();
            return Vec::new();
        }
        self.polling = false;
        self.reading = None;
        self.emul_target = Some(tag.clone());
        self.emulating = true;
        self.emul_type4 = false;
        self.reset_card_stats();
        self.emul_nav.set_len(EMUL_ROWS);
        self.emul_nav.select(0);
        self.stack.push(View::Emulate);
        vec![Effect::StopPoll, Effect::StartEmulate(tag)]
    }

    fn reset_card_stats(&mut self) {
        self.set_card_stats(Stats {
            field: self.demo,
            taps: u32::from(self.demo),
            ..Stats::default()
        });
    }

    pub fn set_card_stats(&mut self, stats: Stats) {
        self.reader_field = stats.field;
        self.activations = stats.taps;
        self.card_reads = stats.reads;
        self.card_writes = stats.writes;
    }

    fn card_to_play(&self) -> Option<NfcTag> {
        let tag = self.emul_target.as_ref()?;
        if self.emul_type4 {
            as_type4(tag)
        } else {
            Some(tag.clone())
        }
    }

    fn card_source(&self, tag: &NfcTag) -> String {
        let from = if self.demo {
            "Made-up demo tag"
        } else if tag.source_file.is_some() {
            "Saved dump"
        } else {
            "Last read tag"
        };
        match (self.emul_type4, memory_text(tag)) {
            (true, _) => format!("{from}, NDEF only"),
            (false, Some(pages)) => format!("{from}, {pages}"),
            (false, None) => from.into(),
        }
    }

    fn quick_tag(&self) -> Option<&NfcTag> {
        self.selected_tag
            .as_ref()
            .or_else(|| self.vault_tags.iter().find(|t| t.emulatable()))
            .or_else(|| self.read_tags.iter().find(|t| t.emulatable()))
    }

    fn quick_emulate(&mut self) -> Vec<Effect> {
        if let Some(tag) = self.quick_tag().cloned() {
            self.start_emulate_tag(tag)
        } else {
            self.toast = "Read a tag first".into();
            Vec::new()
        }
    }

    pub fn set_bridge_state(&mut self, state: BridgeState) {
        self.bridge_state = state;
        let len = self.bridge_items().len();
        self.bridge_nav.set_len(len);
    }

    fn bridge_items(&self) -> Vec<Kv> {
        let st = &self.bridge_state;
        let rf = if !self.bridging {
            BridgeRfState::Stopped
        } else {
            st.rf_state
        };
        let state_tone = match rf {
            BridgeRfState::Stopped => Tone::Dim,
            BridgeRfState::Idle => Tone::Accent,
            BridgeRfState::Active | BridgeRfState::Emulating => Tone::Ok,
        };
        let state_text = if !self.bridging {
            "Stopped".into()
        } else {
            let cli = if st.client_connected {
                "Connected"
            } else {
                "Waiting"
            };
            format!("{} | Client: {cli}", rf.label())
        };
        let (target_text, target_tone) = match st.active_target {
            Some(t) => (t.summary(), Tone::Ok),
            None => ("None".into(), Tone::Dim),
        };
        let atqa_sak = st
            .active_target
            .and_then(|t| t.atqa_sak_summary())
            .unwrap_or_else(|| "-".into());
        let traffic = format!(
            "RX {} | TX {} | RF {}",
            st.host_rx, st.host_tx, st.rf_frames
        );
        let (last_cmd, last_tone) = match st.last_opcode {
            Some(op) => {
                let tone = if st.last_status == Pn532Status::Ok {
                    Tone::Ok
                } else {
                    Tone::Warn
                };
                (
                    format!(
                        "0x{op:02X} {} ({})",
                        pn532_opcode_name(op),
                        st.last_status.label()
                    ),
                    tone,
                )
            }
            None => ("-".into(), Tone::Dim),
        };

        let mut items = vec![
            Kv::new("Device", self.bridge_pty.clone()).tone(if self.bridging {
                Tone::Accent
            } else {
                Tone::Dim
            }),
            Kv::new("State", state_text).tone(state_tone),
            Kv::new("Target", target_text).tone(target_tone),
            Kv::new("ATQA/SAK", atqa_sak),
            Kv::new("Traffic", traffic),
            Kv::new("Last Cmd", last_cmd).tone(last_tone),
        ];
        if let Some(notice) = st.unsupported_notice {
            let (line1, line2) = notice.ui_lines();
            items.push(Kv::new("Notice", line1).tone(Tone::Warn));
            if let Some(cont) = line2 {
                items.push(Kv::new("", cont).tone(Tone::Warn));
            }
        } else {
            items.push(Kv::new("Use", "Tab to Terminal, run nfc-list"));
        }
        items
    }

    fn start_bridge(&mut self) -> Vec<Effect> {
        if self.blocked() {
            return Vec::new();
        }
        self.polling = false;
        self.reading = None;
        self.emulating = false;
        self.bridging = true;
        let next = if self.demo {
            BridgeState {
                client_connected: false,
                rf_state: BridgeRfState::Idle,
                active_target: Some(BridgeTarget::from_slice(
                    BridgeTargetKind::Ntag215,
                    &[0x04, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6],
                    Some([0x44, 0x00]),
                    Some(0x00),
                )),
                host_rx: 4,
                host_tx: 4,
                rf_frames: 6,
                last_opcode: Some(0x40),
                last_status: Pn532Status::Ok,
                unsupported_notice: None,
            }
        } else {
            BridgeState {
                rf_state: BridgeRfState::Idle,
                ..Default::default()
            }
        };
        self.set_bridge_state(next);
        self.bridge_nav.select(0);
        if self.stack.current() != View::Bridge {
            self.stack.push(View::Bridge);
        }
        vec![Effect::StartBridge]
    }

    fn open_home_selection(&mut self) -> Vec<Effect> {
        match self.home_nav.sel {
            0 => self.start_read(),
            1 => {
                self.stack.push(View::Saved);
                vec![Effect::ReloadVault]
            }
            2 => self.quick_emulate(),
            3 => self.start_bridge(),
            4 => self.open_keyring(),
            5 => self.open_diff_picker(None),
            _ => self.open_mfc_write(),
        }
    }

    fn step_back(&mut self, quit_at_root: bool) -> Vec<Effect> {
        let leaving = self.stack.current();
        if self.stack.pop() {
            match leaving {
                View::ReadWait if self.polling => {
                    self.polling = false;
                    self.reading = None;
                    vec![Effect::StopPoll]
                }
                View::Emulate if self.emulating => {
                    self.emulating = false;
                    self.reader_field = false;
                    vec![Effect::StopEmulate]
                }
                View::Bridge if self.bridging => {
                    self.bridging = false;
                    self.bridge_state.rf_state = BridgeRfState::Stopped;
                    self.bridge_state.client_connected = false;
                    self.bridge_state.active_target = None;
                    vec![Effect::StopBridge]
                }
                View::MfcWriteConfirm if self.writing => {
                    self.writing = false;
                    self.write_exec = MfcWriteExecState::Confirm;
                    vec![Effect::StopWrite]
                }
                _ => Vec::new(),
            }
        } else if quit_at_root {
            vec![Effect::Quit]
        } else {
            Vec::new()
        }
    }

    pub fn on_key(&mut self, key: DeckKey) -> Vec<Effect> {
        if InspectPopup::take_key(&mut self.popup, key) {
            return Vec::new();
        }
        if key == DeckKey::Help {
            self.toggle_help();
            return Vec::new();
        }
        match key {
            DeckKey::Esc | DeckKey::Soft(0) => return self.step_back(true),
            DeckKey::Back => return self.step_back(false),
            _ => {}
        }
        match self.stack.current() {
            View::Preflight => match key {
                DeckKey::Enter | DeckKey::Soft(4) => vec![Effect::RetryPreflight],
                DeckKey::Soft(2) => {
                    self.demo = true;
                    self.preflight.ready = true;
                    self.stack.reset(View::Home);
                    vec![Effect::EnterDemo]
                }
                k if self.pre_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Home => match key {
                k if self.home_nav.key(k) => Vec::new(),
                DeckKey::Enter => self.open_home_selection(),
                DeckKey::Soft(1) => self.start_bridge(),
                DeckKey::Soft(4) => self.start_read(),
                DeckKey::Soft(2) => {
                    self.stack.push(View::Saved);
                    vec![Effect::ReloadVault]
                }
                DeckKey::Soft(3) => self.quick_emulate(),
                _ => Vec::new(),
            },
            View::ReadWait => match key {
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if self.polling {
                        self.polling = false;
                        self.reading = None;
                        vec![Effect::StopPoll]
                    } else {
                        self.start_read()
                    }
                }
                _ => Vec::new(),
            },
            View::TagSummary => match key {
                DeckKey::Soft(1) => self.start_read(),
                DeckKey::Enter => {
                    let is_m1_inspect_row = self.summary_nav.sel == 4
                        && self
                            .selected_tag
                            .as_ref()
                            .is_some_and(|t| MfcSize::detect(t).is_some());
                    if is_m1_inspect_row {
                        if let Some(tag) = self.selected_tag.clone() {
                            self.open_mfc_sectors(tag);
                        }
                        return Vec::new();
                    }
                    self.popup = self.inspect_summary();
                    if self.popup.is_none() && self.selected_tag.is_some() {
                        self.qr_frame_idx = 0;
                        self.stack.push(View::Qr);
                    }
                    Vec::new()
                }
                DeckKey::Left => {
                    if let Some(t) = &self.selected_tag {
                        if t.ndef.len() > 1 {
                            self.record_idx = (self.record_idx + t.ndef.len() - 1) % t.ndef.len();
                        }
                    }
                    Vec::new()
                }
                DeckKey::Right => {
                    if let Some(t) = &self.selected_tag {
                        if t.ndef.len() > 1 {
                            self.record_idx = (self.record_idx + 1) % t.ndef.len();
                        }
                    }
                    Vec::new()
                }
                DeckKey::Soft(4) => {
                    if let Some(tag) = self.selected_tag.clone() {
                        vec![Effect::SaveTag(tag)]
                    } else {
                        Vec::new()
                    }
                }
                DeckKey::Soft(2) => {
                    if let Some(tag) = self.selected_tag.clone() {
                        self.start_emulate_tag(tag)
                    } else {
                        Vec::new()
                    }
                }
                DeckKey::Soft(3) => {
                    if let Some(tag) = self.selected_tag.clone() {
                        self.open_raw(tag);
                    }
                    Vec::new()
                }
                k if self.summary_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Saved => match key {
                k if self.saved_nav.key(k) => Vec::new(),
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if let Some(tag) = self.vault_tags.get(self.saved_nav.sel).cloned() {
                        self.select_tag(tag);
                        self.stack.push(View::TagSummary);
                    }
                    Vec::new()
                }
                DeckKey::Soft(1) => {
                    if let Some(tag) = self.vault_tags.get(self.saved_nav.sel).cloned() {
                        self.selected_tag = Some(tag);
                        self.record_idx = 0;
                        self.qr_frame_idx = 0;
                        self.stack.push(View::Qr);
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => {
                    if let Some(tag) = self.vault_tags.get(self.saved_nav.sel).cloned() {
                        self.start_emulate_tag(tag)
                    } else {
                        Vec::new()
                    }
                }
                DeckKey::Soft(3) => {
                    if let Some(tag) = self
                        .vault_tags
                        .get(self.saved_nav.sel)
                        .filter(|t| MfcSize::detect(t).is_some() && !t.mfc_blocks.is_empty())
                        .cloned()
                    {
                        self.open_diff_picker(Some(tag))
                    } else {
                        Vec::new()
                    }
                }
                _ => Vec::new(),
            },
            View::Emulate => match key {
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if self.emulating {
                        self.emulating = false;
                        self.reader_field = false;
                        vec![Effect::StopEmulate]
                    } else if self.blocked() {
                        Vec::new()
                    } else if let Some(tag) = self.card_to_play() {
                        self.emulating = true;
                        self.reset_card_stats();
                        vec![Effect::StartEmulate(tag)]
                    } else {
                        Vec::new()
                    }
                }
                DeckKey::Soft(2) => {
                    if self.emul_target.as_ref().and_then(as_type4).is_none() || self.blocked() {
                        return Vec::new();
                    }
                    self.emul_type4 = !self.emul_type4;
                    self.emulating = true;
                    self.reset_card_stats();
                    self.card_to_play()
                        .map(Effect::StartEmulate)
                        .into_iter()
                        .collect()
                }
                DeckKey::Soft(3) => {
                    if let Some(tag) = self.emul_target.clone() {
                        self.open_raw(tag);
                    }
                    Vec::new()
                }
                k if self.emul_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Bridge => match key {
                DeckKey::Enter => {
                    self.popup = InspectPopup::row(&self.bridge_nav, &self.bridge_items());
                    Vec::new()
                }
                DeckKey::Soft(4) => {
                    if self.bridging {
                        self.bridging = false;
                        self.bridge_state.rf_state = BridgeRfState::Stopped;
                        self.bridge_state.client_connected = false;
                        self.bridge_state.active_target = None;
                        vec![Effect::StopBridge]
                    } else {
                        self.start_bridge()
                    }
                }
                k if self.bridge_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Raw => match key {
                DeckKey::Enter => {
                    self.popup = self.inspect_raw();
                    Vec::new()
                }
                DeckKey::Soft(4) => {
                    if let Some(tag) = self.selected_tag.clone() {
                        vec![Effect::SaveTag(tag)]
                    } else {
                        Vec::new()
                    }
                }
                DeckKey::Soft(1) => {
                    if self.selected_tag.is_some() {
                        self.qr_frame_idx = 0;
                        self.stack.push(View::Qr);
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => {
                    if let Some(tag) = &self.selected_tag {
                        let tgt = Target::new(Kind::Serial, tag.uid_compact(), APP, &tag.card_type);
                        self.toast = "Sent to Hub".into();
                        vec![Effect::PushHub(tgt)]
                    } else {
                        Vec::new()
                    }
                }
                DeckKey::Soft(3) => {
                    if let Some(tag) = self
                        .selected_tag
                        .as_ref()
                        .filter(|t| MfcSize::detect(t).is_some())
                        .cloned()
                    {
                        self.open_mfc_sectors(tag);
                    }
                    Vec::new()
                }
                k if self.raw_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::MfcSectors => match key {
                DeckKey::Enter => {
                    if let Some(tag) = &self.selected_tag {
                        self.popup = Some(match self.sector_nav.sel {
                            0 => inspect_mfc_security_or_hygiene_popup("Key Hygiene", tag),
                            1 => inspect_mfc_mad_popup(tag),
                            idx => inspect_mfc_sector_popup(tag, idx - 2),
                        });
                    }
                    Vec::new()
                }
                DeckKey::Soft(1) => self.open_keyring(),
                DeckKey::Soft(2) => self.open_diff_picker(self.selected_tag.clone()),
                DeckKey::Soft(3) => self.open_mfc_write(),
                DeckKey::Soft(4) => {
                    if let Some(tag) = self.selected_tag.clone() {
                        vec![Effect::SaveTag(tag)]
                    } else {
                        Vec::new()
                    }
                }
                k if self.sector_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Keyring => match key {
                DeckKey::Enter | DeckKey::Soft(4) => {
                    self.pending_input = Some(InputField::AddUserKey);
                    vec![Effect::OpenInput {
                        title: "Add Known M1 Key (12 hex)".into(),
                        prompt: "Key Hex>".into(),
                        initial: String::new(),
                    }]
                }
                DeckKey::Soft(1) => vec![Effect::ReloadKeyring],
                DeckKey::Soft(2) => {
                    if self.keyring_nav.sel < self.keyring.managed_keys.len() {
                        vec![Effect::DeleteUserKey(self.keyring_nav.sel)]
                    } else {
                        Vec::new()
                    }
                }
                DeckKey::Soft(3) => {
                    if !self.keyring.managed_keys.is_empty() {
                        vec![Effect::ClearUserKeys]
                    } else {
                        Vec::new()
                    }
                }
                k if self.keyring_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::MfcDiffPick => match key {
                DeckKey::Enter | DeckKey::Soft(4) => {
                    self.run_selected_diff();
                    Vec::new()
                }
                k if self.diff_pick_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::MfcDiff => match key {
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if let Some(rep) = &self.diff_report {
                        if let Some(diff) = rep.diffs.get(self.diff_nav.sel) {
                            self.popup = Some(inspect_mfc_diff_popup(
                                &rep.old_label,
                                &rep.new_label,
                                diff,
                            ));
                        }
                    }
                    Vec::new()
                }
                k if self.diff_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::MfcWrite => self.handle_write_form_key(key),
            View::MfcWriteConfirm => match key {
                DeckKey::Enter => {
                    let (_, rows) =
                        build_write_confirm_rows(self.write_job.as_ref(), &self.write_exec);
                    self.popup = InspectPopup::row(&self.write_confirm_nav, &rows);
                    Vec::new()
                }
                DeckKey::Soft(1) => match &self.write_exec {
                    MfcWriteExecState::Done(Ok(_)) => {
                        while matches!(
                            self.stack.current(),
                            View::MfcWriteConfirm | View::MfcWrite
                        ) {
                            self.stack.pop();
                        }
                        self.start_read()
                    }
                    MfcWriteExecState::Done(Err(_)) => self.open_keyring(),
                    _ => Vec::new(),
                },
                DeckKey::Soft(4) => match &self.write_exec {
                    MfcWriteExecState::Confirm | MfcWriteExecState::Done(Err(_)) => {
                        if self.blocked() {
                            return Vec::new();
                        }
                        let Some(job) = self.write_job.clone() else {
                            return Vec::new();
                        };
                        if let Err(msg) = job.validate() {
                            self.toast = msg;
                            return Vec::new();
                        }
                        self.writing = true;
                        self.write_exec = MfcWriteExecState::Running(None);
                        let (_, rows) =
                            build_write_confirm_rows(self.write_job.as_ref(), &self.write_exec);
                        self.write_confirm_nav.set_len(rows.len());
                        self.write_confirm_nav.select(0);
                        vec![Effect::StartWrite(job)]
                    }
                    MfcWriteExecState::Running(_) => {
                        self.writing = false;
                        self.write_exec = MfcWriteExecState::Done(Err(MfcWriteError::Aborted));
                        let (_, rows) =
                            build_write_confirm_rows(self.write_job.as_ref(), &self.write_exec);
                        self.write_confirm_nav.set_len(rows.len());
                        vec![Effect::StopWrite]
                    }
                    MfcWriteExecState::Done(Ok(_)) => {
                        while matches!(
                            self.stack.current(),
                            View::MfcWriteConfirm | View::MfcWrite
                        ) {
                            self.stack.pop();
                        }
                        Vec::new()
                    }
                },
                k if self.write_confirm_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Qr => match key {
                DeckKey::Up | DeckKey::Down => {
                    let records = self.selected_tag.as_ref().map_or(0, |t| t.ndef.len());
                    if records > 1 {
                        let step = if key == DeckKey::Up { records - 1 } else { 1 };
                        self.record_idx = (self.record_idx + step) % records;
                        self.qr_frame_idx = 0;
                    }
                    Vec::new()
                }
                DeckKey::Left => {
                    self.qr_frame_idx = self.qr_frame_idx.wrapping_sub(1);
                    Vec::new()
                }
                DeckKey::Right => {
                    self.qr_frame_idx = self.qr_frame_idx.wrapping_add(1);
                    Vec::new()
                }
                DeckKey::Soft(2) => {
                    if let Some(tag) = &self.selected_tag {
                        let tgt = tag_hub_target(tag, self.record_idx);
                        self.toast = "Sent to Hub".into();
                        vec![Effect::PushHub(tgt)]
                    } else {
                        Vec::new()
                    }
                }
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if let Some(tag) = self.selected_tag.clone() {
                        vec![Effect::SaveTag(tag)]
                    } else {
                        Vec::new()
                    }
                }
                _ => Vec::new(),
            },
            View::Help => match key {
                DeckKey::Enter => {
                    self.stack.pop();
                    Vec::new()
                }
                k if self.help_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
        }
    }

    pub fn render(&self) -> Screen {
        let mut chips = Vec::new();
        if self.demo {
            chips.push(Chip::new("DEMO", Tone::Warn));
        }
        if self.passive {
            chips.push(Chip::new("PASSIVE", Tone::Bad));
        }
        chips.push(self.storage_chip());
        let close = Softkey::close(!self.stack.at_root());

        let screen = match self.stack.current() {
            View::Preflight => {
                let items = vec![
                    Kv::new("Required", self.preflight.expected.clone()).tone(Tone::Accent),
                    Kv::new("Detected", self.preflight.detected.clone()).tone(Tone::Warn),
                    Kv::new("Next Step", self.preflight.fix_hint.clone()),
                ];
                Screen {
                    title: "Setup".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::new("Demo"),
                        Softkey::none(),
                        Softkey::new("Retry"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Hardware Check", &self.pre_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
            View::Home => {
                let saved_sub = if self.vault_tags.is_empty() {
                    "No saved tags yet".into()
                } else {
                    format!("{} saved tag(s)", self.vault_tags.len())
                };
                let quick_sub = match self.quick_tag() {
                    Some(t) => format!("{} {}", plain_card_title(t), plain_uid(t)),
                    None => "Read a tag first".into(),
                };
                let keys_sub = format!(
                    "{} user key(s) + {} public",
                    self.keyring.all_user_keys().len(),
                    self.keyring.builtin_count()
                );
                let rows = [
                    (
                        "Read Tag",
                        "Hold a card or tag on top of the Cap",
                        if self.polling { "[ON]" } else { "" },
                    ),
                    ("Saved Tags", saved_sub.as_str(), ""),
                    (
                        "Quick Emulate",
                        quick_sub.as_str(),
                        if self.emulating { "[ON]" } else { "" },
                    ),
                    (
                        "libnfc Bridge",
                        "Run nfc-list / libfreefare in terminal",
                        if self.bridging { "[ON]" } else { "" },
                    ),
                    ("M1 Keyring", keys_sub.as_str(), ""),
                    ("M1 Dump Diff", "Compare MIFARE Classic dumps", ""),
                    (
                        "Format / Write M1",
                        "Compose NDEF or write safe data block",
                        if self.writing { "[ON]" } else { "" },
                    ),
                ];
                let table = Table::windowed(HOME_COLS, &self.home_nav, |i| {
                    let (title, sub, badge) = rows[i];
                    Row::new([title.to_string()])
                        .sub(sub)
                        .badge(badge, Tone::Ok)
                })
                .badge(276, 36);
                Screen {
                    title: "Home".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::probe("Bridge", self.passive),
                        Softkey::new("Saved"),
                        Softkey::probe("Emulate", self.passive),
                        Softkey::probe("Read", self.passive),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::ReadWait => {
                let reading = self.reading.as_ref().filter(|_| self.polling);
                let heading = if reading.is_some() {
                    "Reading Card"
                } else {
                    "Waiting for Tag"
                };
                let items = if let Some(prog) = reading {
                    vec![
                        Kv::new("Prompt", "Keep card still, reading...").tone(Tone::Warn),
                        Kv::new("Card", fit_px(&prog.summary(), 232)).tone(Tone::Ok),
                        Kv::new("Field", "Active pulse (13.56 MHz)").tone(Tone::Ok),
                    ]
                } else {
                    vec![
                        Kv::new(
                            "Prompt",
                            if self.polling {
                                "Hold tag against top of Cap..."
                            } else {
                                "Scanner paused"
                            },
                        )
                        .tone(if self.polling {
                            Tone::Accent
                        } else {
                            Tone::Dim
                        }),
                        Kv::new(
                            "Field",
                            if self.polling {
                                "Active pulse (13.56 MHz)"
                            } else {
                                "Off"
                            },
                        )
                        .tone(if self.polling { Tone::Ok } else { Tone::Dim }),
                        Kv::new("Supports", "NTAG, MIFARE, FeliCa, ISO tags"),
                    ]
                };
                Screen {
                    title: "Read Tag".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        if self.polling {
                            Softkey::new("Pause")
                        } else {
                            Softkey::probe("Scan", self.passive)
                        },
                    ],
                    busy: self.polling,
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed(heading, &self.read_nav, &items).key_w(60),
                    ),
                    ..Default::default()
                }
            }
            View::TagSummary => {
                let emul_ok = self.selected_tag.as_ref().is_some_and(NfcTag::emulatable);
                let items = self
                    .selected_tag
                    .as_ref()
                    .map(|t| {
                        let content_key = if t.ndef.len() > 1 {
                            format!("Rec {}/{}", (self.record_idx % t.ndef.len()) + 1, t.ndef.len())
                        } else {
                            "Content".into()
                        };
                        let security = tag_security(t);
                        let mut rows = vec![
                            Kv::new("Card", plain_card_title(t)).tone(Tone::Accent),
                            Kv::new("UID", plain_uid(t)),
                            Kv::new(
                                content_key,
                                fit_px(&plain_record_summary(t, self.record_idx), 232),
                            )
                            .tone(content_tone(t)),
                            Kv::new("Security", fit_px(&security, 232)).tone(Tone::Accent),
                            Kv::new(
                                "Share",
                                if t.ndef.len() > 1 {
                                    "Enter: QR | L/R: next record"
                                } else {
                                    "Enter: QR popup"
                                },
                            ),
                            self.storage_row(),
                        ];
                        rows.splice(4..4, data_row(t));
                        if MfcSize::detect(t).is_some() {
                            rows.insert(
                                4,
                                Kv::new("Inspect", "Enter: Sectors, Access, MAD & Diff")
                                    .tone(Tone::Accent),
                            );
                        }
                        rows
                    })
                    .unwrap_or_default();
                Screen {
                    title: "Tag Found".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::probe("Rescan", self.passive),
                        Softkey::probe("Emulate", self.passive).enabled(emul_ok),
                        Softkey::new("Raw"),
                        Softkey::new("Save"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Tag Summary", &self.summary_nav, &items).key_w(60),
                    ),
                    ..Default::default()
                }
            }
            View::Saved => {
                let table = Table::windowed(SAVED_COLS, &self.saved_nav, |i| {
                    let t = &self.vault_tags[i];
                    let title = format!("{} · {}", t.card_type, plain_content_summary(t));
                    let badge = match t.source_file.as_deref() {
                        Some(f) if f.to_ascii_lowercase().ends_with(".mfd") => "[.MFD]",
                        Some(f) if f.to_ascii_lowercase().ends_with(".ndef") => "[.NDEF]",
                        _ => t.protocol.badge(),
                    };
                    let row = Row::new([fit_px(&title, 232)]).badge(badge, Tone::Accent);
                    if t.emulatable() {
                        row.sub(format!("UID {}", plain_uid(t)))
                    } else {
                        row.sub(format!("UID {} · read only", plain_uid(t)))
                            .tone(Tone::Dim)
                    }
                })
                .header(format!("Saved Badges ({})", self.vault_tags.len()))
                .badge(252, 58)
                .empty("No saved tags yet");
                let diff_ok = self
                    .vault_tags
                    .get(self.saved_nav.sel)
                    .is_some_and(|t| MfcSize::detect(t).is_some() && !t.mfc_blocks.is_empty());
                Screen {
                    title: "Saved Tags".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("QR").enabled(!self.vault_tags.is_empty()),
                        Softkey::probe("Emulate", self.passive).enabled(
                            self.vault_tags
                                .get(self.saved_nav.sel)
                                .is_some_and(NfcTag::emulatable),
                        ),
                        if diff_ok {
                            Softkey::new("Diff")
                        } else {
                            Softkey::none()
                        },
                        Softkey::new("Open").enabled(!self.vault_tags.is_empty()),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::Emulate => {
                let (card, uid) = self
                    .emul_target
                    .as_ref()
                    .map(|t| (plain_card_title(t), plain_uid(t)))
                    .unwrap_or_else(|| ("No tag selected".into(), "-".into()));
                let status = if !self.emulating {
                    "Stopped"
                } else if self.reader_field {
                    "Reader Field Detected!"
                } else {
                    "Waiting for external reader..."
                };
                let playing = self.card_to_play();
                let mode = playing.as_ref().map(Mode::of);
                let served = match mode {
                    Some(m) if m.whole() => {
                        format!("{} reads, {} writes", self.card_reads, self.card_writes)
                    }
                    _ => "ID only".into(),
                };
                let bridge = self.emul_target.as_ref().and_then(as_type4).is_some();
                let items = vec![
                    Kv::new("Card", card).tone(Tone::Accent),
                    Kv::new("UID", uid),
                    Kv::new("Mode", playing.as_ref().map_or("-", Mode::text)).tone(
                        if mode.is_some_and(Mode::whole) {
                            Tone::Ok
                        } else {
                            Tone::Warn
                        },
                    ),
                    Kv::new(
                        "Data",
                        self.emul_target.as_ref().map_or("-".into(), |t| self.card_source(t)),
                    )
                    .tone(match &self.emul_target {
                        Some(t) if !self.demo && !padded(t) => Tone::Fg,
                        _ => Tone::Warn,
                    }),
                    Kv::new("Status", status).tone(if self.reader_field {
                        Tone::Ok
                    } else {
                        Tone::Warn
                    }),
                    Kv::new("Taps", self.activations.to_string()),
                    Kv::new("Served", served),
                ];
                Screen {
                    title: "Emulate".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        if bridge {
                            Softkey::probe("As Type4", self.passive).active(self.emul_type4)
                        } else {
                            Softkey::none()
                        },
                        Softkey::new("Raw"),
                        if self.emulating {
                            Softkey::new("Stop").active(true)
                        } else {
                            Softkey::probe("Start", self.passive)
                        },
                    ],
                    // No spinner: the LCD is on the SPI bus of the chip, and a reader that reads
                    // a page does not wait for the 32 ms that one step of it takes.
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Card Emulation", &self.emul_nav, &items).key_w(64),
                    ),
                    ..Default::default()
                }
            }
            View::Bridge => {
                let items = self.bridge_items();
                let mut nav = self.bridge_nav;
                nav.set_len(items.len());
                // Not for an emulated card, for the same reason as in `View::Emulate`.
                let rf_busy =
                    self.bridging && self.bridge_state.rf_state == BridgeRfState::Active;
                Screen {
                    title: "libnfc Bridge".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        if self.bridging {
                            Softkey::new("Stop").active(true)
                        } else {
                            Softkey::probe("Start", self.passive)
                        },
                    ],
                    busy: rf_busy,
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("PN532 PTY Bridge", &nav, &items).key_w(58),
                    ),
                    ..Default::default()
                }
            }
            View::Raw => {
                let (items, _) = self.raw_rows();
                let mut nav = self.raw_nav;
                nav.set_len(items.len());
                let is_m1 = self
                    .selected_tag
                    .as_ref()
                    .is_some_and(|t| MfcSize::detect(t).is_some());
                Screen {
                    title: "Raw Hex".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("QR").enabled(self.selected_tag.is_some()),
                        Softkey::new("ToHub"),
                        if is_m1 {
                            Softkey::new("Sectors")
                        } else {
                            Softkey::none()
                        },
                        Softkey::new("Save"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Advanced Tag Details", &nav, &items).key_w(RAW_KEY_W),
                    ),
                    ..Default::default()
                }
            }
            View::MfcSectors => {
                let items = self
                    .selected_tag
                    .as_ref()
                    .map(build_mfc_sector_rows)
                    .unwrap_or_default();
                let mut nav = self.sector_nav;
                nav.set_len(items.len());
                let heading = self
                    .selected_tag
                    .as_ref()
                    .map(|t| format!("{} ({})", t.card_type, plain_uid(t)))
                    .unwrap_or_else(|| "M1 Sectors".into());
                Screen {
                    title: "M1 Sectors".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Keys"),
                        Softkey::new("Diff"),
                        Softkey::probe("Write", self.passive),
                        Softkey::new("Save").enabled(self.selected_tag.is_some()),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed(heading, &nav, &items).key_w(SECTOR_KEY_W),
                    ),
                    ..Default::default()
                }
            }
            View::Keyring => {
                let managed_n = self.keyring.managed_keys.len();
                let total_user = managed_n + self.keyring.dict_keys.len();
                let mut nav = self.keyring_nav;
                nav.set_len(total_user);
                let table = Table::windowed(KEYRING_COLS, &nav, |i| {
                    if i < managed_n {
                        let k = &self.keyring.managed_keys[i];
                        Row::new([format_masked_user_key(i, k)])
                            .sub("User known key (6 bytes)")
                            .badge("[USER]", Tone::Ok)
                    } else {
                        let di = i - managed_n;
                        let k = &self.keyring.dict_keys[di];
                        Row::new([format_masked_user_key(i, k)])
                            .sub("Loaded from .keys file (read only)")
                            .badge("[DICT]", Tone::Accent)
                    }
                })
                .header(format!(
                    "Known Keys: {} user + {} public",
                    total_user,
                    self.keyring.builtin_count()
                ))
                .badge(256, 54)
                .empty("No user keys (10 public keys active)");
                let can_del = nav.sel < managed_n && managed_n > 0;
                Screen {
                    title: "M1 Keyring".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Reload"),
                        Softkey::new("Delete").enabled(can_del),
                        Softkey::new("Clear").enabled(managed_n > 0),
                        Softkey::new("Add Key"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::MfcDiffPick => {
                let cands = self.diff_candidates();
                let mut nav = self.diff_pick_nav;
                nav.set_len(cands.len());
                let tgt_size = self.diff_target.as_ref().and_then(MfcSize::detect);
                let header = match &self.diff_target {
                    Some(t) => fit_px(&format!("Target: {}", tag_diff_label(t)), 304),
                    None => "Select Baseline M1 Dump".into(),
                };
                let table = Table::windowed(DIFF_PICK_COLS, &nav, |i| {
                    let c = &cands[i];
                    let c_size = MfcSize::detect(c);
                    let same_geom = c_size == tgt_size && c_size.is_some();
                    let badge = match c_size {
                        Some(sz) if same_geom => format!("[{}]", sz.short_label()),
                        Some(sz) => format!("[{}!]", sz.short_label()),
                        None => "[?]".into(),
                    };
                    let row = Row::new([fit_px(&tag_diff_label(c), 234)]).badge(
                        badge,
                        if same_geom { Tone::Ok } else { Tone::Warn },
                    );
                    if same_geom {
                        row.sub(format!(
                            "UID {} ({}/{} sec)",
                            plain_uid(c),
                            c.sectors_read,
                            c.sectors_total
                        ))
                    } else {
                        row.sub(format!("UID {} (size mismatch)", plain_uid(c)))
                            .tone(Tone::Dim)
                    }
                })
                .header(header)
                .badge(252, 58)
                .empty("No saved M1 dumps to compare");
                Screen {
                    title: "Diff Baseline".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::new("Compare").enabled(!cands.is_empty()),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::MfcDiff => {
                let mut items = Vec::new();
                let mut heading = "M1 Dump Diff".to_string();
                let mut has_diffs = false;
                if let Some(rep) = &self.diff_report {
                    heading = fit_px(&rep.summary(), 304);
                    has_diffs = !rep.diffs.is_empty();
                    if rep.diffs.is_empty() {
                        items.push(
                            Kv::new("Result", "All readable blocks match").tone(Tone::Ok),
                        );
                    } else {
                        for d in &rep.diffs {
                            let tone = if d.value_delta.is_some() {
                                Tone::Accent
                            } else if d.is_trailer {
                                Tone::Warn
                            } else {
                                Tone::Fg
                            };
                            items.push(
                                Kv::new(d.row_key(), fit_px(&d.row_value(), 236)).tone(tone),
                            );
                        }
                    }
                    if rep.skipped_locked_sectors > 0 {
                        items.push(
                            Kv::new(
                                "Skipped",
                                format!(
                                    "{} locked sec ({} unknown blks)",
                                    rep.skipped_locked_sectors, rep.skipped_unknown_blocks
                                ),
                            )
                            .tone(Tone::Warn),
                        );
                    }
                }
                let mut nav = self.diff_nav;
                nav.set_len(items.len());
                Screen {
                    title: "M1 Diff".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        if has_diffs {
                            Softkey::new("Inspect")
                        } else {
                            Softkey::none()
                        },
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed(heading, &nav, &items).key_w(RAW_KEY_W),
                    ),
                    ..Default::default()
                }
            }
            View::MfcWrite => {
                let items = self
                    .write_draft
                    .form_rows(self.active_m1_tag(), self.loaded_ndef_tag());
                let mut nav = self.write_nav;
                nav.set_len(items.len());
                let can_edit = self.default_write_input_field().is_some();
                let heading = match self.write_draft.mode {
                    MfcWriteMode::FormatNdef => "Compose & Format NDEF on M1",
                    MfcWriteMode::WriteDataBlock => "Safe M1 Data-Block Writer",
                };
                Screen {
                    title: "M1 Write".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Mode"),
                        Softkey::new("Edit").enabled(can_edit),
                        Softkey::new("Keys"),
                        Softkey::probe("Next", self.passive),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(Detail::windowed(heading, &nav, &items).key_w(64)),
                    ..Default::default()
                }
            }
            View::MfcWriteConfirm => {
                let (heading, items) =
                    build_write_confirm_rows(self.write_job.as_ref(), &self.write_exec);
                let mut nav = self.write_confirm_nav;
                nav.set_len(items.len());
                let (sk1, sk4, busy) = match &self.write_exec {
                    MfcWriteExecState::Confirm => (
                        Softkey::none(),
                        Softkey::probe("Confirm", self.passive),
                        false,
                    ),
                    MfcWriteExecState::Running(_) => (
                        Softkey::none(),
                        Softkey::new("Abort").active(true),
                        true,
                    ),
                    MfcWriteExecState::Done(Ok(_)) => (
                        Softkey::probe("Read", self.passive),
                        Softkey::new("Done"),
                        false,
                    ),
                    MfcWriteExecState::Done(Err(_)) => (
                        Softkey::new("Keys"),
                        Softkey::probe("Retry", self.passive),
                        false,
                    ),
                };
                Screen {
                    title: "Confirm Write".into(),
                    chips,
                    softkeys: vec![close, sk1, Softkey::none(), Softkey::none(), sk4],
                    busy,
                    toast: self.toast.clone(),
                    body: Body::Detail(Detail::windowed(heading, &nav, &items).key_w(60)),
                    ..Default::default()
                }
            }
            View::Qr => {
                let body = self
                    .selected_tag
                    .as_ref()
                    .and_then(|t| {
                        let (heading, kind, payload, preview) =
                            tag_qr_payload(t, self.record_idx);
                        cz_kit::qr::build_qr_view(
                            heading,
                            &kind,
                            "nfc_payload.txt",
                            &payload,
                            self.qr_frame_idx,
                            &preview,
                        )
                        .ok()
                        .map(|(qv, _)| Body::Qr(qv))
                    })
                    .unwrap_or_else(|| Body::Detail(Detail::windowed("No Tag", &self.summary_nav, &[])));
                Screen {
                    title: "QR Share".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::new("ToHub"),
                        Softkey::none(),
                        Softkey::new("Save"),
                    ],
                    toast: self.toast.clone(),
                    body,
                    ..Default::default()
                }
            }
            View::Help => {
                let items = vec![
                    Kv::new("What", "Read, save, emulate & libnfc bridge"),
                    Kv::new("Hardware", "Cap CC1101 + NFC (built-in antenna)"),
                    Kv::new("Passive", "Locks reading and emulation"),
                    Kv::new("Storage", "Session or captures, RAM if vault locked"),
                    Kv::new("Enter", "Shows the whole of a row that is cut"),
                    Kv::new("Tip", "Hold tag steady until read ends"),
                ];
                Screen {
                    title: "Help".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                    ],
                    body: Body::Detail(
                        Detail::windowed("NFC Quick Help", &self.help_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
        };
        let waits = match self.view() {
            View::ReadWait => self.polling,
            View::Emulate => self.emulating,
            View::Bridge => self.bridging,
            View::MfcWriteConfirm => self.writing,
            _ => false,
        };
        screen.with_popup(&self.popup).keep_awake(waits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_cap::st25::MfcBlock;

    #[test]
    fn the_numbers_of_pages_and_blocks_fit_in_raw() {
        let mut m = Model::new(false, PreflightCheck::default(), None);
        for mut tag in crate::mock_tags() {
            tag.signature = Some(vec![0; 32]);
            m.selected_tag = Some(tag);
            for kv in m.raw_rows().0 {
                let px = cz_kit::geometry::row_px(kv.key.as_str());
                assert!(px + 11 <= RAW_KEY_W, "{} has {px} px", kv.key.as_str());
            }
        }
    }

    #[test]
    fn progressive_flow_preflight_demo_summary_and_modal_safe_stack() {
        let mut m = Model::new(
            false,
            PreflightCheck {
                ready: false,
                expected: "Cap CC1101 + NFC".into(),
                detected: "No Cap detected".into(),
                fix_hint: "Seat Cap".into(),
                can_pause_mesh: false,
                ..Default::default()
            },
            None,
        );
        assert_eq!(m.view(), View::Preflight);
        assert_eq!(m.render().softkeys[0].label, "Close");
        assert_eq!(m.render().softkeys[4].label, "Retry");
        // Back at root does not quit; Esc/Soft(0) quits.
        assert!(m.on_key(DeckKey::Back).is_empty());
        assert_eq!(m.on_key(DeckKey::Esc), vec![Effect::Quit]);

        m.on_key(DeckKey::Soft(2));
        assert!(m.demo);
        assert_eq!(m.view(), View::Home);

        // Open ReadWait, open Help modal over it, receive tag -> Help stays open, pop lands on TagSummary!
        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::ReadWait);
        m.on_key(DeckKey::Help);
        assert_eq!(m.view(), View::Help);
        m.record_tag(crate::mock_tags()[0].clone());
        assert_eq!(m.view(), View::Help);
        m.on_key(DeckKey::Help);
        assert_eq!(m.view(), View::TagSummary);

        let scr = m.render();
        assert_eq!(scr.softkeys[0].label, "Back");
        assert_eq!(scr.softkeys[1].label, "Rescan");
        assert_eq!(scr.softkeys[2].label, "Emulate");
        assert_eq!(scr.softkeys[3].label, "Raw");
        assert_eq!(scr.softkeys[4].label, "Save");
        let summary = scr.text();
        assert!(summary.contains("URL: kali.org"), "{summary}");
        assert!(!summary.contains("ATQA"), "{summary}");

        m.on_key(DeckKey::Soft(3));
        assert_eq!(m.view(), View::Raw);
        assert!(m.render().text().contains("ATQA"));
        m.on_key(DeckKey::Help);
        assert_eq!(m.view(), View::Help);
        m.on_key(DeckKey::Back);
        assert_eq!(m.view(), View::Raw);
        m.on_key(DeckKey::Back);
        assert_eq!(m.view(), View::TagSummary);
        m.on_key(DeckKey::Back);
        assert_eq!(m.view(), View::Home);
    }

    fn ready_model() -> Model {
        let mut m = Model::new(
            false,
            PreflightCheck::ok(cz_cap::ExpectedHardware::Cc1101Nfc),
            None,
        );
        m.set_vault_tags(crate::mock_tags());
        m
    }

    #[test]
    fn waiting_for_a_card_or_a_reader_keeps_the_panel_lit() {
        let mut m = ready_model();
        assert!(!m.render().keep_awake);
        for view in [View::ReadWait, View::Emulate, View::Bridge] {
            m.stack.push(view);
            (m.polling, m.emulating, m.bridging) = (false, false, false);
            assert!(!m.render().keep_awake, "{view:?} is stopped");
            let on = match view {
                View::ReadWait => &mut m.polling,
                View::Emulate => &mut m.emulating,
                _ => &mut m.bridging,
            };
            *on = true;
            assert!(m.render().keep_awake, "{view:?} works");
            m.stack.push(View::Help);
            assert!(!m.render().keep_awake, "{view:?} is under another page");
            m.stack.pop();
            m.stack.pop();
        }
    }

    #[test]
    fn passive_locks_every_key_that_makes_a_field() {
        let mut m = ready_model();
        assert!(m.set_passive(true).is_empty());

        // Home: Bridge, Read, Quick Emulate and the row under the cursor.
        let sk = m.render().softkeys;
        assert!(sk[1].locked && sk[3].locked && sk[4].locked);
        for key in [
            DeckKey::Soft(1),
            DeckKey::Soft(4),
            DeckKey::Soft(3),
            DeckKey::Enter,
        ] {
            assert!(m.on_key(key).is_empty());
            assert_eq!(m.view(), View::Home);
        }

        m.on_key(DeckKey::Soft(2));
        assert_eq!(m.view(), View::Saved);
        assert!(m.render().softkeys[2].locked);
        assert!(m.on_key(DeckKey::Soft(2)).is_empty());

        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::TagSummary);
        let sk = m.render().softkeys;
        assert!(sk[1].locked && sk[2].locked && sk[4].usable());
        assert!(m.on_key(DeckKey::Soft(1)).is_empty());
        assert!(m.on_key(DeckKey::Soft(2)).is_empty());
        assert_eq!(m.view(), View::TagSummary);
    }

    #[test]
    fn passive_stops_a_running_field_and_keeps_it_off() {
        let mut m = ready_model();
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StartPoll]);
        assert_eq!(m.set_passive(true), vec![Effect::StopPoll]);
        assert!(!m.polling);
        assert!(m.render().softkeys[4].locked);
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());

        m.set_passive(false);
        m.on_key(DeckKey::Soft(0));
        m.on_key(DeckKey::Soft(3));
        assert_eq!(m.view(), View::Emulate);
        assert!(m.emulating);
        assert_eq!(m.set_passive(true), vec![Effect::StopEmulate]);
        // Start stays locked in the view that was already open.
        assert!(m.render().softkeys[4].locked);
        assert!(m.on_key(DeckKey::Enter).is_empty());
        assert!(!m.emulating);

        m.set_passive(false);
        m.on_key(DeckKey::Soft(0));
        assert_eq!(m.on_key(DeckKey::Soft(1)), vec![Effect::StartBridge]);
        assert_eq!(m.view(), View::Bridge);
        assert!(m.bridging);
        assert!(m.render().text().contains("/run/cz-nfc/pn532"));
        assert_eq!(m.set_passive(true), vec![Effect::StopBridge]);
        assert!(!m.bridging);
        assert!(m.render().softkeys[4].locked);
    }

    #[test]
    fn steps_through_multiple_ndef_records_wsc_wifi_qr_and_scrolls_all_231_pages() {
        use cz_cap::st25::NdefRecord;

        let mut m = ready_model();
        let pages = vec![[0xAA, 0xBB, 0xCC, 0xDD]; 231];
        let tag = NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "NTAG216".into(),
            uid: vec![0x04, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66],
            atqa: Some([0x44, 0x00]),
            sak: Some(0x00),
            pages,
            pages_total: 231,
            security: Some("Write-Pwd p20".into()),
            source_file: Some("dump.mfd".into()),
            ndef: vec![
                NdefRecord {
                    kind: "URI".into(),
                    summary: "https://kali.org".into(),
                    qr_payload: None,
                },
                NdefRecord {
                    kind: "Wi-Fi".into(),
                    summary: "LabNet (WPA2-PSK/AES) key:s3cr3t".into(),
                    qr_payload: Some("WIFI:S:LabNet;T:WPA;P:s3cr3t;;".into()),
                },
            ],
            ..Default::default()
        };

        m.set_vault_tags(vec![tag.clone()]);
        m.on_key(DeckKey::Soft(2));
        assert_eq!(m.view(), View::Saved);
        assert!(m.render().text().contains("[.MFD]"));

        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::TagSummary);
        let t1 = m.render().text();
        assert!(t1.contains("Rec 1/2") && t1.contains("URL: kali.org") && t1.contains("Write-Pwd p20"), "{t1}");

        m.on_key(DeckKey::Right);
        let t2 = m.render().text();
        assert!(t2.contains("Rec 2/2") && t2.contains("Wi-Fi: LabNet"), "{t2}");

        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::Qr);
        let qv = m.render().qr().cloned().unwrap();
        assert_eq!(qv.payload, b"WIFI:S:LabNet;T:WPA;P:s3cr3t;;");
        m.on_key(DeckKey::Back);

        m.on_key(DeckKey::Soft(3));
        assert_eq!(m.view(), View::Raw);
        m.on_key(DeckKey::End);
        let raw_end = m.render().text();
        assert!(raw_end.contains("Page 230"), "{raw_end}");
    }

    #[test]
    fn bridge_view_renders_live_telemetry_atqa_sak_split_counters_and_notices() {
        use cz_cap::pn532::BridgeNotice;

        let mut m = ready_model();
        assert_eq!(m.on_key(DeckKey::Soft(1)), vec![Effect::StartBridge]);
        assert_eq!(m.view(), View::Bridge);

        m.set_bridge_state(BridgeState {
            client_connected: true,
            rf_state: BridgeRfState::Active,
            active_target: Some(BridgeTarget::from_slice(
                BridgeTargetKind::MifareClassic1K,
                &[0xC2, 0xA8, 0x2D, 0xF4],
                Some([0x04, 0x00]),
                Some(0x08),
            )),
            host_rx: 12,
            host_tx: 11,
            rf_frames: 7,
            last_opcode: Some(0x40),
            last_status: Pn532Status::MfAuth,
            unsupported_notice: Some(BridgeNotice::MfocPrngUnsupported),
        });
        let scr = m.render();
        assert!(scr.busy);
        let txt = scr.text();
        assert!(txt.contains("Active | Client: Connected"), "{txt}");
        assert!(txt.contains("MIFARE Classic 1K C2:A8:2D:F4"), "{txt}");
        assert!(txt.contains("04 00 / 0x08"), "{txt}");
        assert!(txt.contains("RX 12 | TX 11 | RF 7"), "{txt}");
        assert!(txt.contains("0x40 InDataExch (MFAUTH)"), "{txt}");
        assert!(txt.contains("mfoc/mfcuk PRNG"), "{txt}");
        assert!(txt.contains("timing unsupported on ST25R3916"), "{txt}");

        m.set_bridge_state(BridgeState {
            client_connected: false,
            rf_state: BridgeRfState::Idle,
            active_target: None,
            host_rx: 13,
            host_tx: 12,
            rf_frames: 7,
            last_opcode: Some(0x52),
            last_status: Pn532Status::Ok,
            unsupported_notice: Some(BridgeNotice::NfcDepUnsupported),
        });
        let released = m.render();
        assert!(!released.busy);
        let rtxt = released.text();
        assert!(rtxt.contains("Idle | Client: Waiting"), "{rtxt}");
        assert!(rtxt.contains("Target: None"), "{rtxt}");
        assert!(rtxt.contains("ATQA/SAK: -"), "{rtxt}");
        assert!(rtxt.contains("0x52 InRelease (OK)"), "{rtxt}");
        assert!(rtxt.contains("NFC-DEP P2P unsupported"), "{rtxt}");
    }

    fn emulating(m: &mut Model, tag: NfcTag) -> String {
        m.stack.reset(View::Home);
        assert_eq!(m.start_emulate_tag(tag.clone())[1], Effect::StartEmulate(tag));
        m.render().text()
    }

    #[test]
    fn the_emulate_view_tells_what_a_reader_gets() {
        let mut m = ready_model();
        let [ntag, classic, felica] = &crate::mock_tags()[..] else {
            panic!("three tags")
        };
        assert!(emulating(&mut m, ntag.clone()).contains("Full Type 2 Memory"));
        assert!(!m.render().busy, "a moving LCD stops the chip");
        m.set_card_stats(Stats {
            field: true,
            taps: 2,
            reads: 41,
            writes: 1,
        });
        let text = m.render().text();
        assert!(text.contains("41 reads, 1 writes") && text.contains("Detected"), "{text}");
        assert!(emulating(&mut m, felica.clone()).contains("FeliCa ID Only"));

        let badge = "UID Badge Only (no Crypto1 sectors)";
        assert!(emulating(&mut m, classic.clone()).contains(badge));
        assert!(m.render().softkeys[2].label.is_empty());
        assert!(m.on_key(DeckKey::Soft(2)).is_empty(), "it has no NDEF message");

        let mut linked = classic.clone();
        linked.ndef_raw = b"\xD1\x01\x09U\x04kali.org".to_vec();
        assert!(emulating(&mut m, linked.clone()).contains(badge));
        assert_eq!(m.render().softkeys[2].label, "As Type4");
        let [Effect::StartEmulate(t4)] = &m.on_key(DeckKey::Soft(2))[..] else {
            panic!("it starts again")
        };
        assert_eq!((t4.sak, &t4.uid), (Some(0x20), &linked.uid));
        assert!(m.render().text().contains("Type 4A NDEF"));
        assert_eq!(m.on_key(DeckKey::Soft(2)), vec![Effect::StartEmulate(linked)]);
        m.set_passive(true);
        assert!(m.on_key(DeckKey::Soft(2)).is_empty() && !m.emul_type4);
    }

    #[test]
    fn a_dump_with_holes_says_that_it_was_padded() {
        let mut m = ready_model();
        let mut tag = crate::mock_tags()[0].clone();
        let summary = |m: &mut Model, tag: &NfcTag| {
            m.stack.reset(View::Saved);
            m.set_vault_tags(vec![tag.clone()]);
            m.on_key(DeckKey::Enter);
            m.render().text()
        };
        assert!(!summary(&mut m, &tag).contains("padded"));
        tag.pages.truncate(8);
        let text = summary(&mut m, &tag);
        assert!(text.contains("Data") && text.contains("8/135 pages (padded)"), "{text}");
        m.on_key(DeckKey::End);
        assert_eq!(m.summary_nav.sel, 6);
    }

    #[test]
    fn the_emulate_view_tells_where_the_card_comes_from() {
        let mut m = ready_model();
        assert!(!m.demo);
        let mut tag = crate::mock_tags()[0].clone();
        tag.source_file = Some("tag.nfc".into());
        assert!(emulating(&mut m, tag.clone()).contains("Saved dump, 135/135 pages"));
        m.on_key(DeckKey::End);
        assert_eq!(m.emul_nav.sel, EMUL_ROWS - 1);
        tag.source_file = None;
        tag.pages.truncate(8);
        assert!(emulating(&mut m, tag.clone()).contains("Last read tag, 8/135 pages (padded)"));
        m.demo = true;
        assert!(emulating(&mut m, tag.clone()).contains("Made-up demo tag, 8/135 pages"));
        m.demo = false;

        // The first page names the tag that Quick Emulate takes.
        let mut home = ready_model();
        home.set_vault_tags(Vec::new());
        (home.selected_tag, home.read_tags) = (None, Vec::new());
        home.stack.reset(View::Home);
        assert!(home.render().text().contains("Read a tag first"));
        home.set_vault_tags(vec![tag.clone()]);
        let text = home.render().text();
        assert!(text.contains(&plain_uid(&tag)), "{text}");
    }

    fn inspect_row(m: &mut Model, key: &str) -> (String, Vec<String>) {
        let at = m.raw_rows().0.iter().position(|kv| kv.key == key).unwrap();
        m.raw_nav.select(at);
        assert!(m.on_key(DeckKey::Enter).is_empty());
        let popup = m.popup.clone().unwrap();
        assert!(m.render().text().contains(&format!("[{}", popup.title)));
        assert!(m.on_key(DeckKey::Soft(4)).is_empty() && m.popup.is_some());
        assert!(m.on_key(DeckKey::Enter).is_empty() && m.popup.is_none());
        assert_eq!((m.view(), m.raw_nav.sel), (View::Raw, at));
        (popup.title.clone(), popup.visible().iter().map(|l| l.text.clone()).collect())
    }

    #[test]
    fn enter_on_a_raw_row_shows_all_of_it() {
        let mut m = ready_model();
        let mut tag = crate::mock_tags()[0].clone();
        tag.signature = Some((0x40..0x60).collect());
        tag.pages_missing = vec![5];
        tag.pages[4] = *b"kali";
        let url = format!("https://example.org/{}", "x".repeat(120));
        tag.ndef[0].summary.clone_from(&url);
        m.push_log("a line of the log that is longer than the panel, with the whole reason in it");
        m.open_raw(tag);

        let (title, lines) = inspect_row(&mut m, "Page 004");
        assert_eq!(title, "Page 004 at 010");
        assert_eq!(lines[0], "010: 6B 61 6C 69 ?? ?? ?? ??  |kali????|");
        assert_eq!(inspect_row(&mut m, "Page 134").1.len(), 8, "the end of the memory");
        for key in ["Sig 0..15", "Sig 16..31"] {
            let (title, lines) = inspect_row(&mut m, key);
            assert_eq!((title.as_str(), lines.len()), ("Signature (32 bytes)", 4));
            assert_eq!(lines[3], "018: 58 59 5A 5B 5C 5D 5E 5F  |XYZ[\\]^_|");
        }
        let (_, lines) = inspect_row(&mut m, "NDEF 00");
        assert!(lines.concat().contains(&url), "{lines:?}");
        let (title, lines) = inspect_row(&mut m, "Log 0");
        assert_eq!(title, "Log 0");
        assert!(lines.join(" ").ends_with("with the whole reason in it"));

        let mut badge = crate::mock_tags()[1].clone();
        badge.mfc_blocks = vec![MfcBlock::known(*b"0123456789ABCDEF")];
        badge.mfc_blocks[0].known_mask = 0xFBFF;
        m.open_raw(badge);
        let (title, lines) = inspect_row(&mut m, "Blk 000");
        assert_eq!(title, "Blk 000");
        assert_eq!(
            lines,
            [
                "000: 30 31 32 33 34 35 36 37  |01234567|",
                "008: 38 39 ?? 42 43 44 45 46  |89?BCDEF|",
            ]
        );
    }

    #[test]
    fn enter_shows_long_content_and_the_bridge_goes_on() {
        let mut m = ready_model();
        let mut tag = crate::mock_tags()[0].clone();
        let url = format!("https://example.org/{}", "x".repeat(120));
        tag.ndef[0].summary.clone_from(&url);
        m.start_read();
        m.record_tag(tag);
        for (row, title) in [(2, "Content"), (3, "Security")] {
            m.summary_nav.select(row);
            assert!(m.on_key(DeckKey::Enter).is_empty());
            let popup = m.popup.clone().unwrap();
            assert_eq!((popup.title.as_str(), m.view()), (title, View::TagSummary));
            let whole: String = popup.lines.iter().map(|l| l.text.as_str()).collect();
            assert_eq!(whole.contains(&url), row == 2, "{whole}");
            m.on_key(DeckKey::Esc);
        }
        m.summary_nav.select(0);
        m.on_key(DeckKey::Enter);
        assert_eq!((m.view(), m.popup.is_none()), (View::Qr, true));

        let mut m = ready_model();
        m.on_key(DeckKey::Soft(1));
        m.set_bridge_state(BridgeState {
            unsupported_notice: Some(cz_cap::pn532::BridgeNotice::MfocPrngUnsupported),
            ..BridgeState::default()
        });
        m.on_key(DeckKey::End);
        assert!(m.on_key(DeckKey::Enter).is_empty() && m.bridging);
        let popup = m.popup.clone().unwrap();
        assert_eq!(popup.title, "Notice");
        let whole: Vec<_> = popup.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            whole.join(" "),
            "Auth failed; mfoc/mfcuk PRNG timing unsupported on ST25R3916"
        );
        m.on_key(DeckKey::Back);
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StopBridge]);
    }

    #[test]
    fn saved_offers_only_what_works() {
        let mut m = ready_model();
        m.set_vault_tags(Vec::new());
        m.on_key(DeckKey::Soft(2));
        assert!(m.render().softkeys[1..].iter().all(|k| !k.usable()));

        let iso15693 = NfcTag {
            protocol: NfcProtocol::NfcV,
            uid: vec![0xE0, 4, 1, 2, 3, 4, 5, 6],
            ..NfcTag::default()
        };
        m.set_vault_tags(vec![iso15693, crate::mock_tags()[0].clone()]);
        let sk = m.render().softkeys;
        assert!(sk[1].usable() && !sk[2].usable() && sk[4].usable());
        assert!(m.render().text().contains("read only"));
        m.on_key(DeckKey::Down);
        assert!(m.render().softkeys[2].usable());
    }

    #[test]
    fn in_a_qr_up_and_down_change_the_record_and_the_hub_gets_it() {
        use crate::an10833::NdefRecord;
        let mut m = ready_model();
        let mut tag = crate::mock_tags()[0].clone();
        tag.ndef = vec![
            NdefRecord {
                kind: "URI".into(),
                summary: "https://kali.org/".to_string() + &"a".repeat(900),
                qr_payload: None,
            },
            NdefRecord {
                kind: "Text".into(),
                summary: "door 7".into(),
                qr_payload: None,
            },
        ];
        m.set_vault_tags(vec![tag.clone()]);
        m.on_key(DeckKey::Soft(2));
        m.on_key(DeckKey::Soft(1));
        m.on_key(DeckKey::Right);
        assert_eq!((m.record_idx, m.qr_frame_idx), (0, 1), "the next part of the same record");
        let pushed = |m: &mut Model| match &m.on_key(DeckKey::Soft(2))[..] {
            [Effect::PushHub(t)] => (t.kind, t.value.clone()),
            other => panic!("{other:?}"),
        };
        assert_eq!(pushed(&mut m), (Kind::Uri, tag.ndef[0].summary.clone()));
        m.on_key(DeckKey::Down);
        assert_eq!((m.record_idx, m.qr_frame_idx), (1, 0));
        assert_eq!(pushed(&mut m), (Kind::Text, "door 7".into()));
        m.on_key(DeckKey::Up);
        assert_eq!(m.record_idx, 0);

        m.selected_tag.as_mut().unwrap().ndef.clear();
        assert_eq!(pushed(&mut m), (Kind::Serial, tag.uid_compact()));
    }

    #[test]
    fn type2_summary_only_scans_captured_pages() {
        let tag = NfcTag {
            protocol: NfcProtocol::NfcA,
            pages: vec![[0; 4]; 5],
            pages_total: usize::MAX,
            ..Default::default()
        };
        assert_eq!(plain_content_summary(&tag), "Partial / locked (no NDEF)");
    }

    #[test]
    fn empty_and_non_ndef_tags_report_accurate_content_summaries() {
        use cz_cap::st25::MfcBlock;

        let mut blank_m1 = NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "MIFARE Classic 1K".into(),
            uid: vec![0x11, 0x22, 0x33, 0x44],
            atqa: Some([0x04, 0x00]),
            sak: Some(0x08),
            mfc_blocks: vec![MfcBlock::known([0u8; 16]); 64],
            sectors_read: 16,
            sectors_total: 16,
            ..Default::default()
        };
        blank_m1.mfc_blocks[0] = MfcBlock::known([0x11, 0x22, 0x33, 0x44, 0x00, 0x08, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        for s in 0..16 {
            blank_m1.mfc_blocks[s * 4 + 3] =
                MfcBlock::known([0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x07, 0x80, 0x69, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        }
        assert_eq!(plain_content_summary(&blank_m1), "No data");
        assert!(!plain_content_summary(&blank_m1).contains("web link"));

        let mut mad_empty_m1 = blank_m1.clone();
        mad_empty_m1.mfc_blocks[1].data[2..4].copy_from_slice(&[0x03, 0xE1]);
        mad_empty_m1.mfc_blocks[4].data[..3].copy_from_slice(&[0x03, 0x00, 0xFE]);
        assert_eq!(plain_content_summary(&mad_empty_m1), "No data");

        let mut data_m1 = blank_m1.clone();
        data_m1.mfc_blocks[4].data[..4].copy_from_slice(b"DOOR");
        assert_eq!(plain_content_summary(&data_m1), "Sector data (no NDEF)");

        let locked_m1 = NfcTag {
            mfc_blocks: vec![MfcBlock::UNKNOWN; 64],
            sectors_read: 0,
            sectors_total: 16,
            ..blank_m1
        };
        assert_eq!(plain_content_summary(&locked_m1), "Locked (custom keys)");

        let mut blank_ntag = NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "NTAG215".into(),
            uid: vec![0x04, 1, 2, 3, 4, 5, 6],
            atqa: Some([0x44, 0x00]),
            sak: Some(0x00),
            pages: vec![[0u8; 4]; 135],
            pages_total: 135,
            ..Default::default()
        };
        blank_ntag.pages[4] = [0x01, 0x03, 0xA0, 0x0C];
        blank_ntag.pages[5] = [0x34, 0x03, 0x00, 0xFE];
        blank_ntag.pages[130] = [0x00, 0x00, 0x00, 0xBD];
        assert_eq!(plain_content_summary(&blank_ntag), "No data");

        let mut raw_ntag = blank_ntag.clone();
        raw_ntag.pages[6] = [0xCA, 0xFE, 0xBA, 0xBE];
        assert_eq!(plain_content_summary(&raw_ntag), "Page data (no NDEF)");

        // 4/135 header-only NTAG (zero user payload pages read) must not claim blank memory.
        let header_only_ntag = NfcTag {
            pages: vec![[0u8; 4]; 4],
            pages_total: 135,
            security: Some("Read-Prot p04".into()),
            ..blank_ntag.clone()
        };
        assert_eq!(
            plain_content_summary(&header_only_ntag),
            "Header only (no user pages)"
        );
        assert_ne!(plain_content_summary(&header_only_ntag), "No data");
        assert_eq!(content_tone(&header_only_ntag), Tone::Warn);

        // Partially read NTAG where unread/locked user pages remain and readable ones are blank.
        let partial_ntag = NfcTag {
            pages: blank_ntag.pages[..20].to_vec(),
            pages_total: 135,
            security: Some("Read-Prot p20".into()),
            ..blank_ntag
        };
        assert_eq!(
            plain_content_summary(&partial_ntag),
            "Partial / locked (no NDEF)"
        );
        assert_ne!(plain_content_summary(&partial_ntag), "No data");
        assert_eq!(content_tone(&partial_ntag), Tone::Warn);

        // 0-sector SAK-identified MIFARE Classic (no sectors read) must not claim blank memory.
        let sak_only_mfc = NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "MIFARE Classic 1K".into(),
            uid: vec![0xAA, 0xBB, 0xCC, 0xDD],
            atqa: Some([0x04, 0x00]),
            sak: Some(0x08),
            mfc_blocks: Vec::new(),
            sectors_read: 0,
            sectors_total: 0,
            ..Default::default()
        };
        assert_eq!(
            plain_content_summary(&sak_only_mfc),
            "UID only (0 sectors read)"
        );
        assert_ne!(plain_content_summary(&sak_only_mfc), "No data");
        assert_eq!(content_tone(&sak_only_mfc), Tone::Warn);

        // Partially readable MIFARE Classic where readable sectors are empty and locked ones remain.
        let mut partial_mfc = NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "MIFARE Classic 1K".into(),
            uid: vec![0x11, 0x22, 0x33, 0x44],
            atqa: Some([0x04, 0x00]),
            sak: Some(0x08),
            mfc_blocks: vec![MfcBlock::UNKNOWN; 64],
            sectors_read: 4,
            sectors_total: 16,
            ..Default::default()
        };
        for blk in &mut partial_mfc.mfc_blocks[..16] {
            *blk = MfcBlock::known([0u8; 16]);
        }
        assert_eq!(
            plain_content_summary(&partial_mfc),
            "Partial / locked (no NDEF)"
        );
        assert_ne!(plain_content_summary(&partial_mfc), "No data");
        assert_eq!(content_tone(&partial_mfc), Tone::Warn);

        let uid_only = NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "ISO14443-3A (SAK 0x01)".into(),
            uid: vec![1, 2, 3, 4],
            sak: Some(0x01),
            ..Default::default()
        };
        assert_eq!(plain_content_summary(&uid_only), "UID only (unread)");
        assert!(!plain_content_summary(&uid_only).contains("No data"));
    }

    #[test]
    fn read_wait_shows_keep_still_progress_without_dashes_and_resets_when_paused() {
        let mut m = ready_model();
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StartPoll]);
        assert_eq!(m.view(), View::ReadWait);
        assert!(m.render().text().contains("Waiting for Tag"));

        m.set_reading(Some(ReadProgress {
            card_type: "MIFARE Classic 1K".into(),
            done: 6,
            total: 16,
            unit: "sec",
        }));
        let reading_txt = m.render().text();
        assert!(reading_txt.contains("Reading Card"), "{reading_txt}");
        assert!(
            reading_txt.contains("Keep card still, reading..."),
            "{reading_txt}"
        );
        assert!(
            reading_txt.contains("MIFARE Classic 1K (6/16 sec)"),
            "{reading_txt}"
        );

        m.note_card_lost();
        assert!(m.reading.is_none());
        assert_eq!(m.toast, "Card moved, hold still");
        assert!(m.render().text().contains("Waiting for Tag"));

        m.set_reading(Some(ReadProgress {
            card_type: "NTAG216".into(),
            done: 64,
            total: 231,
            unit: "pages",
        }));
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StopPoll]);
        assert!(m.reading.is_none());
        assert!(m.render().text().contains("Scanner paused"));
    }

    #[test]
    fn mfc_sector_inspector_decodes_4k_groups_mad_v2_value_blocks_bad_complements_and_hygiene() {
        use cz_cap::mfc_codec::{
            build_mfc_mad_v1, build_mfc_mad_v2, encode_mfc_access_bits, encode_mfc_value_block,
            MAD_AID_NDEF, MAD_KEY_A, MAD_V2_GPB,
        };

        let mut blocks = vec![MfcBlock::known([0u8; 16]); 256];
        let mut aids1 = [0u16; 15];
        aids1[0] = MAD_AID_NDEF;
        aids1[1] = 0x5120;
        let (b1, b2) = build_mfc_mad_v1(0x00, &aids1);
        blocks[1] = MfcBlock::known(b1);
        blocks[2] = MfcBlock::known(b2);
        let mut tr0 = [0xFFu8; 16];
        tr0[..6].copy_from_slice(&MAD_KEY_A);
        tr0[6..10].copy_from_slice(&[0x78, 0x77, 0x88, MAD_V2_GPB]);
        blocks[3] = MfcBlock::known(tr0);
        blocks[3].known_mask = 0x03FF;

        let mut aids2 = [0u16; 23];
        aids2[16] = MAD_AID_NDEF;
        let (b64, b65, b66) = build_mfc_mad_v2(0x00, &aids2);
        blocks[64] = MfcBlock::known(b64);
        blocks[65] = MfcBlock::known(b65);
        blocks[66] = MfcBlock::known(b66);
        let mut tr16 = tr0;
        tr16[9] = 0x00;
        blocks[67] = MfcBlock::known(tr16);
        blocks[67].known_mask = 0x03FF;

        for s in 1..40 {
            if s == 16 {
                continue;
            }
            let (first, cnt) = cz_cap::mfc_codec::mfc_sector_range(s);
            let mut tr = [0xFFu8; 16];
            tr[6..10].copy_from_slice(&[0xFF, 0x07, 0x80, 0x69]);
            blocks[first + cnt - 1] = MfcBlock::known(tr);
        }
        blocks[8] = MfcBlock::known(encode_mfc_value_block(-1250, 0x08));
        blocks[11] = MfcBlock::known([
            0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0x78, 0x77, 0x88, 0x00, 0x12, 0x34, 0x56, 0x78,
            0x9A, 0xBC,
        ]);
        blocks[15].data[6] ^= 0x01;
        for b in &mut blocks[16..20] {
            *b = MfcBlock::UNKNOWN;
        }
        let acc_s32 = encode_mfc_access_bits((0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 1), 0x40);
        let mut tr32 = [0x11u8; 16];
        tr32[6..10].copy_from_slice(&acc_s32);
        blocks[143] = MfcBlock::known(tr32);

        let tag = NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "MIFARE Classic 4K".into(),
            uid: vec![0x04, 0xA0, 0xB1, 0xC2, 0xD3, 0xE4, 0xF5],
            atqa: Some([0x44, 0x00]),
            sak: Some(0x18),
            mfc_blocks: blocks,
            sectors_read: 39,
            sectors_total: 40,
            ..Default::default()
        };

        let mut m = ready_model();
        m.select_tag(tag);
        m.stack.push(View::TagSummary);
        m.summary_nav.select(4);
        assert!(m.on_key(DeckKey::Enter).is_empty());
        assert_eq!(m.view(), View::MfcSectors);

        let top_txt = m.render().text();
        assert!(top_txt.contains("MAD v2 (CRC OK)"), "{top_txt}");
        assert!(top_txt.contains("Val=-1250"), "{top_txt}");
        assert!(top_txt.contains("BAD ACCESS BITS!"), "{top_txt}");
        assert!(top_txt.contains("Locked (??)"), "{top_txt}");

        m.sector_nav.select(0);
        m.on_key(DeckKey::Enter);
        let hyg_lines: String = m
            .popup
            .take()
            .unwrap()
            .lines
            .into_iter()
            .map(|l| l.text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(hyg_lines.contains("User known keys (2): S02, S32"), "{hyg_lines}");
        assert!(hyg_lines.contains("Locked sectors (1): S04"), "{hyg_lines}");
        assert!(hyg_lines.contains("Corrupted access bits (1): S03"), "{hyg_lines}");

        m.sector_nav.select(1);
        m.on_key(DeckKey::Enter);
        let mad_lines: String = m
            .popup
            .take()
            .unwrap()
            .lines
            .into_iter()
            .map(|l| l.text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(mad_lines.contains("MAD1 CRC-8: VALID") && mad_lines.contains("MAD2 CRC-8: VALID"), "{mad_lines}");
        assert!(mad_lines.contains("S01: NFC Forum NDEF (0xE103)"), "{mad_lines}");
        assert!(mad_lines.contains("S02: Custom AID 0x5120"), "{mad_lines}");

        m.sector_nav.select(2 + 32);
        m.on_key(DeckKey::Enter);
        let s32_lines: String = m
            .popup
            .take()
            .unwrap()
            .lines
            .into_iter()
            .map(|l| l.text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(s32_lines.contains("B0..4: Transport"), "{s32_lines}");
        assert!(s32_lines.contains("B5..9: R:A|B W:B"), "{s32_lines}");
        assert!(s32_lines.contains("B10..14: Val Dec:A|B Inc:B"), "{s32_lines}");
    }

    #[test]
    fn keyring_keyboard_input_and_m1_dump_diff_workflow() {
        use cz_cap::mfc_codec::encode_mfc_value_block;

        let mut m = ready_model();
        m.home_nav.select(4);
        assert_eq!(m.on_key(DeckKey::Enter), vec![Effect::ReloadKeyring]);
        assert_eq!(m.view(), View::Keyring);

        let eff = m.on_key(DeckKey::Soft(4));
        assert!(matches!(&eff[..], [Effect::OpenInput { .. }]));
        assert!(m.on_input_accepted("BADKEY999".into()).is_empty());
        assert!(!m.toast.contains("BADKEY"));

        m.on_key(DeckKey::Soft(4));
        assert!(m.on_input_accepted("FFFFFFFFFFFF".into()).is_empty());
        assert_eq!(m.toast, "Already in public keys");

        m.on_key(DeckKey::Soft(4));
        let add_eff = m.on_input_accepted("13579BDF2468".into());
        assert_eq!(add_eff, vec![Effect::AddUserKey([0x13, 0x57, 0x9B, 0xDF, 0x24, 0x68])]);
        m.set_keyring(LoadedKeyring {
            managed_keys: vec![[0x13, 0x57, 0x9B, 0xDF, 0x24, 0x68]],
            ..Default::default()
        });
        let kr_txt = m.render().text();
        assert!(kr_txt.contains("********2468") && !kr_txt.contains("13579B"), "{kr_txt}");
        assert_eq!(m.on_key(DeckKey::Soft(2)), vec![Effect::DeleteUserKey(0)]);

        let mut base = crate::mock_tags()[1].clone();
        base.source_file = Some("before.nfc".into());
        base.mfc_blocks[4] = MfcBlock::known(encode_mfc_value_block(500, 4));
        let mut updated = base.clone();
        updated.source_file = None;
        updated.mfc_blocks[4] = MfcBlock::known(encode_mfc_value_block(465, 4));
        updated.mfc_blocks[8] = MfcBlock::UNKNOWN;
        updated.mfc_blocks[9] = MfcBlock::UNKNOWN;
        updated.mfc_blocks[10] = MfcBlock::UNKNOWN;
        updated.mfc_blocks[11] = MfcBlock::UNKNOWN;

        m.stack.reset(View::Home);
        m.set_vault_tags(vec![base]);
        m.open_mfc_sectors(updated);
        assert_eq!(m.view(), View::MfcSectors);
        assert_eq!(m.on_key(DeckKey::Soft(2)), vec![Effect::ReloadVault]);
        assert_eq!(m.view(), View::MfcDiffPick);
        assert!(m.render().text().contains("before.nfc"));

        assert!(m.on_key(DeckKey::Enter).is_empty());
        assert_eq!(m.view(), View::MfcDiff);
        let diff_txt = m.render().text();
        assert!(
            diff_txt.contains("1 blocks differ across 1 sectors (1 locked skipped)"),
            "{diff_txt}"
        );
        assert!(diff_txt.contains("Val 500 -> 465 (-35)"), "{diff_txt}");

        assert!(m.on_key(DeckKey::Enter).is_empty());
        let popup_txt: String = m
            .popup
            .take()
            .unwrap()
            .lines
            .into_iter()
            .map(|l| l.text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(popup_txt.contains("Value: 500 -> 465 (delta -35)"), "{popup_txt}");
        assert!(popup_txt.contains("Old (before.nfc):") && popup_txt.contains("New (Live"), "{popup_txt}");
    }

    #[test]
    fn mfc_write_composer_confirm_gate_passive_interlock_and_anti_brick_guards() {
        use cz_cap::mfc_codec::MfcSize;

        let mut m = ready_model();
        let mut tag_4k = crate::mock_tags()[1].clone();
        tag_4k.card_type = "MIFARE Classic 4K".into();
        tag_4k.sak = Some(0x18);
        tag_4k.mfc_blocks.resize(256, MfcBlock::known([0u8; 16]));
        tag_4k.sectors_read = 40;
        tag_4k.sectors_total = 40;
        m.select_tag(tag_4k.clone());

        m.set_passive(true);
        m.home_nav.select(6);
        assert!(m.on_key(DeckKey::Enter).is_empty());
        assert_eq!(m.view(), View::Home);
        assert_eq!(m.toast, "Blocked: Passive ON");
        m.open_mfc_sectors(tag_4k);
        assert!(m.render().softkeys[3].locked);
        assert!(m.on_key(DeckKey::Soft(3)).is_empty());
        assert_eq!(m.view(), View::MfcSectors);

        m.set_passive(false);
        assert!(m.on_key(DeckKey::Soft(3)).is_empty());
        assert_eq!(m.view(), View::MfcWrite);

        m.write_nav.select(1);
        m.on_key(DeckKey::Right);
        assert_eq!(m.write_draft.ndef_kind, NdefComposeKind::Text);
        m.write_nav.select(2);
        assert!(matches!(
            &m.on_key(DeckKey::Enter)[..],
            [Effect::OpenInput { .. }]
        ));
        m.on_input_accepted("Hello M1 NDEF".into());
        assert_eq!(m.write_draft.text, "Hello M1 NDEF");

        m.write_nav.select(1);
        m.on_key(DeckKey::Right);
        assert_eq!(m.write_draft.ndef_kind, NdefComposeKind::Wifi);
        m.write_nav.select(2);
        m.on_key(DeckKey::Enter);
        m.on_input_accepted("CardputerAP".into());
        m.write_nav.select(3);
        m.on_key(DeckKey::Enter);
        m.on_input_accepted("wpa2pass123".into());
        assert!(m.render().text().contains("11 char(s) set"));

        m.write_nav.select(1);
        m.on_key(DeckKey::Right);
        assert_eq!(m.write_draft.ndef_kind, NdefComposeKind::Loaded);
        let loaded_txt = m.render().text();
        assert!(loaded_txt.contains("URI: https://kali.org"), "{loaded_txt}");

        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        assert_eq!(m.view(), View::MfcWriteConfirm);
        assert!(!m.writing);
        assert!(m.on_key(DeckKey::Enter).is_empty());
        assert!(m.popup.take().is_some());
        assert!(!m.writing);

        m.set_passive(true);
        assert!(m.render().softkeys[4].locked);
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        assert!(!m.writing);
        m.set_passive(false);

        let start_eff = m.on_key(DeckKey::Soft(4));
        assert!(matches!(
            &start_eff[..],
            [Effect::StartWrite(MfcWriteJob::FormatNdef { .. })]
        ));
        assert!(m.writing);
        assert!(m.render().keep_awake);

        m.on_write_progress(MfcWriteProgress {
            card_type: "MIFARE Classic 4K".into(),
            sector: 1,
            block: 5,
            done_blocks: 2,
            total_blocks: 7,
            phase: "Verifying",
        });
        assert!(m.render().text().contains("Verifying S01 B005 (2/7)"));

        assert_eq!(m.set_passive(true), vec![Effect::StopWrite]);
        assert!(!m.writing);
        assert!(!m.render().keep_awake);
        assert!(m.render().text().contains("Passive mode is on"));
        m.set_passive(false);

        m.on_key(DeckKey::Soft(4));
        assert!(m.writing);
        m.on_write_finished(Err(MfcWriteError::TagLost {
            sector: 1,
            block: 6,
            done_blocks: 2,
            total_blocks: 7,
        }));
        let lost_txt = m.render().text();
        assert!(
            lost_txt.contains("Tag lost at S01 B006 (2/7 blks done)"),
            "{lost_txt}"
        );

        m.on_write_finished(Err(MfcWriteError::VerifyMismatch {
            sector: 1,
            block: 5,
        }));
        assert!(m
            .render()
            .text()
            .contains("Read-after-write mismatch at S01 B005"));

        m.on_key(DeckKey::Back);
        assert_eq!(m.view(), View::MfcWrite);
        m.on_key(DeckKey::Soft(1));
        assert_eq!(m.write_draft.mode, MfcWriteMode::WriteDataBlock);

        m.write_nav.select(1);
        assert_eq!(m.write_draft.block, 4);
        m.on_key(DeckKey::Left);
        assert_eq!(m.write_draft.block, 2);
        m.on_key(DeckKey::Left);
        assert_eq!(m.write_draft.block, 1);
        m.on_key(DeckKey::Left);
        assert_eq!(m.write_draft.block, 254);

        for (bad_input, needle) in [
            ("0", "Block 0 (manufacturer) is write-banned"),
            ("3", "Sector 00 trailer"),
            ("143", "Sector 32 trailer"),
        ] {
            m.on_key(DeckKey::Enter);
            assert!(m.on_input_accepted(bad_input.into()).is_empty());
            assert!(m.toast.contains(needle), "got toast: {}", m.toast);
            assert_eq!(m.write_draft.block, 254);
        }
        assert!(
            MfcWriteJob::WriteDataBlock {
                expected_uid: None,
                block: 0,
                data: [0; 16],
                preview: String::new(),
            }
            .validate()
            .is_err()
        );
        assert!(
            MfcWriteJob::WriteDataBlock {
                expected_uid: None,
                block: 143,
                data: [0; 16],
                preview: String::new(),
            }
            .validate()
            .is_err()
        );

        m.on_key(DeckKey::Enter);
        m.on_input_accepted("128".into());
        assert_eq!(m.write_draft.block, 128);
        m.write_nav.select(2);
        m.on_key(DeckKey::Right);
        m.write_nav.select(3);
        m.on_key(DeckKey::Enter);
        m.on_input_accepted("-4200".into());
        m.write_nav.select(5);
        m.on_key(DeckKey::Right);
        assert!(m.write_draft.lock_uid);

        m.on_key(DeckKey::Soft(4));
        assert_eq!(m.view(), View::MfcWriteConfirm);
        let eff = m.on_key(DeckKey::Soft(4));
        let [Effect::StartWrite(MfcWriteJob::WriteDataBlock {
            expected_uid,
            block,
            data,
            ..
        })] = &eff[..]
        else {
            panic!("expected WriteDataBlock job, got {eff:?}");
        };
        assert_eq!(expected_uid.as_deref(), Some(&[0xDE, 0xAD, 0xBE, 0xEF][..]));
        assert_eq!(*block, 128);
        assert_eq!(
            cz_cap::mfc_codec::decode_mfc_value_block(data),
            Some(cz_cap::mfc_codec::MfcValueBlock {
                value: -4200,
                addr: 4
            })
        );

        m.on_write_finished(Ok(MfcWriteReport {
            size: MfcSize::Classic4K,
            uid: vec![0xDE, 0xAD, 0xBE, 0xEF],
            sectors_touched: 1,
            blocks_written: 1,
            summary: "Verified S32 B128 (16 B)".into(),
        }));
        assert!(m.render().text().contains("Verified S32 B128 (16 B)"));
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        assert_eq!(m.view(), View::MfcSectors);
    }
}
