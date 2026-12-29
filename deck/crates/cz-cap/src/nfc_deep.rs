//! Reads whole tags: Type 2 (NTAG, Ultralight), MIFARE Classic with the well-known keys, and the
//! NDEF files of Type 4. Also decodes Wi-Fi credentials (WSC) in NDEF.

use crate::mfc::{suc_n, MfcCipher};
use crate::passive_enabled;
use crate::pn532::cascade_uid;
use crate::st25::{
    classify_nfc_a, crc_a, extract_ndef_from_pages, extract_ndef_from_tlv_stream, ntag_page_count,
    parse_ndef_from_pages, parse_ndef_records, IsoDepState, MfcBlock, NdefRecord, NfcBackend,
    NfcProtocol, NfcTag, RawNfcAFrame, SelectedNfcA,
};

pub const MAX_TYPE4_NDEF_BYTES: usize = 4096;
const FAST_READ_CHUNK_PAGES: usize = 32;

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

fn reselect_a<B: NfcBackend>(backend: &mut B, uid: &[u8]) -> bool {
    if passive_enabled() {
        backend.set_field(false);
        return false;
    }
    let casc = cascade_uid(uid);
    backend.select_nfc_a(true, Some(&casc), false).is_some()
}

fn read_type2_tag<B: NfcBackend>(backend: &mut B, sel: SelectedNfcA) -> NfcTag {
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
    let mut pages: Vec<[u8; 4]> = Vec::with_capacity(pages_total);
    let mut use_fast = get_ver.is_some();
    let mut page = 0usize;

    while page < pages_total {
        if passive_enabled() {
            backend.set_field(false);
            break;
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
    }

    if get_ver.is_none() && !pages.is_empty() && pages.len() < pages_total {
        pages_total = pages.len();
    }

    // Never PWD_AUTH (0x1B): a wrong password can lock the tag.
    let mut signature = None;
    let mut counter = None;
    if get_ver.is_some() && !passive_enabled() {
        match backend.type2_transceive(&[0x3C, 0x00]) {
            Ok(sig) if sig.len() == 32 => signature = Some(sig),
            _ => {
                let _ = reselect_a(backend, &sel.uid);
            }
        }
        if !passive_enabled() {
            if let Ok(cnt) = backend.type2_transceive(&[0x39, 0x02]) {
                if cnt.len() >= 3 {
                    counter = Some(u32::from_le_bytes([cnt[0], cnt[1], cnt[2], 0]));
                }
            }
        }
    }

    backend.halt_nfc_a();
    backend.set_field(false);

    let card_type = if get_ver.is_none() && pages_total == 16 {
        "MIFARE Ultralight".into()
    } else {
        classify_nfc_a(sel.atqa, sel.sak, get_ver.as_deref())
    };
    let ndef_raw = extract_ndef_from_pages(&pages);
    let ndef = parse_ndef_from_pages(&pages);
    let security = Some(summarize_type2_security(&pages, pages_total));

    NfcTag {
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
    }
}

pub fn mfc_geometry_for_sak(sak: u8) -> Option<(usize, usize)> {
    match sak {
        0x09 => Some((5, 20)),
        0x08 | 0x88 | 0x28 => Some((16, 64)),
        0x18 | 0x38 => Some((40, 256)),
        _ => None,
    }
}

pub fn mfc_sector_range(sector: usize) -> (usize, usize) {
    if sector < 32 {
        (sector * 4, 4)
    } else {
        (128 + (sector - 32) * 16, 16)
    }
}

fn mfc_auth_uid(uid: &[u8]) -> [u8; 4] {
    if uid.len() >= 4 {
        let s = uid.len() - 4;
        [uid[s], uid[s + 1], uid[s + 2], uid[s + 3]]
    } else {
        [0u8; 4]
    }
}

fn mfc_try_auth<B: NfcBackend>(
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

fn mfc_read_block<B: NfcBackend>(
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
    let (sectors_total, blocks_total) = mfc_geometry_for_sak(sel.sak).unwrap_or((16, 64));
    let mut blocks = vec![MfcBlock::UNKNOWN; blocks_total];
    let mut sectors_read = 0usize;
    let mut active_cipher: Option<MfcCipher> = None;
    let mut last_key_a: Option<[u8; 6]> = None;
    let mut last_key_b: Option<[u8; 6]> = None;
    let mut saw_mad_key = false;
    let mut auth_seq = 0u32;
    let mut card_lost = false;

    for sec in 0..sectors_total {
        if passive_enabled() || card_lost {
            backend.set_field(false);
            break;
        }
        let (first_blk, count) = mfc_sector_range(sec);
        let trailer_blk = (first_blk + count - 1) as u8;

        let mut cand_a = Vec::with_capacity(DEFAULT_MFC_KEYS.len() + 2);
        if sec > 0 && saw_mad_key && sec != 16 {
            push_unique_key(&mut cand_a, [0xD3, 0xF7, 0xD3, 0xF7, 0xD3, 0xF7]);
        }
        if let Some(k) = last_key_a {
            push_unique_key(&mut cand_a, k);
        }
        for k in DEFAULT_MFC_KEYS {
            push_unique_key(&mut cand_a, k);
        }

        let mut matched: Option<(u8, [u8; 6], MfcCipher)> = None;
        for &key in &cand_a {
            if passive_enabled() {
                break;
            }
            auth_seq = auth_seq.wrapping_add(1);
            if let Some(c) = mfc_try_auth(
                backend,
                &sel.uid,
                0x60,
                trailer_blk,
                key,
                &mut active_cipher,
                auth_seq,
            ) {
                if sec == 0 && key == [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5] {
                    saw_mad_key = true;
                }
                last_key_a = Some(key);
                matched = Some((0x60, key, c));
                break;
            }
            if !reselect_a(backend, &sel.uid) {
                card_lost = true;
                break;
            }
        }

        if matched.is_none() && !card_lost && !passive_enabled() {
            let mut cand_b = Vec::with_capacity(5);
            if let Some(k) = last_key_b {
                push_unique_key(&mut cand_b, k);
            }
            for k in [
                [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
                [0xB0, 0xB1, 0xB2, 0xB3, 0xB4, 0xB5],
                [0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
            ] {
                push_unique_key(&mut cand_b, k);
            }
            for &key in &cand_b {
                if passive_enabled() {
                    break;
                }
                auth_seq = auth_seq.wrapping_add(1);
                if let Some(c) = mfc_try_auth(
                    backend,
                    &sel.uid,
                    0x61,
                    trailer_blk,
                    key,
                    &mut active_cipher,
                    auth_seq,
                ) {
                    last_key_b = Some(key);
                    matched = Some((0x61, key, c));
                    break;
                }
                if !reselect_a(backend, &sel.uid) {
                    card_lost = true;
                    break;
                }
            }
        }

        let Some((cmd, key, mut cipher)) = matched else {
            continue;
        };

        let mut sec_ok = false;
        for off in 0..count {
            let blk_idx = first_blk + off;
            let Some(mut data) = mfc_read_block(backend, &mut cipher, blk_idx as u8) else {
                active_cipher = None;
                if !reselect_a(backend, &sel.uid) {
                    card_lost = true;
                }
                break;
            };
            sec_ok = true;
            if off + 1 == count {
                // Sector trailer: Key A reads back as 00..00 on hardware.
                let mask = if cmd == 0x60 {
                    data[..6].copy_from_slice(&key);
                    if data[10..16] == [0u8; 6] && key == [0xFF; 6] {
                        data[10..16].copy_from_slice(&[0xFF; 6]);
                        0xFFFF
                    } else if data[10..16] != [0u8; 6] {
                        0xFFFF
                    } else {
                        0x03FF
                    }
                } else {
                    data[10..16].copy_from_slice(&key);
                    0xFFC0
                };
                blocks[blk_idx] = MfcBlock {
                    data,
                    known_mask: mask,
                };
            } else {
                blocks[blk_idx] = MfcBlock::known(data);
            }
            if off + 1 == count {
                active_cipher = Some(cipher);
            }
        }
        if sec_ok {
            sectors_read += 1;
        }
    }

    backend.halt_nfc_a();
    backend.set_field(false);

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

    NfcTag {
        protocol: NfcProtocol::NfcA,
        card_type: classify_nfc_a(sel.atqa, sel.sak, None),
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
    }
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
    if passive_enabled() {
        backend.set_field(false);
        return None;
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
    selected?;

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
    cc_ok?;

    let cc_resp = backend
        .isodep_transceive(proto, iso, &[0x00, 0xB0, 0x00, 0x00, 0x0F])
        .ok()?;
    let cc = apdu_ok(&cc_resp).filter(|b| b.len() >= 15)?;
    let mle = usize::from(u16::from_be_bytes([cc[3], cc[4]])).clamp(16, 240);

    let (fid, max_ndef, write_acc, len_bytes) = match (cc[7], cc[8]) {
        (0x04, 0x06) => (
            [cc[9], cc[10]],
            usize::from(u16::from_be_bytes([cc[11], cc[12]])),
            cc[14],
            2usize,
        ),
        (0x06, 0x08) => {
            let ext_resp = backend
                .isodep_transceive(proto, iso, &[0x00, 0xB0, 0x00, 0x00, 0x11])
                .ok()?;
            let ext = apdu_ok(&ext_resp).filter(|b| b.len() >= 17)?;
            (
                [ext[9], ext[10]],
                u32::from_be_bytes([ext[11], ext[12], ext[13], ext[14]]) as usize,
                ext[16],
                4usize,
            )
        }
        _ => return None,
    };
    if fid == [0x00, 0x00] || fid == [0xFF, 0xFF] || max_ndef == 0 {
        return None;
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
    ndef_sel?;

    let hdr_resp = backend
        .isodep_transceive(proto, iso, &[0x00, 0xB0, 0x00, 0x00, len_bytes as u8])
        .ok()?;
    let hdr = apdu_ok(&hdr_resp).filter(|b| b.len() == len_bytes)?;
    let raw_nlen = if len_bytes == 2 {
        usize::from(u16::from_be_bytes([hdr[0], hdr[1]]))
    } else {
        u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize
    };
    let nlen = raw_nlen.min(max_ndef).min(MAX_TYPE4_NDEF_BYTES);
    let mut ndef_bytes = Vec::with_capacity(nlen);
    let mut offset = len_bytes;
    while ndef_bytes.len() < nlen {
        if passive_enabled() {
            backend.set_field(false);
            return None;
        }
        let ask = (nlen - ndef_bytes.len()).min(mle);
        let [off_hi, off_lo] = (offset as u16).to_be_bytes();
        let chunk_resp = backend
            .isodep_transceive(proto, iso, &[0x00, 0xB0, off_hi, off_lo, ask as u8])
            .ok()?;
        let chunk = apdu_ok(&chunk_resp).filter(|b| !b.is_empty())?;
        let take = chunk.len().min(nlen - ndef_bytes.len());
        ndef_bytes.extend_from_slice(&chunk[..take]);
        offset += take;
    }

    Some((ndef_bytes, write_acc != 0x00))
}

pub fn poll_nfc_a_on<B: NfcBackend>(backend: &mut B) -> Option<NfcTag> {
    if passive_enabled() {
        backend.set_field(false);
        return None;
    }
    let Some(sel) = backend.select_nfc_a(true, None, false) else {
        backend.set_field(false);
        return None;
    };

    if sel.sak == 0x00 {
        return Some(read_type2_tag(backend, sel));
    }

    if (sel.sak & 0x20) != 0 {
        if let Ok((ats, mut iso)) = backend.rats() {
            if let Some((ndef_raw, ro)) = read_type4_ndef_on(backend, NfcProtocol::NfcA, &mut iso) {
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
                    card_type: classify_nfc_a(sel.atqa, sel.sak, None),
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
            backend.isodep_deselect_cid(NfcProtocol::NfcA, iso.cid);
            if matches!(sel.sak, 0x28 | 0x38) && reselect_a(backend, &sel.uid) {
                let mut mfc_tag = triage_mifare_classic(backend, sel);
                mfc_tag.ats = Some(ats);
                return Some(mfc_tag);
            }
            backend.halt_nfc_a();
            backend.set_field(false);
            return Some(NfcTag {
                protocol: NfcProtocol::NfcA,
                card_type: classify_nfc_a(sel.atqa, sel.sak, None),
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
        return Some(triage_mifare_classic(backend, sel));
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
    if passive_enabled() {
        backend.set_field(false);
        return None;
    }
    let Some(mut sel_b) = backend.select_nfc_b(0x00) else {
        backend.set_field(false);
        return None;
    };
    let pupi = [sel_b.atqb[1], sel_b.atqb[2], sel_b.atqb[3], sel_b.atqb[4]];
    let app_data = [sel_b.atqb[5], sel_b.atqb[6], sel_b.atqb[7], sel_b.atqb[8]];
    let prot_info = [sel_b.atqb[9], sel_b.atqb[10], sel_b.atqb[11]];

    let (ndef_raw, security) =
        if let Some((raw, ro)) = read_type4_ndef_on(backend, NfcProtocol::NfcB, &mut sel_b.isodep) {
            (
                raw,
                Some(if ro {
                    "Type 4B Read-Only".into()
                } else {
                    "Type 4B R/W".into()
                }),
            )
        } else {
            (Vec::new(), Some("ISO-DEP 4B (no NDEF app)".into()))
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
}
