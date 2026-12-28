//! Writes frames for Wireshark (`LoRaTap` v0 in a classic pcap) and as `.jsonl`.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::decoder::{encode_hex, LoraPacket};

pub const PCAP_MAGIC_LE: u32 = 0xa1b2_c3d4;
pub const PCAP_VERSION_MAJOR: u16 = 2;
pub const PCAP_VERSION_MINOR: u16 = 4;
pub const PCAP_SNAPLEN: u32 = 65_535;
pub const DLT_LORATAP: u32 = 270; // not-a-panel-dimension
pub const LORATAP_V0_LEN: u16 = 15;

pub fn loratap_bw_code(bw_khz: f32) -> u8 {
    if bw_khz < 90.0 {
        0
    } else if bw_khz < 190.0 {
        1
    } else if bw_khz < 375.0 {
        2
    } else {
        4
    }
}

pub fn packet_freq_hz(pkt: &LoraPacket) -> u32 {
    if pkt.freq_hz != 0 {
        pkt.freq_hz
    } else {
        (pkt.freq_mhz * 1_000_000.0).round() as u32
    }
}

pub fn encode_loratap_v0(pkt: &LoraPacket) -> [u8; 15] {
    let mut hdr = [0u8; 15];
    hdr[0] = 0;
    hdr[1] = 0;
    hdr[2..4].copy_from_slice(&LORATAP_V0_LEN.to_be_bytes());
    hdr[4..8].copy_from_slice(&packet_freq_hz(pkt).to_be_bytes());
    hdr[8] = loratap_bw_code(pkt.bw_khz);
    hdr[9] = pkt.sf.clamp(5, 12);
    let rssi_raw = (i32::from(pkt.rssi_dbm) + 139).clamp(0, 254) as u8;
    hdr[10] = rssi_raw;
    hdr[11] = 0xFF;
    hdr[12] = rssi_raw;
    hdr[13] = (pkt.snr_db * 4.0).round().clamp(-128.0, 127.0) as i8 as u8;
    hdr[14] = pkt.sync_word;
    hdr
}

/// `frames` has the newest one first, and the file the oldest.
pub fn build_loratap_pcap(frames: &[LoraPacket], base_epoch_s: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + frames.len() * 64);
    out.extend_from_slice(&PCAP_MAGIC_LE.to_le_bytes());
    out.extend_from_slice(&PCAP_VERSION_MAJOR.to_le_bytes());
    out.extend_from_slice(&PCAP_VERSION_MINOR.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&PCAP_SNAPLEN.to_le_bytes());
    out.extend_from_slice(&DLT_LORATAP.to_le_bytes());

    for (idx, pkt) in frames.iter().rev().enumerate() {
        let lt = encode_loratap_v0(pkt);
        let orig_len = lt.len() + pkt.payload.len();
        let incl_len = orig_len.min(PCAP_SNAPLEN as usize);
        let payload_take = incl_len - lt.len();
        let ts_sec = base_epoch_s.saturating_add((idx / 10) as u32);
        let ts_usec = ((idx % 10) as u32) * 100_000;

        out.extend_from_slice(&ts_sec.to_le_bytes());
        out.extend_from_slice(&ts_usec.to_le_bytes());
        out.extend_from_slice(&(incl_len as u32).to_le_bytes());
        out.extend_from_slice(&(orig_len as u32).to_le_bytes());
        out.extend_from_slice(&lt);
        out.extend_from_slice(&pkt.payload[..payload_take]);
    }
    out
}

pub fn build_loramon_jsonl(frames: &[LoraPacket]) -> String {
    #[derive(Serialize)]
    struct JsonlRecord<'a> {
        ts: &'a str,
        freq_hz: u32,
        freq_mhz: f32,
        sf: u8,
        bw_khz: f32,
        sync_word: String,
        rssi_dbm: i16,
        snr_db: f32,
        crc_ok: bool,
        kind: &'static str,
        summary: &'a str,
        fields: BTreeMap<&'a str, &'a str>,
        payload_hex: String,
    }

    let mut out = String::with_capacity(frames.len() * 192);
    for pkt in frames.iter().rev() {
        let mut fields = BTreeMap::new();
        for (k, v) in &pkt.decoded.fields {
            fields.insert(k.as_str(), v.as_str());
        }
        let hex = if pkt.payload_hex.is_empty() {
            encode_hex(&pkt.payload)
        } else {
            pkt.payload_hex.clone()
        };
        let rec = JsonlRecord {
            ts: &pkt.ts,
            freq_hz: packet_freq_hz(pkt),
            freq_mhz: pkt.freq_mhz,
            sf: pkt.sf,
            bw_khz: pkt.bw_khz,
            sync_word: format!("0x{:02X}", pkt.sync_word),
            rssi_dbm: pkt.rssi_dbm,
            snr_db: (pkt.snr_db * 10.0).round() / 10.0,
            crc_ok: pkt.crc_ok,
            kind: pkt.decoded.kind.short_tag(),
            summary: &pkt.decoded.summary,
            fields,
            payload_hex: hex,
        };
        if let Ok(line) = serde_json::to_string(&rec) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::decode_payload;
    use std::io::Write;
    use std::path::Path;
    use std::process::{Command, Stdio};

    fn sample_lorawan_packet() -> LoraPacket {
        let payload = vec![
            0x80, 0xEF, 0xBE, 0xAD, 0xDE, 0x00, 0x2A, 0x00, 0x01, 0x48, 0x49, 0x11, 0x22, 0x33,
            0x44,
        ];
        let payload_hex = encode_hex(&payload);
        let decoded = decode_payload(&payload, 0x34);
        LoraPacket {
            ts: "14:22:10Z".into(),
            freq_hz: 903_900_000,
            freq_mhz: 903.9,
            sf: 7,
            bw_khz: 125.0,
            sync_word: 0x34,
            rssi_dbm: -72,
            snr_db: 7.5,
            crc_ok: true,
            payload,
            payload_hex,
            decoded,
        }
    }

    #[test]
    fn loratap_pcap_header_and_jsonl_match_wireshark_spec() {
        let pkt = sample_lorawan_packet();
        let pcap = build_loratap_pcap(std::slice::from_ref(&pkt), 1_735_390_000);

        // 24B global + 16B record + 15B LoRaTap + 15B payload = 70 bytes
        assert_eq!(pcap.len(), 70);
        assert_eq!(
            u32::from_le_bytes([pcap[0], pcap[1], pcap[2], pcap[3]]),
            PCAP_MAGIC_LE
        );
        assert_eq!(u16::from_le_bytes([pcap[4], pcap[5]]), 2);
        assert_eq!(u16::from_le_bytes([pcap[6], pcap[7]]), 4);
        assert_eq!(
            u32::from_le_bytes([pcap[20], pcap[21], pcap[22], pcap[23]]),
            DLT_LORATAP
        );

        let lt = &pcap[40..55];
        assert_eq!(lt[0], 0);
        assert_eq!(u16::from_be_bytes([lt[2], lt[3]]), 15);
        assert_eq!(
            u32::from_be_bytes([lt[4], lt[5], lt[6], lt[7]]),
            903_900_000
        );
        assert_eq!(lt[8], 1);
        assert_eq!(lt[9], 7);
        assert_eq!(i32::from(lt[10]) - 139, -72);
        assert_eq!(lt[13] as i8, 30); // in quarters of a dB
        assert_eq!(lt[14], 0x34);

        if Path::new("/usr/bin/tshark").is_file() {
            let mut child = Command::new("/usr/bin/tshark")
                .args(["-r", "-", "-V"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&pcap).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            let txt = String::from_utf8_lossy(&out.stdout);
            assert!(txt.contains("Frequency: 903900000Hz"), "{txt}");
            assert!(txt.contains("Bandwidth: 125 kHz"), "{txt}");
            assert!(txt.contains("Confirmed Data Up"), "{txt}");
            assert!(txt.contains("0xdeadbeef"), "{txt}");
        }

        let jsonl = build_loramon_jsonl(std::slice::from_ref(&pkt));
        let v: serde_json::Value = serde_json::from_str(jsonl.trim()).unwrap();
        assert_eq!(v["freq_hz"], 903_900_000);
        assert_eq!(v["sync_word"], "0x34");
        assert_eq!(v["kind"], "C-UP");
        assert_eq!(v["fields"]["DevAddr"], "DEADBEEF");
    }
}
