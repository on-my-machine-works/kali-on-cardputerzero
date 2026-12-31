use cz_cap::mfc_codec::{
    encode_mfc_value_block, encode_ndef_text, encode_ndef_uri, encode_ndef_wsc_wifi,
    mfc_block_to_sector, mfc_is_trailer_block, wrap_ndef_tlv, MfcSize,
};
use cz_cap::mfc_write::{MfcWriteError, MfcWriteProgress, MfcWriteReport};
use cz_cap::nfc_fmt::tag_to_ndef;
use cz_cap::st25::{format_hex_spaced, NfcTag};
use cz_kit::geometry::fit_px;
use cz_kit::model::{Kv, Tone};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MfcWriteMode {
    FormatNdef,
    WriteDataBlock,
}

impl MfcWriteMode {
    pub const fn toggle(self) -> Self {
        match self {
            Self::FormatNdef => Self::WriteDataBlock,
            Self::WriteDataBlock => Self::FormatNdef,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::FormatNdef => "< Format NDEF (MAD) >",
            Self::WriteDataBlock => "< Safe Block Write >",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NdefComposeKind {
    Url,
    Text,
    Wifi,
    Loaded,
}

impl NdefComposeKind {
    pub const fn step(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Url, true) => Self::Text,
            (Self::Text, true) => Self::Wifi,
            (Self::Wifi, true) => Self::Loaded,
            (Self::Loaded, true) => Self::Url,
            (Self::Url, false) => Self::Loaded,
            (Self::Text, false) => Self::Url,
            (Self::Wifi, false) => Self::Text,
            (Self::Loaded, false) => Self::Wifi,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Url => "< URL >",
            Self::Text => "< Plain Text >",
            Self::Wifi => "< Wi-Fi (WSC) >",
            Self::Loaded => "< Loaded NDEF >",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BlockDataKind {
    RawHex,
    ValueBlock,
}

impl BlockDataKind {
    pub const fn toggle(self) -> Self {
        match self {
            Self::RawHex => Self::ValueBlock,
            Self::ValueBlock => Self::RawHex,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::RawHex => "< Raw 16B Hex >",
            Self::ValueBlock => "< Value Block (i32) >",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MfcWriteJob {
    FormatNdef {
        expected_uid: Option<Vec<u8>>,
        ndef_msg: Vec<u8>,
        tlv_len: usize,
        preview: String,
    },
    WriteDataBlock {
        expected_uid: Option<Vec<u8>>,
        block: u8,
        data: [u8; 16],
        preview: String,
    },
}

impl MfcWriteJob {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::FormatNdef { ndef_msg, .. } => {
                wrap_ndef_tlv(ndef_msg).map(drop)
            }
            Self::WriteDataBlock { block, .. } => {
                if *block == 0 {
                    return Err("Refused: Block 0 (manufacturer) is write-banned".into());
                }
                if mfc_is_trailer_block(usize::from(*block)) {
                    let (sec, _, _) = mfc_block_to_sector(usize::from(*block));
                    return Err(format!(
                        "Refused: Block {block} is Sector {sec:02} trailer"
                    ));
                }
                Ok(())
            }
        }
    }

    pub fn action_title(&self) -> String {
        match self {
            Self::FormatNdef { tlv_len, .. } => format!("Format NDEF ({tlv_len} B TLV + MAD)"),
            Self::WriteDataBlock { block, .. } => {
                let (sec, off, _) = mfc_block_to_sector(usize::from(*block));
                format!("Write Data S{sec:02} B{block:03} (off {off})")
            }
        }
    }

    pub fn preview(&self) -> &str {
        match self {
            Self::FormatNdef { preview, .. } | Self::WriteDataBlock { preview, .. } => preview,
        }
    }

    pub fn target_uid(&self) -> Option<&[u8]> {
        match self {
            Self::FormatNdef { expected_uid, .. } | Self::WriteDataBlock { expected_uid, .. } => {
                expected_uid.as_deref()
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MfcWriteExecState {
    Confirm,
    Running(Option<MfcWriteProgress>),
    Done(Result<MfcWriteReport, MfcWriteError>),
}

#[derive(Clone, Debug)]
pub struct MfcWriteDraft {
    pub mode: MfcWriteMode,
    pub ndef_kind: NdefComposeKind,
    pub url: String,
    pub text: String,
    pub wifi_ssid: String,
    pub wifi_pass: String,
    pub block: u8,
    pub block_kind: BlockDataKind,
    pub raw_hex: [u8; 16],
    pub value_i32: i32,
    pub value_addr: u8,
    pub lock_uid: bool,
}

impl Default for MfcWriteDraft {
    fn default() -> Self {
        Self {
            mode: MfcWriteMode::FormatNdef,
            ndef_kind: NdefComposeKind::Url,
            url: "https://kali.org".into(),
            text: "CardputerZero".into(),
            wifi_ssid: "KaliLab".into(),
            wifi_pass: String::new(),
            block: 4,
            block_kind: BlockDataKind::RawHex,
            raw_hex: [0u8; 16],
            value_i32: 100,
            value_addr: 4,
            lock_uid: false,
        }
    }
}

pub fn parse_16_byte_hex_input(input: &str) -> Result<[u8; 16], &'static str> {
    let cleaned: String = input
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !matches!(c, ':' | '-'))
        .collect();
    if cleaned.len() != 32 || !cleaned.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Need 32 hex digits (16 bytes)");
    }
    let mut out = [0u8; 16];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&cleaned[i * 2..i * 2 + 2], 16)
            .map_err(|_| "Need 32 hex digits (16 bytes)")?;
    }
    Ok(out)
}

impl MfcWriteDraft {
    pub fn max_blocks_for(tag: Option<&NfcTag>) -> usize {
        tag.and_then(MfcSize::detect)
            .map_or(256, MfcSize::blocks)
    }

    pub fn step_safe_block(&mut self, forward: bool, max_blocks: usize) {
        let cap = max_blocks.clamp(4, 256);
        let mut cur = usize::from(self.block).min(cap - 1);
        for _ in 0..cap {
            cur = if forward {
                if cur + 1 >= cap { 1 } else { cur + 1 }
            } else if cur <= 1 {
                cap - 2
            } else {
                cur - 1
            };
            if cur != 0 && !mfc_is_trailer_block(cur) {
                self.block = cur as u8;
                return;
            }
        }
    }

    pub fn set_block_checked(&mut self, block: usize, max_blocks: usize) -> Result<(), String> {
        let cap = max_blocks.clamp(4, 256);
        if block == 0 {
            return Err("Refused: Block 0 (manufacturer) is write-banned".into());
        }
        if block >= cap {
            return Err(format!("Block must be 1..{}", cap - 1));
        }
        if mfc_is_trailer_block(block) {
            let (sec, _, _) = mfc_block_to_sector(block);
            return Err(format!(
                "Refused: Block {block} is Sector {sec:02} trailer"
            ));
        }
        self.block = block as u8;
        Ok(())
    }

    pub fn build_ndef_bytes(&self, loaded_source: Option<&NfcTag>) -> Result<(Vec<u8>, String), String> {
        match self.ndef_kind {
            NdefComposeKind::Url => {
                let msg = encode_ndef_uri(&self.url)?;
                Ok((msg, format!("URL: {}", self.url.trim())))
            }
            NdefComposeKind::Text => {
                let msg = encode_ndef_text("en", &self.text)?;
                Ok((msg, format!("Text: {}", self.text)))
            }
            NdefComposeKind::Wifi => {
                let msg = encode_ndef_wsc_wifi(&self.wifi_ssid, &self.wifi_pass)?;
                let sec = if self.wifi_pass.is_empty() { "Open" } else { "WPA2" };
                Ok((msg, format!("Wi-Fi: {} ({sec})", self.wifi_ssid.trim())))
            }
            NdefComposeKind::Loaded => {
                let Some(tag) = loaded_source else {
                    return Err("No loaded tag with NDEF".into());
                };
                let msg = tag_to_ndef(tag)?;
                let summary = tag
                    .ndef
                    .first()
                    .map(|r| format!("{}: {}", r.kind, r.summary))
                    .unwrap_or_else(|| format!("Loaded NDEF ({} B)", msg.len()));
                Ok((msg, summary))
            }
        }
    }

    pub fn build_job(
        &self,
        active_m1: Option<&NfcTag>,
        loaded_ndef: Option<&NfcTag>,
    ) -> Result<MfcWriteJob, String> {
        let expected_uid = if self.lock_uid {
            active_m1
                .filter(|t| MfcSize::detect(t).is_some() && !t.uid.is_empty())
                .map(|t| t.uid.clone())
        } else {
            None
        };

        let job = match self.mode {
            MfcWriteMode::FormatNdef => {
                let (ndef_msg, preview) = self.build_ndef_bytes(loaded_ndef)?;
                let tlv = wrap_ndef_tlv(&ndef_msg)?;
                MfcWriteJob::FormatNdef {
                    expected_uid,
                    ndef_msg,
                    tlv_len: tlv.len(),
                    preview,
                }
            }
            MfcWriteMode::WriteDataBlock => {
                let max_blks = Self::max_blocks_for(active_m1);
                if self.block == 0 {
                    return Err("Refused: Block 0 (manufacturer) is write-banned".into());
                }
                if usize::from(self.block) >= max_blks {
                    return Err(format!("Block {} exceeds tag ({max_blks} blks)", self.block));
                }
                if mfc_is_trailer_block(usize::from(self.block)) {
                    let (sec, _, _) = mfc_block_to_sector(usize::from(self.block));
                    return Err(format!(
                        "Refused: Block {} is Sector {sec:02} trailer",
                        self.block
                    ));
                }
                let (data, preview) = match self.block_kind {
                    BlockDataKind::RawHex => (
                        self.raw_hex,
                        format!("Hex: {}", format_hex_spaced(&self.raw_hex[..8])),
                    ),
                    BlockDataKind::ValueBlock => (
                        encode_mfc_value_block(self.value_i32, self.value_addr),
                        format!("Value: {} (addr 0x{:02X})", self.value_i32, self.value_addr),
                    ),
                };
                MfcWriteJob::WriteDataBlock {
                    expected_uid,
                    block: self.block,
                    data,
                    preview,
                }
            }
        };
        job.validate()?;
        Ok(job)
    }

    pub fn form_rows(
        &self,
        active_m1: Option<&NfcTag>,
        loaded_ndef: Option<&NfcTag>,
    ) -> Vec<Kv> {
        let m1_uid = active_m1
            .filter(|t| MfcSize::detect(t).is_some() && !t.uid.is_empty())
            .map(|t| {
                t.uid
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(":")
            });
        let target_txt = match (self.lock_uid, m1_uid) {
            (true, Some(u)) => format!("< Lock UID {u} >"),
            (_, Some(u)) => format!("< Any M1 (cur {u}) >"),
            _ => "Any MIFARE Classic 1K / 4K".into(),
        };

        let mut rows = vec![Kv::new("Mode", self.mode.label()).tone(Tone::Accent)];
        match self.mode {
            MfcWriteMode::FormatNdef => {
                rows.push(Kv::new("Payload", self.ndef_kind.label()).tone(Tone::Accent));
                match self.ndef_kind {
                    NdefComposeKind::Url => {
                        rows.push(Kv::new("URL", fit_px(&self.url, 240)));
                    }
                    NdefComposeKind::Text => {
                        rows.push(Kv::new("Text", fit_px(&self.text, 240)));
                    }
                    NdefComposeKind::Wifi => {
                        rows.push(Kv::new("SSID", fit_px(&self.wifi_ssid, 240)));
                        let pw = if self.wifi_pass.is_empty() {
                            "(Open / no password)".into()
                        } else {
                            format!("{} char(s) set", self.wifi_pass.chars().count())
                        };
                        rows.push(Kv::new("Wi-Fi Key", pw));
                    }
                    NdefComposeKind::Loaded => {
                        let src = match self.build_ndef_bytes(loaded_ndef) {
                            Ok((msg, sum)) => fit_px(&format!("{} ({} B)", sum, msg.len()), 240),
                            Err(e) => fit_px(&e, 240),
                        };
                        rows.push(Kv::new("Source", src));
                    }
                }
                let size_txt = match self
                    .build_ndef_bytes(loaded_ndef)
                    .and_then(|(m, _)| wrap_ndef_tlv(&m))
                {
                    Ok(tlv) => {
                        let secs = tlv.len().div_ceil(48).max(1);
                        format!("{} B TLV (~{} NDEF sec + MAD)", tlv.len(), secs)
                    }
                    Err(e) => fit_px(&e, 240),
                };
                rows.push(Kv::new("Layout", size_txt).tone(Tone::Ok));
                rows.push(Kv::new("Target", fit_px(&target_txt, 240)));
                rows.push(
                    Kv::new("Guards", "Blk 0 ban | Safe trailer | R-after-W").tone(Tone::Dim),
                );
            }
            MfcWriteMode::WriteDataBlock => {
                let (sec, off, _) = mfc_block_to_sector(usize::from(self.block));
                rows.push(
                    Kv::new(
                        "Block",
                        format!("< Blk {:03} (Sec {sec:02} off {off}) >", self.block),
                    )
                    .tone(Tone::Accent),
                );
                rows.push(Kv::new("Encoding", self.block_kind.label()).tone(Tone::Accent));
                match self.block_kind {
                    BlockDataKind::RawHex => {
                        rows.push(Kv::new(
                            "Hex 0..15",
                            fit_px(&format_hex_spaced(&self.raw_hex), 240),
                        ));
                    }
                    BlockDataKind::ValueBlock => {
                        rows.push(Kv::new("Value", format!("< {} >", self.value_i32)));
                        rows.push(Kv::new(
                            "Addr",
                            format!("< 0x{:02X} ({}) >", self.value_addr, self.value_addr),
                        ));
                    }
                }
                rows.push(Kv::new("Target", fit_px(&target_txt, 240)));
                rows.push(
                    Kv::new("Guards", "Blk 0 & trailer ban | R-after-W").tone(Tone::Dim),
                );
            }
        }
        rows
    }
}

pub fn format_16_byte_hex_compact(bytes: &[u8; 16]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

pub fn write_error_hint(err: &MfcWriteError) -> &'static str {
    match err {
        MfcWriteError::NoTagInField | MfcWriteError::TagLost { .. } => {
            "Hold M1 card steady on Cap and press 8 Retry"
        }
        MfcWriteError::AuthFailed { .. } => "Add sector key in M1 Keyring, then retry",
        MfcWriteError::VerifyMismatch { .. } => {
            "Read-after-write failed, inspect tag before retry"
        }
        MfcWriteError::PassiveBlocked => "Turn Passive mode off before writing",
        MfcWriteError::WriteDenied { .. } | MfcWriteError::UnsafeTrailer(_) => {
            "Sector permissions refuse write"
        }
        _ => "Check target M1 card and parameters",
    }
}

pub fn build_write_confirm_rows(
    job: Option<&MfcWriteJob>,
    exec: &MfcWriteExecState,
) -> (&'static str, Vec<Kv>) {
    let Some(job) = job else {
        return ("M1 Write", vec![Kv::new("Status", "No write job staged")]);
    };
    let target_str = match job.target_uid() {
        Some(uid) => {
            let u = uid
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(":");
            format!("UID locked: {u}")
        }
        None => "Hold M1 tag on Cap (any UID)".into(),
    };
    match exec {
        MfcWriteExecState::Confirm => (
            "Confirm M1 Tag Write",
            vec![
                Kv::new("Action", fit_px(&job.action_title(), 236)).tone(Tone::Accent),
                Kv::new("Payload", fit_px(job.preview(), 236)),
                Kv::new("Target", fit_px(&target_str, 236)),
                Kv::new("Safety", "Blk 0 banned | Read-after-write").tone(Tone::Ok),
                Kv::new("Gate", "Press 8 Confirm to transmit RF").tone(Tone::Warn),
            ],
        ),
        MfcWriteExecState::Running(prog) => {
            let step = match prog {
                Some(p) => fit_px(&format!("{} ({})", p.summary(), p.card_type), 236),
                None => "Waiting for M1 tag on Cap...".into(),
            };
            (
                "Writing M1 Tag",
                vec![
                    Kv::new("Prompt", "Hold card still until verify ends").tone(Tone::Warn),
                    Kv::new("Action", fit_px(&job.action_title(), 236)),
                    Kv::new("Step", step).tone(Tone::Ok),
                    Kv::new("Field", "Active write + read-after-write").tone(Tone::Ok),
                ],
            )
        }
        MfcWriteExecState::Done(Ok(rep)) => {
            let uid = rep
                .uid
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(":");
            (
                "Write Verified",
                vec![
                    Kv::new("Result", fit_px(&rep.summary, 236)).tone(Tone::Ok),
                    Kv::new("Card", fit_px(&format!("{} ({uid})", rep.size.card_type()), 236))
                        .tone(Tone::Accent),
                    Kv::new(
                        "Verified",
                        format!(
                            "{} blk(s) across {} sector(s)",
                            rep.blocks_written, rep.sectors_touched
                        ),
                    )
                    .tone(Tone::Ok),
                    Kv::new("Payload", fit_px(job.preview(), 236)),
                ],
            )
        }
        MfcWriteExecState::Done(Err(err)) => (
            "Write Stopped",
            vec![
                Kv::new("Error", err.to_string()).tone(Tone::Bad),
                Kv::new("Action", fit_px(&job.action_title(), 236)),
                Kv::new("Hint", write_error_hint(err)).tone(Tone::Warn),
            ],
        ),
    }
}
