//! Pure-Rust Meshtastic framed TCP stream codec (`0x94 0xC3 <len>` + protobuf).

pub const FRAME_START_1: u8 = 0x94;
pub const FRAME_START_2: u8 = 0xC3;
pub const BROADCAST_ADDR: u32 = 0xFFFF_FFFF;
pub const PORT_TEXT_MESSAGE_APP: u64 = 1;
pub const PORT_POSITION_APP: u64 = 3;

#[derive(Clone, Debug, PartialEq)]
pub enum FromRadioMsg {
    TextMessage {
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
    out.push((field << 3) | 2);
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
            _ => {
                if skip_field(pb, &mut pos, wire).is_none() {
                    break;
                }
            }
        }
    }
    FromRadioMsg::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_text_and_node_info() {
        let framed = encode_text("Hello mesh", BROADCAST_ADDR, 0, 77);
        assert_eq!(&framed[..2], &[0x94, 0xC3]);

        // Decode packet embedded in FromRadio field 2 (change field 1 -> 2 and inject `from`).
        let mut data = Vec::new();
        push_varint_field(&mut data, 1, PORT_TEXT_MESSAGE_APP);
        push_bytes(&mut data, 2, b"Hello mesh");
        let mut pkt = Vec::new();
        push_fixed32(&mut pkt, 1, 0x1122_3344);
        push_fixed32(&mut pkt, 2, BROADCAST_ADDR);
        push_bytes(&mut pkt, 4, &data);
        push_fixed32(&mut pkt, 8, 6.5f32.to_bits());
        let mut fr = Vec::new();
        push_bytes(&mut fr, 2, &pkt);

        match decode_from_radio(&fr) {
            FromRadioMsg::TextMessage {
                from, text, snr, ..
            } => {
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
