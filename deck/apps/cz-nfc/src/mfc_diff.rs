use std::fmt;

#[cfg(feature = "gui")]
use cz_cap::mfc_codec::decode_mfc_trailer_block;
use cz_cap::mfc_codec::{
    decode_mfc_block_as_value, mfc_is_trailer_block, mfc_sector_range, MfcSize,
};
use cz_cap::st25::{MfcBlock, NfcTag};
#[cfg(feature = "gui")]
use cz_kit::screen::InspectPopup;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MfcValueDelta {
    pub old_val: i32,
    pub new_val: i32,
    pub delta: i64,
    pub old_addr: u8,
    pub new_addr: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MfcBlockDiff {
    pub sector: usize,
    pub block: usize,
    pub offset_in_sector: usize,
    pub is_trailer: bool,
    pub old_block: MfcBlock,
    pub new_block: MfcBlock,
    pub changed_bytes: u8,
    pub value_delta: Option<MfcValueDelta>,
}

impl MfcBlockDiff {
    pub fn row_key(&self) -> String {
        format!("S{:02} B{:03}", self.sector, self.block)
    }

    pub fn row_value(&self) -> String {
        if let Some(vd) = self.value_delta {
            return format!("Val {} -> {} ({:+})", vd.old_val, vd.new_val, vd.delta);
        }
        let first_change = (0..16usize).find_map(|i| {
            let known = ((self.old_block.known_mask & self.new_block.known_mask) >> i) & 1 != 0;
            (known && self.old_block.data[i] != self.new_block.data[i])
                .then_some((i, self.old_block.data[i], self.new_block.data[i]))
        });
        let role = if self.is_trailer { "Trl " } else { "" };
        match first_change {
            Some((off, a, b)) => format!(
                "{role}{}B chg (+{off:02X}: {a:02X}->{b:02X})",
                self.changed_bytes
            ),
            None => format!("{role}{}B chg", self.changed_bytes),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MfcDiffError {
    NotMifareClassic {
        side: &'static str,
        card_type: String,
    },
    EmptyBlocks {
        side: &'static str,
    },
    GeometryMismatch {
        old_size: MfcSize,
        new_size: MfcSize,
    },
}

impl fmt::Display for MfcDiffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotMifareClassic { side, card_type } => {
                write!(f, "{side} tag is not MIFARE Classic ({card_type})")
            }
            Self::EmptyBlocks { side } => {
                write!(f, "{side} tag has no captured M1 blocks")
            }
            Self::GeometryMismatch { old_size, new_size } => write!(
                f,
                "Geometry mismatch: {} ({} blks) vs {} ({} blks)",
                old_size.short_label(),
                old_size.blocks(),
                new_size.short_label(),
                new_size.blocks()
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MfcDiffReport {
    pub size: MfcSize,
    pub old_label: String,
    pub new_label: String,
    pub diffs: Vec<MfcBlockDiff>,
    pub changed_sectors: usize,
    pub skipped_locked_sectors: usize,
    pub skipped_unknown_blocks: usize,
}

impl MfcDiffReport {
    pub fn summary(&self) -> String {
        let blks = self.diffs.len();
        let secs = self.changed_sectors;
        let skip = self.skipped_locked_sectors;
        match (blks, skip) {
            (0, 0) => "0 blocks differ (identical)".into(),
            (0, s) => format!("0 blocks differ ({s} locked sec skipped)"),
            (x, 0) => format!("{x} blocks differ across {secs} sectors"),
            (x, s) => format!("{x} blocks differ across {secs} sectors ({s} locked skipped)"),
        }
    }
}

pub fn tag_diff_label(tag: &NfcTag) -> String {
    if let Some(file) = &tag.source_file {
        file.clone()
    } else {
        let uid = tag
            .uid
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        format!("Live {} {uid}", tag.card_type)
    }
}

pub fn diff_mfc_dumps(old: &NfcTag, new: &NfcTag) -> Result<MfcDiffReport, MfcDiffError> {
    let Some(old_size) = MfcSize::detect(old) else {
        return Err(MfcDiffError::NotMifareClassic {
            side: "Baseline",
            card_type: old.card_type.clone(),
        });
    };
    let Some(new_size) = MfcSize::detect(new) else {
        return Err(MfcDiffError::NotMifareClassic {
            side: "Target",
            card_type: new.card_type.clone(),
        });
    };
    if old_size != new_size {
        return Err(MfcDiffError::GeometryMismatch { old_size, new_size });
    }
    if old.mfc_blocks.is_empty() {
        return Err(MfcDiffError::EmptyBlocks { side: "Baseline" });
    }
    if new.mfc_blocks.is_empty() {
        return Err(MfcDiffError::EmptyBlocks { side: "Target" });
    }

    let mut diffs = Vec::new();
    let mut changed_sectors = 0usize;
    let mut skipped_locked_sectors = 0usize;
    let mut skipped_unknown_blocks = 0usize;

    for sec in 0..old_size.sectors() {
        let (first, count) = mfc_sector_range(sec);
        let old_sec_known = (first..first + count)
            .filter_map(|i| old.mfc_blocks.get(i))
            .any(MfcBlock::is_any_known);
        let new_sec_known = (first..first + count)
            .filter_map(|i| new.mfc_blocks.get(i))
            .any(MfcBlock::is_any_known);

        if !old_sec_known || !new_sec_known {
            skipped_locked_sectors += 1;
            skipped_unknown_blocks += count;
            continue;
        }

        let mut sec_changed = false;
        for off in 0..count {
            let blk_idx = first + off;
            let old_b = old
                .mfc_blocks
                .get(blk_idx)
                .copied()
                .unwrap_or(MfcBlock::UNKNOWN);
            let new_b = new
                .mfc_blocks
                .get(blk_idx)
                .copied()
                .unwrap_or(MfcBlock::UNKNOWN);

            if !old_b.is_any_known() || !new_b.is_any_known() {
                skipped_unknown_blocks += 1;
                continue;
            }

            let both_known = old_b.known_mask & new_b.known_mask;
            let mut changed_bytes = 0u8;
            for i in 0..16 {
                if ((both_known >> i) & 1) != 0 && old_b.data[i] != new_b.data[i] {
                    changed_bytes += 1;
                }
            }
            if changed_bytes == 0 {
                continue;
            }

            sec_changed = true;
            let is_trailer = mfc_is_trailer_block(blk_idx);
            let value_delta = match (
                decode_mfc_block_as_value(blk_idx, &old_b),
                decode_mfc_block_as_value(blk_idx, &new_b),
            ) {
                (Some(vo), Some(vn)) => Some(MfcValueDelta {
                    old_val: vo.value,
                    new_val: vn.value,
                    delta: i64::from(vn.value) - i64::from(vo.value),
                    old_addr: vo.addr,
                    new_addr: vn.addr,
                }),
                _ => None,
            };

            diffs.push(MfcBlockDiff {
                sector: sec,
                block: blk_idx,
                offset_in_sector: off,
                is_trailer,
                old_block: old_b,
                new_block: new_b,
                changed_bytes,
                value_delta,
            });
        }
        if sec_changed {
            changed_sectors += 1;
        }
    }

    Ok(MfcDiffReport {
        size: old_size,
        old_label: tag_diff_label(old),
        new_label: tag_diff_label(new),
        diffs,
        changed_sectors,
        skipped_locked_sectors,
        skipped_unknown_blocks,
    })
}

#[cfg(feature = "gui")]
pub fn inspect_mfc_diff_popup(
    old_label: &str,
    new_label: &str,
    diff: &MfcBlockDiff,
) -> InspectPopup {
    let title = format!("Diff S{:02} Blk {:03}", diff.sector, diff.block);
    let role = if diff.is_trailer {
        "Sector Trailer".to_string()
    } else if diff.block == 0 {
        "Manufacturer Block".to_string()
    } else {
        format!("Data Block (offset {})", diff.offset_in_sector)
    };
    let mut header = format!("{role} | {} byte(s) changed", diff.changed_bytes);
    if let Some(vd) = diff.value_delta {
        header.push_str(&format!(
            "\nValue: {} -> {} (delta {:+}), addr 0x{:02X} -> 0x{:02X}",
            vd.old_val, vd.new_val, vd.delta, vd.old_addr, vd.new_addr
        ));
    }
    if diff.is_trailer {
        let old_acc = decode_mfc_trailer_block(&diff.old_block)
            .map(|a| format!("{} / {}", a.uniform_data_label(), a.trailer.short_label()))
            .unwrap_or_else(|e| e.label().into());
        let new_acc = decode_mfc_trailer_block(&diff.new_block)
            .map(|a| format!("{} / {}", a.uniform_data_label(), a.trailer.short_label()))
            .unwrap_or_else(|e| e.label().into());
        header.push_str(&format!("\nOld Perm: {old_acc}\nNew Perm: {new_acc}"));
    }
    header.push_str(&format!("\n\nOld ({old_label}):"));

    let old_known: [bool; 16] =
        std::array::from_fn(|i| ((diff.old_block.known_mask >> i) & 1) != 0);
    let new_known: [bool; 16] =
        std::array::from_fn(|i| ((diff.new_block.known_mask >> i) & 1) != 0);

    InspectPopup::text(title, &header)
        .and_bytes(&diff.old_block.data, &old_known)
        .and_text(&format!("\nNew ({new_label}):"))
        .and_bytes(&diff.new_block.data, &new_known)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::an10833::NfcProtocol;
    use cz_cap::mfc_codec::encode_mfc_value_block;

    fn sample_1k() -> NfcTag {
        let mut blocks = vec![MfcBlock::known([0u8; 16]); 64];
        blocks[0] = MfcBlock::known([
            0xDE, 0xAD, 0xBE, 0xEF, 0x22, 0x08, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ]);
        for s in 0..16 {
            blocks[s * 4 + 3] = MfcBlock::known([
                0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x07, 0x80, 0x69, 0xFF, 0xFF, 0xFF, 0xFF,
                0xFF, 0xFF,
            ]);
        }
        blocks[4] = MfcBlock::known(encode_mfc_value_block(100, 0x04));
        NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "MIFARE Classic 1K".into(),
            uid: vec![0xDE, 0xAD, 0xBE, 0xEF],
            atqa: Some([0x04, 0x00]),
            sak: Some(0x08),
            mfc_blocks: blocks,
            sectors_read: 16,
            sectors_total: 16,
            ..Default::default()
        }
    }

    #[test]
    fn diff_handles_identical_value_deltas_locked_sectors_and_size_mismatch() {
        let base = sample_1k();
        let ident = diff_mfc_dumps(&base, &base).unwrap();
        assert!(ident.diffs.is_empty());
        assert_eq!(ident.skipped_locked_sectors, 0);
        assert_eq!(ident.summary(), "0 blocks differ (identical)");

        let mut next = base.clone();
        next.mfc_blocks[4] = MfcBlock::known(encode_mfc_value_block(75, 0x04));
        next.mfc_blocks[8].data[0] = 0x99;
        for b in 20..24 {
            next.mfc_blocks[b] = MfcBlock::UNKNOWN;
        }
        let rep = diff_mfc_dumps(&base, &next).unwrap();
        assert_eq!(rep.diffs.len(), 2);
        assert_eq!(rep.changed_sectors, 2);
        assert_eq!(rep.skipped_locked_sectors, 1);
        assert_eq!(
            rep.summary(),
            "2 blocks differ across 2 sectors (1 locked skipped)"
        );
        assert_eq!(
            rep.diffs[0].value_delta,
            Some(MfcValueDelta {
                old_val: 100,
                new_val: 75,
                delta: -25,
                old_addr: 4,
                new_addr: 4,
            })
        );
        assert_eq!(rep.diffs[0].row_value(), "Val 100 -> 75 (-25)");

        let mut min_tag = base.clone();
        let mut max_tag = base.clone();
        min_tag.mfc_blocks[5] = MfcBlock::known(encode_mfc_value_block(i32::MIN, 5));
        max_tag.mfc_blocks[5] = MfcBlock::known(encode_mfc_value_block(i32::MAX, 5));
        let ext = diff_mfc_dumps(&min_tag, &max_tag).unwrap();
        assert_eq!(
            ext.diffs[0].value_delta.unwrap().delta,
            i64::from(i32::MAX) - i64::from(i32::MIN)
        );

        let mut tag_4k = base.clone();
        tag_4k.card_type = "MIFARE Classic 4K".into();
        tag_4k.sak = Some(0x18);
        tag_4k.mfc_blocks.resize(256, MfcBlock::UNKNOWN);
        assert_eq!(
            diff_mfc_dumps(&base, &tag_4k),
            Err(MfcDiffError::GeometryMismatch {
                old_size: MfcSize::Classic1K,
                new_size: MfcSize::Classic4K,
            })
        );
    }
}
