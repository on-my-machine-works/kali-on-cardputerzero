//! Clean-room forward stream cipher and 16-bit tag nonce generator for known-key MIFARE Classic
//! block operations, derived directly from the published mathematical definitions in:
//! - Garcia et al., "Dismantling MIFARE Classic", ESORICS 2008
//! - Garcia et al., "Wirelessly Pickpocketing a Mifare Classic Card", IEEE S&P 2009

use crate::st25::odd_parity_bit;

const MASK_48: u64 = (1u64 << 48) - 1;

/// Linear feedback tap mask for L(x_0..x_47) with x_0 at bit 47 and x_47 at bit 0:
/// L = x_0 ^ x_5 ^ x_9 ^ x_10 ^ x_12 ^ x_14 ^ x_15 ^ x_17 ^ x_19
///   ^ x_24 ^ x_25 ^ x_27 ^ x_29 ^ x_35 ^ x_39 ^ x_41 ^ x_42 ^ x_43.
const LFSR_TAP_MASK: u64 = (1u64 << 47)
    | (1u64 << (47 - 5))
    | (1u64 << (47 - 9))
    | (1u64 << (47 - 10))
    | (1u64 << (47 - 12))
    | (1u64 << (47 - 14))
    | (1u64 << (47 - 15))
    | (1u64 << (47 - 17))
    | (1u64 << (47 - 19))
    | (1u64 << (47 - 24))
    | (1u64 << (47 - 25))
    | (1u64 << (47 - 27))
    | (1u64 << (47 - 29))
    | (1u64 << (47 - 35))
    | (1u64 << (47 - 39))
    | (1u64 << (47 - 41))
    | (1u64 << (47 - 42))
    | (1u64 << (47 - 43));

#[inline]
fn fa(y0: u8, y1: u8, y2: u8, y3: u8) -> u8 {
    ((y0 | y1) ^ (y0 & y3)) ^ (y2 & ((y0 ^ y1) | y3))
}

#[inline]
fn fb(y0: u8, y1: u8, y2: u8, y3: u8) -> u8 {
    ((y0 & y1) | y2) ^ ((y0 ^ y1) & (y2 | y3))
}

#[inline]
fn fc(y0: u8, y1: u8, y2: u8, y3: u8, y4: u8) -> u8 {
    (y0 | ((y1 | y4) & (y3 ^ y4))) ^ ((y0 ^ (y1 & y3)) & ((y2 ^ y3) | (y1 & y4)))
}

#[inline]
fn put_air_bit(buf: &mut [u8], pos: usize, bit: u8) {
    if (bit & 1) != 0 {
        buf[pos / 8] |= 1u8 << (pos % 8);
    }
}

#[inline]
fn get_air_bit(buf: &[u8], pos: usize) -> u8 {
    (buf.get(pos / 8).copied().unwrap_or(0) >> (pos % 8)) & 1
}

/// Checks whether `nt` satisfies the 16-bit tag PRNG recurrence
/// `n_k ^ n_{k+2} ^ n_{k+3} ^ n_{k+5} ^ n_{k+16} == 0` in LSB-first air bit order.
pub fn is_valid_tag_nonce(nt: [u8; 4]) -> bool {
    (0..16).all(|k| {
        let b0 = get_air_bit(&nt, k);
        let b2 = get_air_bit(&nt, k + 2);
        let b3 = get_air_bit(&nt, k + 3);
        let b5 = get_air_bit(&nt, k + 5);
        let b16 = get_air_bit(&nt, k + 16);
        (b0 ^ b2 ^ b3 ^ b5 ^ b16) == 0
    })
}

/// Advances a 32-bit tag nonce by `steps` ticks of `L_16(x_0..x_15) = x_0 ^ x_2 ^ x_3 ^ x_5`.
pub fn suc_n(nt: [u8; 4], steps: usize) -> [u8; 4] {
    let mut bits = [0u8; 32];
    for (i, slot) in bits.iter_mut().enumerate() {
        *slot = get_air_bit(&nt, i);
    }
    for _ in 0..steps {
        let next = bits[16] ^ bits[18] ^ bits[19] ^ bits[21];
        bits.copy_within(1..32, 0);
        bits[31] = next;
    }
    let mut out = [0u8; 4];
    for (i, &bit) in bits.iter().enumerate() {
        put_air_bit(&mut out, i, bit);
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MfcCipher {
    state: u64,
}

impl MfcCipher {
    /// Initializes the 48-bit shift register from a 6-byte sector key `[K0..K5]` in air bit order.
    pub fn new(key: [u8; 6]) -> Self {
        let mut state = 0u64;
        for &byte in &key {
            for bit in 0..8 {
                state = (state << 1) | u64::from((byte >> bit) & 1);
            }
        }
        Self {
            state: state & MASK_48,
        }
    }

    pub fn from_raw_state(state: u64) -> Self {
        Self {
            state: state & MASK_48,
        }
    }

    pub fn state(&self) -> u64 {
        self.state
    }

    #[inline]
    fn x(&self, idx: u32) -> u8 {
        ((self.state >> (47 - idx)) & 1) as u8
    }

    /// Evaluates the 20-to-1 nonlinear filter `f(x_0..x_47)` without advancing the register.
    #[inline]
    pub fn peek_bit(&self) -> u8 {
        let z0 = fa(self.x(9), self.x(11), self.x(13), self.x(15));
        let z1 = fb(self.x(17), self.x(19), self.x(21), self.x(23));
        let z2 = fb(self.x(25), self.x(27), self.x(29), self.x(31));
        let z3 = fa(self.x(33), self.x(35), self.x(37), self.x(39));
        let z4 = fb(self.x(41), self.x(43), self.x(45), self.x(47));
        fc(z0, z1, z2, z3, z4)
    }

    /// Outputs the current keystream bit and shifts the 48-bit LFSR with `input_bit`.
    #[inline]
    pub fn clock_with_input(&mut self, input_bit: u8) -> u8 {
        let ks = self.peek_bit();
        let fb_bit = ((self.state & LFSR_TAP_MASK).count_ones() as u8 & 1) ^ (input_bit & 1);
        self.state = ((self.state << 1) & MASK_48) | u64::from(fb_bit);
        ks
    }

    #[inline]
    pub fn next_bit(&mut self) -> u8 {
        self.clock_with_input(0)
    }

    /// Feeds `uid ^ nt` (32 bits LSB-first) during unauthenticated initial handshake setup.
    pub fn init_uid_nt(&mut self, uid: [u8; 4], nt: [u8; 4]) {
        for j in 0..4 {
            let mixed = uid[j] ^ nt[j];
            for bit in 0..8 {
                self.clock_with_input((mixed >> bit) & 1);
            }
        }
    }

    /// Encrypts `nt` into a 36-bit air frame while shifting `uid ^ nt` into `self` (card nested auth).
    pub fn encrypt_nested_nt(&mut self, uid: [u8; 4], nt: [u8; 4]) -> ([u8; 5], usize) {
        let mut air = [0u8; 5];
        let mut pos = 0usize;
        for j in 0..4 {
            for bit in 0..8 {
                let nt_b = (nt[j] >> bit) & 1;
                let uid_b = (uid[j] >> bit) & 1;
                let ks = self.clock_with_input(nt_b ^ uid_b);
                put_air_bit(&mut air, pos, nt_b ^ ks);
                pos += 1;
            }
            let enc_par = odd_parity_bit(nt[j]) ^ self.peek_bit();
            put_air_bit(&mut air, pos, enc_par);
            pos += 1;
        }
        (air, 36)
    }

    /// Decrypts a 36-bit `{nt}` frame during nested sector-to-sector authentication.
    pub fn decrypt_nested_nt(
        &mut self,
        uid: [u8; 4],
        air: &[u8],
        air_bits: usize,
    ) -> Option<[u8; 4]> {
        if air_bits != 36 || air.len() < 5 {
            return None;
        }
        let mut nt = [0u8; 4];
        for (j, slot) in nt.iter_mut().enumerate() {
            let mut byte = 0u8;
            for bit in 0..8 {
                let enc_b = get_air_bit(air, j * 9 + bit);
                let nt_b = enc_b ^ self.peek_bit();
                let uid_b = (uid[j] >> bit) & 1;
                self.clock_with_input(nt_b ^ uid_b);
                byte |= nt_b << bit;
            }
            let enc_par = get_air_bit(air, j * 9 + 8);
            if (enc_par ^ self.peek_bit()) != odd_parity_bit(byte) {
                return None;
            }
            *slot = byte;
        }
        Some(nt)
    }

    /// Builds the 72-bit encrypted `{nr} || {ar}` reader challenge and response frame.
    pub fn build_reader_auth(&mut self, nt: [u8; 4], nr: [u8; 4]) -> ([u8; 9], usize) {
        let mut air = [0u8; 9];
        let mut pos = 0usize;
        for &byte in &nr {
            for bit in 0..8 {
                let nr_b = (byte >> bit) & 1;
                let ks = self.clock_with_input(nr_b);
                put_air_bit(&mut air, pos, nr_b ^ ks);
                pos += 1;
            }
            put_air_bit(&mut air, pos, odd_parity_bit(byte) ^ self.peek_bit());
            pos += 1;
        }
        let ar = suc_n(nt, 64);
        for &byte in &ar {
            for bit in 0..8 {
                let ar_b = (byte >> bit) & 1;
                let ks = self.next_bit();
                put_air_bit(&mut air, pos, ar_b ^ ks);
                pos += 1;
            }
            put_air_bit(&mut air, pos, odd_parity_bit(byte) ^ self.peek_bit());
            pos += 1;
        }
        (air, 72)
    }

    /// Decrypts a 72-bit `{nr} || {ar}` frame on the card side, returning `(nr, ar)` if parity is valid.
    pub fn accept_reader_auth(
        &mut self,
        air: &[u8],
        air_bits: usize,
    ) -> Option<([u8; 4], [u8; 4])> {
        if air_bits != 72 || air.len() < 9 {
            return None;
        }
        let mut nr = [0u8; 4];
        for (j, slot) in nr.iter_mut().enumerate() {
            let mut byte = 0u8;
            for bit in 0..8 {
                let enc_b = get_air_bit(air, j * 9 + bit);
                let nr_b = enc_b ^ self.peek_bit();
                self.clock_with_input(nr_b);
                byte |= nr_b << bit;
            }
            let enc_par = get_air_bit(air, j * 9 + 8);
            if (enc_par ^ self.peek_bit()) != odd_parity_bit(byte) {
                return None;
            }
            *slot = byte;
        }
        let ar_vec = self.decrypt_bytes(air, 72, 4, 36)?;
        let ar: [u8; 4] = ar_vec.try_into().ok()?;
        Some((nr, ar))
    }

    /// Encrypts `plain` into a 9-bit-per-byte air stream with encrypted plaintext odd parity.
    pub fn encrypt_bytes(&mut self, plain: &[u8]) -> (Vec<u8>, usize) {
        let total_bits = plain.len() * 9;
        let mut air = vec![0u8; total_bits.div_ceil(8)];
        let mut pos = 0usize;
        for &byte in plain {
            for bit in 0..8 {
                let plain_b = (byte >> bit) & 1;
                let ks = self.next_bit();
                put_air_bit(&mut air, pos, plain_b ^ ks);
                pos += 1;
            }
            put_air_bit(&mut air, pos, odd_parity_bit(byte) ^ self.peek_bit());
            pos += 1;
        }
        (air, total_bits)
    }

    /// Decrypts `byte_len` bytes starting at `bit_offset` in `air`, verifying odd parity on each byte.
    pub fn decrypt_bytes(
        &mut self,
        air: &[u8],
        air_bits: usize,
        byte_len: usize,
        bit_offset: usize,
    ) -> Option<Vec<u8>> {
        if bit_offset + byte_len * 9 != air_bits || air.len() < air_bits.div_ceil(8) {
            return None;
        }
        let mut out = Vec::with_capacity(byte_len);
        for j in 0..byte_len {
            let base = bit_offset + j * 9;
            let mut byte = 0u8;
            for bit in 0..8 {
                let enc_b = get_air_bit(air, base + bit);
                byte |= (enc_b ^ self.next_bit()) << bit;
            }
            let enc_par = get_air_bit(air, base + 8);
            if (enc_par ^ self.peek_bit()) != odd_parity_bit(byte) {
                return None;
            }
            out.push(byte);
        }
        Some(out)
    }

    pub fn encrypt_nibble(&mut self, nibble: u8) -> ([u8; 1], usize) {
        let mut out = 0u8;
        for bit in 0..4 {
            let b = (nibble >> bit) & 1;
            out |= (b ^ self.next_bit()) << bit;
        }
        ([out], 4)
    }

    pub fn decrypt_nibble(&mut self, air: &[u8], air_bits: usize) -> Option<u8> {
        if air_bits != 4 || air.is_empty() {
            return None;
        }
        let mut out = 0u8;
        for bit in 0..4 {
            let enc_b = (air[0] >> bit) & 1;
            out |= (enc_b ^ self.next_bit()) << bit;
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esorics_2008_figure_2_tag_prng_vectors_match() {
        let nt1 = [0x42, 0x97, 0xC0, 0xA4];
        let nt2 = [0x9D, 0xC4, 0x0D, 0x63];
        assert!(is_valid_tag_nonce(nt1));
        assert!(is_valid_tag_nonce(nt2));

        let delta = [
            nt1[0] ^ nt2[0],
            nt1[1] ^ nt2[1],
            nt1[2] ^ nt2[2],
            nt1[3] ^ nt2[3],
        ];
        assert_eq!(delta, [0xDF, 0x53, 0xCD, 0xC7]);
        assert!(is_valid_tag_nonce(delta));
        assert_eq!(suc_n(delta, 64), [0x25, 0x7E, 0x99, 0xC5]);
        assert_eq!(suc_n(delta, 96), [0x60, 0xEA, 0xE7, 0xD2]);
    }

    #[test]
    fn esorics_2008_figure_6_and_7_hardware_vectors_match() {
        // Verify non-palindromic key loading against Garcia page 99 bit-order example
        // ([0x50, 0xD0, 0x30] -> 0x0A0B0C) and NDEF MAD key [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5].
        assert_eq!(
            MfcCipher::new([0x50, 0xD0, 0x30, 0x00, 0x00, 0x00]).state(),
            0x0A0B_0C00_0000
        );
        assert_eq!(
            MfcCipher::new([0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5]).state(),
            0x0585_45C5_25A5
        );
        assert_eq!(
            MfcCipher::new([0xD3, 0xF7, 0xD3, 0xF7, 0xD3, 0xF7]).state(),
            0xCBEF_CBEF_CBEF
        );

        // ESORICS 2008 Figure 7 hardware filter output table across all three state families.
        let xxs = [
            0x55u64, 0x54, 0x51, 0x50, 0x45, 0x44, 0x41, 0x40, 0x15, 0x14, 0x11, 0x10, 0x05, 0x04,
            0x01, 0x00,
        ];
        for (prefix, expected) in [
            (
                0xB05D_53BF_DB00u64,
                [0u8, 0, 0, 0, 1, 1, 0, 1, 1, 1, 0, 1, 0, 0, 1, 1],
            ),
            (
                0xFBB5_7BBC_7F00u64,
                [1u8, 1, 1, 1, 0, 0, 1, 0, 0, 0, 1, 0, 1, 1, 0, 0],
            ),
            (
                0xE2FD_86E2_9900u64,
                [1u8, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1],
            ),
        ] {
            for (&xx, &exp) in xxs.iter().zip(expected.iter()) {
                assert_eq!(MfcCipher::from_raw_state(prefix | xx).peek_bit(), exp);
            }
        }

        // ESORICS 2008 Figure 6 real OpenPCD encrypted reader responses decrypt to the exact
        // same reader challenge nR = 66 0F 88 E7 and suc^64 reader answer 42 87 40 B2.
        let decrypt_trace = |init_state: u64, enc: [u8; 8]| -> ([u8; 4], [u8; 4]) {
            let mut c = MfcCipher::from_raw_state(init_state);
            let mut nr = [0u8; 4];
            for (j, &eb) in enc[..4].iter().enumerate() {
                let mut plain = 0u8;
                for bit in 0..8 {
                    let nr_b = ((eb >> bit) & 1) ^ c.peek_bit();
                    c.clock_with_input(nr_b);
                    plain |= nr_b << bit;
                }
                nr[j] = plain;
            }
            let mut ar = [0u8; 4];
            for (j, &eb) in enc[4..].iter().enumerate() {
                let mut plain = 0u8;
                for bit in 0..8 {
                    plain |= (((eb >> bit) & 1) ^ c.next_bit()) << bit;
                }
                ar[j] = plain;
            }
            (nr, ar)
        };

        let (nr_l, ar_l) = decrypt_trace(
            0xB05D_53BF_DB10,
            [0xDF, 0x19, 0xD5, 0x7A, 0xE5, 0x81, 0xCE, 0xCB],
        );
        let (nr_r, ar_r) = decrypt_trace(
            0xB05D_53BF_DB11,
            [0x5E, 0xEF, 0x51, 0x1E, 0x5E, 0xFB, 0xA6, 0x21],
        );
        assert_eq!(nr_l, [0x66, 0x0F, 0x88, 0xE7]);
        assert_eq!(nr_r, [0x66, 0x0F, 0x88, 0xE7]);
        assert_eq!(ar_l, [0x42, 0x87, 0x40, 0xB2]);
        assert_eq!(ar_l, suc_n([0x13, 0xAB, 0xD0, 0xF3], 64));
        assert_eq!(ar_r, suc_n([0x13, 0xAB, 0xD0, 0x73], 64));
    }
}
