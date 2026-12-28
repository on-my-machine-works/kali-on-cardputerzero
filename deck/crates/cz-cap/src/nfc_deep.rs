//! Reads whole Type 2 tags (NTAG, Ultralight), and decodes Wi-Fi credentials (WSC) in NDEF.

use crate::passive_enabled;
use crate::pn532::cascade_uid;
use crate::st25::{
    classify_nfc_a, extract_ndef_from_pages, ntag_page_count, parse_ndef_from_pages, NdefRecord,
    NfcBackend, NfcProtocol, NfcTag, SelectedNfcA,
};

const FAST_READ_CHUNK_PAGES: usize = 32;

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

fn type2_cfg_layout(pages_total: usize) -> (Option<usize>, Option<usize>, Option<usize>) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pn532::MockNfcBackend;
    use crate::st25::{IsoDepState, Pn532Status, RawNfcAFrame};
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

}
