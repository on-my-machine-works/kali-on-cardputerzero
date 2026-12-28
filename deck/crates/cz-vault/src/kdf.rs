//! scrypt (RFC 7914). The wipe PIN file of a vault holds an scrypt hash, and `cryptsetup` cannot
//! make one.

pub use cz_os::sha256::sha256;
use cz_os::sha256::{scrub, Sha256};

const BLOCK: usize = 64;

/// PBKDF2-HMAC-SHA256 with one iteration, which is all that scrypt needs.
fn pbkdf2(password: &[u8], salt: &[u8], out: &mut [u8]) {
    let mut key = [0u8; BLOCK];
    let mut mac = [0u8; 32];
    if password.len() > BLOCK {
        let mut hash = Sha256::default();
        hash.update(password);
        hash.digest(&mut mac);
        key[..32].copy_from_slice(&mac);
    } else {
        key[..password.len()].copy_from_slice(password);
    }
    let mut keyed = [Sha256::default(), Sha256::default()];
    for (hash, pad) in keyed.iter_mut().zip([0x36, 0x5c]) {
        key.iter_mut().for_each(|b| *b ^= pad);
        hash.update(&key);
        key.iter_mut().for_each(|b| *b ^= pad);
    }
    scrub(&mut key);
    for (i, to) in (1u32..).zip(out.chunks_mut(32)) {
        let (mut inner, mut outer) = (keyed[0].clone(), keyed[1].clone());
        inner.update(salt);
        inner.update(&i.to_be_bytes());
        inner.digest(&mut mac);
        outer.update(&mac);
        outer.digest(&mut mac);
        to.copy_from_slice(&mac[..to.len()]);
    }
    scrub(&mut mac);
}

type Salsa = [u32; 16];

/// `t` is room to work in, which the caller scrubs.
fn salsa20_8(x: &mut Salsa, t: &mut Salsa) {
    *t = *x;
    let mut quarter = |a: usize, b: usize, c: usize, d: usize| {
        t[b] ^= t[a].wrapping_add(t[d]).rotate_left(7);
        t[c] ^= t[b].wrapping_add(t[a]).rotate_left(9);
        t[d] ^= t[c].wrapping_add(t[b]).rotate_left(13);
        t[a] ^= t[d].wrapping_add(t[c]).rotate_left(18);
    };
    for _ in 0..4 {
        quarter(0, 4, 8, 12);
        quarter(5, 9, 13, 1);
        quarter(10, 14, 2, 6);
        quarter(15, 3, 7, 11);
        quarter(0, 1, 2, 3);
        quarter(5, 6, 7, 4);
        quarter(10, 11, 8, 9);
        quarter(15, 12, 13, 14);
    }
    for (to, x) in x.iter_mut().zip(&*t) {
        *to = to.wrapping_add(*x);
    }
}

/// scryptBlockMix: `from` is 2r blocks, and `to` gets the even ones first.
fn block_mix(from: &[Salsa], to: &mut [Salsa]) {
    let half = from.len() / 2;
    let mut x = from[from.len() - 1];
    let mut t = [0; 16];
    for (i, block) in from.iter().enumerate() {
        for (x, b) in x.iter_mut().zip(block) {
            *x ^= b;
        }
        salsa20_8(&mut x, &mut t);
        to[i / 2 + if i % 2 == 0 { 0 } else { half }] = x;
    }
    scrub(&mut x);
    scrub(&mut t);
}

/// The parameters N, r and p.
pub type Cost = (usize, usize, usize);

/// The blocks of a lane. `None` for a cost that is not allowed, or that needs more than
/// `max_memory` bytes. No size of a cost that passes can overflow.
fn lane_blocks((n, r, p): Cost, max_memory: usize) -> Option<usize> {
    let blocks = r.checked_mul(2)?;
    // The table has N lanes, and two more are to work in.
    let lanes = n.checked_add(p)?.checked_add(2)?;
    let need = lanes.checked_mul(blocks)?.checked_mul(BLOCK)?;
    let valid = n > 1 && n.is_power_of_two() && r > 0 && p > 0;
    (valid && need <= max_memory).then_some(blocks)
}

/// Writes the key to `out`, which the caller scrubs. `None` for a cost that `lane_blocks`
/// refuses, or without the memory for it.
pub fn scrypt(
    password: &[u8],
    salt: &[u8],
    cost: Cost,
    max_memory: usize,
    out: &mut [u8; 32],
) -> Option<()> {
    let blocks = lane_blocks(cost, max_memory)?;
    let (n, _, p) = cost;
    // First, so that nothing secret is in memory when it fails.
    let mut table: Vec<Salsa> = Vec::new();
    table.try_reserve_exact(n * blocks).ok()?;
    let mut lanes = vec![0u8; p * blocks * BLOCK];
    pbkdf2(password, salt, &mut lanes);
    let mut x = vec![[0u32; 16]; blocks];
    let mut y = x.clone();
    for lane in lanes.chunks_exact_mut(blocks * BLOCK) {
        for (word, bytes) in x.as_flattened_mut().iter_mut().zip(lane.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*bytes);
        }
        table.clear();
        for _ in 0..n {
            table.extend_from_slice(&x);
            block_mix(&x, &mut y);
            std::mem::swap(&mut x, &mut y);
        }
        for _ in 0..n {
            let j = x[blocks - 1][0] as usize & (n - 1);
            let row = &table[j * blocks..(j + 1) * blocks];
            for (a, b) in x.as_flattened_mut().iter_mut().zip(row.as_flattened()) {
                *a ^= b;
            }
            block_mix(&x, &mut y);
            std::mem::swap(&mut x, &mut y);
        }
        for (bytes, word) in lane.as_chunks_mut::<4>().0.iter_mut().zip(x.as_flattened()) {
            *bytes = word.to_le_bytes();
        }
    }
    pbkdf2(password, &lanes, out);
    scrub(&mut lanes);
    scrub(table.as_flattened_mut());
    scrub(x.as_flattened_mut());
    scrub(y.as_flattened_mut());
    Some(())
}

/// Takes the same time wherever the first difference is.
pub fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let diff = a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y));
    std::hint::black_box(diff) == 0
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let (pairs, []) = text.as_bytes().as_chunks::<2>() else {
        return None;
    };
    let digit = |c: u8| (c as char).to_digit(16);
    pairs
        .iter()
        .map(|[a, b]| Some((digit(*a)? * 16 + digit(*b)?) as u8))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;

    /// The first 32 bytes of the vectors in RFC 7914, section 12.
    #[test]
    fn scrypt_of_the_rfc_vectors() {
        for (password, salt, cost, want) in [
            (
                "",
                "",
                (16, 1, 1),
                "77d6576238657b203b19ca42c18a0497f16b4844e3074ae8dfdffa3fede21442",
            ),
            (
                "password",
                "NaCl",
                (1024, 8, 16),
                "fdbabe1c9d3472007856e7190d01e9fe7c6ad7cbc8237830e77376634b373162",
            ),
            (
                "pleaseletmein",
                "SodiumChloride",
                (16384, 8, 1),
                "7023bdcb3afd7348461c06cd81fd38ebfda8fbba904f8e3ea9b543f6545da1f2",
            ),
        ] {
            let mut got = [0; 32];
            scrypt(
                password.as_bytes(),
                salt.as_bytes(),
                cost,
                64 * MIB,
                &mut got,
            )
            .unwrap();
            assert_eq!(hex(&got), want, "{password:?}");
        }
    }

    #[test]
    fn scrypt_refuses_a_cost_that_makes_no_sense() {
        const HUGE: usize = usize::MAX;
        const TOP: usize = 1 << (usize::BITS - 1);
        for (cost, max_memory) in [
            ((0, 8, 1), HUGE),
            ((1, 8, 1), HUGE),
            ((1000, 8, 1), HUGE),
            ((1024, 0, 1), HUGE),
            ((1024, 8, 0), HUGE),
            ((65536, 16, 1), 64 * MIB),
            ((1024, 8, 65536), 64 * MIB),
            // Sizes that are more than a `usize` holds, or 0 when they wrap around.
            ((TOP, 8, 1), HUGE),
            ((TOP, TOP, 1), HUGE),
            ((1024, TOP, 1), HUGE),
            ((1024, TOP / 64, 1), HUGE),
            ((1024, HUGE, 1), HUGE),
            ((1024, 8, HUGE), HUGE),
            ((1024, 8, HUGE - 1024), HUGE),
            ((HUGE, HUGE, HUGE), HUGE),
            // Allowed, but no computer has this much memory.
            ((TOP >> 11, 8, 1), HUGE),
        ] {
            let mut out = [7; 32];
            assert!(
                scrypt(b"x", b"salt", cost, max_memory, &mut out).is_none(),
                "{cost:?}"
            );
            assert_eq!(out, [7; 32], "{cost:?}");
        }
    }

    #[test]
    fn scrypt_takes_all_the_memory_it_may_and_no_more() {
        let need = (1024 + 1 + 2) * 8 * 2 * BLOCK;
        let cost = (1024, 8, 1);
        assert_eq!(lane_blocks(cost, need), Some(16));
        assert_eq!(lane_blocks(cost, need - 1), None);
    }

    #[test]
    fn a_long_password_is_hashed_first() {
        // From Python: hashlib.scrypt(b"x" * n, salt=b"salt", n=16, r=1, p=2, dklen=32)
        for (len, want) in [
            (
                64,
                "19aaaa1f69538710b433a0fbaf6ef3d82a7a661336a5b70eb18b3fb10bffaa40",
            ),
            (
                65,
                "4fc665d05da830c9e018304a5f18a35a2a5ec188cf932541267a23b976304d93",
            ),
        ] {
            let mut got = [0; 32];
            scrypt(&vec![b'x'; len], b"salt", (16, 1, 2), MIB, &mut got).unwrap();
            assert_eq!(hex(&got), want, "{len} bytes");
        }
    }

    #[test]
    fn hex_goes_both_ways() {
        assert_eq!(unhex("00ff1A").unwrap(), [0, 255, 26]);
        assert_eq!(hex(&[0, 255, 26]), "00ff1a");
        for bad in ["0", "zz", "+1", "0 "] {
            assert!(unhex(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn equal_hashes_are_the_same() {
        let a = sha256(b"a");
        let mut b = a;
        assert!(same(&a, &b));
        b[31] ^= 1;
        assert!(!same(&a, &b));
    }
}
