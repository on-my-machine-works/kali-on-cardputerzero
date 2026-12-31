use cz_cap::mfc_codec::{
    decode_mfc_block_as_value, decode_mfc_mad, decode_mfc_trailer_block, mfc_block_to_sector,
    mfc_group_label, mfc_is_trailer_block, mfc_sector_range, summarize_mfc_key_hygiene,
    AccessBitsError, MfcSize, SectorKeyPosture, MAD_AID_NDEF,
};
use cz_cap::st25::{MfcBlock, NfcTag};
use cz_kit::geometry::fit_px;
use cz_kit::model::{Kv, Tone};
use cz_kit::screen::InspectPopup;

pub const SECTOR_KEY_W: u32 = 58;

fn format_sector_list(secs: &[usize]) -> String {
    if secs.is_empty() {
        return "none".into();
    }
    let mut parts = Vec::new();
    let mut i = 0usize;
    while i < secs.len() {
        let start = secs[i];
        let mut end = start;
        while i + 1 < secs.len() && secs[i + 1] == end + 1 {
            end = secs[i + 1];
            i += 1;
        }
        if end > start + 1 {
            parts.push(format!("S{start:02}..S{end:02}"));
        } else if end == start + 1 {
            parts.push(format!("S{start:02}, S{end:02}"));
        } else {
            parts.push(format!("S{start:02}"));
        }
        i += 1;
    }
    parts.join(", ")
}

pub fn build_mfc_sector_rows(tag: &NfcTag) -> Vec<Kv> {
    let Some(size) = MfcSize::detect(tag) else {
        return Vec::new();
    };
    let hygiene = summarize_mfc_key_hygiene(tag);
    let mad = decode_mfc_mad(&tag.mfc_blocks);

    let hyg_tone = if !hygiene.bad_access_sectors.is_empty() {
        Tone::Bad
    } else if !hygiene.default_sectors.is_empty() || !hygiene.locked_sectors.is_empty() {
        Tone::Warn
    } else {
        Tone::Ok
    };

    let (mad_val, mad_tone) = match &mad {
        Some(m) if m.all_crc_ok() => (m.summary(), Tone::Ok),
        Some(m) => (m.summary(), Tone::Bad),
        None => {
            let sec0_locked = hygiene
                .per_sector
                .first()
                .copied()
                .is_none_or(|p| p == SectorKeyPosture::Locked);
            if sec0_locked {
                ("Sector 00 locked (unread)".into(), Tone::Warn)
            } else {
                ("No MAD directory".into(), Tone::Dim)
            }
        }
    };

    let mut rows = Vec::with_capacity(2 + size.sectors());
    rows.push(Kv::new("Hygiene", fit_px(&hygiene.summary(), 246)).tone(hyg_tone));
    rows.push(Kv::new("MAD", fit_px(&mad_val, 246)).tone(mad_tone));

    for sec in 0..size.sectors() {
        let posture = hygiene
            .per_sector
            .get(sec)
            .copied()
            .unwrap_or(SectorKeyPosture::Locked);
        if posture == SectorKeyPosture::Locked {
            rows.push(Kv::new(format!("Sec {sec:02}"), "Locked (??)").tone(Tone::Dim));
            continue;
        }
        let (first, count) = mfc_sector_range(sec);
        let tr_idx = first + count - 1;
        let tr_blk = tag
            .mfc_blocks
            .get(tr_idx)
            .copied()
            .unwrap_or(MfcBlock::UNKNOWN);

        let first_val = (first..tr_idx).find_map(|b| {
            tag.mfc_blocks
                .get(b)
                .and_then(|blk| decode_mfc_block_as_value(b, blk))
        });

        let role = if sec == 0 && mad.is_some() {
            "MAD1".to_string()
        } else if sec == 16 && mad.as_ref().is_some_and(|m| m.mad2_present) {
            "MAD2".to_string()
        } else if let Some(vb) = first_val {
            format!("Val={}", vb.value)
        } else if let Some(entry) = mad.as_ref().and_then(|m| m.aid_for_sector(sec)) {
            if entry.aid == MAD_AID_NDEF {
                "NDEF".into()
            } else if entry.aid != 0 {
                format!("AID {:04X}", entry.aid)
            } else {
                "Free".into()
            }
        } else {
            "Data".into()
        };

        let (line, tone) = match decode_mfc_trailer_block(&tr_blk) {
            Ok(acc) => {
                let perm = acc.uniform_data_label();
                let txt = format!("{role} | {perm} | {}", posture.short_label());
                let t = match posture {
                    SectorKeyPosture::FactoryDefault => Tone::Warn,
                    SectorKeyPosture::PublicReadStandard => Tone::Accent,
                    SectorKeyPosture::UserKnownKey => Tone::Ok,
                    SectorKeyPosture::Locked => Tone::Dim,
                };
                (txt, t)
            }
            Err(AccessBitsError::ComplementMismatch { .. }) => {
                (format!("{role} | BAD ACCESS BITS!"), Tone::Bad)
            }
            Err(AccessBitsError::UnknownBytes) => (
                format!("{role} | Trailer ?? | {}", posture.short_label()),
                Tone::Warn,
            ),
        };
        rows.push(Kv::new(format!("Sec {sec:02}"), fit_px(&line, 246)).tone(tone));
    }
    rows
}

pub fn inspect_mfc_security_or_hygiene_popup(title: &str, tag: &NfcTag) -> InspectPopup {
    let Some(size) = MfcSize::detect(tag) else {
        let fallback = tag.security.as_deref().unwrap_or("UID / Header");
        return InspectPopup::text(title, fallback);
    };
    let hygiene = summarize_mfc_key_hygiene(tag);
    let mut body = format!(
        "{} ({} sectors, {} blocks, {} B)\nReadable: {}/{} sectors\n\n\
         Default / Factory keys ({}): {}\n\
         Public MAD / NDEF read ({}): {}\n\
         User known keys ({}): {}\n\
         Locked sectors ({}): {}",
        size.card_type(),
        size.sectors(),
        size.blocks(),
        size.bytes(),
        hygiene.sectors_read,
        hygiene.sectors_total,
        hygiene.default_sectors.len(),
        format_sector_list(&hygiene.default_sectors),
        hygiene.public_read_sectors.len(),
        format_sector_list(&hygiene.public_read_sectors),
        hygiene.user_key_sectors.len(),
        format_sector_list(&hygiene.user_key_sectors),
        hygiene.locked_sectors.len(),
        format_sector_list(&hygiene.locked_sectors),
    );
    if !hygiene.bad_access_sectors.is_empty() {
        body.push_str(&format!(
            "\nCorrupted access bits ({}): {}",
            hygiene.bad_access_sectors.len(),
            format_sector_list(&hygiene.bad_access_sectors)
        ));
    }
    if let Some(mad) = decode_mfc_mad(&tag.mfc_blocks) {
        body.push_str(&format!("\n\n{}", mad.summary()));
    }
    InspectPopup::text(title, &body)
}

pub fn inspect_mfc_mad_popup(tag: &NfcTag) -> InspectPopup {
    let Some(mad) = decode_mfc_mad(&tag.mfc_blocks) else {
        return InspectPopup::text(
            "MAD Directory",
            "No MIFARE Application Directory detected in Sector 00.",
        );
    };
    let gpb_txt = mad
        .gpb
        .map(|g| {
            format!(
                "0x{g:02X} (DA={} MA={} ADV={})",
                u8::from(g & 0x80 != 0),
                u8::from(g & 0x40 != 0),
                g & 0x03
            )
        })
        .unwrap_or_else(|| "??".into());
    let mut text = format!(
        "MAD Version: v{} ({})\nSector 00 GPB: {gpb_txt}\nPublisher Info1: 0x{:02X}\n\
         MAD1 CRC-8: {} (stored 0x{:02X}, expected 0x{:02X})",
        mad.version,
        if mad.multi_app { "multi-app" } else { "mono-app" },
        mad.info1,
        if mad.crc1_ok { "VALID" } else { "INVALID!" },
        mad.crc1_stored,
        mad.crc1_expected,
    );
    if mad.mad2_present {
        text.push_str(&format!(
            "\nPublisher Info2: 0x{:02X}\nMAD2 CRC-8: {} (stored 0x{:02X}, expected 0x{:02X})",
            mad.info2.unwrap_or(0),
            if mad.crc2_ok == Some(true) {
                "VALID"
            } else {
                "INVALID!"
            },
            mad.crc2_stored.unwrap_or(0),
            mad.crc2_expected.unwrap_or(0),
        ));
    }
    text.push_str("\n\nDirectory Entries:");
    let mut any_allocated = false;
    for entry in &mad.entries {
        if !entry.is_free() {
            any_allocated = true;
            text.push_str(&format!("\n  S{:02}: {}", entry.sector, entry.role_label()));
        }
    }
    if !any_allocated {
        text.push_str("\n  (all sectors marked free 0x0000)");
    }
    InspectPopup::text("MAD Directory", &text)
}

pub fn inspect_mfc_sector_popup(tag: &NfcTag, sector: usize) -> InspectPopup {
    let (first, count) = mfc_sector_range(sector);
    let tr_idx = first + count - 1;
    let title = format!("Sector {sector:02} (B{first:03}..B{tr_idx:03})");

    let hygiene = summarize_mfc_key_hygiene(tag);
    let posture = hygiene
        .per_sector
        .get(sector)
        .copied()
        .unwrap_or(SectorKeyPosture::Locked);

    let mut text = format!("Posture: {}", posture.short_label());
    if let Some(mad) = decode_mfc_mad(&tag.mfc_blocks) {
        if sector == 0 {
            text.push_str(&format!("\nRole: MAD1 directory ({})", if mad.crc1_ok { "CRC OK" } else { "BAD CRC!" }));
        } else if sector == 16 && mad.mad2_present {
            text.push_str(&format!(
                "\nRole: MAD2 directory ({})",
                if mad.crc2_ok == Some(true) { "CRC OK" } else { "BAD CRC!" }
            ));
        } else if let Some(entry) = mad.aid_for_sector(sector) {
            text.push_str(&format!("\nMAD AID: {}", entry.role_label()));
        }
    }

    let tr_blk = tag
        .mfc_blocks
        .get(tr_idx)
        .copied()
        .unwrap_or(MfcBlock::UNKNOWN);
    if (tr_blk.known_mask & 0x03C0) == 0x03C0 {
        text.push_str(&format!(
            "\nAccess Bytes: {:02X} {:02X} {:02X}  GPB: 0x{:02X}",
            tr_blk.data[6], tr_blk.data[7], tr_blk.data[8], tr_blk.data[9]
        ));
    }
    match decode_mfc_trailer_block(&tr_blk) {
        Ok(acc) => {
            for (grp, perm) in acc.data_groups.iter().enumerate() {
                text.push_str(&format!(
                    "\n{}: {}",
                    mfc_group_label(grp, count),
                    perm.detail_label()
                ));
            }
            text.push_str(&format!("\nTrailer: {}", acc.trailer.detail_label()));
        }
        Err(err) => {
            text.push_str(&format!("\nTrailer Decode: {}", err.label()));
        }
    }

    for blk_idx in first..tr_idx {
        if let Some(blk) = tag.mfc_blocks.get(blk_idx) {
            if let Some(vb) = decode_mfc_block_as_value(blk_idx, blk) {
                text.push_str(&format!(
                    "\nB{blk_idx:03} Value: {} (addr 0x{:02X})",
                    vb.value, vb.addr
                ));
            }
        }
    }

    // Omit the trailer bytes so user keys never appear in the text body.
    text.push_str("\n\nData Blocks:");
    let mut data_bytes = Vec::with_capacity((count - 1) * 16);
    let mut data_known = Vec::with_capacity((count - 1) * 16);
    for blk_idx in first..tr_idx {
        let blk = tag
            .mfc_blocks
            .get(blk_idx)
            .copied()
            .unwrap_or(MfcBlock::UNKNOWN);
        data_bytes.extend_from_slice(&blk.data);
        for bit in 0..16 {
            data_known.push(((blk.known_mask >> bit) & 1) != 0);
        }
    }
    InspectPopup::text(title, &text).and_bytes(&data_bytes, &data_known)
}

pub fn raw_block_annotation(tag: &NfcTag, blk_idx: usize, blk: &MfcBlock) -> Option<String> {
    if tag.mfc_blocks.len() < 4 {
        return None;
    }
    if let Some(vb) = decode_mfc_block_as_value(blk_idx, blk) {
        return Some(format!(
            "\nValue Block: {} (0x{:08X}), backup addr 0x{:02X}",
            vb.value, vb.value as u32, vb.addr
        ));
    }
    if mfc_is_trailer_block(blk_idx) {
        let (sec, _, cnt) = mfc_block_to_sector(blk_idx);
        let note = match decode_mfc_trailer_block(blk) {
            Ok(acc) => format!(
                "\nSec {sec:02} Trailer (GPB 0x{:02X}): {}: {}, {}: {}, {}: {} | {}",
                acc.gpb,
                mfc_group_label(0, cnt),
                acc.data_groups[0].short_label(),
                mfc_group_label(1, cnt),
                acc.data_groups[1].short_label(),
                mfc_group_label(2, cnt),
                acc.data_groups[2].short_label(),
                acc.trailer.detail_label()
            ),
            Err(e) => format!("\nSec {sec:02} Trailer: {}", e.label()),
        };
        return Some(note);
    }
    None
}
