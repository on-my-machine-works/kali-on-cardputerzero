//! Reads whole tags: Type 2 (NTAG, Ultralight), MIFARE Classic with the well-known keys, and the
//! NDEF files of Type 4. Also decodes Wi-Fi credentials (WSC) in NDEF.

use crate::mfc::{suc_n, MfcCipher};
use crate::mfc_codec::{decode_mfc_access_bits, mfc_sector_range as codec_sector_range, MfcSize};
use crate::passive_enabled;
use crate::pn532::cascade_uid;
use crate::st25::{
    classify_nfc_a, crc_a, extract_ndef_from_pages, extract_ndef_from_tlv_stream, ntag_page_count,
    parse_ndef_from_pages, parse_ndef_records, IsoDepState, MfcBlock, NdefRecord, NfcBackend,
    NfcProtocol, NfcTag, RawNfcAFrame, SelectedNfcA,
};

pub const MAX_TYPE4_NDEF_BYTES: usize = 4096;
const FAST_READ_CHUNK_PAGES: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadProgress {
    pub card_type: String,
    pub done: usize,
    pub total: usize,
    pub unit: &'static str,
}

impl ReadProgress {
    pub fn summary(&self) -> String {
        if self.total > 0 {
            format!("{} ({}/{} {})", self.card_type, self.done, self.total, self.unit)
        } else {
            self.card_type.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadEvent {
    Progress(ReadProgress),
    CardLost,
}

pub const DEFAULT_MFC_KEYS: [[u8; 6]; 10] = [
    [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
    [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5],
    [0xD3, 0xF7, 0xD3, 0xF7, 0xD3, 0xF7],
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    [0xB0, 0xB1, 0xB2, 0xB3, 0xB4, 0xB5],
    [0x4D, 0x3A, 0x99, 0xC3, 0x51, 0xDD],
    [0x1A, 0x98, 0x2C, 0x7E, 0x45, 0x9A],
    [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF],
    [0x71, 0x4C, 0x5C, 0x88, 0x6E, 0x97],
    [0x58, 0x7E, 0xE5, 0xF9, 0x35, 0x0F],
];

fn escape_wifi_qr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if matches!(c, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[derive(Default)]
struct WscCred {
    ssid: Option<String>,
    auth: Option<u16>,
    encr: Option<u16>,
    key: Option<String>,
}

fn parse_wsc_attrs(buf: &[u8], cred: &mut WscCred) {
    let mut pos = 0usize;
    while pos + 4 <= buf.len() {
        let attr = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let len = usize::from(u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]));
        pos += 4;
        if pos + len > buf.len() {
            break;
        }
        let val = &buf[pos..pos + len];
        pos += len;
        match attr {
            0x100E => {
                let mut inner = WscCred::default();
                parse_wsc_attrs(val, &mut inner);
                if inner.ssid.is_some() && cred.ssid.is_none() {
                    *cred = inner;
                }
            }
            0x1045 if cred.ssid.is_none() => {
                let trimmed = val.strip_suffix(&[0]).unwrap_or(val);
                let s = String::from_utf8_lossy(trimmed).trim_end_matches('\0').to_string();
                if !s.is_empty() {
                    cred.ssid = Some(s);
                }
            }
            0x1003 if len == 2 && cred.auth.is_none() => {
                cred.auth = Some(u16::from_be_bytes([val[0], val[1]]));
            }
            0x100F if len == 2 && cred.encr.is_none() => {
                cred.encr = Some(u16::from_be_bytes([val[0], val[1]]));
            }
            0x1027 if cred.key.is_none() => {
                let s = String::from_utf8_lossy(val).trim_end_matches('\0').to_string();
                cred.key = Some(s);
            }
            _ => {}
        }
    }
}

/// Gives a summary and a `WIFI:` text for a QR code.
pub fn decode_wsc_wifi(payload: &[u8]) -> Option<NdefRecord> {
    let mut cred = WscCred::default();
    parse_wsc_attrs(payload, &mut cred);
    let ssid = cred.ssid?;
    let auth_bits = cred.auth.unwrap_or(0x0001);
    let encr_bits = cred.encr.unwrap_or(0x0001);
    let key = cred.key.unwrap_or_default();

    let auth_label = if (auth_bits & 0x0040) != 0 {
        "WPA3-SAE"
    } else if (auth_bits & 0x0020) != 0 {
        "WPA2-PSK"
    } else if (auth_bits & 0x0002) != 0 {
        "WPA-PSK"
    } else if (auth_bits & 0x0018) != 0 {
        "WPA-EAP"
    } else if (auth_bits & 0x0004) != 0 {
        "Shared"
    } else {
        "Open"
    };
    let encr_label = if (encr_bits & 0x0008) != 0 {
        "AES"
    } else if (encr_bits & 0x0004) != 0 {
        "TKIP"
    } else if (encr_bits & 0x0002) != 0 {
        "WEP"
    } else {
        "None"
    };

    let qr_type = if key.is_empty() || (auth_label == "Open" && encr_label == "None") {
        "nopass"
    } else if encr_label == "WEP" || auth_label == "Shared" {
        "WEP"
    } else {
        "WPA"
    };
    let esc_ssid = escape_wifi_qr(&ssid);
    let qr = if qr_type == "nopass" {
        format!("WIFI:S:{esc_ssid};T:nopass;;")
    } else {
        let esc_key = escape_wifi_qr(&key);
        format!("WIFI:S:{esc_ssid};T:{qr_type};P:{esc_key};;")
    };

    let summary = if qr_type == "nopass" {
        format!("{ssid} (Open)")
    } else {
        format!("{ssid} ({auth_label}/{encr_label}) key:{key}")
    };

    Some(NdefRecord {
        kind: "Wi-Fi".into(),
        summary,
        qr_payload: Some(qr),
    })
}

/// Where the dynamic lock bytes, `CFG0` and `CFG1` are. `PWD` and `PACK` follow, and end the chip.
pub(crate) fn type2_cfg_layout(pages_total: usize) -> (Option<usize>, Option<usize>, Option<usize>) {
    match pages_total {
        20 => (None, Some(16), Some(17)),
        41 => (Some(36), Some(37), Some(38)),
        45 => (Some(40), Some(41), Some(42)),
        135 => (Some(130), Some(131), Some(132)),
        231 => (Some(226), Some(227), Some(228)),
        _ => (None, None, None),
    }
}

pub fn summarize_type2_security(pages: &[[u8; 4]], pages_total: usize) -> String {
    if pages.len() < 3 {
        return if pages_total > 0 {
            format!("Partial {}/{pages_total}p", pages.len())
        } else {
            "UID only".into()
        };
    }
    let static_locked = pages[2][2] != 0 || pages[2][3] != 0;
    let cc_ro = pages
        .get(3)
        .is_some_and(|cc| cc[0] == 0xE1 && (cc[3] & 0x0F) == 0x0F);

    let (dyn_idx, cfg0_idx, cfg1_idx) = type2_cfg_layout(pages_total);
    let dyn_locked = dyn_idx
        .and_then(|i| pages.get(i))
        .is_some_and(|d| d[0] != 0 || d[1] != 0 || (d[2] & 0x3F) != 0);

    if let (Some(c0), Some(c1)) = (
        cfg0_idx.and_then(|i| pages.get(i)),
        cfg1_idx.and_then(|i| pages.get(i)),
    ) {
        let auth0 = usize::from(c0[3]);
        let access = c1[0];
        let prot_rw = (access & 0x80) != 0;
        let cfg_locked = (access & 0x40) != 0;
        let any_lock = static_locked || dyn_locked || cc_ro || cfg_locked;
        if pages_total > 0 && auth0 < pages_total {
            let base = if prot_rw {
                format!("R+W-Pwd p{auth0:02}")
            } else {
                format!("Write-Pwd p{auth0:02}")
            };
            return if any_lock {
                format!("{base} +Locked")
            } else {
                base
            };
        }
        if any_lock {
            return "Locked/RO".into();
        }
    } else if pages_total > 0 && pages.len() < pages_total {
        return format!("Read-Prot p{:02}", pages.len());
    } else if static_locked || dyn_locked || cc_ro {
        return "Locked/RO".into();
    }

    "Open".into()
}

pub(crate) fn reselect_a<B: NfcBackend>(backend: &mut B, uid: &[u8]) -> bool {
    if passive_enabled() {
        backend.set_field(false);
        return false;
    }
    let casc = cascade_uid(uid);
    if backend.select_nfc_a(true, Some(&casc), false).is_some() {
        return true;
    }
    // A wrong nested key leaves the tag in AwaitReaderAuth, where the first WUPA only drops the handshake.
    if backend
        .select_nfc_a(true, None, false)
        .is_some_and(|sel| sel.uid == uid)
    {
        return true;
    }
    backend
        .select_nfc_a(true, None, true)
        .is_some_and(|sel| sel.uid == uid)
}

fn read_type2_tag<B, A, F>(
    backend: &mut B,
    sel: SelectedNfcA,
    abort: &A,
    on_event: &mut F,
) -> Option<NfcTag>
where
    B: NfcBackend,
    A: Fn() -> bool,
    F: FnMut(ReadEvent),
{
    let stopped = || abort() || passive_enabled();
    on_event(ReadEvent::Progress(ReadProgress {
        card_type: classify_nfc_a(sel.atqa, sel.sak, None),
        done: 0,
        total: 0,
        unit: "pages",
    }));
    if stopped() {
        backend.set_field(false);
        return None;
    }

    let mut get_ver = None;
    match backend.type2_transceive(&[0x60]) {
        Ok(ver) if ver.len() >= 8 => {
            get_ver = Some(ver);
        }
        _ => {
            // Basic Ultralight NACKs 0x60 and drops out of ACTIVE; re-select before READ.
            let _ = reselect_a(backend, &sel.uid);
        }
    }

    let mut pages_total = if get_ver.is_some() {
        ntag_page_count(get_ver.as_deref())
    } else {
        64
    };
    let live_name = classify_nfc_a(sel.atqa, sel.sak, get_ver.as_deref());
    on_event(ReadEvent::Progress(ReadProgress {
        card_type: live_name.clone(),
        done: 0,
        total: pages_total,
        unit: "pages",
    }));

    let mut pages: Vec<[u8; 4]> = Vec::with_capacity(pages_total);
    let mut use_fast = get_ver.is_some();
    let mut page = 0usize;

    while page < pages_total {
        if stopped() {
            backend.set_field(false);
            return None;
        }
        if use_fast {
            let end = (page + FAST_READ_CHUNK_PAGES - 1).min(pages_total - 1);
            let want = end - page + 1;
            match backend.type2_transceive(&[0x3A, page as u8, end as u8]) {
                Ok(buf) if buf.len() >= want * 4 => {
                    for &chunk in buf[..want * 4].as_chunks::<4>().0 {
                        pages.push(chunk);
                    }
                    page = end + 1;
                    on_event(ReadEvent::Progress(ReadProgress {
                        card_type: live_name.clone(),
                        done: pages.len(),
                        total: pages_total,
                        unit: "pages",
                    }));
                    continue;
                }
                _ => {
                    use_fast = false;
                    if !reselect_a(backend, &sel.uid) {
                        break;
                    }
                }
            }
        }

        let Ok(block) = backend.type2_transceive(&[0x30, page as u8]) else {
            let _ = reselect_a(backend, &sel.uid);
            break;
        };
        if block.len() < 16 {
            break;
        }
        let chunks = block[..16].as_chunks::<4>().0;
        // 64-byte basic MIFARE Ultralight wraps page 16 back to page 0..3.
        if get_ver.is_none() && page == 16 && pages.len() >= 4 && chunks[..2] == pages[..2] {
            pages_total = 16;
            break;
        }
        for &chunk in chunks {
            if pages.len() < pages_total {
                pages.push(chunk);
            }
        }
        page += 4;
        on_event(ReadEvent::Progress(ReadProgress {
            card_type: live_name.clone(),
            done: pages.len(),
            total: pages_total,
            unit: "pages",
        }));
    }

    if pages.is_empty() {
        backend.halt_nfc_a();
        backend.set_field(false);
        on_event(ReadEvent::CardLost);
        return None;
    }

    if get_ver.is_none() && pages.len() < pages_total {
        pages_total = pages.len();
    }

    // Never PWD_AUTH (0x1B): a wrong password can lock the tag.
    let mut signature = None;
    let mut counter = None;
    if get_ver.is_some() && !stopped() {
        match backend.type2_transceive(&[0x3C, 0x00]) {
            Ok(sig) if sig.len() == 32 => signature = Some(sig),
            _ => {
                let _ = reselect_a(backend, &sel.uid);
            }
        }
        if !stopped() {
            if let Ok(cnt) = backend.type2_transceive(&[0x39, 0x02]) {
                if cnt.len() >= 3 {
                    counter = Some(u32::from_le_bytes([cnt[0], cnt[1], cnt[2], 0]));
                }
            }
        }
    }

    backend.halt_nfc_a();
    backend.set_field(false);
    if stopped() {
        return None;
    }

    let card_type = if get_ver.is_none() && pages_total == 16 {
        "MIFARE Ultralight".into()
    } else {
        live_name
    };
    let ndef_raw = extract_ndef_from_pages(&pages);
    let ndef = parse_ndef_from_pages(&pages);
    let security = Some(summarize_type2_security(&pages, pages_total));

    Some(NfcTag {
        protocol: NfcProtocol::NfcA,
        card_type,
        uid: sel.uid,
        atqa: Some(sel.atqa),
        sak: Some(sel.sak),
        pages,
        pages_total,
        ndef,
        ndef_raw,
        security,
        signature,
        counter,
        ..Default::default()
    })
}

pub fn mfc_geometry_for_sak(sak: u8) -> Option<(usize, usize)> {
    MfcSize::from_sak(sak).map(|sz| (sz.sectors(), sz.blocks()))
}

pub fn mfc_sector_range(sector: usize) -> (usize, usize) {
    codec_sector_range(sector)
}

fn mfc_auth_uid(uid: &[u8]) -> [u8; 4] {
    if uid.len() >= 4 {
        let s = uid.len() - 4;
        [uid[s], uid[s + 1], uid[s + 2], uid[s + 3]]
    } else {
        [0u8; 4]
    }
}

pub(crate) fn mfc_try_auth<B: NfcBackend>(
    backend: &mut B,
    uid: &[u8],
    cmd: u8,
    block: u8,
    key: [u8; 6],
    active: &mut Option<MfcCipher>,
    seq: u32,
) -> Option<MfcCipher> {
    let uid4 = mfc_auth_uid(uid);
    let mut next_cipher = MfcCipher::new(key);

    let nt = if let Some(mut cur) = active.take() {
        let crc = crc_a(&[cmd, block]);
        let (air_cmd, bits) = cur.encrypt_bytes(&[cmd, block, crc[0], crc[1]]);
        let Ok((rx, last_bits)) = backend.raw_nfc_a_bits_transceive(RawNfcAFrame {
            data: &air_cmd,
            tx_bits: bits,
            tx_crc: false,
            rx_crc: false,
            raw_parity: true,
            nrt_us: 10_000,
        }) else {
            return None;
        };
        let rx_bits = if last_bits == 0 {
            rx.len() * 8
        } else {
            (rx.len() - 1) * 8 + usize::from(last_bits)
        };
        next_cipher.decrypt_nested_nt(uid4, &rx, rx_bits)?
    } else {
        let Ok((rx, last_bits)) = backend.raw_nfc_a_bits_transceive(RawNfcAFrame {
            data: &[cmd, block],
            tx_bits: 16,
            tx_crc: true,
            rx_crc: false,
            raw_parity: false,
            nrt_us: 10_000,
        }) else {
            return None;
        };
        if last_bits != 0 || rx.len() != 4 {
            return None;
        }
        let nt = [rx[0], rx[1], rx[2], rx[3]];
        next_cipher.init_uid_nt(uid4, nt);
        nt
    };

    let nr = (0x5A3C_91E7u32.wrapping_add(seq.wrapping_mul(0x9E37_79B9))).to_le_bytes();
    let (auth_air, auth_bits) = next_cipher.build_reader_auth(nt, nr);
    let Ok((rx, last_bits)) = backend.raw_nfc_a_bits_transceive(RawNfcAFrame {
        data: &auth_air,
        tx_bits: auth_bits,
        tx_crc: false,
        rx_crc: false,
        raw_parity: true,
        nrt_us: 12_000,
    }) else {
        return None;
    };
    let rx_bits = if last_bits == 0 {
        rx.len() * 8
    } else {
        (rx.len() - 1) * 8 + usize::from(last_bits)
    };
    let at = next_cipher.decrypt_bytes(&rx, rx_bits, 4, 0)?;
    if at.as_slice() != suc_n(nt, 96) {
        return None;
    }
    Some(next_cipher)
}

pub(crate) fn mfc_read_block<B: NfcBackend>(
    backend: &mut B,
    cipher: &mut MfcCipher,
    block: u8,
) -> Option<[u8; 16]> {
    let crc = crc_a(&[0x30, block]);
    let (air_cmd, bits) = cipher.encrypt_bytes(&[0x30, block, crc[0], crc[1]]);
    let (rx, last_bits) = backend
        .raw_nfc_a_bits_transceive(RawNfcAFrame {
            data: &air_cmd,
            tx_bits: bits,
            tx_crc: false,
            rx_crc: false,
            raw_parity: true,
            nrt_us: 15_000,
        })
        .ok()?;
    let rx_bits = if last_bits == 0 {
        rx.len() * 8
    } else {
        (rx.len() - 1) * 8 + usize::from(last_bits)
    };
    let plain = cipher.decrypt_bytes(&rx, rx_bits, 18, 0)?;
    if crc_a(&plain[..16]) != [plain[16], plain[17]] {
        return None;
    }
    plain[..16].try_into().ok()
}

/// Finds the NDEF sectors in the MAD, or takes the first TLV without one.
pub fn extract_ndef_from_classic_blocks(blocks: &[MfcBlock]) -> Vec<u8> {
    if blocks.len() < 8 {
        return Vec::new();
    }
    let num_sectors = if blocks.len() >= 256 {
        40
    } else if blocks.len() >= 64 {
        16
    } else {
        blocks.len() / 4
    };

    let mut mad_sectors = Vec::new();
    if blocks[1].is_fully_known() && blocks[2].is_fully_known() {
        let mut mad1 = [0u8; 32];
        mad1[..16].copy_from_slice(&blocks[1].data);
        mad1[16..].copy_from_slice(&blocks[2].data);
        for s in 1..16.min(num_sectors) {
            if mad1[s * 2..s * 2 + 2] == [0x03, 0xE1] {
                mad_sectors.push(s);
            }
        }
    }
    if num_sectors > 16
        && blocks[65].is_fully_known()
        && blocks[66].is_fully_known()
    {
        let mut mad2 = [0u8; 48];
        if blocks[64].is_fully_known() {
            mad2[..16].copy_from_slice(&blocks[64].data);
        }
        mad2[16..32].copy_from_slice(&blocks[65].data);
        mad2[32..48].copy_from_slice(&blocks[66].data);
        for s in 17..num_sectors {
            let off = (s - 16) * 2;
            if off + 2 <= mad2.len() && mad2[off..off + 2] == [0x03, 0xE1] {
                mad_sectors.push(s);
            }
        }
    }

    let collect_sectors = |secs: &[usize]| -> Vec<u8> {
        let mut stream = Vec::new();
        for &sec in secs {
            let (first, count) = mfc_sector_range(sec);
            for b in first..(first + count - 1) {
                if b == 0 || b == 64 {
                    continue;
                }
                if let Some(blk) = blocks.get(b) {
                    if blk.is_fully_known() {
                        stream.extend_from_slice(&blk.data);
                    } else {
                        return stream;
                    }
                }
            }
        }
        stream
    };

    if !mad_sectors.is_empty() {
        let raw = extract_ndef_from_tlv_stream(&collect_sectors(&mad_sectors));
        if !raw.is_empty() {
            return raw;
        }
    }

    let all_user: Vec<usize> = (1..num_sectors).filter(|&s| s != 16).collect();
    extract_ndef_from_tlv_stream(&collect_sectors(&all_user))
}

fn push_unique_key(list: &mut Vec<[u8; 6]>, key: [u8; 6]) {
    if !list.contains(&key) {
        list.push(key);
    }
}

pub fn triage_mifare_classic<B: NfcBackend>(backend: &mut B, sel: SelectedNfcA) -> NfcTag {
    let (atqa, sak) = (sel.atqa, sel.sak);
    let fallback_type = classify_nfc_a(atqa, sak, None);
    let fallback_uid = sel.uid.clone();
    let (sectors_total, blocks_total) = mfc_geometry_for_sak(sak).unwrap_or((16, 64));
    triage_mifare_classic_with_progress(backend, sel, &|| false, &mut |_| {}).unwrap_or_else(|| {
        NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: fallback_type,
            uid: fallback_uid,
            atqa: Some(atqa),
            sak: Some(sak),
            security: Some(format!("0/{sectors_total} sectors (custom keys)")),
            mfc_blocks: vec![MfcBlock::UNKNOWN; blocks_total],
            sectors_read: 0,
            sectors_total,
            ..Default::default()
        }
    })
}

pub fn triage_mifare_classic_with_progress<B, A, F>(
    backend: &mut B,
    sel: SelectedNfcA,
    abort: &A,
    on_event: &mut F,
) -> Option<NfcTag>
where
    B: NfcBackend,
    A: Fn() -> bool,
    F: FnMut(ReadEvent),
{
    triage_mifare_classic_with_keys(backend, sel, &[], abort, on_event)
}

pub fn triage_mifare_classic_with_keys<B, A, F>(
    backend: &mut B,
    sel: SelectedNfcA,
    user_keys: &[[u8; 6]],
    abort: &A,
    on_event: &mut F,
) -> Option<NfcTag>
where
    B: NfcBackend,
    A: Fn() -> bool,
    F: FnMut(ReadEvent),
{
    let stopped = || abort() || passive_enabled();
    let card_type = classify_nfc_a(sel.atqa, sel.sak, None);
    let (sectors_total, blocks_total) = mfc_geometry_for_sak(sel.sak).unwrap_or((16, 64));
    on_event(ReadEvent::Progress(ReadProgress {
        card_type: card_type.clone(),
        done: 0,
        total: sectors_total,
        unit: "sec",
    }));

    let mut blocks = vec![MfcBlock::UNKNOWN; blocks_total];
    let mut sectors_read = 0usize;
    let mut active_cipher: Option<MfcCipher> = None;
    let mut last_key_a: Option<[u8; 6]> = None;
    let mut last_key_b: Option<[u8; 6]> = None;
    let mut saw_mad_key = false;
    let mut auth_seq = 0u32;
    let mut card_lost = false;

    for sec in 0..sectors_total {
        if stopped() {
            backend.set_field(false);
            return None;
        }
        if card_lost {
            backend.set_field(false);
            break;
        }
        let (first_blk, count) = mfc_sector_range(sec);
        let trailer_idx = first_blk + count - 1;
        let trailer_blk = trailer_idx as u8;

        let mut cand_a = Vec::with_capacity(user_keys.len() + DEFAULT_MFC_KEYS.len() + 2);
        if sec == 16 && saw_mad_key {
            push_unique_key(&mut cand_a, [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5]);
        } else if sec > 0 && saw_mad_key {
            push_unique_key(&mut cand_a, [0xD3, 0xF7, 0xD3, 0xF7, 0xD3, 0xF7]);
        }
        if let Some(k) = last_key_a {
            push_unique_key(&mut cand_a, k);
        }
        for &k in user_keys {
            push_unique_key(&mut cand_a, k);
        }
        for k in DEFAULT_MFC_KEYS {
            push_unique_key(&mut cand_a, k);
        }

        let mut sec_ok = false;
        let mut need_key_b_for_data = false;

        for &key in &cand_a {
            if stopped() {
                backend.set_field(false);
                return None;
            }
            auth_seq = auth_seq.wrapping_add(1);
            if let Some(mut cipher) = mfc_try_auth(
                backend,
                &sel.uid,
                0x60,
                trailer_blk,
                key,
                &mut active_cipher,
                auth_seq,
            ) {
                if (sec == 0 || sec == 16) && key == [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5] {
                    saw_mad_key = true;
                }
                last_key_a = Some(key);
                // Read trailer first so access bits tell us if any data group requires Key B.
                if let Some(mut tr_data) = mfc_read_block(backend, &mut cipher, trailer_blk) {
                    sec_ok = true;
                    tr_data[..6].copy_from_slice(&key);
                    let decoded_acc =
                        decode_mfc_access_bits([tr_data[6], tr_data[7], tr_data[8], tr_data[9]])
                            .ok();
                    let key_b_readable = decoded_acc
                        .is_some_and(|acc| acc.trailer.key_b_readable_by_a());
                    let mask = if key_b_readable || tr_data[10..16] != [0u8; 6] {
                        0xFFFF
                    } else {
                        0x03FF
                    };
                    blocks[trailer_idx] = MfcBlock {
                        data: tr_data,
                        known_mask: mask,
                    };

                    let mut session_alive = true;
                    for off in 0..(count - 1) {
                        if stopped() {
                            backend.set_field(false);
                            return None;
                        }
                        let readable_by_a = decoded_acc.is_none_or(|acc| {
                            acc.data_perm_for_offset(off, count)
                                .is_some_and(|p| p.read.allows(false))
                        });
                        if !readable_by_a {
                            if decoded_acc.is_some_and(|acc| {
                                acc.data_perm_for_offset(off, count)
                                    .is_some_and(|p| p.read.allows(true))
                            }) {
                                need_key_b_for_data = true;
                            }
                            continue;
                        }
                        let blk_idx = first_blk + off;
                        match mfc_read_block(backend, &mut cipher, blk_idx as u8) {
                            Some(data) => blocks[blk_idx] = MfcBlock::known(data),
                            None => {
                                session_alive = false;
                                active_cipher = None;
                                if !reselect_a(backend, &sel.uid) {
                                    card_lost = true;
                                }
                                break;
                            }
                        }
                    }
                    if session_alive {
                        active_cipher = Some(cipher);
                    }
                } else {
                    active_cipher = None;
                    if !reselect_a(backend, &sel.uid) {
                        card_lost = true;
                    }
                }
                break;
            }
            if !reselect_a(backend, &sel.uid) {
                card_lost = true;
                break;
            }
        }

        if (!sec_ok || need_key_b_for_data) && !card_lost {
            let mut cand_b = Vec::with_capacity(user_keys.len() + DEFAULT_MFC_KEYS.len() + 1);
            if let Some(k) = last_key_b {
                push_unique_key(&mut cand_b, k);
            }
            for &k in user_keys {
                push_unique_key(&mut cand_b, k);
            }
            for k in [
                [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
                [0xB0, 0xB1, 0xB2, 0xB3, 0xB4, 0xB5],
                [0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
            ] {
                push_unique_key(&mut cand_b, k);
            }
            for k in DEFAULT_MFC_KEYS {
                push_unique_key(&mut cand_b, k);
            }
            for &key in &cand_b {
                if stopped() {
                    backend.set_field(false);
                    return None;
                }
                auth_seq = auth_seq.wrapping_add(1);
                if let Some(mut cipher) = mfc_try_auth(
                    backend,
                    &sel.uid,
                    0x61,
                    trailer_blk,
                    key,
                    &mut active_cipher,
                    auth_seq,
                ) {
                    last_key_b = Some(key);
                    let mut session_alive = true;
                    if (blocks[trailer_idx].known_mask & 0x03C0) != 0x03C0 {
                        if let Some(mut tr_data) = mfc_read_block(backend, &mut cipher, trailer_blk) {
                            sec_ok = true;
                            tr_data[10..16].copy_from_slice(&key);
                            blocks[trailer_idx].data[6..16].copy_from_slice(&tr_data[6..16]);
                            blocks[trailer_idx].known_mask |= 0xFFC0;
                        } else {
                            session_alive = false;
                            active_cipher = None;
                            if !reselect_a(backend, &sel.uid) {
                                card_lost = true;
                            }
                        }
                    } else {
                        sec_ok = true;
                        blocks[trailer_idx].data[10..16].copy_from_slice(&key);
                        blocks[trailer_idx].known_mask |= 0xFC00;
                    }

                    if session_alive {
                        let decoded_acc = crate::mfc_codec::decode_mfc_trailer_block(&blocks[trailer_idx]).ok();
                        for off in 0..(count - 1) {
                            if stopped() {
                                backend.set_field(false);
                                return None;
                            }
                            let blk_idx = first_blk + off;
                            if blocks[blk_idx].is_fully_known() {
                                continue;
                            }
                            let readable_by_b = decoded_acc.is_none_or(|acc| {
                                acc.data_perm_for_offset(off, count)
                                    .is_some_and(|p| p.read.allows(true))
                            });
                            if !readable_by_b {
                                continue;
                            }
                            match mfc_read_block(backend, &mut cipher, blk_idx as u8) {
                                Some(data) => blocks[blk_idx] = MfcBlock::known(data),
                                None => {
                                    session_alive = false;
                                    active_cipher = None;
                                    if !reselect_a(backend, &sel.uid) {
                                        card_lost = true;
                                    }
                                    break;
                                }
                            }
                        }
                    }
                    if session_alive {
                        active_cipher = Some(cipher);
                    }
                    break;
                }
                if !reselect_a(backend, &sel.uid) {
                    card_lost = true;
                    break;
                }
            }
        }

        if sec_ok {
            sectors_read += 1;
        }

        if !card_lost {
            on_event(ReadEvent::Progress(ReadProgress {
                card_type: card_type.clone(),
                done: sec + 1,
                total: sectors_total,
                unit: "sec",
            }));
        }
    }

    backend.halt_nfc_a();
    backend.set_field(false);
    if stopped() {
        return None;
    }
    if card_lost && sectors_read == 0 {
        on_event(ReadEvent::CardLost);
        return None;
    }

    let ndef_raw = extract_ndef_from_classic_blocks(&blocks);
    let ndef = parse_ndef_records(&ndef_raw);
    let security = Some(if sectors_read == sectors_total {
        format!("{sectors_read}/{sectors_total} sectors (open)")
    } else if sectors_read == 0 {
        format!("0/{sectors_total} sectors (custom keys)")
    } else {
        format!(
            "{sectors_read}/{sectors_total} sectors ({} locked)",
            sectors_total - sectors_read
        )
    });

    Some(NfcTag {
        protocol: NfcProtocol::NfcA,
        card_type,
        uid: sel.uid,
        atqa: Some(sel.atqa),
        sak: Some(sel.sak),
        ndef,
        ndef_raw,
        security,
        mfc_blocks: blocks,
        sectors_read,
        sectors_total,
        ..Default::default()
    })
}

fn apdu_ok(resp: &[u8]) -> Option<&[u8]> {
    if resp.len() >= 2 && resp[resp.len() - 2..] == [0x90, 0x00] {
        Some(&resp[..resp.len() - 2])
    } else {
        None
    }
}

pub fn read_type4_ndef_on<B: NfcBackend>(
    backend: &mut B,
    proto: NfcProtocol,
    iso: &mut IsoDepState,
) -> Option<(Vec<u8>, bool)> {
    read_type4_ndef_with_progress(backend, proto, iso, "Type 4", &|| false, &mut |_| {}).ok()?
}

fn read_type4_ndef_with_progress<B, A, F>(
    backend: &mut B,
    proto: NfcProtocol,
    iso: &mut IsoDepState,
    card_type: &str,
    abort: &A,
    on_event: &mut F,
) -> Result<Option<(Vec<u8>, bool)>, ()>
where
    B: NfcBackend,
    A: Fn() -> bool,
    F: FnMut(ReadEvent),
{
    let stopped = || abort() || passive_enabled();
    if stopped() {
        backend.set_field(false);
        return Err(());
    }

    // Select NDEF Tag Application v2.0 (D2760000850101) or v1.0 (D2760000850100).
    let aid_v2 = [
        0x00, 0xA4, 0x04, 0x00, 0x07, 0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x01, 0x00,
    ];
    let aid_v1 = [
        0x00, 0xA4, 0x04, 0x00, 0x07, 0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x00, 0x00,
    ];
    let selected = backend
        .isodep_transceive(proto, iso, &aid_v2)
        .ok()
        .filter(|r| apdu_ok(r).is_some())
        .or_else(|| {
            backend
                .isodep_transceive(proto, iso, &aid_v1)
                .ok()
                .filter(|r| apdu_ok(r).is_some())
        });
    if selected.is_none() {
        return Ok(None);
    }
    if stopped() {
        backend.set_field(false);
        return Err(());
    }

    let sel_cc_v2 = [0x00, 0xA4, 0x00, 0x0C, 0x02, 0xE1, 0x03];
    let sel_cc_v1 = [0x00, 0xA4, 0x00, 0x00, 0x02, 0xE1, 0x03];
    let cc_ok = backend
        .isodep_transceive(proto, iso, &sel_cc_v2)
        .ok()
        .filter(|r| apdu_ok(r).is_some())
        .or_else(|| {
            backend
                .isodep_transceive(proto, iso, &sel_cc_v1)
                .ok()
                .filter(|r| apdu_ok(r).is_some())
        });
    if cc_ok.is_none() {
        return Ok(None);
    }

    let Ok(cc_resp) = backend.isodep_transceive(proto, iso, &[0x00, 0xB0, 0x00, 0x00, 0x0F]) else {
        return Ok(None);
    };
    let Some(cc) = apdu_ok(&cc_resp).filter(|b| b.len() >= 15) else {
        return Ok(None);
    };
    let mle = usize::from(u16::from_be_bytes([cc[3], cc[4]])).clamp(16, 240);

    let (fid, max_ndef, write_acc, len_bytes) = match (cc[7], cc[8]) {
        (0x04, 0x06) => (
            [cc[9], cc[10]],
            usize::from(u16::from_be_bytes([cc[11], cc[12]])),
            cc[14],
            2usize,
        ),
        (0x06, 0x08) => {
            let Ok(ext_resp) =
                backend.isodep_transceive(proto, iso, &[0x00, 0xB0, 0x00, 0x00, 0x11])
            else {
                return Ok(None);
            };
            let Some(ext) = apdu_ok(&ext_resp).filter(|b| b.len() >= 17) else {
                return Ok(None);
            };
            (
                [ext[9], ext[10]],
                u32::from_be_bytes([ext[11], ext[12], ext[13], ext[14]]) as usize,
                ext[16],
                4usize,
            )
        }
        _ => return Ok(None),
    };
    if fid == [0x00, 0x00] || fid == [0xFF, 0xFF] || max_ndef == 0 {
        return Ok(None);
    }

    let sel_ndef_v2 = [0x00, 0xA4, 0x00, 0x0C, 0x02, fid[0], fid[1]];
    let sel_ndef_v1 = [0x00, 0xA4, 0x00, 0x00, 0x02, fid[0], fid[1]];
    let ndef_sel = backend
        .isodep_transceive(proto, iso, &sel_ndef_v2)
        .ok()
        .filter(|r| apdu_ok(r).is_some())
        .or_else(|| {
            backend
                .isodep_transceive(proto, iso, &sel_ndef_v1)
                .ok()
                .filter(|r| apdu_ok(r).is_some())
        });
    if ndef_sel.is_none() {
        return Ok(None);
    }

    let Ok(hdr_resp) =
        backend.isodep_transceive(proto, iso, &[0x00, 0xB0, 0x00, 0x00, len_bytes as u8])
    else {
        return Ok(None);
    };
    let Some(hdr) = apdu_ok(&hdr_resp).filter(|b| b.len() == len_bytes) else {
        return Ok(None);
    };
    let raw_nlen = if len_bytes == 2 {
        usize::from(u16::from_be_bytes([hdr[0], hdr[1]]))
    } else {
        u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize
    };
    let nlen = raw_nlen.min(max_ndef).min(MAX_TYPE4_NDEF_BYTES);
    let mut ndef_bytes = Vec::with_capacity(nlen);
    let mut offset = len_bytes;
    on_event(ReadEvent::Progress(ReadProgress {
        card_type: card_type.to_string(),
        done: 0,
        total: nlen,
        unit: "B",
    }));
    while ndef_bytes.len() < nlen {
        if stopped() {
            backend.set_field(false);
            return Err(());
        }
        let ask = (nlen - ndef_bytes.len()).min(mle);
        let [off_hi, off_lo] = (offset as u16).to_be_bytes();
        let Ok(chunk_resp) =
            backend.isodep_transceive(proto, iso, &[0x00, 0xB0, off_hi, off_lo, ask as u8])
        else {
            return Ok(None);
        };
        let Some(chunk) = apdu_ok(&chunk_resp).filter(|b| !b.is_empty()) else {
            return Ok(None);
        };
        let take = chunk.len().min(nlen - ndef_bytes.len());
        ndef_bytes.extend_from_slice(&chunk[..take]);
        offset += take;
        on_event(ReadEvent::Progress(ReadProgress {
            card_type: card_type.to_string(),
            done: ndef_bytes.len(),
            total: nlen,
            unit: "B",
        }));
    }

    Ok(Some((ndef_bytes, write_acc != 0x00)))
}

pub fn poll_nfc_a_on<B: NfcBackend>(backend: &mut B) -> Option<NfcTag> {
    poll_nfc_a_with_progress(backend, &|| false, &mut |_| {})
}

pub fn poll_nfc_a_with_progress<B, A, F>(
    backend: &mut B,
    abort: &A,
    on_event: &mut F,
) -> Option<NfcTag>
where
    B: NfcBackend,
    A: Fn() -> bool,
    F: FnMut(ReadEvent),
{
    poll_nfc_a_with_keys(backend, &[], abort, on_event)
}

pub fn poll_nfc_a_with_keys<B, A, F>(
    backend: &mut B,
    user_keys: &[[u8; 6]],
    abort: &A,
    on_event: &mut F,
) -> Option<NfcTag>
where
    B: NfcBackend,
    A: Fn() -> bool,
    F: FnMut(ReadEvent),
{
    if abort() || passive_enabled() {
        backend.set_field(false);
        return None;
    }
    let Some(sel) = backend.select_nfc_a(true, None, false) else {
        backend.set_field(false);
        return None;
    };

    if sel.sak == 0x00 {
        return read_type2_tag(backend, sel, abort, on_event);
    }

    if (sel.sak & 0x20) != 0 {
        let card_type = classify_nfc_a(sel.atqa, sel.sak, None);
        on_event(ReadEvent::Progress(ReadProgress {
            card_type: card_type.clone(),
            done: 0,
            total: 0,
            unit: "B",
        }));
        if let Ok((ats, mut iso)) = backend.rats() {
            match read_type4_ndef_with_progress(
                backend,
                NfcProtocol::NfcA,
                &mut iso,
                &card_type,
                abort,
                on_event,
            ) {
                Err(()) => return None,
                Ok(Some((ndef_raw, ro))) => {
                    backend.isodep_deselect_cid(NfcProtocol::NfcA, iso.cid);
                    backend.halt_nfc_a();
                    backend.set_field(false);
                    let ndef = parse_ndef_records(&ndef_raw);
                    let security = Some(if ro {
                        "Type 4 Read-Only".into()
                    } else {
                        "Type 4 R/W".into()
                    });
                    return Some(NfcTag {
                        protocol: NfcProtocol::NfcA,
                        card_type,
                        uid: sel.uid,
                        atqa: Some(sel.atqa),
                        sak: Some(sel.sak),
                        ndef,
                        ndef_raw,
                        ats: Some(ats),
                        security,
                        ..Default::default()
                    });
                }
                Ok(None) => {}
            }
            backend.isodep_deselect_cid(NfcProtocol::NfcA, iso.cid);
            if matches!(sel.sak, 0x28 | 0x38) && reselect_a(backend, &sel.uid) {
                let mut mfc_tag =
                    triage_mifare_classic_with_keys(backend, sel, user_keys, abort, on_event)?;
                mfc_tag.ats = Some(ats);
                return Some(mfc_tag);
            }
            backend.halt_nfc_a();
            backend.set_field(false);
            return Some(NfcTag {
                protocol: NfcProtocol::NfcA,
                card_type,
                uid: sel.uid,
                atqa: Some(sel.atqa),
                sak: Some(sel.sak),
                ats: Some(ats),
                security: Some("ISO-DEP (no NDEF app)".into()),
                ..Default::default()
            });
        }
    }

    if mfc_geometry_for_sak(sel.sak).is_some() {
        return triage_mifare_classic_with_keys(backend, sel, user_keys, abort, on_event);
    }

    backend.halt_nfc_a();
    backend.set_field(false);
    Some(NfcTag {
        protocol: NfcProtocol::NfcA,
        card_type: classify_nfc_a(sel.atqa, sel.sak, None),
        uid: sel.uid,
        atqa: Some(sel.atqa),
        sak: Some(sel.sak),
        security: Some("UID only".into()),
        ..Default::default()
    })
}

pub fn poll_nfc_b_isodep_on<B: NfcBackend>(backend: &mut B) -> Option<NfcTag> {
    poll_nfc_b_isodep_with_progress(backend, &|| false, &mut |_| {})
}

pub fn poll_nfc_b_isodep_with_progress<B, A, F>(
    backend: &mut B,
    abort: &A,
    on_event: &mut F,
) -> Option<NfcTag>
where
    B: NfcBackend,
    A: Fn() -> bool,
    F: FnMut(ReadEvent),
{
    if abort() || passive_enabled() {
        backend.set_field(false);
        return None;
    }
    let Some(mut sel_b) = backend.select_nfc_b(0x00) else {
        backend.set_field(false);
        return None;
    };
    on_event(ReadEvent::Progress(ReadProgress {
        card_type: "ISO14443-4B".into(),
        done: 0,
        total: 0,
        unit: "B",
    }));
    let pupi = [sel_b.atqb[1], sel_b.atqb[2], sel_b.atqb[3], sel_b.atqb[4]];
    let app_data = [sel_b.atqb[5], sel_b.atqb[6], sel_b.atqb[7], sel_b.atqb[8]];
    let prot_info = [sel_b.atqb[9], sel_b.atqb[10], sel_b.atqb[11]];

    let (ndef_raw, security) = match read_type4_ndef_with_progress(
        backend,
        NfcProtocol::NfcB,
        &mut sel_b.isodep,
        "ISO14443-4B",
        abort,
        on_event,
    ) {
        Err(()) => return None,
        Ok(Some((raw, ro))) => (
            raw,
            Some(if ro {
                "Type 4B Read-Only".into()
            } else {
                "Type 4B R/W".into()
            }),
        ),
        Ok(None) => (Vec::new(), Some("ISO-DEP 4B (no NDEF app)".into())),
    };
    backend.isodep_deselect_cid(NfcProtocol::NfcB, sel_b.isodep.cid);
    backend.set_field(false);
    let ndef = parse_ndef_records(&ndef_raw);

    Some(NfcTag {
        protocol: NfcProtocol::NfcB,
        card_type: "ISO14443-4B".into(),
        uid: pupi.to_vec(),
        pupi: Some(pupi),
        app_data: Some(app_data),
        prot_info: Some(prot_info),
        ndef,
        ndef_raw,
        ats: (!sel_b.attrib_res.is_empty()).then_some(sel_b.attrib_res),
        security,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pn532::{MockNfcBackend, VirtualMfcCard};
    use crate::st25::Pn532Status;
    use std::os::unix::io::RawFd;

    #[test]
    fn decodes_wsc_wifi_nested_and_flat_credentials() {
        fn tlv(tag: u16, val: &[u8]) -> Vec<u8> {
            let mut v = Vec::with_capacity(4 + val.len());
            v.extend_from_slice(&tag.to_be_bytes());
            v.extend_from_slice(&(val.len() as u16).to_be_bytes());
            v.extend_from_slice(val);
            v
        }
        let mut cred = Vec::new();
        cred.extend(tlv(0x1045, b"KaliLab;5G"));
        cred.extend(tlv(0x1003, &0x0020u16.to_be_bytes()));
        cred.extend(tlv(0x100F, &0x0008u16.to_be_bytes()));
        cred.extend(tlv(0x1027, b"hunter2:pass"));
        let wrapped = tlv(0x100E, &cred);

        let rec = decode_wsc_wifi(&wrapped).unwrap();
        assert_eq!(rec.kind, "Wi-Fi");
        assert!(rec.summary.contains("KaliLab;5G") && rec.summary.contains("WPA2-PSK/AES"));
        assert_eq!(
            rec.qr_payload.as_deref(),
            Some(r"WIFI:S:KaliLab\;5G;T:WPA;P:hunter2\:pass;;")
        );

        let mut open_flat = Vec::new();
        open_flat.extend(tlv(0x1045, b"GuestOpen"));
        open_flat.extend(tlv(0x1003, &0x0001u16.to_be_bytes()));
        open_flat.extend(tlv(0x100F, &0x0001u16.to_be_bytes()));
        let rec_open = decode_wsc_wifi(&open_flat).unwrap();
        assert_eq!(
            rec_open.qr_payload.as_deref(),
            Some("WIFI:S:GuestOpen;T:nopass;;")
        );
    }

    struct CustomType2Backend {
        inner: MockNfcBackend,
        reject_fast_read: bool,
        pwd_auth_called: bool,
        sig: Option<[u8; 32]>,
        cnt: Option<[u8; 3]>,
    }

    impl NfcBackend for CustomType2Backend {
        fn set_field(&mut self, on: bool) -> bool {
            self.inner.set_field(on)
        }
        fn field_active(&self) -> bool {
            self.inner.field_active()
        }
        fn power_down(&mut self) {
            self.inner.power_down()
        }
        fn select_nfc_a(
            &mut self,
            w: bool,
            c: Option<&[u8]>,
            r: bool,
        ) -> Option<SelectedNfcA> {
            self.inner.select_nfc_a(w, c, r)
        }
        fn select_nfc_b(&mut self, afi: u8) -> Option<crate::st25::SelectedNfcB> {
            self.inner.select_nfc_b(afi)
        }
        fn select_nfc_f(&mut self, b: bool, p: &[u8]) -> Option<crate::st25::SelectedNfcF> {
            self.inner.select_nfc_f(b, p)
        }
        fn halt_nfc_a(&mut self) {
            self.inner.halt_nfc_a()
        }
        fn rats(&mut self) -> Result<(Vec<u8>, IsoDepState), Pn532Status> {
            self.inner.rats()
        }
        fn type2_transceive(&mut self, cmd: &[u8]) -> Result<Vec<u8>, Pn532Status> {
            match cmd.first().copied() {
                Some(0x1B) => {
                    self.pwd_auth_called = true;
                    Err(Pn532Status::OpNotAllowed)
                }
                Some(0x3A) if self.reject_fast_read => {
                    self.inner.halted = true;
                    Err(Pn532Status::Framing)
                }
                Some(0x3C) => self
                    .sig
                    .map(|s| s.to_vec())
                    .ok_or(Pn532Status::Framing),
                Some(0x39) => self
                    .cnt
                    .map(|c| c.to_vec())
                    .ok_or(Pn532Status::Framing),
                _ => self.inner.type2_transceive(cmd),
            }
        }
        fn raw_crc_a_transceive(&mut self, c: &[u8], t: u64) -> Result<Vec<u8>, Pn532Status> {
            self.inner.raw_crc_a_transceive(c, t)
        }
        fn raw_nfc_a_bits_transceive(
            &mut self,
            req: RawNfcAFrame<'_>,
        ) -> Result<(Vec<u8>, u8), Pn532Status> {
            self.inner.raw_nfc_a_bits_transceive(req)
        }
        fn raw_nfc_b_transceive(&mut self, c: &[u8], t: u64) -> Result<Vec<u8>, Pn532Status> {
            self.inner.raw_nfc_b_transceive(c, t)
        }
        fn raw_nfc_f_transceive(
            &mut self,
            b: bool,
            c: &[u8],
            t: u64,
        ) -> Result<Vec<u8>, Pn532Status> {
            self.inner.raw_nfc_f_transceive(b, c, t)
        }
        fn irq_fd(&self) -> Option<RawFd> {
            None
        }
    }

    #[test]
    fn reads_full_ntag216_231_pages_fast_read_fallback_sig_cnt_and_auth0_without_pwd_auth() {
        let _g = crate::ENV_LOCK.lock().unwrap();
        std::env::remove_var("CZ_STEALTH");

        let mut pages = vec![[0u8; 4]; 231];
        pages[0] = [0x04, 0x11, 0x22, 0xBB];
        pages[1] = [0x33, 0x44, 0x55, 0x66];
        pages[2] = [0x11, 0x48, 0x00, 0x00];
        pages[3] = [0xE1, 0x10, 0x6D, 0x00];
        let text_body = "K".repeat(350);
        let mut rec = vec![0xD1, 0x01, 0x00, b'T'];
        // Non-SR record because payload > 255.
        rec = vec![0xC1, 0x01];
        let plen = (3 + text_body.len()) as u32;
        rec.extend_from_slice(&plen.to_be_bytes());
        rec.push(b'T');
        rec.extend_from_slice(&[0x02, b'e', b'n']);
        rec.extend_from_slice(text_body.as_bytes());
        let mut tlv = vec![0x03, 0xFF];
        tlv.extend_from_slice(&(rec.len() as u16).to_be_bytes());
        tlv.extend_from_slice(&rec);
        tlv.push(0xFE);
        while !tlv.len().is_multiple_of(4) {
            tlv.push(0);
        }
        for (i, &c) in tlv.as_chunks::<4>().0.iter().enumerate() {
            pages[4 + i] = c;
        }
        // NTAG216 CFG0 = page 227 (AUTH0 = 20), CFG1 = page 228 (PROT = 0 -> Write-Pwd p20).
        pages[227] = [0x00, 0x00, 0x00, 20];
        pages[228] = [0x00, 0x05, 0x00, 0x00];

        let mut backend = CustomType2Backend {
            inner: MockNfcBackend {
                ntag_version: [0x00, 0x04, 0x04, 0x02, 0x01, 0x00, 0x13, 0x03],
                pages,
                ..Default::default()
            },
            reject_fast_read: false,
            pwd_auth_called: false,
            sig: Some([0xAB; 32]),
            cnt: Some([0x2A, 0x01, 0x00]),
        };

        let tag = poll_nfc_a_on(&mut backend).unwrap();
        assert!(!backend.pwd_auth_called);
        assert_eq!(tag.card_type, "NTAG216");
        assert_eq!(tag.pages.len(), 231);
        assert_eq!(tag.ndef.len(), 1);
        assert_eq!(tag.ndef[0].summary.len(), 350);
        assert_eq!(tag.security.as_deref(), Some("Write-Pwd p20"));
        assert_eq!(tag.signature.as_deref(), Some(&[0xAB; 32][..]));
        assert_eq!(tag.counter, Some(0x012A));

        // Without FAST_READ, every page still comes by READ.
        backend.reject_fast_read = true;
        backend.inner.pages[226] = [0x01, 0x00, 0x00, 0x00];
        backend.inner.pages[228] = [0x80, 0x05, 0x00, 0x00];
        let tag_fb = poll_nfc_a_on(&mut backend).unwrap();
        assert!(!backend.pwd_auth_called);
        assert_eq!(tag_fb.pages.len(), 231);
        assert_eq!(tag_fb.ndef[0].summary.len(), 350);
        assert_eq!(tag_fb.security.as_deref(), Some("R+W-Pwd p20 +Locked"));
    }

    #[test]
    fn triages_mifare_classic_with_mad_ndef_reselect_and_partial_locked_sectors() {
        let _g = crate::ENV_LOCK.lock().unwrap();
        std::env::remove_var("CZ_STEALTH");

        let uid = vec![0xC2, 0xA8, 0x2D, 0xF4];
        let mut vcard = VirtualMfcCard::new_1k(&uid);
        // The MAD in sector 0 says that sector 1 has NDEF.
        vcard.set_sector_keys(0, [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5], [0xFF; 6]);
        vcard.blocks[1][2] = 0x03;
        vcard.blocks[1][3] = 0xE1;
        vcard.set_sector_keys(1, [0xD3, 0xF7, 0xD3, 0xF7, 0xD3, 0xF7], [0xFF; 6]);
        let ndef_tlv = [
            0x03, 0x0D, 0xD1, 0x01, 0x09, b'U', 0x04, b'k', b'a', b'l', b'i', b'.', b'o', b'r',
            b'g', 0xFE,
        ];
        vcard.blocks[4] = ndef_tlv;
        // An unknown key for sector 5 does not end the read.
        vcard.set_sector_keys(5, [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC], [0x99, 0x88, 0x77, 0x66, 0x55, 0x44]);

        let mut backend = MockNfcBackend {
            nfc_a: Some(SelectedNfcA {
                atqa: [0x04, 0x00],
                sak: 0x08,
                uid,
            }),
            mfc: Some(vcard),
            ..Default::default()
        };

        let tag = poll_nfc_a_on(&mut backend).unwrap();
        assert_eq!(tag.card_type, "MIFARE Classic 1K");
        assert_eq!((tag.sectors_read, tag.sectors_total), (15, 16));
        assert_eq!(tag.security.as_deref(), Some("15/16 sectors (1 locked)"));
        assert_eq!(tag.ndef.len(), 1);
        assert_eq!(tag.ndef[0].summary, "https://kali.org");
        assert!(!tag.mfc_blocks[20].is_any_known());
        assert!(tag.mfc_blocks[24].is_fully_known());
    }

    struct MockType4Backend {
        inner: MockNfcBackend,
        has_ndef_app: bool,
        ndef_msg: Vec<u8>,
        sel_file: u16,
    }

    impl NfcBackend for MockType4Backend {
        fn set_field(&mut self, on: bool) -> bool {
            self.inner.set_field(on)
        }
        fn field_active(&self) -> bool {
            self.inner.field_active()
        }
        fn power_down(&mut self) {
            self.inner.power_down()
        }
        fn select_nfc_a(
            &mut self,
            w: bool,
            c: Option<&[u8]>,
            r: bool,
        ) -> Option<SelectedNfcA> {
            self.inner.select_nfc_a(w, c, r)
        }
        fn select_nfc_b(&mut self, afi: u8) -> Option<crate::st25::SelectedNfcB> {
            self.inner.select_nfc_b(afi)
        }
        fn select_nfc_f(&mut self, b: bool, p: &[u8]) -> Option<crate::st25::SelectedNfcF> {
            self.inner.select_nfc_f(b, p)
        }
        fn halt_nfc_a(&mut self) {
            self.inner.halt_nfc_a()
        }
        fn rats(&mut self) -> Result<(Vec<u8>, IsoDepState), Pn532Status> {
            self.inner.rats()
        }
        fn type2_transceive(&mut self, cmd: &[u8]) -> Result<Vec<u8>, Pn532Status> {
            self.inner.type2_transceive(cmd)
        }
        fn raw_crc_a_transceive(&mut self, cmd: &[u8], _t: u64) -> Result<Vec<u8>, Pn532Status> {
            if cmd == [0x50, 0x00] || cmd == [0xC2] {
                return Err(Pn532Status::Timeout);
            }
            let pcb = cmd[0];
            let apdu = &cmd[1..];
            let mut reply = match apdu {
                [0x00, 0xA4, 0x04, 0x00, 0x07, 0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x01, 0x00] => {
                    if self.has_ndef_app {
                        vec![0x90, 0x00]
                    } else {
                        vec![0x6A, 0x82]
                    }
                }
                [0x00, 0xA4, 0x00, 0x0C, 0x02, hi, lo] => {
                    self.sel_file = u16::from_be_bytes([*hi, *lo]);
                    vec![0x90, 0x00]
                }
                [0x00, 0xB0, off_hi, off_lo, le] => {
                    let off = usize::from(u16::from_be_bytes([*off_hi, *off_lo]));
                    let ask = usize::from(*le);
                    let file_data = if self.sel_file == 0xE103 {
                        vec![
                            0x00, 0x0F, 0x20, 0x00, 0x3B, 0x00, 0x34, 0x04, 0x06, 0xE1, 0x04, 0x10,
                            0x00, 0x00, 0xFF,
                        ]
                    } else {
                        let mut f = (self.ndef_msg.len() as u16).to_be_bytes().to_vec();
                        f.extend_from_slice(&self.ndef_msg);
                        f
                    };
                    let end = (off + ask).min(file_data.len());
                    let mut out = file_data[off.min(end)..end].to_vec();
                    out.extend_from_slice(&[0x90, 0x00]);
                    out
                }
                _ => vec![0x6A, 0x82],
            };
            let mut tcl = vec![0x02 | (pcb & 1)];
            tcl.append(&mut reply);
            Ok(tcl)
        }
        fn raw_nfc_a_bits_transceive(
            &mut self,
            req: RawNfcAFrame<'_>,
        ) -> Result<(Vec<u8>, u8), Pn532Status> {
            self.inner.raw_nfc_a_bits_transceive(req)
        }
        fn raw_nfc_b_transceive(&mut self, c: &[u8], t: u64) -> Result<Vec<u8>, Pn532Status> {
            self.inner.raw_nfc_b_transceive(c, t)
        }
        fn raw_nfc_f_transceive(
            &mut self,
            b: bool,
            c: &[u8],
            t: u64,
        ) -> Result<Vec<u8>, Pn532Status> {
            self.inner.raw_nfc_f_transceive(b, c, t)
        }
    }

    #[test]
    fn reads_type4_isodep_cc_and_chunked_ndef_and_degrades_when_absent() {
        let _g = crate::ENV_LOCK.lock().unwrap();
        std::env::remove_var("CZ_STEALTH");

        let mut msg = vec![0xD1, 0x01, 130, b'T', 0x02, b'e', b'n'];
        msg.extend_from_slice(&[b'Z'; 127]);

        let mut backend = MockType4Backend {
            inner: MockNfcBackend {
                nfc_a: Some(SelectedNfcA {
                    atqa: [0x44, 0x03],
                    sak: 0x20,
                    uid: vec![0x04, 0x99, 0x88, 0x77, 0x66, 0x55, 0x44],
                }),
                ats: Some(vec![0x06, 0x75, 0x77, 0x81, 0x02, 0x80]),
                ..Default::default()
            },
            has_ndef_app: true,
            ndef_msg: msg.clone(),
            sel_file: 0,
        };

        let tag = poll_nfc_a_on(&mut backend).unwrap();
        assert_eq!(tag.card_type, "MIFARE DESFire");
        assert_eq!(tag.security.as_deref(), Some("Type 4 Read-Only"));
        assert_eq!(tag.ndef_raw, msg);
        assert_eq!(tag.ndef.len(), 1);
        assert_eq!(tag.ndef[0].summary.len(), 127);

        backend.has_ndef_app = false;
        let smartcard = poll_nfc_a_on(&mut backend).unwrap();
        assert!(smartcard.ndef.is_empty());
        assert_eq!(smartcard.security.as_deref(), Some("ISO-DEP (no NDEF app)"));
        assert_eq!(
            smartcard.ats.as_deref(),
            Some(&[0x06, 0x75, 0x77, 0x81, 0x02, 0x80][..])
        );
    }

    #[test]
    fn mifare_classic_progress_counts_sectors_and_aborts_or_detects_lost_card() {
        use std::cell::Cell;

        let _g = crate::ENV_LOCK.lock().unwrap();
        std::env::remove_var("CZ_STEALTH");

        let uid = vec![0xDE, 0xAD, 0xBE, 0xEF];
        let vcard = VirtualMfcCard::new_1k(&uid);
        let mut backend = MockNfcBackend {
            nfc_a: Some(SelectedNfcA {
                atqa: [0x04, 0x00],
                sak: 0x08,
                uid: uid.clone(),
            }),
            mfc: Some(vcard.clone()),
            ..Default::default()
        };

        let mut events = Vec::new();
        let tag =
            poll_nfc_a_with_progress(&mut backend, &|| false, &mut |ev| events.push(ev)).unwrap();
        assert_eq!(tag.sectors_read, 16);
        assert_eq!(
            events.first(),
            Some(&ReadEvent::Progress(ReadProgress {
                card_type: "MIFARE Classic 1K".into(),
                done: 0,
                total: 16,
                unit: "sec",
            }))
        );
        assert_eq!(
            events.last(),
            Some(&ReadEvent::Progress(ReadProgress {
                card_type: "MIFARE Classic 1K".into(),
                done: 16,
                total: 16,
                unit: "sec",
            }))
        );

        let steps = Cell::new(0usize);
        let mut backend_abort = MockNfcBackend {
            nfc_a: Some(SelectedNfcA {
                atqa: [0x04, 0x00],
                sak: 0x08,
                uid,
            }),
            mfc: Some(vcard),
            ..Default::default()
        };
        let aborted = poll_nfc_a_with_progress(
            &mut backend_abort,
            &|| steps.get() >= 4,
            &mut |_| steps.set(steps.get() + 1),
        );
        assert!(aborted.is_none());
        assert!(!backend_abort.field_active());
        assert_eq!(steps.get(), 4);
    }

    #[test]
    fn reads_mini_and_4k_with_user_keys_key_b_only_data_and_prompt_multikey_abort() {
        use crate::mfc_codec::{encode_mfc_access_bits, summarize_mfc_key_hygiene};
        use std::cell::Cell;

        let _g = crate::ENV_LOCK.lock().unwrap();
        std::env::remove_var("CZ_STEALTH");

        let uid_mini = vec![0x21, 0x43, 0x65, 0x87];
        let mut mini = VirtualMfcCard::new_mini(&uid_mini);
        let usr_ka = [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC];
        let usr_kb = [0x65, 0x43, 0x21, 0xFE, 0xDC, 0xBA];
        let rb_acc = encode_mfc_access_bits((0, 1, 1), (0, 1, 1), (0, 1, 1), (0, 1, 1), 0x00);
        mini.set_sector_trailer(2, usr_ka, [rb_acc[0], rb_acc[1], rb_acc[2]], 0x00, usr_kb);
        mini.blocks[8] = *b"KEY-B-ONLY-DATA!";

        let mut mini_backend = MockNfcBackend {
            nfc_a: Some(SelectedNfcA {
                atqa: [0x04, 0x00],
                sak: 0x09,
                uid: uid_mini,
            }),
            mfc: Some(mini),
            ..Default::default()
        };
        let tag_mini =
            poll_nfc_a_with_keys(&mut mini_backend, &[usr_ka, usr_kb], &|| false, &mut |_| {})
                .unwrap();
        assert_eq!(tag_mini.card_type, "MIFARE Mini");
        assert_eq!((tag_mini.sectors_read, tag_mini.sectors_total, tag_mini.mfc_blocks.len()), (5, 5, 20));
        assert_eq!(&tag_mini.mfc_blocks[8].data, b"KEY-B-ONLY-DATA!");
        assert_eq!(tag_mini.mfc_blocks[11].known_mask, 0xFFFF);
        let hyg = summarize_mfc_key_hygiene(&tag_mini);
        assert_eq!(hyg.user_key_sectors, vec![2]);
        assert_eq!(hyg.default_sectors, vec![0, 1, 3, 4]);

        let uid_4k = vec![0x99, 0x88, 0x77, 0x66];
        let mut locked_4k = VirtualMfcCard::new_4k(&uid_4k);
        for s in 0..40 {
            locked_4k.set_sector_keys(s, [0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55], [0x55, 0xAA, 0x55, 0xAA, 0x55, 0xAA]);
        }
        let many_keys: Vec<[u8; 6]> = (0..64u8).map(|i| [0x10, 0x20, 0x30, 0x40, 0x50, i]).collect();
        let mut backend_4k = MockNfcBackend {
            nfc_a: Some(SelectedNfcA {
                atqa: [0x02, 0x00],
                sak: 0x18,
                uid: uid_4k,
            }),
            mfc: Some(locked_4k),
            ..Default::default()
        };
        let abort_polls = Cell::new(0usize);
        let max_sector_done = Cell::new(0usize);
        let res = poll_nfc_a_with_keys(
            &mut backend_4k,
            &many_keys,
            &|| {
                let n = abort_polls.get() + 1;
                abort_polls.set(n);
                n >= 6
            },
            &mut |ev| {
                if let ReadEvent::Progress(p) = ev {
                    max_sector_done.set(max_sector_done.get().max(p.done));
                }
            },
        );
        assert!(res.is_none());
        assert!(!backend_4k.field_active());
        assert_eq!(max_sector_done.get(), 0, "aborted within sector 0");
    }

    #[test]
    fn reselect_a_recovers_from_nested_wrong_key_handshake_and_clone_field_reset() {
        use crate::mfc_codec::{
            build_mfc_mad_v1, encode_ndef_uri, wrap_ndef_tlv, FACTORY_KEY, MAD_ACCESS_BYTES,
            MAD_AID_NDEF, MAD_KEY_A, MAD_V1_GPB, NDEF_KEY_A, NDEF_RW_ACCESS_BYTES, NDEF_RW_GPB,
        };
        use crate::st25::{IsoDepState, Pn532Status, RawNfcAFrame, SelectedNfcB, SelectedNfcF};

        struct StrictCloneBackend {
            inner: MockNfcBackend,
            require_field_reset_on_crypto_abort: bool,
            wedged_until_field_reset: bool,
        }

        impl NfcBackend for StrictCloneBackend {
            fn set_field(&mut self, on: bool) -> bool {
                if !on {
                    self.wedged_until_field_reset = false;
                }
                self.inner.set_field(on)
            }
            fn field_active(&self) -> bool {
                self.inner.field_active()
            }
            fn power_down(&mut self) {
                self.wedged_until_field_reset = false;
                self.inner.power_down()
            }
            fn select_nfc_a(
                &mut self,
                use_wupa: bool,
                cascaded_uid: Option<&[u8]>,
                reset_if_active: bool,
            ) -> Option<SelectedNfcA> {
                if reset_if_active {
                    self.wedged_until_field_reset = false;
                    if let Some(mfc) = self.inner.mfc.as_mut() {
                        mfc.reset_session();
                    }
                    return self.inner.select_nfc_a(use_wupa, cascaded_uid, true);
                }
                if self.wedged_until_field_reset {
                    return None;
                }
                if self
                    .inner
                    .mfc
                    .as_ref()
                    .is_some_and(crate::pn532::VirtualMfcCard::in_crypto_session)
                {
                    if let Some(mfc) = self.inner.mfc.as_mut() {
                        mfc.reset_session();
                    }
                    if self.require_field_reset_on_crypto_abort {
                        self.wedged_until_field_reset = true;
                    }
                    // First 7-bit WUPA aborts AwaitReaderAuth into HALT without returning ATQA.
                    return None;
                }
                self.inner.select_nfc_a(use_wupa, cascaded_uid, false)
            }
            fn select_nfc_b(&mut self, afi: u8) -> Option<SelectedNfcB> {
                self.inner.select_nfc_b(afi)
            }
            fn select_nfc_f(&mut self, b: bool, p: &[u8]) -> Option<SelectedNfcF> {
                self.inner.select_nfc_f(b, p)
            }
            fn halt_nfc_a(&mut self) {
                self.inner.halt_nfc_a()
            }
            fn rats(&mut self) -> Result<(Vec<u8>, IsoDepState), Pn532Status> {
                self.inner.rats()
            }
            fn type2_transceive(&mut self, cmd: &[u8]) -> Result<Vec<u8>, Pn532Status> {
                self.inner.type2_transceive(cmd)
            }
            fn raw_crc_a_transceive(&mut self, c: &[u8], t: u64) -> Result<Vec<u8>, Pn532Status> {
                self.inner.raw_crc_a_transceive(c, t)
            }
            fn raw_nfc_a_bits_transceive(
                &mut self,
                req: RawNfcAFrame<'_>,
            ) -> Result<(Vec<u8>, u8), Pn532Status> {
                self.inner.raw_nfc_a_bits_transceive(req)
            }
            fn raw_nfc_b_transceive(&mut self, c: &[u8], t: u64) -> Result<Vec<u8>, Pn532Status> {
                self.inner.raw_nfc_b_transceive(c, t)
            }
            fn raw_nfc_f_transceive(
                &mut self,
                b: bool,
                c: &[u8],
                t: u64,
            ) -> Result<Vec<u8>, Pn532Status> {
                self.inner.raw_nfc_f_transceive(b, c, t)
            }
        }

        let _g = crate::ENV_LOCK.lock().unwrap();
        std::env::remove_var("CZ_STEALTH");

        let url = encode_ndef_uri("https://kali.org/cz-m1").unwrap();
        let tlv = wrap_ndef_tlv(&url).unwrap();
        let mut aids = [0u16; 15];
        aids[0] = MAD_AID_NDEF;
        let (b1, b2) = build_mfc_mad_v1(0x00, &aids);

        for require_reset in [false, true] {
            let mut inner = MockNfcBackend::classic_1k();
            let vcard = inner.mfc.as_mut().unwrap();
            vcard.blocks[1] = b1;
            vcard.blocks[2] = b2;
            vcard.set_sector_trailer(0, MAD_KEY_A, MAD_ACCESS_BYTES, MAD_V1_GPB, FACTORY_KEY);
            for (i, chunk) in tlv.chunks(16).enumerate() {
                vcard.blocks[4 + i][..chunk.len()].copy_from_slice(chunk);
            }
            vcard.set_sector_trailer(
                1,
                NDEF_KEY_A,
                NDEF_RW_ACCESS_BYTES,
                NDEF_RW_GPB,
                FACTORY_KEY,
            );

            let mut strict = StrictCloneBackend {
                inner,
                require_field_reset_on_crypto_abort: require_reset,
                wedged_until_field_reset: false,
            };
            let tag = poll_nfc_a_with_keys(&mut strict, &[], &|| false, &mut |_| {}).unwrap();
            assert_eq!(tag.sectors_read, 16, "require_reset={require_reset}");
            assert_eq!(&tag.mfc_blocks[3].data[..6], &MAD_KEY_A);
            assert_eq!(&tag.mfc_blocks[7].data[..6], &NDEF_KEY_A);
            assert_eq!(&tag.mfc_blocks[11].data[..6], &FACTORY_KEY);
            assert_eq!(tag.ndef[0].summary, "https://kali.org/cz-m1");
        }
    }
}
