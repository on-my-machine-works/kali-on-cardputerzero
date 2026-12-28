//! Decodes Wi-Fi credentials (WSC) in NDEF.

use crate::st25::NdefRecord;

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

#[cfg(test)]
mod tests {
    use super::*;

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

}
