//! Pure-Rust Meshtastic framed TCP stream codec (`0x94 0xC3 <len>` + protobuf).

pub const FRAME_START_1: u8 = 0x94;
pub const FRAME_START_2: u8 = 0xC3;
pub const BROADCAST_ADDR: u32 = 0xFFFF_FFFF;
pub const PORT_TEXT_MESSAGE_APP: u64 = 1;
pub const PORT_POSITION_APP: u64 = 3;
pub const PORT_ADMIN_APP: u64 = 6;
/// `want_config_id` that leaves out the node list.
pub const NONCE_ONLY_CONFIG: u32 = 69420;
/// `Config.LoRaConfig.region`.
const LORA_REGION: u64 = 7;

#[derive(Clone, Debug, PartialEq)]
pub enum FromRadioMsg {
    TextMessage {
        id: u32,
        /// When the node heard it, in seconds of the epoch. 0 when it has no clock.
        rx_time: u32,
        from: u32,
        to: u32,
        text: String,
        snr: f32,
        rssi: i32,
        hop_limit: u8,
        hop_start: u8,
    },
    Position {
        from: u32,
        lat: f64,
        lon: f64,
        snr: f32,
        rssi: i32,
    },
    NodeInfo {
        num: u32,
        long_name: String,
        short_name: String,
        snr: f32,
        last_heard: u32,
        hops_away: u8,
        lat: Option<f64>,
        lon: Option<f64>,
    },
    MyNodeNum(u32),
    /// The `Config.LoRaConfig` bytes as they came.
    LoraConfig(Vec<u8>),
    ConfigComplete(u32),
    Other,
}

fn push_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn push_bytes(out: &mut Vec<u8>, field: u8, data: &[u8]) {
    push_varint(out, u64::from(field) << 3 | 2);
    push_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn push_varint_field(out: &mut Vec<u8>, field: u8, val: u64) {
    out.push(field << 3);
    push_varint(out, val);
}

fn push_fixed32(out: &mut Vec<u8>, field: u8, val: u32) {
    out.push((field << 3) | 5);
    out.extend_from_slice(&val.to_le_bytes());
}

pub fn frame_tcp(pb: &[u8]) -> Vec<u8> {
    let len = pb.len().min(u16::MAX as usize);
    let mut out = Vec::with_capacity(4 + len);
    out.push(FRAME_START_1);
    out.push(FRAME_START_2);
    out.push((len >> 8) as u8);
    out.push((len & 0xFF) as u8);
    out.extend_from_slice(&pb[..len]);
    out
}

pub fn encode_want_config(nonce: u32) -> Vec<u8> {
    let mut pb = Vec::with_capacity(8);
    push_varint_field(&mut pb, 3, u64::from(nonce));
    frame_tcp(&pb)
}

/// The service answers it, and keeps the texts that wait for a client. After a request for the
/// config it sends them too, and each only once.
pub fn encode_heartbeat() -> Vec<u8> {
    let mut pb = Vec::with_capacity(2);
    push_bytes(&mut pb, 7, &[]);
    frame_tcp(&pb)
}

pub fn encode_text(text: &str, to: u32, channel: u8, id: u32) -> Vec<u8> {
    let mut data = Vec::with_capacity(text.len() + 6);
    push_varint_field(&mut data, 1, PORT_TEXT_MESSAGE_APP);
    push_bytes(&mut data, 2, text.as_bytes());
    let mut pkt = Vec::with_capacity(data.len() + 24);
    push_fixed32(&mut pkt, 2, to);
    if channel != 0 {
        push_varint_field(&mut pkt, 3, u64::from(channel));
    }
    push_bytes(&mut pkt, 4, &data);
    push_fixed32(&mut pkt, 6, id);
    push_varint_field(&mut pkt, 9, 3);
    let mut to_radio = Vec::with_capacity(pkt.len() + 4);
    push_bytes(&mut to_radio, 1, &pkt);
    frame_tcp(&to_radio)
}

/// `LoRaConfig.region`. The protocol leaves out a field that is zero, so a missing one is 0 (unset).
/// `None` when the bytes are damaged.
pub fn lora_region(lora: &[u8]) -> Option<u32> {
    let mut pos = 0;
    let mut region = 0;
    while pos < lora.len() {
        let tag = read_varint(lora, &mut pos)?;
        if tag == LORA_REGION << 3 {
            region = read_varint(lora, &mut pos)? as u32;
        } else {
            skip_field(lora, &mut pos, tag & 7)?;
        }
    }
    Some(region)
}

/// `lora` with another region. Every other field, also one that this code does not know, keeps
/// its bytes and its place.
pub fn with_lora_region(lora: &[u8], region: u32) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(lora.len() + 3);
    let mut pos = 0;
    let mut done = false;
    while pos < lora.len() {
        let start = pos;
        let tag = read_varint(lora, &mut pos)?;
        skip_field(lora, &mut pos, tag & 7)?;
        if tag != LORA_REGION << 3 {
            out.extend_from_slice(&lora[start..pos]);
        } else if !done {
            push_varint_field(&mut out, LORA_REGION as u8, u64::from(region));
            done = true;
        }
    }
    if !done {
        push_varint_field(&mut out, LORA_REGION as u8, u64::from(region));
    }
    Some(out)
}

/// `AdminMessage.set_config` for the node itself. It has no `from`, which is how the service
/// knows a local client, and it does not go on the air.
pub fn encode_set_lora_config(lora: &[u8], node: u32, id: u32) -> Vec<u8> {
    let mut config = Vec::with_capacity(lora.len() + 4);
    push_bytes(&mut config, 6, lora);
    let mut admin = Vec::with_capacity(config.len() + 4);
    push_bytes(&mut admin, 34, &config);
    let mut data = Vec::with_capacity(admin.len() + 6);
    push_varint_field(&mut data, 1, PORT_ADMIN_APP);
    push_bytes(&mut data, 2, &admin);
    let mut pkt = Vec::with_capacity(data.len() + 16);
    push_fixed32(&mut pkt, 2, node);
    push_bytes(&mut pkt, 4, &data);
    push_fixed32(&mut pkt, 6, id);
    let mut to_radio = Vec::with_capacity(pkt.len() + 4);
    push_bytes(&mut to_radio, 1, &pkt);
    frame_tcp(&to_radio)
}

/// The first `field` with a length, such as one message in another.
fn sub_message(buf: &[u8], field: u64) -> Option<&[u8]> {
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        if tag == field << 3 | 2 {
            let len = read_varint(buf, &mut pos)?;
            return take_slice(buf, &mut pos, len);
        }
        skip_field(buf, &mut pos, tag & 7)?;
    }
    None
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut res = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        res |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Some(res);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
    None
}

fn take_slice<'a>(buf: &'a [u8], pos: &mut usize, len_u64: u64) -> Option<&'a [u8]> {
    let len = usize::try_from(len_u64).ok()?;
    let end = pos.checked_add(len)?;
    let slice = buf.get(*pos..end)?;
    *pos = end;
    Some(slice)
}

fn take_fixed4(buf: &[u8], pos: &mut usize) -> Option<[u8; 4]> {
    let end = pos.checked_add(4)?;
    let raw: [u8; 4] = buf.get(*pos..end)?.try_into().ok()?;
    *pos = end;
    Some(raw)
}

fn skip_field(buf: &[u8], pos: &mut usize, wire: u64) -> Option<()> {
    match wire {
        0 => {
            read_varint(buf, pos)?;
        }
        1 => *pos = pos.checked_add(8)?,
        2 => {
            let l = usize::try_from(read_varint(buf, pos)?).ok()?;
            *pos = pos.checked_add(l)?;
        }
        5 => *pos = pos.checked_add(4)?,
        _ => return None,
    }
    (*pos <= buf.len()).then_some(())
}

fn parse_data(buf: &[u8]) -> (u64, &[u8]) {
    let mut pos = 0;
    let mut port = 0;
    let mut payload: &[u8] = &[];
    while pos < buf.len() {
        let Some(tag) = read_varint(buf, &mut pos) else {
            break;
        };
        let (field, wire) = (tag >> 3, tag & 7);
        match (field, wire) {
            (1, 0) => port = read_varint(buf, &mut pos).unwrap_or(0),
            (2, 2) => {
                let Some(l) = read_varint(buf, &mut pos) else {
                    break;
                };
                let Some(slice) = take_slice(buf, &mut pos, l) else {
                    break;
                };
                payload = slice;
            }
            _ => {
                if skip_field(buf, &mut pos, wire).is_none() {
                    break;
                }
            }
        }
    }
    (port, payload)
}

fn parse_position(buf: &[u8]) -> Option<(f64, f64)> {
    let mut pos = 0;
    let mut lat_i = None;
    let mut lon_i = None;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wire) = (tag >> 3, tag & 7);
        match (field, wire) {
            (1, 5) => lat_i = Some(i32::from_le_bytes(take_fixed4(buf, &mut pos)?)),
            (2, 5) => lon_i = Some(i32::from_le_bytes(take_fixed4(buf, &mut pos)?)),
            _ => skip_field(buf, &mut pos, wire)?,
        }
    }
    Some((lat_i? as f64 * 1e-7, lon_i? as f64 * 1e-7))
}

fn parse_user(buf: &[u8]) -> (String, String) {
    let mut pos = 0;
    let mut long_name = String::new();
    let mut short_name = String::new();
    while pos < buf.len() {
        let Some(tag) = read_varint(buf, &mut pos) else {
            break;
        };
        let (field, wire) = (tag >> 3, tag & 7);
        match (field, wire) {
            (2, 2) => {
                let Some(l) = read_varint(buf, &mut pos) else {
                    break;
                };
                let Some(slice) = take_slice(buf, &mut pos, l) else {
                    break;
                };
                long_name = String::from_utf8_lossy(slice).into_owned();
            }
            (3, 2) => {
                let Some(l) = read_varint(buf, &mut pos) else {
                    break;
                };
                let Some(slice) = take_slice(buf, &mut pos, l) else {
                    break;
                };
                short_name = String::from_utf8_lossy(slice).into_owned();
            }
            _ => {
                if skip_field(buf, &mut pos, wire).is_none() {
                    break;
                }
            }
        }
    }
    (long_name, short_name)
}

fn parse_node_info(buf: &[u8]) -> Option<FromRadioMsg> {
    let mut pos = 0;
    let mut num = 0u32;
    let mut long_name = String::new();
    let mut short_name = String::new();
    let mut snr = 0.0f32;
    let mut last_heard = 0u32;
    let mut hops_away = 0u8;
    let mut lat_lon = None;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wire) = (tag >> 3, tag & 7);
        match (field, wire) {
            (1, 0) => num = read_varint(buf, &mut pos)? as u32,
            (2, 2) => {
                let l = read_varint(buf, &mut pos)?;
                let slice = take_slice(buf, &mut pos, l)?;
                (long_name, short_name) = parse_user(slice);
            }
            (3, 2) => {
                let l = read_varint(buf, &mut pos)?;
                let slice = take_slice(buf, &mut pos, l)?;
                lat_lon = parse_position(slice);
            }
            (4, 5) => snr = f32::from_le_bytes(take_fixed4(buf, &mut pos)?),
            (5, 5) => last_heard = u32::from_le_bytes(take_fixed4(buf, &mut pos)?),
            (9, 0) => hops_away = read_varint(buf, &mut pos)? as u8,
            _ => skip_field(buf, &mut pos, wire)?,
        }
    }
    if num == 0 {
        return None;
    }
    Some(FromRadioMsg::NodeInfo {
        num,
        long_name,
        short_name,
        snr,
        last_heard,
        hops_away,
        lat: lat_lon.map(|v| v.0),
        lon: lat_lon.map(|v| v.1),
    })
}

fn parse_packet(buf: &[u8]) -> Option<FromRadioMsg> {
    let mut pos = 0;
    let mut id = 0u32;
    let mut rx_time = 0u32;
    let mut from = 0u32;
    let mut to = BROADCAST_ADDR;
    let mut decoded: Option<(u64, &[u8])> = None;
    let mut snr = 0.0f32;
    let mut rssi = 0i32;
    let mut hop_limit = 0u8;
    let mut hop_start = 0u8;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wire) = (tag >> 3, tag & 7);
        match (field, wire) {
            (1, 5) => from = u32::from_le_bytes(take_fixed4(buf, &mut pos)?),
            (2, 5) => to = u32::from_le_bytes(take_fixed4(buf, &mut pos)?),
            (4, 2) => {
                let l = read_varint(buf, &mut pos)?;
                let slice = take_slice(buf, &mut pos, l)?;
                decoded = Some(parse_data(slice));
            }
            (6, 5) => id = u32::from_le_bytes(take_fixed4(buf, &mut pos)?),
            (7, 5) => rx_time = u32::from_le_bytes(take_fixed4(buf, &mut pos)?),
            (8, 5) => snr = f32::from_le_bytes(take_fixed4(buf, &mut pos)?),
            (9, 0) => hop_limit = read_varint(buf, &mut pos)? as u8,
            (12, 0) => rssi = read_varint(buf, &mut pos)? as i32,
            (15, 0) => hop_start = read_varint(buf, &mut pos)? as u8,
            _ => skip_field(buf, &mut pos, wire)?,
        }
    }
    let (port, payload) = decoded?;
    if port == PORT_TEXT_MESSAGE_APP {
        return Some(FromRadioMsg::TextMessage {
            id,
            rx_time,
            from,
            to,
            text: String::from_utf8_lossy(payload).into_owned(),
            snr,
            rssi,
            hop_limit,
            hop_start,
        });
    }
    if port == PORT_POSITION_APP {
        let (lat, lon) = parse_position(payload)?;
        return Some(FromRadioMsg::Position {
            from,
            lat,
            lon,
            snr,
            rssi,
        });
    }
    Some(FromRadioMsg::Other)
}

pub fn decode_from_radio(pb: &[u8]) -> FromRadioMsg {
    let mut pos = 0;
    while pos < pb.len() {
        let Some(tag) = read_varint(pb, &mut pos) else {
            break;
        };
        let (field, wire) = (tag >> 3, tag & 7);
        match (field, wire) {
            (2, 2) => {
                let Some(l) = read_varint(pb, &mut pos) else {
                    break;
                };
                let Some(slice) = take_slice(pb, &mut pos, l) else {
                    break;
                };
                if let Some(msg) = parse_packet(slice) {
                    return msg;
                }
            }
            (3, 2) => {
                let Some(l) = read_varint(pb, &mut pos) else {
                    break;
                };
                let Some(slice) = take_slice(pb, &mut pos, l) else {
                    break;
                };
                let mut ipos = 0;
                while ipos < slice.len() {
                    let Some(it) = read_varint(slice, &mut ipos) else {
                        break;
                    };
                    if (it >> 3) == 1 && (it & 7) == 0 {
                        let num = read_varint(slice, &mut ipos).unwrap_or(0) as u32;
                        return FromRadioMsg::MyNodeNum(num);
                    }
                    if skip_field(slice, &mut ipos, it & 7).is_none() {
                        break;
                    }
                }
            }
            (4, 2) => {
                let Some(l) = read_varint(pb, &mut pos) else {
                    break;
                };
                let Some(slice) = take_slice(pb, &mut pos, l) else {
                    break;
                };
                if let Some(msg) = parse_node_info(slice) {
                    return msg;
                }
            }
            (5, 2) => {
                let Some(l) = read_varint(pb, &mut pos) else {
                    break;
                };
                let Some(slice) = take_slice(pb, &mut pos, l) else {
                    break;
                };
                if let Some(lora) = sub_message(slice, 6) {
                    return FromRadioMsg::LoraConfig(lora.to_vec());
                }
            }
            (7, 0) => {
                let Some(id) = read_varint(pb, &mut pos) else {
                    break;
                };
                return FromRadioMsg::ConfigComplete(id as u32);
            }
            _ => {
                if skip_field(pb, &mut pos, wire).is_none() {
                    break;
                }
            }
        }
    }
    FromRadioMsg::Other
}

/// What the service and the node send, for the tests of the programs that talk to them.
#[cfg(any(test, feature = "mesh-samples"))]
pub mod sample {
    use super::*;

    /// A `LoRaConfig` in the order and with the values that a real node sends, plus field 200,
    /// which no version has.
    pub fn sample_lora(region: Option<u32>) -> Vec<u8> {
        let mut lora = Vec::new();
        push_varint_field(&mut lora, 1, 1); // use_preset
        if let Some(r) = region {
            push_varint_field(&mut lora, 7, u64::from(r));
        }
        push_varint_field(&mut lora, 8, 3); // hop_limit
        push_varint_field(&mut lora, 9, 1); // tx_enabled
        push_varint_field(&mut lora, 10, 22); // tx_power
        push_fixed32(&mut lora, 14, 906.875f32.to_bits()); // override_frequency
        push_bytes(&mut lora, 200, b"later");
        lora
    }

    pub fn from_radio_config(lora: &[u8]) -> Vec<u8> {
        let mut config = Vec::new();
        push_bytes(&mut config, 6, lora);
        let mut fr = Vec::new();
        push_varint_field(&mut fr, 1, 9); // id
        push_bytes(&mut fr, 5, &config);
        frame_tcp(&fr)
    }

    pub fn from_radio_my_node(node: u32) -> Vec<u8> {
        let mut info = Vec::new();
        push_varint_field(&mut info, 1, u64::from(node));
        let mut fr = Vec::new();
        push_bytes(&mut fr, 3, &info);
        frame_tcp(&fr)
    }

    pub fn from_radio_complete(nonce: u32) -> Vec<u8> {
        let mut fr = Vec::new();
        push_varint_field(&mut fr, 7, u64::from(nonce));
        frame_tcp(&fr)
    }

    pub fn from_radio_text(from: u32, id: u32, rx_time: u32, text: &str) -> Vec<u8> {
        let mut data = Vec::new();
        push_varint_field(&mut data, 1, PORT_TEXT_MESSAGE_APP);
        push_bytes(&mut data, 2, text.as_bytes());
        let mut pkt = Vec::new();
        push_fixed32(&mut pkt, 1, from);
        push_fixed32(&mut pkt, 2, BROADCAST_ADDR);
        push_bytes(&mut pkt, 4, &data);
        push_fixed32(&mut pkt, 6, id);
        push_fixed32(&mut pkt, 7, rx_time);
        push_fixed32(&mut pkt, 8, 6.5f32.to_bits());
        push_varint_field(&mut pkt, 9, 2);
        push_varint_field(&mut pkt, 15, 3);
        let mut fr = Vec::new();
        push_bytes(&mut fr, 2, &pkt);
        frame_tcp(&fr)
    }

    /// The id and text of a framed `ToRadio` text packet.
    pub fn text_in_packet(frame: &[u8]) -> Option<(u32, String)> {
        match parse_packet(sub_message(frame.get(4..)?, 1)?)? {
            FromRadioMsg::TextMessage { id, text, .. } => Some((id, text)),
            _ => None,
        }
    }

    /// The `LoRaConfig` in a framed `ToRadio` admin packet for `node`, or `None` for any other.
    pub fn lora_in_admin(frame: &[u8], node: u32) -> Option<Vec<u8>> {
        let packet = sub_message(frame.get(4..)?, 1)?;
        assert_eq!(packet[..5], [&[0x15], &node.to_le_bytes()[..]].concat());
        let data = sub_message(packet, 4)?;
        let (port, admin) = parse_data(data);
        assert_eq!(port, PORT_ADMIN_APP);
        Some(sub_message(sub_message(admin, 34)?, 6)?.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::sample::*;
    use super::*;

    #[test]
    fn a_new_region_leaves_every_other_byte_alone() {
        // In its place, with a field that no version has.
        let old = sample_lora(Some(1));
        assert_eq!(lora_region(&old), Some(1));
        assert_eq!(with_lora_region(&old, 3), Some(sample_lora(Some(3))));

        // A node without a region does not send the field.
        let unset = sample_lora(None);
        assert_eq!(lora_region(&unset), Some(0));
        let new = with_lora_region(&unset, 10).unwrap();
        assert_eq!(new, [&unset[..], &[0x38, 10]].concat());
        assert_eq!(lora_region(&new), Some(10));

        // The last one of two counts, so both must go.
        let twice = [&old[..], &[0x38, 2]].concat();
        assert_eq!(lora_region(&twice), Some(2));
        assert_eq!(with_lora_region(&twice, 3), Some(sample_lora(Some(3))));

        // Damaged bytes are not sent back.
        assert_eq!(with_lora_region(&old[..old.len() - 2], 3), None);
        assert_eq!(lora_region(&[0x38]), None);
    }

    #[test]
    fn the_admin_packet_has_the_bytes_that_the_service_reads() {
        let frame = encode_set_lora_config(&[0x38, 0x03], 0x1122_3344, 7);
        assert_eq!(
            frame,
            [
                0x94, 0xC3, 0, 25, // frame
                0x0A, 23, // ToRadio.packet
                0x15, 0x44, 0x33, 0x22, 0x11, // to
                0x22, 11, // decoded
                0x08, 6, // portnum ADMIN_APP
                0x12, 7, // payload
                0x92, 0x02, 4, // AdminMessage.set_config (34)
                0x32, 2, // Config.lora
                0x38, 0x03, // region
                0x35, 7, 0, 0, 0, // id
            ]
        );
        assert_eq!(lora_in_admin(&frame, 0x1122_3344), Some(vec![0x38, 0x03]));
    }

    #[test]
    fn decodes_the_config_and_its_end() {
        let lora = sample_lora(Some(3));
        assert_eq!(
            decode_from_radio(&from_radio_config(&lora)[4..]),
            FromRadioMsg::LoraConfig(lora)
        );
        assert_eq!(
            decode_from_radio(&from_radio_complete(NONCE_ONLY_CONFIG)[4..]),
            FromRadioMsg::ConfigComplete(NONCE_ONLY_CONFIG)
        );
        // Config.device
        assert_eq!(
            decode_from_radio(&[0x2A, 0x02, 0x0A, 0x00]),
            FromRadioMsg::Other
        );
    }

    #[test]
    fn round_trips_text_and_node_info() {
        let framed = encode_text("Hello mesh", BROADCAST_ADDR, 0, 77);
        assert_eq!(&framed[..2], &[0x94, 0xC3]);

        assert_eq!(text_in_packet(&framed), Some((77, "Hello mesh".into())));

        let framed = from_radio_text(0x1122_3344, 77, 1_798_000_000, "Hello mesh");
        match decode_from_radio(&framed[4..]) {
            FromRadioMsg::TextMessage {
                id,
                rx_time,
                from,
                text,
                snr,
                ..
            } => {
                assert_eq!((id, rx_time), (77, 1_798_000_000));
                assert_eq!(from, 0x1122_3344);
                assert_eq!(text, "Hello mesh");
                assert!((snr - 6.5).abs() < 0.01);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn crafted_huge_varint_lengths_never_panic() {
        // Field 2 (packet) with varint length u64::MAX
        let bad_pkt = [
            0x12, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01,
        ];
        assert_eq!(decode_from_radio(&bad_pkt), FromRadioMsg::Other);
        // Field 4 (node_info) with length usize::MAX
        let bad_node = [
            0x22, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01,
        ];
        assert_eq!(decode_from_radio(&bad_node), FromRadioMsg::Other);
        // Inner Data field 2 with huge length
        let inner = [
            0x12, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01,
        ];
        assert_eq!(parse_data(&inner), (0, &[][..]));
    }
}
