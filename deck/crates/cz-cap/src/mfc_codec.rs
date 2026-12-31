use crate::nfc_deep::DEFAULT_MFC_KEYS;
use crate::st25::{MfcBlock, NfcProtocol, NfcTag};

pub const MAD_KEY_A: [u8; 6] = [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5];
pub const NDEF_KEY_A: [u8; 6] = [0xD3, 0xF7, 0xD3, 0xF7, 0xD3, 0xF7];
pub const FACTORY_KEY: [u8; 6] = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
pub const ZERO_KEY: [u8; 6] = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00];

pub const MAD_AID_NDEF: u16 = 0xE103;
pub const MAD_ACCESS_BYTES: [u8; 3] = [0x78, 0x77, 0x88];
pub const NDEF_RW_ACCESS_BYTES: [u8; 3] = [0x7F, 0x07, 0x88];
pub const TRANSPORT_ACCESS_BYTES: [u8; 3] = [0xFF, 0x07, 0x80];
pub const MAD_V1_GPB: u8 = 0xC1;
pub const MAD_V2_GPB: u8 = 0xC2;
pub const NDEF_RW_GPB: u8 = 0x40;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MfcSize {
    Mini,
    Classic1K,
    Classic4K,
}

impl MfcSize {
    pub const fn sectors(self) -> usize {
        match self {
            Self::Mini => 5,
            Self::Classic1K => 16,
            Self::Classic4K => 40,
        }
    }

    pub const fn blocks(self) -> usize {
        match self {
            Self::Mini => 20,
            Self::Classic1K => 64,
            Self::Classic4K => 256,
        }
    }

    pub const fn bytes(self) -> usize {
        self.blocks() * 16
    }

    pub const fn default_sak(self) -> u8 {
        match self {
            Self::Mini => 0x09,
            Self::Classic1K => 0x08,
            Self::Classic4K => 0x18,
        }
    }

    pub const fn default_atqa(self) -> [u8; 2] {
        match self {
            Self::Mini | Self::Classic1K => [0x04, 0x00],
            Self::Classic4K => [0x02, 0x00],
        }
    }

    pub const fn card_type(self) -> &'static str {
        match self {
            Self::Mini => "MIFARE Mini",
            Self::Classic1K => "MIFARE Classic 1K",
            Self::Classic4K => "MIFARE Classic 4K",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Mini => "Mini",
            Self::Classic1K => "1K",
            Self::Classic4K => "4K",
        }
    }

    pub const fn from_blocks_len(len: usize) -> Option<Self> {
        match len {
            20 => Some(Self::Mini),
            64 => Some(Self::Classic1K),
            256 => Some(Self::Classic4K),
            _ => None,
        }
    }

    pub const fn from_sectors(sectors: usize) -> Option<Self> {
        match sectors {
            5 => Some(Self::Mini),
            16 => Some(Self::Classic1K),
            40 => Some(Self::Classic4K),
            _ => None,
        }
    }

    pub const fn from_sak(sak: u8) -> Option<Self> {
        match sak {
            0x09 => Some(Self::Mini),
            0x08 | 0x28 | 0x88 => Some(Self::Classic1K),
            0x18 | 0x38 => Some(Self::Classic4K),
            _ => None,
        }
    }

    pub fn from_subtype_str(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        if lower == "mini" || lower.contains("mifare mini") || lower.contains("classic mini") {
            Some(Self::Mini)
        } else if lower == "4k" || lower.contains("4k") {
            Some(Self::Classic4K)
        } else if lower == "1k" || lower.contains("1k") {
            Some(Self::Classic1K)
        } else {
            None
        }
    }

    pub fn detect(tag: &NfcTag) -> Option<Self> {
        if let Some(sz) = Self::from_blocks_len(tag.mfc_blocks.len()) {
            return Some(sz);
        }
        if !tag.mfc_blocks.is_empty() {
            return Some(if tag.mfc_blocks.len() > 64 {
                Self::Classic4K
            } else if tag.mfc_blocks.len() > 20 {
                Self::Classic1K
            } else {
                Self::Mini
            });
        }
        if let Some(sz) = Self::from_sectors(tag.sectors_total) {
            return Some(sz);
        }
        if tag.protocol != NfcProtocol::NfcA {
            return None;
        }
        if let Some(sz) = Self::from_subtype_str(&tag.card_type) {
            return Some(sz);
        }
        if let Some(sak) = tag.sak {
            if tag.ats.is_none() || matches!(sak, 0x28 | 0x38) {
                if let Some(sz) = Self::from_sak(sak) {
                    return Some(sz);
                }
            }
        }
        let lower = tag.card_type.to_ascii_lowercase();
        if lower.contains("mifare classic") || lower.contains("infineon mifare") {
            return Some(Self::Classic1K);
        }
        None
    }
}

#[inline]
pub const fn mfc_sector_range(sector: usize) -> (usize, usize) {
    if sector < 32 {
        (sector * 4, 4)
    } else {
        (128 + (sector - 32) * 16, 16)
    }
}

#[inline]
pub const fn mfc_sector_trailer_block(sector: usize) -> usize {
    let (first, count) = mfc_sector_range(sector);
    first + count - 1
}

#[inline]
pub const fn mfc_block_to_sector(block: usize) -> (usize, usize, usize) {
    if block < 128 {
        (block / 4, block % 4, 4)
    } else {
        (32 + (block - 128) / 16, (block - 128) % 16, 16)
    }
}

#[inline]
pub const fn mfc_is_trailer_block(block: usize) -> bool {
    let (_, off, cnt) = mfc_block_to_sector(block);
    off + 1 == cnt
}

#[inline]
pub const fn mfc_access_group(offset_in_sector: usize, blocks_in_sector: usize) -> Option<usize> {
    match blocks_in_sector {
        4 if offset_in_sector < 4 => Some(offset_in_sector),
        16 if offset_in_sector < 16 => Some(match offset_in_sector {
            0..=4 => 0,
            5..=9 => 1,
            10..=14 => 2,
            _ => 3,
        }),
        _ => None,
    }
}

pub const fn mfc_data_group_offsets(group: usize, blocks_in_sector: usize) -> &'static [usize] {
    match (blocks_in_sector, group) {
        (4, 0) => &[0],
        (4, 1) => &[1],
        (4, 2) => &[2],
        (16, 0) => &[0, 1, 2, 3, 4],
        (16, 1) => &[5, 6, 7, 8, 9],
        (16, 2) => &[10, 11, 12, 13, 14],
        _ => &[],
    }
}

pub const fn mfc_group_label(group: usize, blocks_in_sector: usize) -> &'static str {
    match (blocks_in_sector, group) {
        (4, 0) => "B0",
        (4, 1) => "B1",
        (4, 2) => "B2",
        (4, 3) => "Trailer",
        (16, 0) => "B0..4",
        (16, 1) => "B5..9",
        (16, 2) => "B10..14",
        (16, 3) => "Trailer",
        _ => "?",
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum KeyRule {
    Never,
    KeyA,
    KeyB,
    KeyAB,
}

impl KeyRule {
    pub const fn allows(self, is_key_b: bool) -> bool {
        match self {
            Self::Never => false,
            Self::KeyA => !is_key_b,
            Self::KeyB => is_key_b,
            Self::KeyAB => true,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Never => "-",
            Self::KeyA => "A",
            Self::KeyB => "B",
            Self::KeyAB => "A|B",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DataBlockPerm {
    pub bits: (u8, u8, u8),
    pub read: KeyRule,
    pub write: KeyRule,
    pub increment: KeyRule,
    pub dec_transfer_restore: KeyRule,
}

impl DataBlockPerm {
    pub const fn from_bits(c1: u8, c2: u8, c3: u8) -> Self {
        let bits = (c1 & 1, c2 & 1, c3 & 1);
        match bits {
            (0, 0, 0) => Self {
                bits,
                read: KeyRule::KeyAB,
                write: KeyRule::KeyAB,
                increment: KeyRule::KeyAB,
                dec_transfer_restore: KeyRule::KeyAB,
            },
            (0, 1, 0) => Self {
                bits,
                read: KeyRule::KeyAB,
                write: KeyRule::Never,
                increment: KeyRule::Never,
                dec_transfer_restore: KeyRule::Never,
            },
            (1, 0, 0) => Self {
                bits,
                read: KeyRule::KeyAB,
                write: KeyRule::KeyB,
                increment: KeyRule::Never,
                dec_transfer_restore: KeyRule::Never,
            },
            (1, 1, 0) => Self {
                bits,
                read: KeyRule::KeyAB,
                write: KeyRule::KeyB,
                increment: KeyRule::KeyB,
                dec_transfer_restore: KeyRule::KeyAB,
            },
            (0, 0, 1) => Self {
                bits,
                read: KeyRule::KeyAB,
                write: KeyRule::Never,
                increment: KeyRule::Never,
                dec_transfer_restore: KeyRule::KeyAB,
            },
            (0, 1, 1) => Self {
                bits,
                read: KeyRule::KeyB,
                write: KeyRule::KeyB,
                increment: KeyRule::Never,
                dec_transfer_restore: KeyRule::Never,
            },
            (1, 0, 1) => Self {
                bits,
                read: KeyRule::KeyB,
                write: KeyRule::Never,
                increment: KeyRule::Never,
                dec_transfer_restore: KeyRule::Never,
            },
            _ => Self {
                bits,
                read: KeyRule::Never,
                write: KeyRule::Never,
                increment: KeyRule::Never,
                dec_transfer_restore: KeyRule::Never,
            },
        }
    }

    pub const fn short_label(&self) -> &'static str {
        match self.bits {
            (0, 0, 0) => "Transport",
            (0, 1, 0) => "Read-Only",
            (1, 0, 0) => "R:A|B W:B",
            (1, 1, 0) => "Val Dec:A|B Inc:B",
            (0, 0, 1) => "Val Dec:A|B",
            (0, 1, 1) => "R:B W:B",
            (1, 0, 1) => "R:B Read-Only",
            _ => "No Access",
        }
    }

    pub fn detail_label(&self) -> String {
        format!(
            "{} (R:{} W:{} Inc:{} Dec:{})",
            self.short_label(),
            self.read.label(),
            self.write.label(),
            self.increment.label(),
            self.dec_transfer_restore.label()
        )
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TrailerPerm {
    pub bits: (u8, u8, u8),
    pub key_a_write: KeyRule,
    pub access_read: KeyRule,
    pub access_write: KeyRule,
    pub key_b_read: KeyRule,
    pub key_b_write: KeyRule,
}

impl TrailerPerm {
    /// Hardware never returns Key A on a trailer read.
    pub const fn from_bits(c1: u8, c2: u8, c3: u8) -> Self {
        let bits = (c1 & 1, c2 & 1, c3 & 1);
        match bits {
            (0, 0, 0) => Self {
                bits,
                key_a_write: KeyRule::KeyA,
                access_read: KeyRule::KeyA,
                access_write: KeyRule::Never,
                key_b_read: KeyRule::KeyA,
                key_b_write: KeyRule::KeyA,
            },
            (0, 1, 0) => Self {
                bits,
                key_a_write: KeyRule::Never,
                access_read: KeyRule::KeyA,
                access_write: KeyRule::Never,
                key_b_read: KeyRule::KeyA,
                key_b_write: KeyRule::Never,
            },
            (1, 0, 0) => Self {
                bits,
                key_a_write: KeyRule::KeyB,
                access_read: KeyRule::KeyAB,
                access_write: KeyRule::Never,
                key_b_read: KeyRule::Never,
                key_b_write: KeyRule::KeyB,
            },
            (1, 1, 0) => Self {
                bits,
                key_a_write: KeyRule::Never,
                access_read: KeyRule::KeyAB,
                access_write: KeyRule::Never,
                key_b_read: KeyRule::Never,
                key_b_write: KeyRule::Never,
            },
            (0, 0, 1) => Self {
                bits,
                key_a_write: KeyRule::KeyA,
                access_read: KeyRule::KeyA,
                access_write: KeyRule::KeyA,
                key_b_read: KeyRule::KeyA,
                key_b_write: KeyRule::KeyA,
            },
            (0, 1, 1) => Self {
                bits,
                key_a_write: KeyRule::KeyB,
                access_read: KeyRule::KeyAB,
                access_write: KeyRule::KeyB,
                key_b_read: KeyRule::Never,
                key_b_write: KeyRule::KeyB,
            },
            (1, 0, 1) => Self {
                bits,
                key_a_write: KeyRule::Never,
                access_read: KeyRule::KeyAB,
                access_write: KeyRule::KeyB,
                key_b_read: KeyRule::Never,
                key_b_write: KeyRule::Never,
            },
            _ => Self {
                bits,
                key_a_write: KeyRule::Never,
                access_read: KeyRule::KeyAB,
                access_write: KeyRule::Never,
                key_b_read: KeyRule::Never,
                key_b_write: KeyRule::Never,
            },
        }
    }

    pub const fn key_b_readable_by_a(&self) -> bool {
        matches!(self.key_b_read, KeyRule::KeyA | KeyRule::KeyAB)
    }

    pub const fn has_full_recovery(&self) -> bool {
        matches!(self.bits, (0, 0, 1) | (0, 1, 1))
    }

    pub const fn recovery_key_rule(&self) -> KeyRule {
        match self.bits {
            (0, 0, 1) => KeyRule::KeyA,
            (0, 1, 1) => KeyRule::KeyB,
            _ => KeyRule::Never,
        }
    }

    pub const fn short_label(&self) -> &'static str {
        match self.bits {
            (0, 0, 1) => "Transport (W:A)",
            (0, 1, 1) => "Managed (W:B)",
            (0, 0, 0) => "Keys W:A, Acc RO",
            (1, 0, 0) => "Keys W:B, Acc RO",
            (1, 0, 1) => "Keys RO, Acc W:B",
            (0, 1, 0) => "Frozen RO (KeyB R:A)",
            _ => "Frozen RO",
        }
    }

    pub fn detail_label(&self) -> String {
        format!(
            "KeyA W:{} | Acc R:{} W:{} | KeyB R:{} W:{}",
            self.key_a_write.label(),
            self.access_read.label(),
            self.access_write.label(),
            self.key_b_read.label(),
            self.key_b_write.label()
        )
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AccessBitsError {
    UnknownBytes,
    ComplementMismatch {
        c1_ok: bool,
        c2_ok: bool,
        c3_ok: bool,
    },
}

impl AccessBitsError {
    pub const fn label(self) -> &'static str {
        match self {
            Self::UnknownBytes => "Access bytes unread (??)",
            Self::ComplementMismatch { .. } => "Corrupted access bits (~C1/~C2/~C3 mismatch)",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DecodedAccessBits {
    pub data_groups: [DataBlockPerm; 3],
    pub trailer: TrailerPerm,
    pub gpb: u8,
}

impl DecodedAccessBits {
    pub fn data_perm_for_offset(
        &self,
        offset_in_sector: usize,
        blocks_in_sector: usize,
    ) -> Option<DataBlockPerm> {
        let grp = mfc_access_group(offset_in_sector, blocks_in_sector)?;
        (grp < 3).then(|| self.data_groups[grp])
    }

    pub fn uniform_data_label(&self) -> &'static str {
        let l0 = self.data_groups[0].short_label();
        if self.data_groups[1].short_label() == l0 && self.data_groups[2].short_label() == l0 {
            l0
        } else {
            "Mixed Perms"
        }
    }
}

pub fn decode_mfc_access_bits(bytes_6_to_9: [u8; 4]) -> Result<DecodedAccessBits, AccessBitsError> {
    let [b6, b7, b8, gpb] = bytes_6_to_9;
    let inv_c1 = b6 & 0x0F;
    let inv_c2 = (b6 >> 4) & 0x0F;
    let inv_c3 = b7 & 0x0F;
    let c1 = (b7 >> 4) & 0x0F;
    let c2 = b8 & 0x0F;
    let c3 = (b8 >> 4) & 0x0F;

    let c1_ok = (inv_c1 ^ c1) == 0x0F;
    let c2_ok = (inv_c2 ^ c2) == 0x0F;
    let c3_ok = (inv_c3 ^ c3) == 0x0F;
    if !(c1_ok && c2_ok && c3_ok) {
        return Err(AccessBitsError::ComplementMismatch {
            c1_ok,
            c2_ok,
            c3_ok,
        });
    }

    let tuple = |g: u8| ((c1 >> g) & 1, (c2 >> g) & 1, (c3 >> g) & 1);
    let (g0_1, g0_2, g0_3) = tuple(0);
    let (g1_1, g1_2, g1_3) = tuple(1);
    let (g2_1, g2_2, g2_3) = tuple(2);
    let (tr_1, tr_2, tr_3) = tuple(3);

    Ok(DecodedAccessBits {
        data_groups: [
            DataBlockPerm::from_bits(g0_1, g0_2, g0_3),
            DataBlockPerm::from_bits(g1_1, g1_2, g1_3),
            DataBlockPerm::from_bits(g2_1, g2_2, g2_3),
        ],
        trailer: TrailerPerm::from_bits(tr_1, tr_2, tr_3),
        gpb,
    })
}

pub fn decode_mfc_trailer_block(blk: &MfcBlock) -> Result<DecodedAccessBits, AccessBitsError> {
    if (blk.known_mask & 0x03C0) != 0x03C0 {
        return Err(AccessBitsError::UnknownBytes);
    }
    decode_mfc_access_bits([blk.data[6], blk.data[7], blk.data[8], blk.data[9]])
}

pub const fn encode_mfc_access_bits(
    g0: (u8, u8, u8),
    g1: (u8, u8, u8),
    g2: (u8, u8, u8),
    tr: (u8, u8, u8),
    gpb: u8,
) -> [u8; 4] {
    let c1 = (g0.0 & 1) | ((g1.0 & 1) << 1) | ((g2.0 & 1) << 2) | ((tr.0 & 1) << 3);
    let c2 = (g0.1 & 1) | ((g1.1 & 1) << 1) | ((g2.1 & 1) << 2) | ((tr.1 & 1) << 3);
    let c3 = (g0.2 & 1) | ((g1.2 & 1) << 1) | ((g2.2 & 1) << 2) | ((tr.2 & 1) << 3);
    let inv_c1 = (!c1) & 0x0F;
    let inv_c2 = (!c2) & 0x0F;
    let inv_c3 = (!c3) & 0x0F;
    let b6 = inv_c1 | (inv_c2 << 4);
    let b7 = inv_c3 | (c1 << 4);
    let b8 = c2 | (c3 << 4);
    [b6, b7, b8, gpb]
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SafeTrailerError {
    CorruptedAccessBits,
    TrailerLockout,
    DataBlockLockout,
}

impl SafeTrailerError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::CorruptedAccessBits => "refused trailer write: invalid C1/C2/C3 complement bits",
            Self::TrailerLockout => {
                "refused trailer write: access bits would lock out future trailer writes"
            }
            Self::DataBlockLockout => {
                "refused trailer write: data access bits (1,1,1) lock out block access"
            }
        }
    }
}

pub fn validate_safe_sector_trailer(
    trailer: &[u8; 16],
) -> Result<DecodedAccessBits, SafeTrailerError> {
    let decoded = decode_mfc_access_bits([trailer[6], trailer[7], trailer[8], trailer[9]])
        .map_err(|_| SafeTrailerError::CorruptedAccessBits)?;
    if !decoded.trailer.has_full_recovery() {
        return Err(SafeTrailerError::TrailerLockout);
    }
    if decoded.data_groups.iter().any(|g| g.bits == (1, 1, 1)) {
        return Err(SafeTrailerError::DataBlockLockout);
    }
    Ok(decoded)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MfcValueBlock {
    pub value: i32,
    pub addr: u8,
}

pub const fn encode_mfc_value_block(value: i32, addr: u8) -> [u8; 16] {
    let v = value.to_le_bytes();
    [
        v[0], v[1], v[2], v[3], !v[0], !v[1], !v[2], !v[3], v[0], v[1], v[2], v[3], addr, !addr,
        addr, !addr,
    ]
}

pub fn decode_mfc_value_block(bytes: &[u8; 16]) -> Option<MfcValueBlock> {
    for i in 0..4 {
        if bytes[i] != bytes[8 + i] || (bytes[i] ^ bytes[4 + i]) != 0xFF {
            return None;
        }
    }
    let addr = bytes[12];
    if bytes[14] != addr || bytes[13] != !addr || bytes[15] != !addr {
        return None;
    }
    Some(MfcValueBlock {
        value: i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        addr,
    })
}

pub fn decode_mfc_block_as_value(block_idx: usize, blk: &MfcBlock) -> Option<MfcValueBlock> {
    if block_idx == 0 || mfc_is_trailer_block(block_idx) || !blk.is_fully_known() {
        return None;
    }
    decode_mfc_value_block(&blk.data)
}

/// CRC-8/MIFARE-MAD (AN10787): polynomial `0x1D`, bit-mirrored preset `0xC7`.
pub fn mad_crc8(data: &[u8]) -> u8 {
    let mut crc = 0xC7u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x1D
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MadEntry {
    pub sector: usize,
    pub aid: u16,
}

impl MadEntry {
    pub const fn is_free(self) -> bool {
        self.aid == 0x0000
    }

    pub const fn is_ndef(self) -> bool {
        self.aid == MAD_AID_NDEF
    }

    pub fn role_label(self) -> String {
        match self.aid {
            0x0000 => "Free (0x0000)".into(),
            0x0001 => "Defect (0x0001)".into(),
            0x0002 => "Reserved (0x0002)".into(),
            0x0003 => "Dir Trail (0x0003)".into(),
            0x0004 => "Holder Info (0x0004)".into(),
            0x0005 => "Not Applicable (0x0005)".into(),
            MAD_AID_NDEF => "NFC Forum NDEF (0xE103)".into(),
            other => format!("Custom AID 0x{other:04X}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedMad {
    pub version: u8,
    pub gpb: Option<u8>,
    pub multi_app: bool,
    pub info1: u8,
    pub crc1_stored: u8,
    pub crc1_expected: u8,
    pub crc1_ok: bool,
    pub mad2_present: bool,
    pub info2: Option<u8>,
    pub crc2_stored: Option<u8>,
    pub crc2_expected: Option<u8>,
    pub crc2_ok: Option<bool>,
    pub entries: Vec<MadEntry>,
}

impl DecodedMad {
    pub fn all_crc_ok(&self) -> bool {
        self.crc1_ok && self.crc2_ok.unwrap_or(true)
    }

    pub fn ndef_sectors(&self) -> Vec<usize> {
        self.entries
            .iter()
            .filter(|e| e.is_ndef())
            .map(|e| e.sector)
            .collect()
    }

    pub fn custom_entries(&self) -> Vec<MadEntry> {
        self.entries
            .iter()
            .copied()
            .filter(|e| !e.is_free() && !e.is_ndef())
            .collect()
    }

    pub fn aid_for_sector(&self, sector: usize) -> Option<MadEntry> {
        self.entries.iter().copied().find(|e| e.sector == sector)
    }

    pub fn summary(&self) -> String {
        let crc_txt = if self.all_crc_ok() {
            "CRC OK"
        } else if !self.crc1_ok {
            "MAD1 BAD CRC"
        } else {
            "MAD2 BAD CRC"
        };
        let ndef_n = self.ndef_sectors().len();
        let custom_n = self.custom_entries().len();
        match (ndef_n, custom_n) {
            (0, 0) => format!("MAD v{} ({crc_txt}): empty", self.version),
            (n, 0) => format!("MAD v{} ({crc_txt}): {n} NDEF sec", self.version),
            (0, c) => format!("MAD v{} ({crc_txt}): {c} app sec", self.version),
            (n, c) => format!("MAD v{} ({crc_txt}): {n} NDEF, {c} app", self.version),
        }
    }
}

pub fn decode_mfc_mad(blocks: &[MfcBlock]) -> Option<DecodedMad> {
    if blocks.len() < 4 || !blocks[1].is_fully_known() || !blocks[2].is_fully_known() {
        return None;
    }
    let sectors_total = MfcSize::from_blocks_len(blocks.len()).map_or_else(
        || {
            if blocks.len() >= 256 {
                40
            } else if blocks.len() >= 64 {
                16
            } else {
                blocks.len() / 4
            }
        },
        MfcSize::sectors,
    );

    let mut mad1 = [0u8; 32];
    mad1[..16].copy_from_slice(&blocks[1].data);
    mad1[16..32].copy_from_slice(&blocks[2].data);

    let crc1_stored = mad1[0];
    let info1 = mad1[1];
    let crc1_expected = mad_crc8(&mad1[1..32]);
    let crc1_ok = crc1_stored == crc1_expected;

    let tr0 = &blocks[3];
    let tr0_gpb = ((tr0.known_mask & (1 << 9)) != 0).then_some(tr0.data[9]);
    let tr0_has_mad_key = (tr0.known_mask & 0x003F) == 0x003F && tr0.data[..6] == MAD_KEY_A;
    let gpb_claims_mad = tr0_gpb.is_some_and(|g| (g & 0x80) != 0 && matches!(g & 0x03, 1 | 2));
    let any_ndef_aid = (1..=15usize).any(|s| mad1[s * 2..s * 2 + 2] == [0x03, 0xE1]);
    let non_zero_body = mad1[1..32].iter().any(|&b| b != 0);

    if !(tr0_has_mad_key || gpb_claims_mad || any_ndef_aid || (crc1_ok && non_zero_body)) {
        return None;
    }

    let mut entries = Vec::new();
    for s in 1..sectors_total.min(16) {
        let aid = u16::from_le_bytes([mad1[s * 2], mad1[s * 2 + 1]]);
        entries.push(MadEntry { sector: s, aid });
    }

    let mut version = match tr0_gpb.map(|g| g & 0x03) {
        Some(2) => 2,
        _ => 1,
    };
    let multi_app = tr0_gpb.is_some_and(|g| (g & 0x40) != 0);

    let mut mad2_present = false;
    let mut info2 = None;
    let mut crc2_stored = None;
    let mut crc2_expected = None;
    let mut crc2_ok = None;

    if sectors_total > 16
        && blocks.len() >= 68
        && blocks[64].is_fully_known()
        && blocks[65].is_fully_known()
        && blocks[66].is_fully_known()
    {
        let mut mad2 = [0u8; 48];
        mad2[..16].copy_from_slice(&blocks[64].data);
        mad2[16..32].copy_from_slice(&blocks[65].data);
        mad2[32..48].copy_from_slice(&blocks[66].data);
        let c2_st = mad2[0];
        let c2_exp = mad_crc8(&mad2[1..48]);
        let c2_valid = c2_st == c2_exp;
        let tr16 = &blocks[67];
        let tr16_mad_key = (tr16.known_mask & 0x003F) == 0x003F && tr16.data[..6] == MAD_KEY_A;
        let any_mad2_ndef = (1..=23usize).any(|i| mad2[i * 2..i * 2 + 2] == [0x03, 0xE1]);
        let mad2_nonzero = mad2[1..48].iter().any(|&b| b != 0);

        if version == 2 || tr16_mad_key || any_mad2_ndef || (c2_valid && mad2_nonzero) {
            version = 2;
            mad2_present = true;
            info2 = Some(mad2[1]);
            crc2_stored = Some(c2_st);
            crc2_expected = Some(c2_exp);
            crc2_ok = Some(c2_valid);
            for idx in 1..=23usize {
                let sec = 16 + idx;
                if sec < sectors_total {
                    let aid = u16::from_le_bytes([mad2[idx * 2], mad2[idx * 2 + 1]]);
                    entries.push(MadEntry { sector: sec, aid });
                }
            }
        }
    }

    Some(DecodedMad {
        version,
        gpb: tr0_gpb,
        multi_app,
        info1,
        crc1_stored,
        crc1_expected,
        crc1_ok,
        mad2_present,
        info2,
        crc2_stored,
        crc2_expected,
        crc2_ok,
        entries,
    })
}

pub fn build_mfc_mad_v1(info_byte: u8, aids_1_to_15: &[u16; 15]) -> ([u8; 16], [u8; 16]) {
    let mut raw = [0u8; 32];
    raw[1] = info_byte & 0x3F;
    for (i, &aid) in aids_1_to_15.iter().enumerate() {
        let [lo, hi] = aid.to_le_bytes();
        raw[2 + i * 2] = lo;
        raw[2 + i * 2 + 1] = hi;
    }
    raw[0] = mad_crc8(&raw[1..32]);
    let mut b1 = [0u8; 16];
    let mut b2 = [0u8; 16];
    b1.copy_from_slice(&raw[..16]);
    b2.copy_from_slice(&raw[16..32]);
    (b1, b2)
}

pub fn build_mfc_mad_v2(
    info_byte: u8,
    aids_17_to_39: &[u16; 23],
) -> ([u8; 16], [u8; 16], [u8; 16]) {
    let mut raw = [0u8; 48];
    raw[1] = info_byte & 0x3F;
    for (i, &aid) in aids_17_to_39.iter().enumerate() {
        let [lo, hi] = aid.to_le_bytes();
        raw[2 + i * 2] = lo;
        raw[2 + i * 2 + 1] = hi;
    }
    raw[0] = mad_crc8(&raw[1..48]);
    let mut b64 = [0u8; 16];
    let mut b65 = [0u8; 16];
    let mut b66 = [0u8; 16];
    b64.copy_from_slice(&raw[..16]);
    b65.copy_from_slice(&raw[16..32]);
    b66.copy_from_slice(&raw[32..48]);
    (b64, b65, b66)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SectorKeyPosture {
    FactoryDefault,
    PublicReadStandard,
    UserKnownKey,
    Locked,
}

impl SectorKeyPosture {
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::FactoryDefault => "Default",
            Self::PublicReadStandard => "Public R",
            Self::UserKnownKey => "User key",
            Self::Locked => "Locked",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MfcKeyHygiene {
    pub sectors_total: usize,
    pub sectors_read: usize,
    pub default_sectors: Vec<usize>,
    pub public_read_sectors: Vec<usize>,
    pub user_key_sectors: Vec<usize>,
    pub locked_sectors: Vec<usize>,
    pub bad_access_sectors: Vec<usize>,
    pub per_sector: Vec<SectorKeyPosture>,
}

impl MfcKeyHygiene {
    pub fn summary(&self) -> String {
        if self.sectors_total == 0 {
            return "0 sectors".into();
        }
        let def_n = self.default_sectors.len() + self.public_read_sectors.len();
        let usr_n = self.user_key_sectors.len();
        let lck_n = self.locked_sectors.len();
        match (def_n, usr_n, lck_n) {
            (d, 0, 0) => format!("{d}/{} default/public", self.sectors_total),
            (0, u, 0) => format!("{u}/{} user keys", self.sectors_total),
            (0, 0, l) => format!("0/{l} read (all locked)"),
            (d, u, 0) => format!("{d} default, {u} user"),
            (d, 0, l) => format!("{d} default, {l} locked"),
            (0, u, l) => format!("{u} user, {l} locked"),
            (d, u, l) => format!("{d} def, {u} usr, {l} lck"),
        }
    }
}

pub fn is_builtin_public_key(key: &[u8; 6]) -> bool {
    DEFAULT_MFC_KEYS.contains(key)
}

pub fn summarize_mfc_key_hygiene(tag: &NfcTag) -> MfcKeyHygiene {
    let sectors_total = MfcSize::detect(tag).map_or(tag.sectors_total, MfcSize::sectors);
    let mut default_sectors = Vec::new();
    let mut public_read_sectors = Vec::new();
    let mut user_key_sectors = Vec::new();
    let mut locked_sectors = Vec::new();
    let mut bad_access_sectors = Vec::new();
    let mut per_sector = Vec::with_capacity(sectors_total);
    let mut sectors_read = 0usize;

    for sec in 0..sectors_total {
        let (first, count) = mfc_sector_range(sec);
        let tr_idx = first + count - 1;
        let any_known = (first..=tr_idx)
            .filter_map(|i| tag.mfc_blocks.get(i))
            .any(MfcBlock::is_any_known);
        if !any_known {
            locked_sectors.push(sec);
            per_sector.push(SectorKeyPosture::Locked);
            continue;
        }
        sectors_read += 1;

        let Some(tr) = tag.mfc_blocks.get(tr_idx) else {
            default_sectors.push(sec);
            per_sector.push(SectorKeyPosture::FactoryDefault);
            continue;
        };

        let acc = decode_mfc_trailer_block(tr);
        if matches!(acc, Err(AccessBitsError::ComplementMismatch { .. })) {
            bad_access_sectors.push(sec);
        }

        let key_a = ((tr.known_mask & 0x003F) == 0x003F)
            .then(|| <[u8; 6]>::try_from(&tr.data[0..6]).unwrap());
        let key_b = ((tr.known_mask & 0xFC00) == 0xFC00)
            .then(|| <[u8; 6]>::try_from(&tr.data[10..16]).unwrap());

        let a_is_pub_std = key_a.is_some_and(|k| k == MAD_KEY_A || k == NDEF_KEY_A);
        let a_is_def = key_a.is_some_and(|k| is_builtin_public_key(&k));
        let b_is_def = key_b.is_some_and(|k| is_builtin_public_key(&k));
        let a_is_usr = key_a.is_some_and(|k| !is_builtin_public_key(&k));
        let b_is_usr = key_b.is_some_and(|k| !is_builtin_public_key(&k));

        let posture = if a_is_pub_std && !b_is_def {
            let key_a_writes_tr = acc
                .ok()
                .is_some_and(|d| d.trailer.access_write.allows(false));
            if key_a_writes_tr {
                SectorKeyPosture::FactoryDefault
            } else {
                SectorKeyPosture::PublicReadStandard
            }
        } else if a_is_def || b_is_def {
            SectorKeyPosture::FactoryDefault
        } else if a_is_usr || b_is_usr {
            SectorKeyPosture::UserKnownKey
        } else {
            SectorKeyPosture::FactoryDefault
        };

        match posture {
            SectorKeyPosture::FactoryDefault => default_sectors.push(sec),
            SectorKeyPosture::PublicReadStandard => public_read_sectors.push(sec),
            SectorKeyPosture::UserKnownKey => user_key_sectors.push(sec),
            SectorKeyPosture::Locked => locked_sectors.push(sec),
        }
        per_sector.push(posture);
    }

    MfcKeyHygiene {
        sectors_total,
        sectors_read,
        default_sectors,
        public_read_sectors,
        user_key_sectors,
        locked_sectors,
        bad_access_sectors,
        per_sector,
    }
}

const URI_PREFIX_MAP: &[(u8, &str)] = &[
    (0x02, "https://www."),
    (0x01, "http://www."),
    (0x04, "https://"),
    (0x03, "http://"),
    (0x05, "tel:"),
    (0x06, "mailto:"),
    (0x0D, "ftp://"),
    (0x0A, "sftp://"),
    (0x0B, "smb://"),
    (0x1D, "file://"),
];

fn build_single_ndef_record(tnf: u8, rec_type: &[u8], payload: &[u8]) -> Result<Vec<u8>, String> {
    if rec_type.len() > 255 {
        return Err("NDEF type exceeds 255 B".into());
    }
    let sr = payload.len() <= 255;
    let hdr = 0x80 | 0x40 | (if sr { 0x10 } else { 0x00 }) | (tnf & 0x07);
    let mut out = Vec::with_capacity(6 + rec_type.len() + payload.len());
    out.push(hdr);
    out.push(rec_type.len() as u8);
    if sr {
        out.push(payload.len() as u8);
    } else {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    }
    out.extend_from_slice(rec_type);
    out.extend_from_slice(payload);
    Ok(out)
}

pub fn encode_ndef_uri(url: &str) -> Result<Vec<u8>, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("URL cannot be empty".into());
    }
    let (code, rest) = URI_PREFIX_MAP
        .iter()
        .find_map(|&(c, pfx)| trimmed.strip_prefix(pfx).map(|r| (c, r)))
        .unwrap_or((0x00, trimmed));
    let mut payload = Vec::with_capacity(1 + rest.len());
    payload.push(code);
    payload.extend_from_slice(rest.as_bytes());
    build_single_ndef_record(0x01, b"U", &payload)
}

pub fn encode_ndef_text(lang: &str, text: &str) -> Result<Vec<u8>, String> {
    if text.is_empty() {
        return Err("text payload cannot be empty".into());
    }
    let lang_b = lang.trim().as_bytes();
    if lang_b.is_empty() || lang_b.len() > 0x3F {
        return Err("invalid language code".into());
    }
    let mut payload = Vec::with_capacity(1 + lang_b.len() + text.len());
    payload.push(lang_b.len() as u8);
    payload.extend_from_slice(lang_b);
    payload.extend_from_slice(text.as_bytes());
    build_single_ndef_record(0x01, b"T", &payload)
}

pub fn encode_ndef_wsc_wifi(ssid: &str, pass: &str) -> Result<Vec<u8>, String> {
    let ssid_b = ssid.trim().as_bytes();
    if ssid_b.is_empty() || ssid_b.len() > 32 {
        return Err("Wi-Fi SSID must be 1..=32 bytes".into());
    }
    let pass_b = pass.as_bytes();
    if pass_b.len() > 64 {
        return Err("Wi-Fi key exceeds 64 bytes".into());
    }
    let push_tlv = |buf: &mut Vec<u8>, attr: u16, val: &[u8]| {
        buf.extend_from_slice(&attr.to_be_bytes());
        buf.extend_from_slice(&(val.len() as u16).to_be_bytes());
        buf.extend_from_slice(val);
    };
    let (auth, encr): (u16, u16) = if pass_b.is_empty() {
        (0x0001, 0x0001)
    } else {
        (0x0020, 0x0008)
    };
    let mut cred = Vec::with_capacity(32 + ssid_b.len() + pass_b.len());
    push_tlv(&mut cred, 0x1026, &[0x01]);
    push_tlv(&mut cred, 0x1045, ssid_b);
    push_tlv(&mut cred, 0x1003, &auth.to_be_bytes());
    push_tlv(&mut cred, 0x100F, &encr.to_be_bytes());
    push_tlv(&mut cred, 0x1027, pass_b);
    push_tlv(&mut cred, 0x1020, &[0xFF; 6]);

    let mut outer = Vec::with_capacity(4 + cred.len());
    push_tlv(&mut outer, 0x100E, &cred);
    build_single_ndef_record(0x02, b"application/vnd.wfa.wsc", &outer)
}

pub fn wrap_ndef_tlv(ndef_msg: &[u8]) -> Result<Vec<u8>, String> {
    crate::nfc_fmt::validate_ndef_message(ndef_msg)?;
    if ndef_msg.len() > 0xFFFE {
        return Err("NDEF message too large for 16-bit TLV length".into());
    }
    let mut tlv = Vec::with_capacity(ndef_msg.len() + 5);
    tlv.push(0x03);
    if ndef_msg.len() < 0xFF {
        tlv.push(ndef_msg.len() as u8);
    } else {
        tlv.push(0xFF);
        tlv.extend_from_slice(&(ndef_msg.len() as u16).to_be_bytes());
    }
    tlv.extend_from_slice(ndef_msg);
    tlv.push(0xFE);
    Ok(tlv)
}

pub fn mfc_max_ndef_tlv_bytes(size: MfcSize) -> usize {
    let mut cap = 0usize;
    for sec in 1..size.sectors() {
        if sec == 16 {
            continue;
        }
        let (_, count) = mfc_sector_range(sec);
        cap += (count - 1) * 16;
    }
    cap
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::st25::parse_ndef_records;

    #[test]
    fn geometry_covers_mini_1k_and_4k_with_upper_16_block_groups() {
        assert_eq!(
            (
                MfcSize::Mini.sectors(),
                MfcSize::Mini.blocks(),
                MfcSize::Mini.bytes()
            ),
            (5, 20, 320) // not-a-panel-dimension: MIFARE Classic Mini byte size
        );
        assert_eq!(
            (
                MfcSize::Classic1K.sectors(),
                MfcSize::Classic1K.blocks(),
                MfcSize::Classic1K.bytes()
            ),
            (16, 64, 1024)
        );
        assert_eq!(
            (
                MfcSize::Classic4K.sectors(),
                MfcSize::Classic4K.blocks(),
                MfcSize::Classic4K.bytes()
            ),
            (40, 256, 4096)
        );

        for sec in 0..32 {
            assert_eq!(mfc_sector_range(sec), (sec * 4, 4));
            assert_eq!(mfc_sector_trailer_block(sec), sec * 4 + 3);
            for off in 0..4 {
                let blk = sec * 4 + off;
                assert_eq!(mfc_block_to_sector(blk), (sec, off, 4));
                assert_eq!(mfc_is_trailer_block(blk), off == 3);
                assert_eq!(mfc_access_group(off, 4), Some(off));
            }
        }
        for sec in 32..40 {
            let base = 128 + (sec - 32) * 16;
            assert_eq!(mfc_sector_range(sec), (base, 16));
            assert_eq!(mfc_sector_trailer_block(sec), base + 15);
            for off in 0..16 {
                let blk = base + off;
                assert_eq!(mfc_block_to_sector(blk), (sec, off, 16));
                assert_eq!(mfc_is_trailer_block(blk), off == 15);
                let expected_grp = match off {
                    0..=4 => 0,
                    5..=9 => 1,
                    10..=14 => 2,
                    _ => 3,
                };
                assert_eq!(mfc_access_group(off, 16), Some(expected_grp));
            }
        }
    }

    #[test]
    fn access_bits_decode_all_8_data_and_8_trailer_configs_and_reject_corrupted_complements() {
        let all_tuples = [
            (0, 0, 0),
            (0, 1, 0),
            (1, 0, 0),
            (1, 1, 0),
            (0, 0, 1),
            (0, 1, 1),
            (1, 0, 1),
            (1, 1, 1),
        ];

        assert_eq!(
            encode_mfc_access_bits((0, 0, 0), (0, 0, 0), (0, 0, 0), (0, 0, 1), 0x69),
            [0xFF, 0x07, 0x80, 0x69]
        );
        assert_eq!(
            encode_mfc_access_bits((0, 0, 0), (0, 0, 0), (0, 0, 0), (0, 1, 1), 0x40),
            [0x7F, 0x07, 0x88, 0x40]
        );
        assert_eq!(
            encode_mfc_access_bits((1, 0, 0), (1, 0, 0), (1, 0, 0), (0, 1, 1), 0xC1),
            [0x78, 0x77, 0x88, 0xC1]
        );
        assert_eq!(
            encode_mfc_access_bits((0, 1, 0), (0, 1, 0), (0, 1, 0), (1, 1, 0), 0x41),
            [0x07, 0x8F, 0x0F, 0x41]
        );

        for &d_cfg in &all_tuples {
            for &t_cfg in &all_tuples {
                let raw = encode_mfc_access_bits(d_cfg, (0, 1, 0), (1, 1, 0), t_cfg, 0x42);
                let dec = decode_mfc_access_bits(raw).unwrap();
                assert_eq!(dec.gpb, 0x42);
                assert_eq!(dec.data_groups[0].bits, d_cfg);
                assert_eq!(dec.data_groups[1].bits, (0, 1, 0));
                assert_eq!(dec.data_groups[2].bits, (1, 1, 0));
                assert_eq!(dec.trailer.bits, t_cfg);

                for off in 0..=4 {
                    assert_eq!(dec.data_perm_for_offset(off, 16).unwrap().bits, d_cfg);
                }
                for off in 5..=9 {
                    assert_eq!(dec.data_perm_for_offset(off, 16).unwrap().bits, (0, 1, 0));
                }
                for off in 10..=14 {
                    assert_eq!(dec.data_perm_for_offset(off, 16).unwrap().bits, (1, 1, 0));
                }
                assert!(dec.data_perm_for_offset(15, 16).is_none());

                let mut tr_blk = [0xFFu8; 16];
                tr_blk[6..10].copy_from_slice(&raw);
                let safe_res = validate_safe_sector_trailer(&tr_blk);
                if matches!(t_cfg, (0, 0, 1) | (0, 1, 1)) && d_cfg != (1, 1, 1) {
                    assert!(
                        safe_res.is_ok(),
                        "expected safe for d={d_cfg:?} t={t_cfg:?}"
                    );
                } else {
                    assert!(
                        safe_res.is_err(),
                        "expected lockout rejection for d={d_cfg:?} t={t_cfg:?}"
                    );
                }

                for byte_idx in 0..3 {
                    for bit in 0..8 {
                        let mut corrupted = raw;
                        corrupted[byte_idx] ^= 1u8 << bit;
                        assert!(
                            matches!(
                                decode_mfc_access_bits(corrupted),
                                Err(AccessBitsError::ComplementMismatch { .. })
                            ),
                            "corrupted byte {byte_idx} bit {bit} must fail"
                        );
                        let mut bad_tr = tr_blk;
                        bad_tr[6..10].copy_from_slice(&corrupted);
                        assert_eq!(
                            validate_safe_sector_trailer(&bad_tr),
                            Err(SafeTrailerError::CorruptedAccessBits)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn value_blocks_round_trip_extremes_and_reject_every_single_bit_flip() {
        for (val, addr) in [
            (0, 0x00),
            (1, 0x04),
            (-1, 0x05),
            (12_345_678, 0x20),
            (-98_765_432, 0x7F),
            (i32::MAX, 0xFE),
            (i32::MIN, 0xFF),
        ] {
            let raw = encode_mfc_value_block(val, addr);
            let dec = decode_mfc_value_block(&raw).unwrap();
            assert_eq!(dec, MfcValueBlock { value: val, addr });

            let known_blk = MfcBlock::known(raw);
            assert!(decode_mfc_block_as_value(0, &known_blk).is_none());
            assert!(decode_mfc_block_as_value(3, &known_blk).is_none());
            assert!(decode_mfc_block_as_value(143, &known_blk).is_none());
            assert_eq!(
                decode_mfc_block_as_value(131, &known_blk),
                Some(MfcValueBlock { value: val, addr })
            );

            for bit in 0..128 {
                let mut bad = raw;
                bad[bit / 8] ^= 1u8 << (bit % 8);
                assert!(
                    decode_mfc_value_block(&bad).is_none(),
                    "single-bit flip {bit} on value {val} must be rejected"
                );
            }
        }
    }

    #[test]
    fn mad_v1_and_v2_crc8_and_ndef_codecs_round_trip_on_1k_and_4k() {
        let aids1 = [MAD_AID_NDEF; 15];
        let (b1, b2) = build_mfc_mad_v1(0x01, &aids1);
        assert_eq!(b1[0], 0x14);
        assert_eq!(b1[1], 0x01);
        assert_eq!(&b2[..2], &[0x03, 0xE1]);

        let mut blank_1k = vec![MfcBlock::known([0u8; 16]); 64];
        for s in 0..16 {
            let mut tr = [0xFFu8; 16];
            tr[6..10].copy_from_slice(&[0xFF, 0x07, 0x80, 0x69]);
            blank_1k[s * 4 + 3] = MfcBlock::known(tr);
        }
        assert!(decode_mfc_mad(&blank_1k).is_none());

        let mut blocks_4k = vec![MfcBlock::known([0u8; 16]); 256];
        let mut custom_aids1 = [0u16; 15];
        custom_aids1[0] = MAD_AID_NDEF;
        custom_aids1[1] = 0x4811;
        let (m1_b1, m1_b2) = build_mfc_mad_v1(0x00, &custom_aids1);
        blocks_4k[1] = MfcBlock::known(m1_b1);
        blocks_4k[2] = MfcBlock::known(m1_b2);
        let mut tr0 = [0xFFu8; 16];
        tr0[..6].copy_from_slice(&MAD_KEY_A);
        tr0[6..10].copy_from_slice(&[0x78, 0x77, 0x88, MAD_V2_GPB]);
        blocks_4k[3] = MfcBlock::known(tr0);

        let mut aids2 = [0u16; 23];
        aids2[0] = MAD_AID_NDEF;
        aids2[22] = MAD_AID_NDEF;
        let (b64, b65, b66) = build_mfc_mad_v2(0x00, &aids2);
        blocks_4k[64] = MfcBlock::known(b64);
        blocks_4k[65] = MfcBlock::known(b65);
        blocks_4k[66] = MfcBlock::known(b66);
        let mut tr16 = tr0;
        tr16[9] = 0x00;
        blocks_4k[67] = MfcBlock::known(tr16);

        let mad = decode_mfc_mad(&blocks_4k).unwrap();
        assert_eq!(mad.version, 2);
        assert!(mad.all_crc_ok());
        assert_eq!(mad.ndef_sectors(), vec![1, 17, 39]);
        assert_eq!(
            mad.custom_entries(),
            vec![MadEntry {
                sector: 2,
                aid: 0x4811
            }]
        );

        blocks_4k[64].data[0] ^= 0x01;
        let bad_mad = decode_mfc_mad(&blocks_4k).unwrap();
        assert!(bad_mad.crc1_ok);
        assert_eq!(bad_mad.crc2_ok, Some(false));
        assert!(!bad_mad.all_crc_ok());

        let uri_msg = encode_ndef_uri("https://kali.org/docs").unwrap();
        let uri_recs = parse_ndef_records(&uri_msg);
        assert_eq!(uri_recs.len(), 1);
        assert_eq!(
            (uri_recs[0].kind.as_str(), uri_recs[0].summary.as_str()),
            ("URI", "https://kali.org/docs")
        );

        let txt_msg = encode_ndef_text("en", "CardputerZero M1").unwrap();
        let txt_recs = parse_ndef_records(&txt_msg);
        assert_eq!(
            (txt_recs[0].kind.as_str(), txt_recs[0].summary.as_str()),
            ("Text", "CardputerZero M1")
        );

        let wifi_msg = encode_ndef_wsc_wifi("KaliField", "hunter22").unwrap();
        let wifi_recs = parse_ndef_records(&wifi_msg);
        assert_eq!(wifi_recs[0].kind, "Wi-Fi");
        assert_eq!(
            wifi_recs[0].qr_payload.as_deref(),
            Some("WIFI:S:KaliField;T:WPA;P:hunter22;;")
        );
        assert!(wrap_ndef_tlv(&wifi_msg).is_ok());
    }
}
