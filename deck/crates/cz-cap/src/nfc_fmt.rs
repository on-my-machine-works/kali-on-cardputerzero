//! Tag files: Flipper NFC (`.nfc`), binary dumps (`.mfd`), and NDEF messages (`.ndef`).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::atomic_write_private;
use crate::mfc_codec::MfcSize;
use crate::nfc_deep::{
    extract_ndef_from_classic_blocks, summarize_type2_security, MAX_TYPE4_NDEF_BYTES,
};
use crate::st25::{
    extract_ndef_from_pages, extract_ndef_from_tlv_stream, format_hex_spaced,
    parse_ndef_from_pages, parse_ndef_records, MfcBlock, NfcProtocol, NfcTag,
};

const MAX_NFC_FILE_BYTES: u64 = 65_536;
const MAX_NFC_PAGES: usize = 1024;
const MFD_MINI_BYTES: usize = 20 * 16;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NfcFormat {
    FlipperNfc,
    Mfd,
    Ndef,
}

impl NfcFormat {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
            "nfc" => Some(Self::FlipperNfc),
            "mfd" | "bin" | "dmp" => Some(Self::Mfd),
            "ndef" => Some(Self::Ndef),
            _ => None,
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        path.extension().and_then(|e| e.to_str()).and_then(Self::parse)
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::FlipperNfc => "nfc",
            Self::Mfd => "mfd",
            Self::Ndef => "ndef",
        }
    }
}

fn parse_hex_bytes(s: &str) -> Vec<u8> {
    s.split_whitespace()
        .filter_map(|t| {
            if t == "??" {
                Some(0x00)
            } else {
                u8::from_str_radix(t, 16).ok()
            }
        })
        .collect()
}

fn parse_mfc_block_line(s: &str) -> Option<MfcBlock> {
    let mut data = [0u8; 16];
    let mut mask = 0u16;
    let mut count = 0usize;
    for tok in s.split_whitespace() {
        if count >= 16 {
            return None;
        }
        if tok == "??" {
            data[count] = 0;
        } else {
            data[count] = u8::from_str_radix(tok, 16).ok()?;
            mask |= 1u16 << count;
        }
        count += 1;
    }
    (count == 16).then_some(MfcBlock {
        data,
        known_mask: mask,
    })
}

fn is_ntag_or_ultralight(card_type: &str) -> bool {
    let lower = card_type.to_ascii_lowercase();
    lower.contains("ntag") || lower.contains("ultralight")
}

fn is_mifare_classic_type(card_type: &str, sak: Option<u8>, has_blocks: bool) -> bool {
    let lower = card_type.to_ascii_lowercase();
    has_blocks
        || lower.contains("classic")
        || lower.contains("mifare mini")
        || lower.contains("infineon mifare")
        || matches!(sak, Some(0x08 | 0x09 | 0x18 | 0x28 | 0x38 | 0x88))
}

fn mfc_subtype_label(blocks_len: usize, sak: Option<u8>, card_type: &str) -> &'static str {
    if let Some(sz) = MfcSize::from_blocks_len(blocks_len)
        .or_else(|| MfcSize::from_subtype_str(card_type))
        .or_else(|| sak.and_then(MfcSize::from_sak))
    {
        sz.short_label()
    } else {
        "1K"
    }
}

pub fn format_flipper_nfc(tag: &NfcTag) -> String {
    let mut out = String::new();
    out.push_str("Filetype: Flipper NFC device\n");
    out.push_str("Version: 4\n");
    let mfc = tag.protocol == NfcProtocol::NfcA
        && is_mifare_classic_type(&tag.card_type, tag.sak, !tag.mfc_blocks.is_empty());
    let ntag_ul =
        !mfc && tag.protocol == NfcProtocol::NfcA && is_ntag_or_ultralight(&tag.card_type);
    if mfc {
        out.push_str("Device type: Mifare Classic\n");
    } else if ntag_ul {
        out.push_str("Device type: NTAG/Ultralight\n");
    } else {
        out.push_str(&format!("Device type: {}\n", tag.card_type));
    }
    out.push_str(&format!("UID: {}\n", tag.uid_hex()));

    match tag.protocol {
        NfcProtocol::NfcA => {
            if let Some(atqa) = tag.atqa {
                out.push_str(&format!("ATQA: {:02X} {:02X}\n", atqa[0], atqa[1]));
            }
            if let Some(sak) = tag.sak {
                out.push_str(&format!("SAK: {sak:02X}\n"));
            }
            if mfc {
                let sub = mfc_subtype_label(tag.mfc_blocks.len(), tag.sak, &tag.card_type);
                out.push_str(&format!("Mifare Classic type: {sub}\n"));
                out.push_str("Data format version: 2\n");
                for (idx, blk) in tag.mfc_blocks.iter().enumerate() {
                    out.push_str(&format!("Block {idx}: {}\n", blk.format_hex()));
                }
            } else {
                if ntag_ul {
                    out.push_str("Data format version: 2\n");
                    out.push_str(&format!("NTAG/Ultralight type: {}\n", tag.card_type));
                    if let Some(sig) = &tag.signature {
                        if sig.len() == 32 {
                            out.push_str(&format!("Signature: {}\n", format_hex_spaced(sig)));
                        }
                    }
                    if let Some(cnt) = tag.counter {
                        out.push_str(&format!("Counter 2: {cnt}\n"));
                    }
                }
                if let Some(ats) = &tag.ats {
                    if !ats.is_empty() {
                        out.push_str(&format!("ATS: {}\n", format_hex_spaced(ats)));
                    }
                }
                if !tag.pages.is_empty() {
                    let total = tag.pages_total.max(tag.pages.len());
                    out.push_str(&format!("Pages total: {total}\n"));
                    out.push_str(&format!("Pages read: {}\n", tag.pages_read()));
                    let known = |(idx, _): &(usize, _)| !tag.pages_missing.contains(idx);
                    for (idx, p) in tag.pages.iter().enumerate().filter(known) {
                        out.push_str(&format!("Page {idx}: {}\n", format_hex_spaced(p)));
                    }
                } else if !tag.ndef_raw.is_empty() {
                    out.push_str(&format!("NDEF: {}\n", format_hex_spaced(&tag.ndef_raw)));
                }
            }
        }
        NfcProtocol::NfcB => {
            if let Some(pupi) = tag.pupi {
                out.push_str(&format!("PUPI: {}\n", format_hex_spaced(&pupi)));
            }
            if let Some(app) = tag.app_data {
                out.push_str(&format!("Application Data: {}\n", format_hex_spaced(&app)));
            }
            if let Some(pi) = tag.prot_info {
                out.push_str(&format!("Protocol Info: {}\n", format_hex_spaced(&pi)));
            }
            if !tag.ndef_raw.is_empty() {
                out.push_str(&format!("NDEF: {}\n", format_hex_spaced(&tag.ndef_raw)));
            }
        }
        NfcProtocol::NfcF => {
            if let Some(idm) = tag.idm {
                out.push_str(&format!("IDm: {}\n", format_hex_spaced(&idm)));
            }
            if let Some(pmm) = tag.pmm {
                out.push_str(&format!("PMm: {}\n", format_hex_spaced(&pmm)));
            }
        }
        NfcProtocol::NfcV => {
            if let Some(dsfid) = tag.dsfid {
                out.push_str(&format!("DSFID: {dsfid:02X}\n"));
            }
        }
    }
    out
}

fn summarize_mfc_blocks(blocks: &[MfcBlock]) -> (usize, usize, Option<String>) {
    if blocks.is_empty() {
        return (0, 0, None);
    }
    let sectors_total = if blocks.len() >= 256 {
        40
    } else if blocks.len() >= 64 {
        16
    } else {
        blocks.len() / 4
    };
    let mut sectors_read = 0usize;
    for sec in 0..sectors_total {
        let (first, count) = crate::nfc_deep::mfc_sector_range(sec);
        let readable = (first..first + count)
            .filter_map(|i| blocks.get(i))
            .any(MfcBlock::is_any_known);
        if readable {
            sectors_read += 1;
        }
    }
    let summary = if sectors_read == sectors_total {
        format!("{sectors_read}/{sectors_total} sectors (open)")
    } else if sectors_read == 0 {
        format!("0/{sectors_total} sectors (custom keys)")
    } else {
        format!(
            "{sectors_read}/{sectors_total} sectors ({} locked)",
            sectors_total - sectors_read
        )
    };
    (sectors_read, sectors_total, Some(summary))
}

fn page_number(field: &str, value: &str, max: usize) -> Result<usize, String> {
    value
        .parse::<usize>()
        .ok()
        .filter(|&n| n <= max)
        .ok_or_else(|| format!("invalid {field}: expected 0 to {max}"))
}

pub fn parse_flipper_nfc(text: &str) -> Result<NfcTag, String> {
    let mut is_flipper = false;
    let mut card_type = String::new();
    let mut ntag_subtype = String::new();
    let mut mfc_subtype = String::new();
    let mut uid = Vec::new();
    let mut atqa = None;
    let mut sak = None;
    let mut pupi = None;
    let mut app_data = None;
    let mut prot_info = None;
    let mut idm = None;
    let mut pmm = None;
    let mut dsfid = None;
    let mut signature = None;
    let mut counter = None;
    let mut ats = None;
    let mut explicit_ndef = Vec::new();
    let mut pages_total = 0usize;
    let mut pages_read = None;
    let mut pages_indexed: Vec<(usize, [u8; 4])> = Vec::new();
    let mut blocks_indexed: Vec<(usize, MfcBlock)> = Vec::new();

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key_lower = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key_lower.as_str() {
            "filetype" => is_flipper = val.to_ascii_lowercase().starts_with("flipper nfc"),
            "device type" => card_type = val.to_string(),
            "ntag/ultralight type" => ntag_subtype = val.to_string(),
            "mifare classic type" => mfc_subtype = val.to_string(),
            "uid" => uid = parse_hex_bytes(val),
            "atqa" => {
                let b = parse_hex_bytes(val);
                if b.len() == 2 {
                    atqa = Some([b[0], b[1]]);
                }
            }
            "sak" => {
                let b = parse_hex_bytes(val);
                if b.len() == 1 {
                    sak = Some(b[0]);
                }
            }
            "pupi" => {
                if let Ok(a) = <[u8; 4]>::try_from(parse_hex_bytes(val)) {
                    pupi = Some(a);
                }
            }
            "application data" => {
                if let Ok(a) = <[u8; 4]>::try_from(parse_hex_bytes(val)) {
                    app_data = Some(a);
                }
            }
            "protocol info" => {
                if let Ok(a) = <[u8; 3]>::try_from(parse_hex_bytes(val)) {
                    prot_info = Some(a);
                }
            }
            "idm" | "manufacture id" => {
                if let Ok(a) = <[u8; 8]>::try_from(parse_hex_bytes(val)) {
                    idm = Some(a);
                }
            }
            "pmm" | "manufacture parameter" => {
                if let Ok(a) = <[u8; 8]>::try_from(parse_hex_bytes(val)) {
                    pmm = Some(a);
                }
            }
            "dsfid" => {
                let b = parse_hex_bytes(val);
                if b.len() == 1 {
                    dsfid = Some(b[0]);
                }
            }
            "signature" => {
                let b = parse_hex_bytes(val);
                if b.len() == 32 {
                    signature = Some(b);
                }
            }
            "counter 2" | "counter 0" => {
                if let Ok(c) = val.parse::<u32>() {
                    counter = Some(c);
                }
            }
            "ats" => {
                let b = parse_hex_bytes(val);
                if !b.is_empty() {
                    ats = Some(b);
                }
            }
            "ndef" => {
                let b = parse_hex_bytes(val);
                if !b.is_empty() && b.len() <= MAX_TYPE4_NDEF_BYTES {
                    explicit_ndef = b;
                }
            }
            "pages total" => pages_total = page_number(k, val, MAX_NFC_PAGES)?,
            "pages read" => pages_read = Some(page_number(k, val, MAX_NFC_PAGES)?),
            _ if key_lower.starts_with("page ") => {
                let idx = page_number("page index", key_lower[5..].trim(), MAX_NFC_PAGES - 1)?;
                if let Ok(page) = <[u8; 4]>::try_from(parse_hex_bytes(val)) {
                    pages_indexed.push((idx, page));
                }
            }
            _ if key_lower.starts_with("block ") => {
                if let Ok(idx) = key_lower[6..].trim().parse::<usize>() {
                    if idx < 256 {
                        if let Some(blk) = parse_mfc_block_line(val) {
                            blocks_indexed.push((idx, blk));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if !is_flipper {
        return Err("not an NFC device file".into());
    }
    if !ntag_subtype.is_empty() {
        card_type = ntag_subtype;
    } else if !mfc_subtype.is_empty() || card_type.eq_ignore_ascii_case("mifare classic") {
        card_type = match mfc_subtype.to_ascii_uppercase().as_str() {
            "MINI" => "MIFARE Mini".into(),
            "4K" => "MIFARE Classic 4K".into(),
            _ => "MIFARE Classic 1K".into(),
        };
    }

    // Each page keeps its number, so that the configuration at the end stays there.
    let len = pages_indexed.iter().map(|(i, _)| i + 1).max().unwrap_or(0);
    // A Flipper Zero also writes lines for the pages after the last one that it could read.
    let made_up = pages_read.filter(|read| *read < pages_indexed.len()).unwrap_or(len);
    let pages_missing: Vec<usize> = (0..len)
        .filter(|n| *n >= made_up || !pages_indexed.iter().any(|(i, _)| i == n))
        .collect();
    let mut pages = vec![[0u8; 4]; len];
    for (idx, page) in pages_indexed {
        pages[idx] = page;
    }
    if pages_total < pages.len() {
        pages_total = pages.len();
    }

    let hinted_mfc_size = MfcSize::from_subtype_str(&mfc_subtype)
        .or_else(|| MfcSize::from_subtype_str(&card_type))
        .or_else(|| {
            (ats.is_none() || !mfc_subtype.is_empty() || !blocks_indexed.is_empty())
                .then(|| sak.and_then(MfcSize::from_sak))
                .flatten()
        });
    let is_mfc_file = !blocks_indexed.is_empty()
        || !mfc_subtype.is_empty()
        || card_type.eq_ignore_ascii_case("mifare classic");

    let mut mfc_blocks = Vec::new();
    if !blocks_indexed.is_empty() {
        let max_idx = blocks_indexed.iter().map(|(i, _)| *i).max().unwrap_or(0);
        let min_by_idx = if max_idx >= 64 {
            256
        } else if max_idx >= 20 {
            64
        } else {
            20
        };
        let declared_len = hinted_mfc_size.map_or(64, MfcSize::blocks);
        let target_len = declared_len.max(min_by_idx);
        mfc_blocks = vec![MfcBlock::UNKNOWN; target_len];
        for (idx, blk) in blocks_indexed {
            if idx < mfc_blocks.len() {
                mfc_blocks[idx] = blk;
            }
        }
    } else if is_mfc_file {
        let sz = hinted_mfc_size.unwrap_or(MfcSize::Classic1K);
        mfc_blocks = vec![MfcBlock::UNKNOWN; sz.blocks()];
    }

    if let Some(sz) = MfcSize::from_blocks_len(mfc_blocks.len()) {
        if !mfc_subtype.is_empty()
            || card_type.eq_ignore_ascii_case("mifare classic")
            || card_type.is_empty()
        {
            card_type = sz.card_type().into();
        }
    }

    let protocol = if idm.is_some() || card_type.to_ascii_lowercase().contains("felica") {
        NfcProtocol::NfcF
    } else if pupi.is_some() || card_type.to_ascii_lowercase().contains("nfc-b") || card_type.to_ascii_lowercase().contains("14443-b") || card_type.to_ascii_lowercase().contains("14443-4b") {
        NfcProtocol::NfcB
    } else if dsfid.is_some() || card_type.to_ascii_lowercase().contains("iso15693") {
        NfcProtocol::NfcV
    } else {
        NfcProtocol::NfcA
    };
    if uid.is_empty() {
        if let Some(id) = idm {
            uid = id.to_vec();
        } else if let Some(p) = pupi {
            uid = p.to_vec();
        }
    }
    if card_type.is_empty() {
        card_type = protocol.label().into();
    }

    let (ndef_raw, ndef) = if !explicit_ndef.is_empty() {
        let recs = parse_ndef_records(&explicit_ndef);
        (explicit_ndef, recs)
    } else if !pages.is_empty() {
        (extract_ndef_from_pages(&pages), parse_ndef_from_pages(&pages))
    } else if !mfc_blocks.is_empty() {
        let raw = extract_ndef_from_classic_blocks(&mfc_blocks);
        let recs = parse_ndef_records(&raw);
        (raw, recs)
    } else {
        (Vec::new(), Vec::new())
    };

    let (sectors_read, sectors_total, mfc_sec) = summarize_mfc_blocks(&mfc_blocks);
    let security = if mfc_sec.is_some() {
        mfc_sec
    } else if !pages.is_empty() {
        Some(summarize_type2_security(&pages, pages_total))
    } else if ats.is_some() && !ndef_raw.is_empty() {
        Some("Type 4 NDEF".into())
    } else if ats.is_some() {
        Some("ISO-DEP (no NDEF app)".into())
    } else {
        None
    };

    Ok(NfcTag {
        protocol,
        card_type,
        uid,
        atqa,
        sak,
        pupi,
        app_data,
        prot_info,
        idm,
        pmm,
        dsfid,
        pages,
        pages_total,
        pages_missing,
        ndef,
        source_file: None,
        security,
        signature,
        counter,
        ats,
        ndef_raw,
        mfc_blocks,
        sectors_read,
        sectors_total,
    })
}

fn type2_name_for_pages(pages_total: usize) -> Option<&'static str> {
    match pages_total {
        16 => Some("MIFARE Ultralight"),
        20 => Some("Ultralight EV1 (11)"),
        41 => Some("Ultralight EV1 (21)"),
        45 => Some("NTAG213"),
        48 => Some("MIFARE Ultralight C"),
        135 => Some("NTAG215"),
        231 => Some("NTAG216"),
        _ => None,
    }
}

pub fn parse_mfd(bytes: &[u8]) -> Result<NfcTag, String> {
    match bytes.len() {
        64 | 80 | 164 | 180 | 192 | 540 | 924 => {
            let pages_total = bytes.len() / 4;
            let card_type = type2_name_for_pages(pages_total)
                .unwrap_or("NTAG/Ultralight")
                .to_string();
            let pages: Vec<[u8; 4]> = bytes.as_chunks::<4>().0.to_vec();
            let p0 = pages[0];
            let p1 = pages[1];
            let uid = vec![p0[0], p0[1], p0[2], p1[0], p1[1], p1[2], p1[3]];
            let ndef_raw = extract_ndef_from_pages(&pages);
            let ndef = parse_ndef_from_pages(&pages);
            let security = Some(summarize_type2_security(&pages, pages_total));
            Ok(NfcTag {
                protocol: NfcProtocol::NfcA,
                card_type,
                uid,
                atqa: Some([0x44, 0x00]),
                sak: Some(0x00),
                pages,
                pages_total,
                ndef,
                ndef_raw,
                security,
                ..Default::default()
            })
        }
        MFD_MINI_BYTES | 1024 | 4096 => {
            let blocks: Vec<MfcBlock> = bytes
                .as_chunks::<16>()
                .0
                .iter()
                .copied()
                .map(MfcBlock::known)
                .collect();
            let b0 = blocks[0].data;
            let (card_type, mut atqa, sak) = match bytes.len() {
                MFD_MINI_BYTES => ("MIFARE Mini", [0x04, 0x00], 0x09),
                1024 => ("MIFARE Classic 1K", [0x04, 0x00], 0x08),
                _ => ("MIFARE Classic 4K", [0x02, 0x00], 0x18),
            };
            // NXP 7-byte Classic EV1 block 0 places UID0..6 at 0..7, SAK at 7, and double-size ATQA at 8..10.
            let is_uid7 = (b0[8] & 0xC0) == 0x40
                && matches!(b0[7], 0x08 | 0x09 | 0x18 | 0x28 | 0x38 | 0x88)
                && b0[0..7] != [0; 7];
            let uid = if is_uid7 {
                atqa = [b0[8], b0[9]];
                b0[0..7].to_vec()
            } else {
                b0[0..4].to_vec()
            };
            let ndef_raw = extract_ndef_from_classic_blocks(&blocks);
            let ndef = parse_ndef_records(&ndef_raw);
            let (sectors_read, sectors_total, security) = summarize_mfc_blocks(&blocks);
            Ok(NfcTag {
                protocol: NfcProtocol::NfcA,
                card_type: card_type.into(),
                uid,
                atqa: Some(atqa),
                sak: Some(sak),
                ndef,
                ndef_raw,
                security,
                mfc_blocks: blocks,
                sectors_read,
                sectors_total,
                ..Default::default()
            })
        }
        other => Err(format!(
            "invalid .mfd size {other} B (expected 64/80/164/180/192/540/924 B Type 2 or {MFD_MINI_BYTES}/1024/4096 B MIFARE Classic)"
        )),
    }
}

pub fn mfc_unknown_counts(tag: &NfcTag) -> (usize, usize) {
    let mut incomplete_blocks = 0usize;
    let mut unknown_bytes = 0usize;
    for blk in &tag.mfc_blocks {
        if !blk.is_fully_known() {
            incomplete_blocks += 1;
            unknown_bytes += (16u32 - blk.known_mask.count_ones()) as usize;
        }
    }
    (incomplete_blocks, unknown_bytes)
}

pub fn tag_to_mfd(tag: &NfcTag) -> Result<(Vec<u8>, bool), String> {
    if !tag.mfc_blocks.is_empty() {
        if !matches!(tag.mfc_blocks.len(), 20 | 64 | 256) {
            return Err(format!(
                "unsupported Classic block count {} for .mfd export",
                tag.mfc_blocks.len()
            ));
        }
        let mut out = Vec::with_capacity(tag.mfc_blocks.len() * 16);
        let mut had_unknown = false;
        for blk in &tag.mfc_blocks {
            if !blk.is_fully_known() {
                had_unknown = true;
            }
            for i in 0..16 {
                if (blk.known_mask & (1u16 << i)) != 0 {
                    out.push(blk.data[i]);
                } else {
                    out.push(0x00);
                }
            }
        }
        return Ok((out, had_unknown));
    }
    if !tag.pages.is_empty() {
        let total_pages = tag.pages_total.max(tag.pages.len());
        if !matches!(total_pages, 16 | 20 | 41 | 45 | 48 | 135 | 231) {
            return Err(format!(
                "unsupported Type 2 page count {total_pages} for .mfd export"
            ));
        }
        let had_partial = tag.pages.len() < total_pages || !tag.pages_missing.is_empty();
        let mut out = Vec::with_capacity(total_pages * 4);
        for idx in 0..total_pages {
            let p = if tag.pages_missing.contains(&idx) {
                [0u8; 4]
            } else {
                tag.pages.get(idx).copied().unwrap_or([0u8; 4])
            };
            out.extend_from_slice(&p);
        }
        return Ok((out, had_partial));
    }
    Err("tag has no Type 2 pages or MIFARE Classic blocks for .mfd export".into())
}

pub fn tag_to_mfd_complete(tag: &NfcTag) -> Result<Vec<u8>, String> {
    let (bytes, partial) = tag_to_mfd(tag)?;
    if partial {
        if !tag.mfc_blocks.is_empty() {
            let (inc_blks, unk_bytes) = mfc_unknown_counts(tag);
            return Err(format!(
                "refusing incomplete .mfd export: {inc_blks} block(s) ({unk_bytes} unknown byte(s)) are unread or locked; save as .nfc to preserve ??"
            ));
        }
        let total_pages = tag.pages_total.max(tag.pages.len());
        let missing = total_pages.saturating_sub(tag.pages_read());
        return Err(format!(
            "refusing incomplete .mfd export: {missing} of {total_pages} page(s) unread; save as .nfc to preserve partial memory"
        ));
    }
    Ok(bytes)
}

pub fn validate_ndef_message(msg: &[u8]) -> Result<(), String> {
    if msg.is_empty() {
        return Err("empty NDEF message".into());
    }
    if msg.len() > MAX_TYPE4_NDEF_BYTES {
        return Err(format!(
            "NDEF message exceeds {MAX_TYPE4_NDEF_BYTES} B limit ({} B)",
            msg.len()
        ));
    }
    let mut pos = 0usize;
    let mut first = true;
    let mut saw_me = false;
    while pos < msg.len() {
        let hdr = msg[pos];
        pos += 1;
        if first && (hdr & 0x80) == 0 {
            return Err("first NDEF record lacks MB flag".into());
        }
        first = false;
        let me = (hdr & 0x40) != 0;
        let cf = (hdr & 0x20) != 0;
        let sr = (hdr & 0x10) != 0;
        let il = (hdr & 0x08) != 0;
        let tnf = hdr & 0x07;
        if tnf == 0x07 || (cf && me) {
            return Err("invalid NDEF record header".into());
        }
        if pos >= msg.len() {
            return Err("truncated NDEF type length".into());
        }
        let type_len = usize::from(msg[pos]);
        pos += 1;
        let payload_len = if sr {
            if pos >= msg.len() {
                return Err("truncated NDEF SR length".into());
            }
            let v = usize::from(msg[pos]);
            pos += 1;
            v
        } else {
            if pos + 4 > msg.len() {
                return Err("truncated NDEF payload length".into());
            }
            let v =
                u32::from_be_bytes([msg[pos], msg[pos + 1], msg[pos + 2], msg[pos + 3]]) as usize;
            pos += 4;
            v
        };
        let id_len = if il {
            if pos >= msg.len() {
                return Err("truncated NDEF ID length".into());
            }
            let v = usize::from(msg[pos]);
            pos += 1;
            v
        } else {
            0
        };
        let need = type_len
            .checked_add(id_len)
            .and_then(|n| n.checked_add(payload_len))
            .ok_or_else(|| "NDEF record length overflow".to_string())?;
        if pos + need > msg.len() {
            return Err("truncated NDEF record body".into());
        }
        pos += need;
        if me {
            saw_me = true;
            break;
        }
    }
    if !saw_me {
        return Err("NDEF message missing ME terminator flag".into());
    }
    Ok(())
}

fn deterministic_uid7(seed: &[u8]) -> [u8; 7] {
    let mut h = 0x811C_9DC5u64;
    for &b in seed {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    let b = h.to_le_bytes();
    [0x04, b[0], b[1], b[2], b[3], b[4], b[5]]
}

pub fn parse_ndef_bytes(bytes: &[u8]) -> Result<NfcTag, String> {
    if bytes.is_empty() || bytes.len() > MAX_TYPE4_NDEF_BYTES {
        return Err(format!(
            "invalid .ndef size {} B (expected 1..={MAX_TYPE4_NDEF_BYTES} B)",
            bytes.len()
        ));
    }
    let msg = if validate_ndef_message(bytes).is_ok() {
        bytes.to_vec()
    } else {
        let unwrapped = extract_ndef_from_tlv_stream(bytes);
        validate_ndef_message(&unwrapped)?;
        unwrapped
    };

    let uid = deterministic_uid7(&msg);
    let mut tlv = Vec::with_capacity(msg.len() + 5);
    tlv.push(0x03);
    if msg.len() < 0xFF {
        tlv.push(msg.len() as u8);
    } else {
        tlv.push(0xFF);
        tlv.extend_from_slice(&(msg.len() as u16).to_be_bytes());
    }
    tlv.extend_from_slice(&msg);
    tlv.push(0xFE);

    // Wrap into NTAG213/215/216 when fitting Type 2 user memory, else Type 4 NDEF tag.
    let type2_spec = if tlv.len() <= 144 {
        Some(("NTAG213", 45usize, 0x12u8, 40usize))
    } else if tlv.len() <= 504 {
        Some(("NTAG215", 135usize, 0x3Eu8, 130usize))
    } else if tlv.len() <= 888 {
        Some(("NTAG216", 231usize, 0x6Du8, 226usize))
    } else {
        None
    };

    let ndef = parse_ndef_records(&msg);
    if let Some((card_type, pages_total, cc_size, cfg_base)) = type2_spec {
        let mut pages = vec![[0u8; 4]; pages_total];
        let bcc0 = 0x88 ^ uid[0] ^ uid[1] ^ uid[2];
        let bcc1 = uid[3] ^ uid[4] ^ uid[5] ^ uid[6];
        pages[0] = [uid[0], uid[1], uid[2], bcc0];
        pages[1] = [uid[3], uid[4], uid[5], uid[6]];
        pages[2] = [bcc1, 0x48, 0x00, 0x00];
        pages[3] = [0xE1, 0x10, cc_size, 0x00];
        while !tlv.len().is_multiple_of(4) {
            tlv.push(0x00);
        }
        for (i, &chunk) in tlv.as_chunks::<4>().0.iter().enumerate() {
            if 4 + i < cfg_base {
                pages[4 + i] = chunk;
            }
        }
        pages[cfg_base + 1] = [0x00, 0x00, 0x00, 0xFF];
        Ok(NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: card_type.into(),
            uid: uid.to_vec(),
            atqa: Some([0x44, 0x00]),
            sak: Some(0x00),
            pages,
            pages_total,
            ndef,
            ndef_raw: msg,
            security: Some("Open".into()),
            ..Default::default()
        })
    } else {
        Ok(NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "MIFARE DESFire".into(),
            uid: uid.to_vec(),
            atqa: Some([0x44, 0x03]),
            sak: Some(0x20),
            ats: Some(vec![0x06, 0x75, 0x77, 0x81, 0x02, 0x80]),
            ndef,
            ndef_raw: msg,
            security: Some("Type 4 NDEF".into()),
            ..Default::default()
        })
    }
}

pub fn tag_to_ndef(tag: &NfcTag) -> Result<Vec<u8>, String> {
    let raw = if !tag.ndef_raw.is_empty() {
        tag.ndef_raw.clone()
    } else if !tag.pages.is_empty() {
        extract_ndef_from_pages(&tag.pages)
    } else if !tag.mfc_blocks.is_empty() {
        extract_ndef_from_classic_blocks(&tag.mfc_blocks)
    } else {
        Vec::new()
    };
    if raw.is_empty() {
        return Err("tag contains no NDEF message".into());
    }
    validate_ndef_message(&raw)?;
    Ok(raw)
}

pub fn detect_nfc_format(bytes: &[u8], hint: Option<NfcFormat>) -> NfcFormat {
    if let Some(fmt) = hint {
        return fmt;
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        if s.lines()
            .any(|l| l.trim().to_ascii_lowercase().starts_with("filetype: flipper nfc"))
        {
            return NfcFormat::FlipperNfc;
        }
    }
    if matches!(
        bytes.len(),
        64 | 80 | 164 | 180 | 192 | MFD_MINI_BYTES | 540 | 924 | 1024 | 4096
    ) && validate_ndef_message(bytes).is_err()
    {
        return NfcFormat::Mfd;
    }
    NfcFormat::Ndef
}

pub fn parse_tag_bytes(bytes: &[u8], fmt: Option<NfcFormat>) -> Result<(NfcTag, NfcFormat), String> {
    let detected = detect_nfc_format(bytes, fmt);
    let tag = match detected {
        NfcFormat::FlipperNfc => {
            let text = std::str::from_utf8(bytes).map_err(|_| "invalid UTF-8 in .nfc file")?;
            parse_flipper_nfc(text)?
        }
        NfcFormat::Mfd => parse_mfd(bytes)?,
        NfcFormat::Ndef => parse_ndef_bytes(bytes)?,
    };
    Ok((tag, detected))
}

pub fn convert_nfc_bytes_with_mode(
    input: &[u8],
    in_fmt: Option<NfcFormat>,
    out_fmt: NfcFormat,
    strict_mfd: bool,
) -> Result<(Vec<u8>, Option<String>), String> {
    let (tag, _) = parse_tag_bytes(input, in_fmt)?;
    match out_fmt {
        NfcFormat::FlipperNfc => Ok((format_flipper_nfc(&tag).into_bytes(), None)),
        NfcFormat::Mfd if strict_mfd => Ok((tag_to_mfd_complete(&tag)?, None)),
        NfcFormat::Mfd => {
            let (bytes, partial) = tag_to_mfd(&tag)?;
            let warn = partial.then(|| {
                if !tag.mfc_blocks.is_empty() {
                    let (blks, unk) = mfc_unknown_counts(&tag);
                    format!(
                        "warning: {blks} incomplete/locked block(s) ({unk} unknown ?? byte(s)) were zero-filled in .mfd output (pass --strict to refuse)"
                    )
                } else {
                    "warning: unknown or unread pages were zero-filled in .mfd output (pass --strict to refuse)"
                        .to_string()
                }
            });
            Ok((bytes, warn))
        }
        NfcFormat::Ndef => Ok((tag_to_ndef(&tag)?, None)),
    }
}

pub fn convert_nfc_bytes(
    input: &[u8],
    in_fmt: Option<NfcFormat>,
    out_fmt: NfcFormat,
) -> Result<(Vec<u8>, Option<String>), String> {
    convert_nfc_bytes_with_mode(input, in_fmt, out_fmt, false)
}

pub fn read_bounded_nofollow(path: &Path) -> io::Result<Vec<u8>> {
    crate::loot::read_bounded_nofollow(path, MAX_NFC_FILE_BYTES)
}

pub fn write_private_output(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if !parent.exists() {
        fs::create_dir_all(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
    }
    let fname = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid output filename"))?
        .to_string_lossy();
    let tmp = parent.join(format!(".{fname}.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp, path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

pub fn save_tag(dir: &Path, tag: &NfcTag, stamp: &str) -> io::Result<PathBuf> {
    let uid = tag.uid_compact();
    let suffix = if uid.is_empty() { "tag" } else { &uid };
    let filename = format!("nfc_{stamp}_{suffix}.nfc");
    let content = format_flipper_nfc(tag);
    atomic_write_private(dir, &filename, content.as_bytes())
}

pub fn load_saved_tags(dirs: &[&Path]) -> Vec<NfcTag> {
    let mut paths: Vec<PathBuf> = dirs
        .iter()
        .filter_map(|dir| {
            let meta = fs::symlink_metadata(dir).ok()?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return None;
            }
            fs::read_dir(dir).ok()
        })
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            NfcFormat::from_path(p).is_some()
                && !p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        })
        .collect();
    paths.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    let mut out = Vec::new();
    for p in paths {
        let Some(fmt) = NfcFormat::from_path(&p) else {
            continue;
        };
        let Ok(bytes) = read_bounded_nofollow(&p) else {
            continue;
        };
        if let Ok((mut tag, _)) = parse_tag_bytes(&bytes, Some(fmt)) {
            tag.source_file = p.file_name().map(|n| n.to_string_lossy().into_owned());
            out.push(tag);
        }
    }
    out
}

/// Build the 15-byte ST25R3916 Passive Target A memory block (`OP_PT_A_LOAD = 0xA0`).
pub fn build_pt_a_memory(uid: &[u8], atqa: [u8; 2], sak: u8) -> Option<(bool, [u8; 15])> {
    let mut pt = [0u8; 15];
    match uid.len() {
        4 => {
            pt[0..4].copy_from_slice(uid);
            pt[4] = uid[0] ^ uid[1] ^ uid[2] ^ uid[3];
            pt[10] = atqa[0];
            pt[11] = atqa[1];
            pt[12] = sak;
            Some((false, pt))
        }
        7 => {
            pt[0..7].copy_from_slice(uid);
            pt[10] = atqa[0];
            pt[11] = atqa[1];
            pt[12] = 0x04;
            pt[13] = sak;
            Some((true, pt))
        }
        _ => None,
    }
}

/// Build the 21-byte ST25R3916 Passive Target F memory block (`OP_PT_F_LOAD = 0xA8`).
pub fn build_pt_f_memory(idm: &[u8; 8], pmm: &[u8; 8]) -> [u8; 21] {
    let mut pt = [0u8; 21];
    pt[0] = 0xFF;
    pt[1] = 0xFF;
    pt[2] = 0x01;
    pt[3..11].copy_from_slice(idm);
    pt[11..19].copy_from_slice(pmm);
    pt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_ntag215_and_classic_1k_between_nfc_mfd_and_ndef() {
        let raw_ndef = b"\xD1\x01\x09U\x04kali.org";
        let (nfc_bytes, _) =
            convert_nfc_bytes(raw_ndef, Some(NfcFormat::Ndef), NfcFormat::FlipperNfc).unwrap();
        let (mfd_bytes, warn) =
            convert_nfc_bytes(&nfc_bytes, Some(NfcFormat::FlipperNfc), NfcFormat::Mfd).unwrap();
        assert!(warn.is_none());
        assert_eq!(mfd_bytes.len(), 180); // a short message gets an NTAG213
        let (nfc2_bytes, _) =
            convert_nfc_bytes(&mfd_bytes, Some(NfcFormat::Mfd), NfcFormat::FlipperNfc).unwrap();
        let (ndef2_bytes, _) =
            convert_nfc_bytes(&nfc2_bytes, Some(NfcFormat::FlipperNfc), NfcFormat::Ndef).unwrap();
        assert_eq!(ndef2_bytes, raw_ndef);

        let mut blocks = vec![MfcBlock::known([0u8; 16]); 64];
        blocks[0] = MfcBlock::known([
            0xDE, 0xAD, 0xBE, 0xEF, 0x22, 0x08, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ]);
        blocks[1].data[2..4].copy_from_slice(&[0x03, 0xE1]);
        blocks[4] = MfcBlock::known([
            0x03, 0x0D, 0xD1, 0x01, 0x09, b'U', 0x04, b'k', b'a', b'l', b'i', b'.', b'o', b'r',
            b'g', 0xFE,
        ]);
        blocks[8] = MfcBlock::UNKNOWN;
        let mfc_tag = NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "MIFARE Classic 1K".into(),
            uid: vec![0xDE, 0xAD, 0xBE, 0xEF],
            atqa: Some([0x04, 0x00]),
            sak: Some(0x08),
            mfc_blocks: blocks,
            ..Default::default()
        };
        let mfc_text = format_flipper_nfc(&mfc_tag);
        assert!(mfc_text.contains("Device type: Mifare Classic"));
        assert!(mfc_text.contains("Block 8: ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ??"));
        let reparsed = parse_flipper_nfc(&mfc_text).unwrap();
        assert!(!reparsed.mfc_blocks[8].is_any_known());
        assert_eq!(reparsed.ndef[0].summary, "https://kali.org");

        let (mfc_mfd, warn) = tag_to_mfd(&reparsed).unwrap();
        assert!(warn);
        assert_eq!(mfc_mfd.len(), 1024);
        let from_mfd = parse_mfd(&mfc_mfd).unwrap();
        assert_eq!(from_mfd.uid, vec![0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(tag_to_ndef(&from_mfd).unwrap(), raw_ndef);

        assert!(parse_mfd(&[0u8; 100]).is_err());
        assert!(parse_ndef_bytes(&[]).is_err());
        assert!(parse_ndef_bytes(&[0u8; MAX_TYPE4_NDEF_BYTES + 1]).is_err());
        assert!(parse_ndef_bytes(&[0x11, 0x01, 0x01, b'U', 0x00]).is_err());

        let tmp = std::env::temp_dir().join(format!("cz-nfc-fmt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        write_private_output(&tmp.join("1_tag.nfc"), &nfc_bytes).unwrap();
        write_private_output(&tmp.join("2_dump.mfd"), &mfc_mfd).unwrap();
        write_private_output(&tmp.join("3_msg.ndef"), raw_ndef).unwrap();
        let loaded = load_saved_tags(&[tmp.as_path()]);
        assert_eq!(loaded.len(), 3);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn nfc_page_counts_and_indices_share_the_same_limit() {
        let parse = |fields: &str| {
            parse_flipper_nfc(&format!("Filetype: Flipper NFC device\n{fields}\n"))
        };
        let tag = parse("Pages total: 1024\nPages read: 1\nPage 1023: 01 02 03 04").unwrap();
        assert_eq!(tag.pages_total, 1024);
        assert_eq!(tag.pages[1023], [1, 2, 3, 4]);
        assert_eq!(tag.pages_read(), 1);
        for fields in [
            "Pages total: 1025",
            "Pages total: 18446744073709551616",
            "Pages total: -1",
            "Pages read: 1025",
            "Page 1024: 01 02 03 04",
        ] {
            assert!(parse(fields).is_err(), "{fields}");
        }
    }

    #[test]
    fn a_dump_with_holes_keeps_the_place_of_each_page() {
        let text = "Filetype: Flipper NFC device\nVersion: 4\nDevice type: NTAG/Ultralight\n\
            UID: 04 A1 B2 C3 D4 E5 F6\nATQA: 00 44\nSAK: 00\nPages total: 135\nPages read: 7\n\
            Page 0: 04 A1 B2 9F\nPage 1: C3 D4 E5 F6\nPage 2: 04 48 00 00\nPage 3: E1 10 3E 00\n\
            Page 131: 04 00 00 04\nPage 132: 80 05 00 00\nPage 5: 01 02 03 04\n";
        let tag = parse_flipper_nfc(text).unwrap();
        assert_eq!((tag.pages.len(), tag.pages_total), (133, 135));
        assert_eq!((tag.pages_missing.len(), tag.pages_read()), (126, 7));
        assert_eq!(parse_flipper_nfc(&format_flipper_nfc(&tag)).unwrap(), tag);
        assert_eq!(tag.pages[4], [0; 4]);
        assert_eq!(tag.pages[5], [1, 2, 3, 4]);
        assert_eq!(tag.pages[131], [4, 0, 0, 4], "CFG0");
        assert_eq!(tag.security.as_deref(), Some("R+W-Pwd p04"));
    }

    #[test]
    fn round_trips_mini_1k_and_4k_nfc_and_mfd_and_guards_partial_mfd_exports() {
        for (size, uid) in [
            (MfcSize::Mini, vec![0x11, 0x22, 0x33, 0x44]),
            (MfcSize::Classic1K, vec![0xAA, 0xBB, 0xCC, 0xDD]),
            (
                MfcSize::Classic4K,
                vec![0x04, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC],
            ),
        ] {
            let mut raw = vec![0u8; size.bytes()];
            if uid.len() == 7 {
                raw[0..7].copy_from_slice(&uid);
                raw[7] = size.default_sak();
                raw[8..10].copy_from_slice(&[0x44, 0x00]);
            } else {
                raw[0..4].copy_from_slice(&uid);
                raw[4] = uid[0] ^ uid[1] ^ uid[2] ^ uid[3];
                raw[5] = size.default_sak();
                raw[6..8].copy_from_slice(&size.default_atqa());
            }
            for sec in 0..size.sectors() {
                let (first, count) = crate::mfc_codec::mfc_sector_range(sec);
                for off in 0..(count - 1) {
                    let blk = first + off;
                    if blk == 0 {
                        continue;
                    }
                    for b in 0..16 {
                        raw[blk * 16 + b] = ((blk as u8).wrapping_mul(13)).wrapping_add(b as u8);
                    }
                }
                let tr_off = (first + count - 1) * 16;
                raw[tr_off..tr_off + 6].copy_from_slice(&[0xFF; 6]);
                raw[tr_off + 6..tr_off + 10].copy_from_slice(&[0xFF, 0x07, 0x80, 0x69]);
                raw[tr_off + 10..tr_off + 16].copy_from_slice(&[0xFF; 6]);
            }

            let parsed_mfd = parse_mfd(&raw).unwrap();
            assert_eq!(MfcSize::detect(&parsed_mfd), Some(size));
            assert_eq!(parsed_mfd.uid, uid);
            assert_eq!(parsed_mfd.sectors_total, size.sectors());
            assert_eq!(parsed_mfd.sectors_read, size.sectors());

            let nfc_txt = format_flipper_nfc(&parsed_mfd);
            assert!(nfc_txt.contains(&format!("Mifare Classic type: {}", size.short_label())));
            let from_nfc = parse_flipper_nfc(&nfc_txt).unwrap();
            assert_eq!(from_nfc.mfc_blocks, parsed_mfd.mfc_blocks);
            assert_eq!(tag_to_mfd_complete(&from_nfc).unwrap(), raw);

            let mut partial = from_nfc.clone();
            let locked_blk = if size == MfcSize::Classic4K { 131 } else { 4 };
            partial.mfc_blocks[locked_blk] = MfcBlock::UNKNOWN;
            partial.mfc_blocks[3].known_mask = 0x03FF;
            let partial_txt = format_flipper_nfc(&partial);
            let partial_rt = parse_flipper_nfc(&partial_txt).unwrap();
            assert_eq!(partial_rt.mfc_blocks[locked_blk], MfcBlock::UNKNOWN);
            assert_eq!(partial_rt.mfc_blocks[3].known_mask, 0x03FF);
            assert!(tag_to_mfd_complete(&partial_rt).is_err());
            assert!(convert_nfc_bytes_with_mode(
                partial_txt.as_bytes(),
                Some(NfcFormat::FlipperNfc),
                NfcFormat::Mfd,
                true,
            )
            .is_err());
            let (_, warn) = convert_nfc_bytes(
                partial_txt.as_bytes(),
                Some(NfcFormat::FlipperNfc),
                NfcFormat::Mfd,
            )
            .unwrap();
            assert!(warn.unwrap().contains("22 unknown ?? byte(s)"));
        }

        let sparse_4k = "\
Filetype: Flipper NFC device
Version: 4
Device type: Mifare Classic
UID: 11 22 33 44
ATQA: 02 00
SAK: 18
Mifare Classic type: 4K
Data format version: 2
Block 0: 11 22 33 44 00 18 02 00 00 00 00 00 00 00 00 00
";
        let sp = parse_flipper_nfc(sparse_4k).unwrap();
        assert_eq!(sp.card_type, "MIFARE Classic 4K");
        assert_eq!(sp.mfc_blocks.len(), 256);
        assert_eq!((sp.sectors_read, sp.sectors_total), (1, 40));
    }
}
