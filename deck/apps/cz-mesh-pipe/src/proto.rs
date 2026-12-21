pub const FRAME_START_1: u8 = 0x94;
pub const FRAME_START_2: u8 = 0xC3;
pub const BROADCAST_ADDR: u32 = 0xFFFF_FFFF;
pub const PORT_TEXT_MESSAGE_APP: u64 = 1;
pub const MAX_ALERT_BYTES: usize = 180;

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

fn push_bytes_field(out: &mut Vec<u8>, field_num: u8, data: &[u8]) {
    out.push((field_num << 3) | 2);
    push_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn push_varint_field(out: &mut Vec<u8>, field_num: u8, val: u64) {
    out.push(field_num << 3);
    push_varint(out, val);
}

fn push_fixed32_field(out: &mut Vec<u8>, field_num: u8, val: u32) {
    out.push((field_num << 3) | 5);
    out.extend_from_slice(&val.to_le_bytes());
}

pub fn encode_text_to_radio(text: &str, channel: u8, packet_id: u32, hop_limit: u8) -> Vec<u8> {
    let mut payload = text.as_bytes();
    if payload.len() > MAX_ALERT_BYTES {
        let mut end = MAX_ALERT_BYTES;
        while !text.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        payload = &text.as_bytes()[..end];
    }

    let mut data_msg = Vec::with_capacity(payload.len() + 6);
    push_varint_field(&mut data_msg, 1, PORT_TEXT_MESSAGE_APP);
    push_bytes_field(&mut data_msg, 2, payload);

    let mut pkt = Vec::with_capacity(data_msg.len() + 24);
    push_fixed32_field(&mut pkt, 2, BROADCAST_ADDR);
    if channel != 0 {
        push_varint_field(&mut pkt, 3, channel as u64);
    }
    push_bytes_field(&mut pkt, 4, &data_msg);
    push_fixed32_field(&mut pkt, 6, packet_id);
    push_varint_field(&mut pkt, 9, hop_limit as u64);

    let mut to_radio = Vec::with_capacity(pkt.len() + 4);
    push_bytes_field(&mut to_radio, 1, &pkt);
    to_radio
}

pub fn frame_tcp_packet(protobuf: &[u8]) -> Vec<u8> {
    let len = protobuf.len().min(u16::MAX as usize);
    let mut framed = Vec::with_capacity(4 + len);
    framed.push(FRAME_START_1);
    framed.push(FRAME_START_2);
    framed.push((len >> 8) as u8);
    framed.push((len & 0xFF) as u8);
    framed.extend_from_slice(&protobuf[..len]);
    framed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_framed_meshtastic_text_to_radio() {
        let pb = encode_text_to_radio("HIT AA:BB", 0, 0x0102_0304, 3);
        let framed = frame_tcp_packet(&pb);
        assert_eq!(&framed[..2], &[0x94, 0xC3]);
        let payload_len = ((framed[2] as usize) << 8) | framed[3] as usize;
        assert_eq!(payload_len, pb.len());
        assert_eq!(pb[0], 0x0A); // ToRadio.packet (field 1, LEN)
        assert!(pb.windows(4).any(|w| w == [0xFF, 0xFF, 0xFF, 0xFF]));
        assert!(pb.windows(4).any(|w| w == [0x04, 0x03, 0x02, 0x01]));
        assert!(pb.windows(9).any(|w| w == b"HIT AA:BB"));
    }

    #[test]
    fn truncates_oversized_alerts_on_utf8_boundary() {
        let long = "a".repeat(250);
        let pb = encode_text_to_radio(&long, 1, 7, 3);
        assert!(pb.len() < 220);
        assert!(pb.windows(2).any(|w| w == [0x18, 0x01])); // channel = 1
    }
}
