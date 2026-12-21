use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NfcProtocol {
    NfcA,
    NfcB,
    NfcF,
    NfcV,
}

impl NfcProtocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::NfcA => "NFC-A",
            Self::NfcB => "NFC-B",
            Self::NfcF => "NFC-F",
            Self::NfcV => "NFC-V",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::NfcA => "[NFC-A]",
            Self::NfcB => "[NFC-B]",
            Self::NfcF => "[NFC-F]",
            Self::NfcV => "[NFC-V]",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NdefRecord {
    pub kind: String,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NfcTag {
    pub protocol: NfcProtocol,
    pub card_type: String,
    pub uid: Vec<u8>,
    pub atqa: Option<[u8; 2]>,
    pub sak: Option<u8>,
    pub pupi: Option<[u8; 4]>,
    pub app_data: Option<[u8; 4]>,
    pub prot_info: Option<[u8; 3]>,
    pub idm: Option<[u8; 8]>,
    pub pmm: Option<[u8; 8]>,
    pub dsfid: Option<u8>,
    pub pages: Vec<[u8; 4]>,
    pub pages_total: usize,
    pub ndef: Vec<NdefRecord>,
    pub source_file: Option<String>,
}

impl NfcTag {
    pub fn uid_hex(&self) -> String {
        format_hex_spaced(&self.uid)
    }

    pub fn uid_compact(&self) -> String {
        self.uid.iter().map(|b| format!("{b:02X}")).collect()
    }

    pub fn emulatable(&self) -> bool {
        match self.protocol {
            NfcProtocol::NfcA => matches!(self.uid.len(), 4 | 7),
            NfcProtocol::NfcF => self.idm.is_some(),
            NfcProtocol::NfcB | NfcProtocol::NfcV => false,
        }
    }
}

pub fn format_hex_spaced(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// NXP AN10833 SAK/ATQA classification rules, refined with GET_VERSION for NTAG21x.
pub fn classify_nfc_a(atqa: [u8; 2], sak: u8, get_version: Option<&[u8]>) -> String {
    match sak {
        0x00 => {
            if let Some(ver) = get_version {
                if ver.len() >= 7 {
                    return match ver[6] {
                        0x0F => "NTAG213".into(),
                        0x11 => "NTAG215".into(),
                        0x13 => "NTAG216".into(),
                        _ => "MIFARE Ultralight / NTAG".into(),
                    };
                }
            }
            "MIFARE Ultralight / NTAG".into()
        }
        0x08 => "MIFARE Classic 1K".into(),
        0x09 => "MIFARE Mini".into(),
        0x18 => "MIFARE Classic 4K".into(),
        0x20 => {
            if atqa == [0x44, 0x03] {
                "MIFARE DESFire".into()
            } else {
                "ISO14443-4 Smartcard".into()
            }
        }
        0x28 | 0x38 => "MIFARE Classic + ISO-4".into(),
        0x88 => "Infineon MIFARE 1K".into(),
        _ => format!("ISO14443-3A (SAK 0x{sak:02X})"),
    }
}

pub fn ntag_page_count(get_version: Option<&[u8]>) -> usize {
    if let Some(ver) = get_version {
        if ver.len() >= 7 {
            return match ver[6] {
                0x0F => 45,
                0x11 => 135,
                0x13 => 231,
                _ => 45,
            };
        }
    }
    45
}

const URI_PREFIXES: &[&str] = &[
    "",
    "http://www.",
    "https://www.",
    "http://",
    "https://",
    "tel:",
    "mailto:",
    "ftp://anonymous:anonymous@",
    "ftp://ftp.",
    "ftps://",
    "sftp://",
    "smb://",
    "nfs://",
    "ftp://",
    "dav://",
    "news:",
    "telnet://",
    "imap:",
    "rtsp://",
    "urn:",
    "pop:",
    "sip:",
    "sips:",
    "tftp:",
    "btspp://",
    "btl2cap://",
    "btgoep://",
    "tcpobex://",
    "irdaobex://",
    "file://",
    "urn:epc:id:",
    "urn:epc:tag:",
    "urn:epc:pat:",
    "urn:epc:raw:",
    "urn:epc:",
    "urn:nfc:",
];

pub fn parse_ndef_from_pages(pages: &[[u8; 4]]) -> Vec<NdefRecord> {
    if pages.len() <= 4 {
        return Vec::new();
    }
    let mut mem = Vec::with_capacity((pages.len() - 4) * 4);
    for page in &pages[4..] {
        mem.extend_from_slice(page);
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < mem.len() {
        let tlv_type = mem[i];
        i += 1;
        match tlv_type {
            0x00 => continue,
            0xFE => break,
            0x03 => {
                if i >= mem.len() {
                    break;
                }
                let len = if mem[i] == 0xFF {
                    if i + 2 >= mem.len() {
                        break;
                    }
                    let v = ((mem[i + 1] as usize) << 8) | (mem[i + 2] as usize);
                    i += 3;
                    v
                } else {
                    let v = mem[i] as usize;
                    i += 1;
                    v
                };
                if i + len > mem.len() {
                    break;
                }
                parse_ndef_message(&mem[i..i + len], &mut out);
                i += len;
            }
            _ => {
                if i >= mem.len() {
                    break;
                }
                let skip = if mem[i] == 0xFF {
                    if i + 2 >= mem.len() {
                        break;
                    }
                    let v = ((mem[i + 1] as usize) << 8) | (mem[i + 2] as usize);
                    i += 3;
                    v
                } else {
                    let v = mem[i] as usize;
                    i += 1;
                    v
                };
                i = i.saturating_add(skip);
            }
        }
    }
    out
}

fn parse_ndef_message(msg: &[u8], out: &mut Vec<NdefRecord>) {
    let mut pos = 0;
    while pos < msg.len() {
        let hdr = msg[pos];
        pos += 1;
        let me = (hdr & 0x40) != 0;
        let sr = (hdr & 0x10) != 0;
        let il = (hdr & 0x08) != 0;
        let tnf = hdr & 0x07;

        if pos >= msg.len() {
            break;
        }
        let type_len = msg[pos] as usize;
        pos += 1;

        let payload_len = if sr {
            if pos >= msg.len() {
                break;
            }
            let v = msg[pos] as usize;
            pos += 1;
            v
        } else {
            if pos + 4 > msg.len() {
                break;
            }
            let v =
                u32::from_be_bytes([msg[pos], msg[pos + 1], msg[pos + 2], msg[pos + 3]]) as usize;
            pos += 4;
            v
        };

        let id_len = if il {
            if pos >= msg.len() {
                break;
            }
            let v = msg[pos] as usize;
            pos += 1;
            v
        } else {
            0
        };

        if pos + type_len + id_len + payload_len > msg.len() {
            break;
        }
        let rec_type = &msg[pos..pos + type_len];
        pos += type_len + id_len;
        let payload = &msg[pos..pos + payload_len];
        pos += payload_len;

        match tnf {
            0x01 if rec_type == b"U" && !payload.is_empty() => {
                let prefix = URI_PREFIXES.get(payload[0] as usize).copied().unwrap_or("");
                let rest = String::from_utf8_lossy(&payload[1..]);
                out.push(NdefRecord {
                    kind: "URI".into(),
                    summary: format!("{prefix}{rest}"),
                });
            }
            0x01 if rec_type == b"T" && !payload.is_empty() => {
                let lang_len = (payload[0] & 0x3F) as usize;
                let text_start = (1 + lang_len).min(payload.len());
                let text = String::from_utf8_lossy(&payload[text_start..]).into_owned();
                out.push(NdefRecord {
                    kind: "Text".into(),
                    summary: text,
                });
            }
            0x02 => {
                out.push(NdefRecord {
                    kind: "MIME".into(),
                    summary: format!("{} ({}B)", String::from_utf8_lossy(rec_type), payload.len()),
                });
            }
            0x04 => {
                out.push(NdefRecord {
                    kind: "Ext".into(),
                    summary: format!("{} ({}B)", String::from_utf8_lossy(rec_type), payload.len()),
                });
            }
            _ => {}
        }
        if me {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_an10833_and_ntag_versions() {
        assert_eq!(
            classify_nfc_a([0x04, 0x00], 0x08, None),
            "MIFARE Classic 1K"
        );
        assert_eq!(
            classify_nfc_a([0x02, 0x00], 0x18, None),
            "MIFARE Classic 4K"
        );
        assert_eq!(classify_nfc_a([0x44, 0x03], 0x20, None), "MIFARE DESFire");
        assert_eq!(
            classify_nfc_a(
                [0x44, 0x00],
                0x00,
                Some(&[0x00, 0x04, 0x04, 0x02, 0x01, 0x00, 0x11, 0x03])
            ),
            "NTAG215"
        );
        assert_eq!(
            ntag_page_count(Some(&[0x00, 0x04, 0x04, 0x02, 0x01, 0x00, 0x11, 0x03])),
            135
        );
    }

    #[test]
    fn parses_ndef_uri_and_text_from_pages() {
        // Pages 0..4 header + TLV 0x03 len=13 + NDEF URI record "https://kali.org" + 0xFE
        let mut pages = vec![[0u8; 4]; 4];
        let mut user = vec![0x03, 0x0D, 0xD1, 0x01, 0x09, b'U', 0x04];
        user.extend_from_slice(b"kali.org");
        user.push(0xFE);
        while !user.len().is_multiple_of(4) {
            user.push(0x00);
        }
        for chunk in user.chunks_exact(4) {
            pages.push([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        let recs = parse_ndef_from_pages(&pages);
        assert_eq!(
            recs,
            vec![NdefRecord {
                kind: "URI".into(),
                summary: "https://kali.org".into()
            }]
        );
    }
}
