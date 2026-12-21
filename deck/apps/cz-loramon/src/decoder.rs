use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameKind {
    JoinRequest,
    JoinAccept,
    UnconfDataUp,
    UnconfDataDown,
    ConfDataUp,
    ConfDataDown,
    Proprietary,
    MeshCore,
    MeshRaw,
    RawLora,
}

impl FrameKind {
    pub fn short_tag(self) -> &'static str {
        match self {
            Self::JoinRequest => "JOIN-REQ",
            Self::JoinAccept => "JOIN-ACC",
            Self::UnconfDataUp => "U-UP",
            Self::UnconfDataDown => "U-DOWN",
            Self::ConfDataUp => "C-UP",
            Self::ConfDataDown => "C-DOWN",
            Self::Proprietary => "PROP",
            Self::MeshCore => "MCORE",
            Self::MeshRaw => "MESH",
            Self::RawLora => "RAW",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedFrame {
    pub kind: FrameKind,
    pub summary: String,
    pub fields: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoraPacket {
    pub ts: String,
    #[serde(default)]
    pub freq_hz: u32,
    pub freq_mhz: f32,
    pub sf: u8,
    pub bw_khz: f32,
    pub sync_word: u8,
    pub rssi_dbm: i16,
    pub snr_db: f32,
    pub crc_ok: bool,
    pub payload: Vec<u8>,
    #[serde(default)]
    pub payload_hex: String,
    pub decoded: DecodedFrame,
}

pub fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl LoraPacket {
    pub fn hex_preview(&self) -> String {
        self.payload
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn ascii_preview(&self) -> String {
        self.payload
            .iter()
            .map(|&b| {
                if (0x20..=0x7E).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect()
    }
}

fn hex_rev(bytes: &[u8]) -> String {
    bytes
        .iter()
        .rev()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join("")
}

fn hex_plain(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join("")
}

fn meshcore_payload_type(ptype: u8) -> Option<&'static str> {
    match ptype {
        0x00 => Some("Req"),
        0x01 => Some("Resp"),
        0x02 => Some("TxtMsg"),
        0x03 => Some("Ack"),
        0x04 => Some("Advert"),
        0x05 => Some("GrpTxt"),
        0x06 => Some("GrpData"),
        0x07 => Some("AnonReq"),
        0x08 => Some("Path"),
        0x09 => Some("Trace"),
        0x0B => Some("Control"),
        0x0F => Some("Custom"),
        _ => None,
    }
}

fn meshcore_route_type(route: u8) -> &'static str {
    match route & 0x03 {
        0 => "T-Flood",
        1 => "Flood",
        2 => "Direct",
        _ => "T-Direct",
    }
}

fn try_decode_meshcore(payload: &[u8]) -> Option<DecodedFrame> {
    if payload.len() < 4 || payload.iter().all(|b| (0x20..=0x7E).contains(b)) {
        return None;
    }
    let hdr = payload[0];
    let ver = (hdr >> 6) & 0x03;
    if ver != 0 {
        return None;
    }
    let route = hdr & 0x03;
    let ptype = (hdr >> 2) & 0x0F;
    let ptype_name = meshcore_payload_type(ptype)?;
    let path_idx = if route == 0 || route == 3 { 5 } else { 1 };
    if payload.len() <= path_idx + 1 {
        return None;
    }
    let path_len = payload[path_idx] as usize;
    if path_len > 64 || path_idx + 1 + path_len >= payload.len() {
        return None;
    }
    let route_name = meshcore_route_type(route);
    let body_len = payload.len() - (path_idx + 1 + path_len);
    Some(DecodedFrame {
        kind: FrameKind::MeshCore,
        summary: format!(
            "{}B {} · {} {}h",
            payload.len(),
            ptype_name,
            route_name,
            path_len
        ),
        fields: vec![
            (
                "Len".into(),
                format!("{} B ({} B body)", payload.len(), body_len),
            ),
            ("Hdr".into(), format!("0x{hdr:02X} (v{ver})")),
            ("Type".into(), ptype_name.into()),
            ("Route".into(), route_name.into()),
            ("Hops".into(), format!("{path_len}")),
        ],
    })
}

fn decode_meshtastic_raw(payload: &[u8]) -> DecodedFrame {
    let to = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let from = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let pkt_id = u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
    let flags = payload[12];
    let hop_limit = flags & 0x07;
    let hop_start = (flags >> 5) & 0x07;
    let chan = payload[13];
    DecodedFrame {
        kind: FrameKind::MeshRaw,
        summary: format!("{}B {from:08X}->{to:08X}", payload.len()),
        fields: vec![
            ("Len".into(), format!("{} B", payload.len())),
            ("From".into(), format!("!{from:08x}")),
            ("To".into(), format!("!{to:08x}")),
            ("ID".into(), format!("0x{pkt_id:08X}")),
            ("Hops".into(), format!("{hop_limit}/{hop_start}")),
            ("Chan".into(), format!("0x{chan:02X}")),
        ],
    }
}

pub fn decode_payload(payload: &[u8], sync_word: u8) -> DecodedFrame {
    if payload.is_empty() {
        return DecodedFrame {
            kind: FrameKind::RawLora,
            summary: "empty frame".into(),
            fields: vec![("Len".into(), "0".into())],
        };
    }

    let lorawan_sync = sync_word == 0x34;
    let mhdr = payload[0];
    let mtype = mhdr >> 5;
    let major = mhdr & 0x03;

    if lorawan_sync && major == 0 {
        match mtype {
            0 if payload.len() == 23 => {
                let join_eui = hex_rev(&payload[1..9]);
                let dev_eui = hex_rev(&payload[9..17]);
                let dev_nonce = u16::from_le_bytes([payload[17], payload[18]]);
                let mic = hex_plain(&payload[19..23]);
                return DecodedFrame {
                    kind: FrameKind::JoinRequest,
                    summary: format!("DevEUI ..{}", &dev_eui[dev_eui.len() - 8..]),
                    fields: vec![
                        ("JoinEUI".into(), join_eui),
                        ("DevEUI".into(), dev_eui),
                        ("Nonce".into(), format!("0x{dev_nonce:04X}")),
                        ("MIC".into(), mic),
                    ],
                };
            }
            1 if payload.len() >= 17 => {
                let mic = hex_plain(&payload[payload.len() - 4..]);
                return DecodedFrame {
                    kind: FrameKind::JoinAccept,
                    summary: format!("{}B encrypted", payload.len() - 5),
                    fields: vec![
                        ("Len".into(), format!("{} B", payload.len())),
                        ("MIC".into(), mic),
                    ],
                };
            }
            2..=5 if payload.len() >= 12 => {
                let dev_addr = hex_rev(&payload[1..5]);
                let fctrl = payload[5];
                let fopts_len = (fctrl & 0x0F) as usize;
                let fcnt = u16::from_le_bytes([payload[6], payload[7]]);
                let mic = hex_plain(&payload[payload.len() - 4..]);
                let hdr_end = 8 + fopts_len;
                let (fport_str, app_len) = if payload.len() > hdr_end + 4 {
                    (payload[hdr_end].to_string(), payload.len() - hdr_end - 5)
                } else {
                    ("-".into(), 0)
                };
                let kind = match mtype {
                    2 => FrameKind::UnconfDataUp,
                    3 => FrameKind::UnconfDataDown,
                    4 => FrameKind::ConfDataUp,
                    _ => FrameKind::ConfDataDown,
                };
                return DecodedFrame {
                    kind,
                    summary: format!("{dev_addr} #{fcnt} P:{fport_str}"),
                    fields: vec![
                        ("DevAddr".into(), dev_addr),
                        ("FCtrl".into(), format!("0x{fctrl:02X}")),
                        ("FCnt".into(), fcnt.to_string()),
                        ("FPort".into(), fport_str),
                        ("AppLen".into(), format!("{app_len} B")),
                        ("MIC".into(), mic),
                    ],
                };
            }
            7 => {
                return DecodedFrame {
                    kind: FrameKind::Proprietary,
                    summary: format!("{}B prop", payload.len() - 1),
                    fields: vec![("Len".into(), format!("{} B", payload.len()))],
                };
            }
            _ => {}
        }
    }

    if sync_word == 0x2B && payload.len() >= 16 {
        return decode_meshtastic_raw(payload);
    }

    if sync_word == 0x12 {
        if let Some(mc) = try_decode_meshcore(payload) {
            return mc;
        }
        if payload.len() >= 16 && !payload.iter().all(|b| (0x20..=0x7E).contains(b)) {
            let flags = payload[12];
            let hop_limit = flags & 0x07;
            let hop_start = (flags >> 5) & 0x07;
            if hop_start == 0 || hop_limit <= hop_start {
                return decode_meshtastic_raw(payload);
            }
        }
    }

    let ascii: String = payload
        .iter()
        .take(12)
        .map(|&b| {
            if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                '.'
            }
        })
        .collect();
    let hdr = payload[0];
    DecodedFrame {
        kind: FrameKind::RawLora,
        summary: format!("{}B hdr:0x{hdr:02X} {ascii}", payload.len()),
        fields: vec![
            ("Len".into(), format!("{} B", payload.len())),
            ("Hdr".into(), format!("0x{hdr:02X}")),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_lorawan_join_request_and_data_up() {
        let mut join = vec![0x00u8]; // Join-Request, Major=0
        join.extend_from_slice(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]); // JoinEUI LE
        join.extend_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]); // DevEUI LE
        join.extend_from_slice(&[0x34, 0x12]); // DevNonce LE
        join.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]); // MIC
        let d = decode_payload(&join, 0x34);
        assert_eq!(d.kind, FrameKind::JoinRequest);
        assert!(d.fields.iter().any(|(k, v)| k == "Nonce" && v == "0x1234"));
        assert!(d
            .fields
            .iter()
            .any(|(k, v)| k == "DevEUI" && v == "8877665544332211"));

        let data = vec![
            0x80, // Confirmed Data Up
            0xEF, 0xBE, 0xAD, 0xDE, // DevAddr LE
            0x00, // FCtrl
            0x05, 0x00, // FCnt
            0x01, // FPort
            0x41, 0x42, // App payload
            0x01, 0x02, 0x03, 0x04, // MIC
        ];
        let u = decode_payload(&data, 0x34);
        assert_eq!(u.kind, FrameKind::ConfDataUp);
        assert_eq!(u.summary, "DEADBEEF #5 P:1");

        let unconf = vec![
            0x40, 0x01, 0x02, 0x03, 0x04, 0x00, 0x09, 0x00, 0x02, 0xFE, 0x11, 0x22, 0x33, 0x44,
        ];
        assert_eq!(decode_payload(&unconf, 0x34).kind, FrameKind::UnconfDataUp);
    }

    #[test]
    fn classifies_mesh_meshcore_and_raw_frames() {
        let mut mesh = vec![
            0xFF, 0xFF, 0xFF, 0xFF, 0x44, 0x33, 0x22, 0x11, 0x01, 0x02, 0x03, 0x04,
        ];
        mesh.extend_from_slice(&[0x63, 0x08, 0x00, 0x00, 0xAA, 0xBB, 0xCC, 0xDD]);
        let dm = decode_payload(&mesh, 0x2B);
        assert_eq!(dm.kind, FrameKind::MeshRaw);
        assert!(dm.summary.starts_with("20B "), "{}", dm.summary);

        // MeshCore v1 Flood Advert: route=1 (Flood), ptype=4 (Advert) -> hdr = (4 << 2) | 1 = 0x11, path_len=2
        let mut mc = vec![0x11, 0x02, 0xA1, 0xB2];
        mc.extend_from_slice(&[0x55; 20]);
        let dmc = decode_payload(&mc, 0x12);
        assert_eq!(dmc.kind, FrameKind::MeshCore);
        assert!(
            dmc.summary.contains("24B Advert · Flood 2h"),
            "{}",
            dmc.summary
        );

        let raw = decode_payload(b"PING", 0x12);
        assert_eq!(raw.kind, FrameKind::RawLora);
        assert!(raw.summary.contains("4B hdr:0x50 PING"), "{}", raw.summary);
    }
}
