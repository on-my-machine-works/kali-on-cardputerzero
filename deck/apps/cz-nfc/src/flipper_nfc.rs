use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cz_cap::atomic_write_private;

use crate::an10833::{format_hex_spaced, parse_ndef_from_pages, NfcProtocol, NfcTag};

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

fn is_ntag_or_ultralight(card_type: &str) -> bool {
    let lower = card_type.to_ascii_lowercase();
    lower.contains("ntag") || lower.contains("ultralight")
}

pub fn format_flipper_nfc(tag: &NfcTag) -> String {
    let mut out = String::new();
    out.push_str("Filetype: Flipper NFC device\n");
    out.push_str("Version: 4\n");
    let ntag_ul = tag.protocol == NfcProtocol::NfcA && is_ntag_or_ultralight(&tag.card_type);
    if ntag_ul {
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
            if ntag_ul {
                out.push_str("Data format version: 2\n");
                out.push_str(&format!("NTAG/Ultralight type: {}\n", tag.card_type));
            }
            if !tag.pages.is_empty() {
                let total = tag.pages_total.max(tag.pages.len());
                out.push_str(&format!("Pages total: {total}\n"));
                out.push_str(&format!("Pages read: {}\n", tag.pages.len()));
                for (idx, p) in tag.pages.iter().enumerate() {
                    out.push_str(&format!("Page {idx}: {}\n", format_hex_spaced(p)));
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

pub fn parse_flipper_nfc(text: &str) -> Result<NfcTag, String> {
    let mut is_flipper = false;
    let mut card_type = String::new();
    let mut ntag_subtype = String::new();
    let mut uid = Vec::new();
    let mut atqa = None;
    let mut sak = None;
    let mut pupi = None;
    let mut app_data = None;
    let mut prot_info = None;
    let mut idm = None;
    let mut pmm = None;
    let mut dsfid = None;
    let mut pages_total = 0usize;
    let mut pages_indexed: Vec<(usize, [u8; 4])> = Vec::new();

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
            "pages total" => {
                pages_total = val.parse().unwrap_or(0);
            }
            _ if key_lower.starts_with("page ") => {
                if let Ok(idx) = key_lower[5..].trim().parse::<usize>() {
                    if let Ok(page) = <[u8; 4]>::try_from(parse_hex_bytes(val)) {
                        pages_indexed.push((idx, page));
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
    }
    pages_indexed.sort_by_key(|(i, _)| *i);
    let pages: Vec<[u8; 4]> = pages_indexed.into_iter().map(|(_, p)| p).collect();
    if pages_total < pages.len() {
        pages_total = pages.len();
    }

    let protocol = if idm.is_some() || card_type.to_ascii_lowercase().contains("felica") {
        NfcProtocol::NfcF
    } else if pupi.is_some() || card_type.to_ascii_lowercase().contains("nfc-b") {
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
    let ndef = parse_ndef_from_pages(&pages);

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
        ndef,
        source_file: None,
        ..Default::default()
    })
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
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "nfc"))
        .collect();
    paths.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    let mut out = Vec::new();
    for p in paths {
        if let Ok(text) = fs::read_to_string(&p) {
            if let Ok(mut tag) = parse_flipper_nfc(&text) {
                tag.source_file = p.file_name().map(|n| n.to_string_lossy().into_owned());
                out.push(tag);
            }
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

/// Build the 21-byte ST25R3916 Passive Target F memory block (`OP_PT_F_LOAD = 0xA8`, offsets 15..=35).
pub fn build_pt_f_memory(idm: &[u8; 8], pmm: &[u8; 8]) -> [u8; 21] {
    let mut pt = [0u8; 21];
    pt[0] = 0xFF;
    pt[1] = 0xFF;
    pt[2] = 0x01; // SENSF_RES command code
    pt[3..11].copy_from_slice(idm);
    pt[11..19].copy_from_slice(pmm);
    pt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_ntag_and_felica() {
        let ntag = NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "NTAG215".into(),
            uid: vec![0x04, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6],
            atqa: Some([0x44, 0x00]),
            sak: Some(0x00),
            pupi: None,
            app_data: None,
            prot_info: None,
            idm: None,
            pmm: None,
            dsfid: None,
            pages: vec![[0x04, 0xA1, 0xB2, 0x00], [0xC3, 0xD4, 0xE5, 0xF6]],
            pages_total: 135,
            ndef: Vec::new(),
            source_file: None,
            ..Default::default()
        };
        let txt = format_flipper_nfc(&ntag);
        assert!(txt.contains("Filetype: Flipper NFC device"));
        let parsed = parse_flipper_nfc(&txt).unwrap();
        assert_eq!(parsed.uid, ntag.uid);
        assert_eq!(parsed.atqa, Some([0x44, 0x00]));
        assert_eq!(parsed.pages_total, 135);

        let (id7, pt_a) = build_pt_a_memory(&ntag.uid, [0x44, 0x00], 0x00).unwrap();
        assert!(id7);
        assert_eq!(&pt_a[0..7], &ntag.uid[..]);
        assert_eq!(
            (pt_a[10], pt_a[11], pt_a[12], pt_a[13]),
            (0x44, 0x00, 0x04, 0x00)
        );

        let idm = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
        let pmm = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        let felica = NfcTag {
            protocol: NfcProtocol::NfcF,
            card_type: "FeliCa".into(),
            uid: idm.to_vec(),
            atqa: None,
            sak: None,
            pupi: None,
            app_data: None,
            prot_info: None,
            idm: Some(idm),
            pmm: Some(pmm),
            dsfid: None,
            pages: Vec::new(),
            pages_total: 0,
            ndef: Vec::new(),
            source_file: None,
            ..Default::default()
        };
        let f_parsed = parse_flipper_nfc(&format_flipper_nfc(&felica)).unwrap();
        assert_eq!(f_parsed.protocol, NfcProtocol::NfcF);
        assert_eq!(f_parsed.idm, Some(idm));
        assert_eq!(f_parsed.pmm, Some(pmm));
        let pt_f = build_pt_f_memory(&idm, &pmm);
        assert_eq!(pt_f[2], 0x01);
        assert_eq!(&pt_f[3..11], &idm);
        assert_eq!(&pt_f[11..19], &pmm);
    }

    #[test]
    fn parses_external_flipper_v4_edge_cases() {
        // 1. NTAG/Ultralight v4 with comments, lowercase hex, NTAG/Ultralight type, and `??` partial page
        let raw_ntag = "\
# Flipper Zero NTAG215 dump
filetype: Flipper NFC device
Version: 4
Device type: NTAG/Ultralight
UID: 04 ed ba 63 d3 2a 81
ATQA: 44 00
SAK: 00
Data format version: 2
NTAG/Ultralight type: NTAG215
Pages total: 135
Pages read: 2
Page 0: 04 ed ba 55
Page 1: ?? ?? e5 f6
";
        let tag = parse_flipper_nfc(raw_ntag).unwrap();
        assert_eq!(tag.card_type, "NTAG215");
        assert_eq!(tag.pages.len(), 2);
        assert_eq!(tag.pages[1], [0x00, 0x00, 0xE5, 0xF6]);
        let rt = format_flipper_nfc(&tag);
        assert!(rt.contains("Device type: NTAG/Ultralight"));
        assert!(rt.contains("NTAG/Ultralight type: NTAG215"));
        assert_eq!(parse_flipper_nfc(&rt).unwrap().card_type, "NTAG215");

        // 2. Upstream FeliCa Manufacture id / Manufacture parameter aliases
        let raw_felica = "\
Filetype: Flipper NFC device
Version: 4
Device type: FeliCa
Manufacture id: 01 2E 45 67 89 AB CD EF
Manufacture parameter: 00 11 22 33 44 55 66 77
";
        let f = parse_flipper_nfc(raw_felica).unwrap();
        assert_eq!(f.protocol, NfcProtocol::NfcF);
        assert_eq!(
            f.idm,
            Some([0x01, 0x2E, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF])
        );
        assert_eq!(
            f.pmm,
            Some([0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77])
        );
        assert!(f.emulatable());

        // 3. UID-only NFC-A external file (no ATQA/SAK)
        let raw_uid = "\
Filetype: Flipper NFC device
Version: 4
Device type: UID
UID: DE AD BE EF
";
        let u = parse_flipper_nfc(raw_uid).unwrap();
        assert_eq!(u.protocol, NfcProtocol::NfcA);
        assert_eq!(u.uid, vec![0xDE, 0xAD, 0xBE, 0xEF]);
        assert!(u.emulatable());
    }
}
