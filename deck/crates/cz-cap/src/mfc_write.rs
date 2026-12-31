use std::fmt;

use crate::mfc::MfcCipher;
use crate::mfc_codec::{
    build_mfc_mad_v1, build_mfc_mad_v2, decode_mfc_access_bits, decode_mfc_mad,
    mfc_block_to_sector, mfc_is_trailer_block, mfc_max_ndef_tlv_bytes, mfc_sector_range,
    mfc_sector_trailer_block, validate_safe_sector_trailer, wrap_ndef_tlv, DecodedAccessBits,
    MfcSize, SafeTrailerError, FACTORY_KEY, MAD_ACCESS_BYTES, MAD_AID_NDEF, MAD_KEY_A,
    MAD_V1_GPB, MAD_V2_GPB, NDEF_KEY_A, NDEF_RW_ACCESS_BYTES, NDEF_RW_GPB,
};
use crate::nfc_deep::{mfc_read_block, mfc_try_auth, reselect_a, DEFAULT_MFC_KEYS};
use crate::passive_enabled;
use crate::st25::{crc_a, NfcBackend, RawNfcAFrame};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MfcWriteProgress {
    pub card_type: String,
    pub sector: usize,
    pub block: usize,
    pub done_blocks: usize,
    pub total_blocks: usize,
    pub phase: &'static str,
}

impl MfcWriteProgress {
    pub fn summary(&self) -> String {
        format!(
            "{} S{:02} B{:03} ({}/{})",
            self.phase, self.sector, self.block, self.done_blocks, self.total_blocks
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MfcWriteReport {
    pub size: MfcSize,
    pub uid: Vec<u8>,
    pub sectors_touched: usize,
    pub blocks_written: usize,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MfcWriteError {
    PassiveBlocked,
    Aborted,
    NoTagInField,
    NotMifareClassic(String),
    UidMismatch {
        expected: Vec<u8>,
        found: Vec<u8>,
    },
    Block0Forbidden,
    BlockOutOfRange {
        block: usize,
        total: usize,
    },
    TrailerWriteForbidden {
        sector: usize,
        block: usize,
    },
    UnsafeTrailer(SafeTrailerError),
    InvalidNdef(String),
    PayloadTooLarge {
        needed: usize,
        capacity: usize,
    },
    AuthFailed {
        sector: usize,
    },
    WriteDenied {
        sector: usize,
        block: usize,
    },
    TagLost {
        sector: usize,
        block: usize,
        done_blocks: usize,
        total_blocks: usize,
    },
    VerifyMismatch {
        sector: usize,
        block: usize,
    },
}

fn fmt_uid(uid: &[u8]) -> String {
    uid.iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

impl fmt::Display for MfcWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PassiveBlocked => f.write_str("Write blocked: Passive mode is on"),
            Self::Aborted => f.write_str("Write cancelled"),
            Self::NoTagInField => f.write_str("No MIFARE Classic tag in field"),
            Self::NotMifareClassic(kind) => write!(f, "Unsupported tag for M1 write: {kind}"),
            Self::UidMismatch { expected, found } => write!(
                f,
                "UID mismatch: expected {}, saw {}",
                fmt_uid(expected),
                fmt_uid(found)
            ),
            Self::Block0Forbidden => {
                f.write_str("Refused: Sector 0 Block 0 (manufacturer block) is write-banned")
            }
            Self::BlockOutOfRange { block, total } => {
                write!(f, "Block {block} exceeds tag size ({total} blocks)")
            }
            Self::TrailerWriteForbidden { sector, block } => write!(
                f,
                "Refused: Block {block} is Sector {sector:02} trailer (use NDEF formatter)"
            ),
            Self::UnsafeTrailer(e) => f.write_str(e.message()),
            Self::InvalidNdef(e) => write!(f, "Invalid NDEF: {e}"),
            Self::PayloadTooLarge { needed, capacity } => {
                write!(f, "NDEF TLV {needed} B exceeds tag capacity {capacity} B")
            }
            Self::AuthFailed { sector } => {
                write!(f, "Known keys did not authenticate Sector {sector:02}")
            }
            Self::WriteDenied { sector, block } => {
                write!(f, "Write denied by access bits at S{sector:02} B{block:03}")
            }
            Self::TagLost {
                sector,
                block,
                done_blocks,
                total_blocks,
            } => write!(
                f,
                "Tag lost at S{sector:02} B{block:03} ({done_blocks}/{total_blocks} blks done)"
            ),
            Self::VerifyMismatch { sector, block } => {
                write!(f, "Read-after-write mismatch at S{sector:02} B{block:03}")
            }
        }
    }
}

#[derive(Copy, Clone)]
enum RawWriteFail {
    Passive,
    Lost,
    Nack,
}

fn send_write_step<B: NfcBackend>(
    backend: &mut B,
    cipher: &mut MfcCipher,
    plain_with_crc: &[u8],
    nrt_us: u64,
) -> Result<(), RawWriteFail> {
    if passive_enabled() {
        backend.set_field(false);
        return Err(RawWriteFail::Passive);
    }
    let (tx_air, tx_bits) = cipher.encrypt_bytes(plain_with_crc);
    let Ok((rx_air, rx_last)) = backend.raw_nfc_a_bits_transceive(RawNfcAFrame {
        data: &tx_air,
        tx_bits,
        tx_crc: false,
        rx_crc: false,
        raw_parity: true,
        nrt_us,
    }) else {
        return Err(RawWriteFail::Lost);
    };
    let rx_bits = if rx_last == 0 {
        rx_air.len() * 8
    } else {
        rx_air.len().saturating_sub(1) * 8 + usize::from(rx_last)
    };
    let Some(ack) = cipher.decrypt_nibble(&rx_air, rx_bits) else {
        return Err(RawWriteFail::Lost);
    };
    if ack == 0x0A {
        Ok(())
    } else {
        Err(RawWriteFail::Nack)
    }
}

pub fn mfc_write_raw_block<B: NfcBackend>(
    backend: &mut B,
    cipher: &mut MfcCipher,
    block: u8,
    data: &[u8; 16],
    done_blocks: usize,
    total_blocks: usize,
) -> Result<(), MfcWriteError> {
    if block == 0 {
        backend.set_field(false);
        return Err(MfcWriteError::Block0Forbidden);
    }
    if passive_enabled() {
        backend.set_field(false);
        return Err(MfcWriteError::PassiveBlocked);
    }
    let (sector, _, _) = mfc_block_to_sector(usize::from(block));
    let blk = usize::from(block);
    let map_fail = |fail: RawWriteFail| match fail {
        RawWriteFail::Passive => MfcWriteError::PassiveBlocked,
        RawWriteFail::Lost => MfcWriteError::TagLost {
            sector,
            block: blk,
            done_blocks,
            total_blocks,
        },
        RawWriteFail::Nack => MfcWriteError::WriteDenied { sector, block: blk },
    };

    let c1 = crc_a(&[0xA0, block]);
    send_write_step(backend, cipher, &[0xA0, block, c1[0], c1[1]], 15_000).map_err(map_fail)?;

    let mut phase2 = [0u8; 18];
    phase2[..16].copy_from_slice(data);
    let c2 = crc_a(data);
    phase2[16] = c2[0];
    phase2[17] = c2[1];
    send_write_step(backend, cipher, &phase2, 25_000).map_err(map_fail)
}

fn build_candidate_keys(user_keys: &[[u8; 6]]) -> Vec<[u8; 6]> {
    let mut out = Vec::with_capacity(user_keys.len() + DEFAULT_MFC_KEYS.len());
    for &k in user_keys {
        if !out.contains(&k) {
            out.push(k);
        }
    }
    for k in DEFAULT_MFC_KEYS {
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

struct AuthedSector {
    key: [u8; 6],
    trailer: [u8; 16],
    access: Option<DecodedAccessBits>,
    cipher: MfcCipher,
}

#[derive(Default)]
struct AuthLoop {
    active: Option<MfcCipher>,
    seq: u32,
    card_lost: bool,
}

fn auth_sector_with_candidates<B: NfcBackend>(
    backend: &mut B,
    uid: &[u8],
    sector: usize,
    cmd: u8,
    candidates: &[[u8; 6]],
    st: &mut AuthLoop,
) -> Option<AuthedSector> {
    let tr_blk = mfc_sector_trailer_block(sector) as u8;
    for &key in candidates {
        if passive_enabled() {
            backend.set_field(false);
            return None;
        }
        st.seq = st.seq.wrapping_add(1);
        if let Some(mut cipher) =
            mfc_try_auth(backend, uid, cmd, tr_blk, key, &mut st.active, st.seq)
        {
            let Some(trailer) = mfc_read_block(backend, &mut cipher, tr_blk) else {
                st.active = None;
                if !reselect_a(backend, uid) {
                    st.card_lost = true;
                }
                return None;
            };
            let access =
                decode_mfc_access_bits([trailer[6], trailer[7], trailer[8], trailer[9]]).ok();
            return Some(AuthedSector {
                key,
                trailer,
                access,
                cipher,
            });
        }
        if !reselect_a(backend, uid) {
            st.card_lost = true;
            return None;
        }
    }
    None
}

fn finish_session<B: NfcBackend, T>(backend: &mut B, res: T) -> T {
    backend.halt_nfc_a();
    backend.set_field(false);
    res
}

pub fn write_mfc_data_block_on<B, A, F>(
    backend: &mut B,
    expected_uid: Option<&[u8]>,
    block: u8,
    data: [u8; 16],
    user_keys: &[[u8; 6]],
    abort: &A,
    on_progress: &mut F,
) -> Result<MfcWriteReport, MfcWriteError>
where
    B: NfcBackend,
    A: Fn() -> bool,
    F: FnMut(MfcWriteProgress),
{
    if passive_enabled() {
        backend.set_field(false);
        return Err(MfcWriteError::PassiveBlocked);
    }
    if abort() {
        backend.set_field(false);
        return Err(MfcWriteError::Aborted);
    }
    let blk_idx = usize::from(block);
    if blk_idx == 0 {
        backend.set_field(false);
        return Err(MfcWriteError::Block0Forbidden);
    }
    let (sector, off, cnt) = mfc_block_to_sector(blk_idx);
    if mfc_is_trailer_block(blk_idx) {
        backend.set_field(false);
        return Err(MfcWriteError::TrailerWriteForbidden {
            sector,
            block: blk_idx,
        });
    }

    let Some(sel) = backend.select_nfc_a(true, None, false) else {
        backend.set_field(false);
        return Err(MfcWriteError::NoTagInField);
    };
    let Some(size) = MfcSize::from_sak(sel.sak) else {
        let kind = crate::st25::classify_nfc_a(sel.atqa, sel.sak, None);
        return finish_session(backend, Err(MfcWriteError::NotMifareClassic(kind)));
    };
    if blk_idx >= size.blocks() {
        return finish_session(
            backend,
            Err(MfcWriteError::BlockOutOfRange {
                block: blk_idx,
                total: size.blocks(),
            }),
        );
    }
    if let Some(exp) = expected_uid {
        if !exp.is_empty() && sel.uid != exp {
            return finish_session(
                backend,
                Err(MfcWriteError::UidMismatch {
                    expected: exp.to_vec(),
                    found: sel.uid,
                }),
            );
        }
    }

    let card_type = size.card_type().to_string();
    on_progress(MfcWriteProgress {
        card_type: card_type.clone(),
        sector,
        block: blk_idx,
        done_blocks: 0,
        total_blocks: 1,
        phase: "Checking",
    });

    let candidates = build_candidate_keys(user_keys);
    let mut auth_st = AuthLoop {
        seq: 0x100,
        ..Default::default()
    };
    let mut saw_any_auth = false;
    let mut write_cipher: Option<MfcCipher> = None;

    if let Some(authed_a) = auth_sector_with_candidates(
        backend,
        &sel.uid,
        sector,
        0x60,
        &candidates,
        &mut auth_st,
    ) {
        saw_any_auth = true;
        match authed_a.access.and_then(|a| a.data_perm_for_offset(off, cnt)) {
            Some(perm) if perm.write.allows(false) => {
                write_cipher = Some(authed_a.cipher);
            }
            Some(perm) if !perm.write.allows(true) => {
                return finish_session(
                    backend,
                    Err(MfcWriteError::WriteDenied {
                        sector,
                        block: blk_idx,
                    }),
                );
            }
            _ => {
                auth_st.active = Some(authed_a.cipher);
            }
        }
    }

    if write_cipher.is_none() && !auth_st.card_lost {
        if let Some(authed_b) = auth_sector_with_candidates(
            backend,
            &sel.uid,
            sector,
            0x61,
            &candidates,
            &mut auth_st,
        ) {
            saw_any_auth = true;
            let allowed = authed_b
                .access
                .and_then(|a| a.data_perm_for_offset(off, cnt))
                .is_some_and(|p| p.write.allows(true));
            if allowed {
                write_cipher = Some(authed_b.cipher);
            } else {
                return finish_session(
                    backend,
                    Err(MfcWriteError::WriteDenied {
                        sector,
                        block: blk_idx,
                    }),
                );
            }
        }
    }

    if auth_st.card_lost {
        backend.set_field(false);
        return Err(MfcWriteError::TagLost {
            sector,
            block: blk_idx,
            done_blocks: 0,
            total_blocks: 1,
        });
    }
    let Some(mut cipher) = write_cipher else {
        return finish_session(
            backend,
            Err(if saw_any_auth {
                MfcWriteError::WriteDenied {
                    sector,
                    block: blk_idx,
                }
            } else {
                MfcWriteError::AuthFailed { sector }
            }),
        );
    };

    if abort() {
        return finish_session(backend, Err(MfcWriteError::Aborted));
    }
    if passive_enabled() {
        backend.set_field(false);
        return Err(MfcWriteError::PassiveBlocked);
    }

    on_progress(MfcWriteProgress {
        card_type: card_type.clone(),
        sector,
        block: blk_idx,
        done_blocks: 0,
        total_blocks: 1,
        phase: "Writing",
    });

    if let Err(e) = mfc_write_raw_block(backend, &mut cipher, block, &data, 0, 1) {
        return finish_session(backend, Err(e));
    }

    on_progress(MfcWriteProgress {
        card_type: card_type.clone(),
        sector,
        block: blk_idx,
        done_blocks: 0,
        total_blocks: 1,
        phase: "Verifying",
    });

    let Some(read_back) = mfc_read_block(backend, &mut cipher, block) else {
        backend.set_field(false);
        return Err(MfcWriteError::TagLost {
            sector,
            block: blk_idx,
            done_blocks: 0,
            total_blocks: 1,
        });
    };
    if read_back != data {
        return finish_session(
            backend,
            Err(MfcWriteError::VerifyMismatch {
                sector,
                block: blk_idx,
            }),
        );
    }

    on_progress(MfcWriteProgress {
        card_type,
        sector,
        block: blk_idx,
        done_blocks: 1,
        total_blocks: 1,
        phase: "Done",
    });

    finish_session(
        backend,
        Ok(MfcWriteReport {
            size,
            uid: sel.uid,
            sectors_touched: 1,
            blocks_written: 1,
            summary: format!("Verified S{sector:02} B{blk_idx:03} (16 B)"),
        }),
    )
}

#[derive(Clone)]
struct SectorWritePlan {
    sector: usize,
    auth_cmd: u8,
    auth_key: [u8; 6],
    data_writes: Vec<(usize, [u8; 16])>,
    desired_trailer: [u8; 16],
    write_trailer: bool,
    verify_cmd: u8,
    verify_key: [u8; 6],
}

fn trailer_fully_writable(acc: &DecodedAccessBits, is_key_b: bool) -> bool {
    acc.trailer.key_a_write.allows(is_key_b)
        && acc.trailer.access_write.allows(is_key_b)
        && acc.trailer.key_b_write.allows(is_key_b)
}

fn all_data_writable(acc: &DecodedAccessBits, sector: usize, is_key_b: bool) -> bool {
    let (_, count) = mfc_sector_range(sector);
    let start_off = usize::from(sector == 0);
    (start_off..(count - 1)).all(|off| {
        acc.data_perm_for_offset(off, count)
            .is_some_and(|p| p.write.allows(is_key_b))
    })
}

fn build_desired_trailer(key_a: [u8; 6], access: [u8; 3], gpb: u8, key_b: [u8; 6]) -> [u8; 16] {
    let mut tr = [0u8; 16];
    tr[..6].copy_from_slice(&key_a);
    tr[6..9].copy_from_slice(&access);
    tr[9] = gpb;
    tr[10..16].copy_from_slice(&key_b);
    tr
}

pub fn format_mfc_ndef_on<B, A, F>(
    backend: &mut B,
    expected_uid: Option<&[u8]>,
    ndef_msg: &[u8],
    user_keys: &[[u8; 6]],
    abort: &A,
    on_progress: &mut F,
) -> Result<MfcWriteReport, MfcWriteError>
where
    B: NfcBackend,
    A: Fn() -> bool,
    F: FnMut(MfcWriteProgress),
{
    if passive_enabled() {
        backend.set_field(false);
        return Err(MfcWriteError::PassiveBlocked);
    }
    if abort() {
        backend.set_field(false);
        return Err(MfcWriteError::Aborted);
    }
    let mut tlv = wrap_ndef_tlv(ndef_msg).map_err(MfcWriteError::InvalidNdef)?;

    let Some(sel) = backend.select_nfc_a(true, None, false) else {
        backend.set_field(false);
        return Err(MfcWriteError::NoTagInField);
    };
    let Some(size) = MfcSize::from_sak(sel.sak) else {
        let kind = crate::st25::classify_nfc_a(sel.atqa, sel.sak, None);
        return finish_session(backend, Err(MfcWriteError::NotMifareClassic(kind)));
    };
    if let Some(exp) = expected_uid {
        if !exp.is_empty() && sel.uid != exp {
            return finish_session(
                backend,
                Err(MfcWriteError::UidMismatch {
                    expected: exp.to_vec(),
                    found: sel.uid,
                }),
            );
        }
    }

    let max_cap = mfc_max_ndef_tlv_bytes(size);
    if tlv.len() > max_cap {
        return finish_session(
            backend,
            Err(MfcWriteError::PayloadTooLarge {
                needed: tlv.len(),
                capacity: max_cap,
            }),
        );
    }

    let mut ndef_sectors = Vec::new();
    let mut cap_acc = 0usize;
    for sec in 1..size.sectors() {
        if sec == 16 {
            continue;
        }
        ndef_sectors.push(sec);
        let (_, count) = mfc_sector_range(sec);
        cap_acc += (count - 1) * 16;
        if cap_acc >= tlv.len() {
            break;
        }
    }
    tlv.resize(cap_acc, 0x00);

    let needs_mad2_required = ndef_sectors.iter().any(|&s| s > 16);
    let candidates = build_candidate_keys(user_keys);
    let mut auth_st = AuthLoop {
        seq: 0x500,
        ..Default::default()
    };
    let card_type = size.card_type().to_string();

    let mut audit_sector = |backend: &mut B,
                            auth_st: &mut AuthLoop,
                            sector: usize,
                            target_key_a: [u8; 6],
                            target_acc: [u8; 3],
                            target_gpb: u8,
                            data_writes: Vec<(usize, [u8; 16])>|
     -> Result<(SectorWritePlan, Vec<[u8; 16]>), MfcWriteError> {
        if abort() {
            return Err(MfcWriteError::Aborted);
        }
        if passive_enabled() {
            backend.set_field(false);
            return Err(MfcWriteError::PassiveBlocked);
        }
        let (first, count) = mfc_sector_range(sector);
        let tr_idx = first + count - 1;
        on_progress(MfcWriteProgress {
            card_type: card_type.clone(),
            sector,
            block: tr_idx,
            done_blocks: 0,
            total_blocks: 0,
            phase: "Checking",
        });

        let mut saw_auth = false;
        let mut existing_data = Vec::new();

        if let Some(mut authed_a) = auth_sector_with_candidates(
            backend,
            &sel.uid,
            sector,
            0x60,
            &candidates,
            auth_st,
        ) {
            saw_auth = true;
            if sector == 0 || sector == 16 {
                let start_off = usize::from(sector == 0);
                for off in start_off..(count - 1) {
                    if let Some(b) = mfc_read_block(backend, &mut authed_a.cipher, (first + off) as u8) {
                        existing_data.push(b);
                    }
                }
            }
            if let Some(acc) = authed_a.access {
                let key_b_on_card = if acc.trailer.key_b_readable_by_a()
                    && authed_a.trailer[10..16] != [0u8; 6]
                {
                    <[u8; 6]>::try_from(&authed_a.trailer[10..16]).unwrap()
                } else {
                    FACTORY_KEY
                };
                let desired_tr =
                    build_desired_trailer(target_key_a, target_acc, target_gpb, key_b_on_card);
                validate_safe_sector_trailer(&desired_tr).map_err(MfcWriteError::UnsafeTrailer)?;

                let trailer_matches = authed_a.key == target_key_a
                    && authed_a.trailer[6..10] == desired_tr[6..10];
                if all_data_writable(&acc, sector, false)
                    && (trailer_matches || trailer_fully_writable(&acc, false))
                {
                    auth_st.active = Some(authed_a.cipher);
                    let (verify_cmd, verify_key) = if trailer_matches {
                        (0x60, target_key_a)
                    } else {
                        (0x61, key_b_on_card)
                    };
                    return Ok((
                        SectorWritePlan {
                            sector,
                            auth_cmd: 0x60,
                            auth_key: authed_a.key,
                            data_writes,
                            desired_trailer: desired_tr,
                            write_trailer: !trailer_matches,
                            verify_cmd,
                            verify_key,
                        },
                        existing_data,
                    ));
                }
            }
            auth_st.active = Some(authed_a.cipher);
        }

        if auth_st.card_lost {
            return Err(MfcWriteError::TagLost {
                sector,
                block: tr_idx,
                done_blocks: 0,
                total_blocks: 0,
            });
        }

        if let Some(mut authed_b) = auth_sector_with_candidates(
            backend,
            &sel.uid,
            sector,
            0x61,
            &candidates,
            auth_st,
        ) {
            saw_auth = true;
            if existing_data.is_empty() && (sector == 0 || sector == 16) {
                let start_off = usize::from(sector == 0);
                for off in start_off..(count - 1) {
                    if let Some(b) = mfc_read_block(backend, &mut authed_b.cipher, (first + off) as u8) {
                        existing_data.push(b);
                    }
                }
            }
            auth_st.active = Some(authed_b.cipher);
            let Some(acc) = authed_b.access else {
                return Err(MfcWriteError::WriteDenied {
                    sector,
                    block: tr_idx,
                });
            };
            let desired_tr =
                build_desired_trailer(target_key_a, target_acc, target_gpb, authed_b.key);
            validate_safe_sector_trailer(&desired_tr).map_err(MfcWriteError::UnsafeTrailer)?;
            if all_data_writable(&acc, sector, true) && trailer_fully_writable(&acc, true) {
                return Ok((
                    SectorWritePlan {
                        sector,
                        auth_cmd: 0x61,
                        auth_key: authed_b.key,
                        data_writes,
                        desired_trailer: desired_tr,
                        write_trailer: true,
                        verify_cmd: 0x61,
                        verify_key: authed_b.key,
                    },
                    existing_data,
                ));
            }
        }

        if auth_st.card_lost {
            Err(MfcWriteError::TagLost {
                sector,
                block: tr_idx,
                done_blocks: 0,
                total_blocks: 0,
            })
        } else if saw_auth {
            Err(MfcWriteError::WriteDenied {
                sector,
                block: first + usize::from(sector == 0),
            })
        } else {
            Err(MfcWriteError::AuthFailed { sector })
        }
    };

    let mut ndef_plans = Vec::with_capacity(ndef_sectors.len());
    let mut tlv_cursor = 0usize;
    for &sec in &ndef_sectors {
        let (first, count) = mfc_sector_range(sec);
        let mut data_writes = Vec::with_capacity(count - 1);
        for off in 0..(count - 1) {
            let mut blk = [0u8; 16];
            blk.copy_from_slice(&tlv[tlv_cursor..tlv_cursor + 16]);
            tlv_cursor += 16;
            data_writes.push((first + off, blk));
        }
        let (plan, _) = match audit_sector(
            backend,
            &mut auth_st,
            sec,
            NDEF_KEY_A,
            NDEF_RW_ACCESS_BYTES,
            NDEF_RW_GPB,
            data_writes,
        ) {
            Ok(p) => p,
            Err(e) => return finish_session(backend, Err(e)),
        };
        ndef_plans.push(plan);
    }

    let mut mad2_plan: Option<(SectorWritePlan, Vec<[u8; 16]>)> = None;
    if size == MfcSize::Classic4K {
        match audit_sector(
            backend,
            &mut auth_st,
            16,
            MAD_KEY_A,
            MAD_ACCESS_BYTES,
            0x00,
            vec![(64, [0; 16]), (65, [0; 16]), (66, [0; 16])],
        ) {
            Ok(pair) => mad2_plan = Some(pair),
            Err(e) if needs_mad2_required => return finish_session(backend, Err(e)),
            Err(MfcWriteError::TagLost { .. } | MfcWriteError::PassiveBlocked | MfcWriteError::Aborted) => {
                backend.set_field(false);
                return Err(MfcWriteError::TagLost {
                    sector: 16,
                    block: 67,
                    done_blocks: 0,
                    total_blocks: 0,
                });
            }
            Err(_) => {
                // Fall back to MAD v1 when Sector 16 belongs to another app and NDEF fits in 1..=15.
                auth_st.active = None;
                let _ = reselect_a(backend, &sel.uid);
            }
        }
    }

    let mad0_gpb = if mad2_plan.is_some() {
        MAD_V2_GPB
    } else {
        MAD_V1_GPB
    };
    let (mut mad1_plan, old_mad1_blks) = match audit_sector(
        backend,
        &mut auth_st,
        0,
        MAD_KEY_A,
        MAD_ACCESS_BYTES,
        mad0_gpb,
        vec![(1, [0; 16]), (2, [0; 16])],
    ) {
        Ok(p) => p,
        Err(e) => return finish_session(backend, Err(e)),
    };

    let mut aids1 = [0u16; 15];
    if old_mad1_blks.len() == 2 {
        let mut fake = vec![crate::st25::MfcBlock::UNKNOWN; 4];
        fake[1] = crate::st25::MfcBlock::known(old_mad1_blks[0]);
        fake[2] = crate::st25::MfcBlock::known(old_mad1_blks[1]);
        if let Some(old_mad) = decode_mfc_mad(&fake).filter(|m| m.crc1_ok) {
            for entry in old_mad.entries {
                if (1..=15).contains(&entry.sector) && !entry.is_ndef() {
                    aids1[entry.sector - 1] = entry.aid;
                }
            }
        }
    }
    for &sec in &ndef_sectors {
        if (1..=15).contains(&sec) {
            aids1[sec - 1] = MAD_AID_NDEF;
        }
    }
    let (m1_b1, m1_b2) = build_mfc_mad_v1(0x00, &aids1);
    mad1_plan.data_writes = vec![(1, m1_b1), (2, m1_b2)];

    let mut ordered_plans = ndef_plans;
    if let Some((mut m2_plan, old_mad2_blks)) = mad2_plan {
        let mut aids2 = [0u16; 23];
        if old_mad2_blks.len() == 3 {
            let mut raw2 = [0u8; 48];
            raw2[..16].copy_from_slice(&old_mad2_blks[0]);
            raw2[16..32].copy_from_slice(&old_mad2_blks[1]);
            raw2[32..48].copy_from_slice(&old_mad2_blks[2]);
            if crate::mfc_codec::mad_crc8(&raw2[1..48]) == raw2[0] {
                for idx in 0..23 {
                    let aid = u16::from_le_bytes([raw2[2 + idx * 2], raw2[3 + idx * 2]]);
                    if aid != MAD_AID_NDEF {
                        aids2[idx] = aid;
                    }
                }
            }
        }
        for &sec in &ndef_sectors {
            if (17..=39).contains(&sec) {
                aids2[sec - 17] = MAD_AID_NDEF;
            }
        }
        let (b64, b65, b66) = build_mfc_mad_v2(0x00, &aids2);
        m2_plan.data_writes = vec![(64, b64), (65, b65), (66, b66)];
        ordered_plans.push(m2_plan);
    }
    // Publish Sector 0 MAD pointers last so readers never follow incomplete NDEF sectors.
    ordered_plans.push(mad1_plan);

    let total_blocks: usize = ordered_plans
        .iter()
        .map(|p| p.data_writes.len() + usize::from(p.write_trailer))
        .sum();
    let mut done_blocks = 0usize;
    let mut active = auth_st.active;
    let mut seq = auth_st.seq;

    for plan in &ordered_plans {
        if abort() {
            return finish_session(backend, Err(MfcWriteError::Aborted));
        }
        if passive_enabled() {
            backend.set_field(false);
            return Err(MfcWriteError::PassiveBlocked);
        }
        let tr_blk = mfc_sector_trailer_block(plan.sector);
        seq = seq.wrapping_add(1);
        let Some(mut cipher) = mfc_try_auth(
            backend,
            &sel.uid,
            plan.auth_cmd,
            tr_blk as u8,
            plan.auth_key,
            &mut active,
            seq,
        )
        .or_else(|| {
            active = None;
            if !reselect_a(backend, &sel.uid) {
                return None;
            }
            seq = seq.wrapping_add(1);
            mfc_try_auth(
                backend,
                &sel.uid,
                plan.auth_cmd,
                tr_blk as u8,
                plan.auth_key,
                &mut active,
                seq,
            )
        }) else {
            backend.set_field(false);
            return Err(MfcWriteError::TagLost {
                sector: plan.sector,
                block: plan.data_writes.first().map_or(tr_blk, |(b, _)| *b),
                done_blocks,
                total_blocks,
            });
        };

        for &(blk_idx, ref expected) in &plan.data_writes {
            if blk_idx == 0 {
                return finish_session(backend, Err(MfcWriteError::Block0Forbidden));
            }
            if abort() {
                return finish_session(backend, Err(MfcWriteError::Aborted));
            }
            if passive_enabled() {
                backend.set_field(false);
                return Err(MfcWriteError::PassiveBlocked);
            }
            on_progress(MfcWriteProgress {
                card_type: card_type.clone(),
                sector: plan.sector,
                block: blk_idx,
                done_blocks,
                total_blocks,
                phase: "Writing",
            });
            if let Err(e) = mfc_write_raw_block(
                backend,
                &mut cipher,
                blk_idx as u8,
                expected,
                done_blocks,
                total_blocks,
            ) {
                return finish_session(backend, Err(e));
            }

            on_progress(MfcWriteProgress {
                card_type: card_type.clone(),
                sector: plan.sector,
                block: blk_idx,
                done_blocks,
                total_blocks,
                phase: "Verifying",
            });
            let Some(got) = mfc_read_block(backend, &mut cipher, blk_idx as u8) else {
                backend.set_field(false);
                return Err(MfcWriteError::TagLost {
                    sector: plan.sector,
                    block: blk_idx,
                    done_blocks,
                    total_blocks,
                });
            };
            if &got != expected {
                return finish_session(
                    backend,
                    Err(MfcWriteError::VerifyMismatch {
                        sector: plan.sector,
                        block: blk_idx,
                    }),
                );
            }
            done_blocks += 1;
        }

        if plan.write_trailer {
            if abort() {
                return finish_session(backend, Err(MfcWriteError::Aborted));
            }
            if passive_enabled() {
                backend.set_field(false);
                return Err(MfcWriteError::PassiveBlocked);
            }
            if let Err(e) = validate_safe_sector_trailer(&plan.desired_trailer) {
                return finish_session(backend, Err(MfcWriteError::UnsafeTrailer(e)));
            }
            on_progress(MfcWriteProgress {
                card_type: card_type.clone(),
                sector: plan.sector,
                block: tr_blk,
                done_blocks,
                total_blocks,
                phase: "Writing",
            });
            if let Err(e) = mfc_write_raw_block(
                backend,
                &mut cipher,
                tr_blk as u8,
                &plan.desired_trailer,
                done_blocks,
                total_blocks,
            ) {
                return finish_session(backend, Err(e));
            }

            on_progress(MfcWriteProgress {
                card_type: card_type.clone(),
                sector: plan.sector,
                block: tr_blk,
                done_blocks,
                total_blocks,
                phase: "Verifying",
            });
            active = Some(cipher);
            seq = seq.wrapping_add(1);
            let Some(mut verify_cipher) = mfc_try_auth(
                backend,
                &sel.uid,
                plan.verify_cmd,
                tr_blk as u8,
                plan.verify_key,
                &mut active,
                seq,
            )
            .or_else(|| {
                active = None;
                if !reselect_a(backend, &sel.uid) {
                    return None;
                }
                seq = seq.wrapping_add(1);
                mfc_try_auth(
                    backend,
                    &sel.uid,
                    plan.verify_cmd,
                    tr_blk as u8,
                    plan.verify_key,
                    &mut active,
                    seq,
                )
            }) else {
                backend.set_field(false);
                return Err(MfcWriteError::TagLost {
                    sector: plan.sector,
                    block: tr_blk,
                    done_blocks,
                    total_blocks,
                });
            };
            let Some(tr_read) = mfc_read_block(backend, &mut verify_cipher, tr_blk as u8) else {
                backend.set_field(false);
                return Err(MfcWriteError::TagLost {
                    sector: plan.sector,
                    block: tr_blk,
                    done_blocks,
                    total_blocks,
                });
            };
            if tr_read[6..10] != plan.desired_trailer[6..10] {
                return finish_session(
                    backend,
                    Err(MfcWriteError::VerifyMismatch {
                        sector: plan.sector,
                        block: tr_blk,
                    }),
                );
            }
            active = Some(verify_cipher);
            done_blocks += 1;
        } else {
            active = Some(cipher);
        }
    }

    let mad_ver = if ordered_plans.iter().any(|p| p.sector == 16) {
        "MAD v2"
    } else {
        "MAD v1"
    };
    let sectors_touched = ordered_plans.len();
    finish_session(
        backend,
        Ok(MfcWriteReport {
            size,
            uid: sel.uid,
            sectors_touched,
            blocks_written: done_blocks,
            summary: format!(
                "Formatted {mad_ver} + {} NDEF sec ({done_blocks} blks verified)",
                ndef_sectors.len()
            ),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mfc_codec::{encode_ndef_text, encode_ndef_uri, encode_ndef_wsc_wifi};
    use crate::nfc_deep::poll_nfc_a_with_keys;
    use crate::pn532::{MockNfcBackend, VirtualMfcCard};
    use crate::st25::{IsoDepState, Pn532Status, SelectedNfcA, SelectedNfcB, SelectedNfcF};

    struct FaultyMfcBackend {
        inner: MockNfcBackend,
        drop_after_writes: Option<usize>,
        corrupt_readback_block: Option<u8>,
        writes_seen: usize,
        pending_write_phase2: bool,
    }

    impl FaultyMfcBackend {
        fn new(inner: MockNfcBackend) -> Self {
            Self {
                inner,
                drop_after_writes: None,
                corrupt_readback_block: None,
                writes_seen: 0,
                pending_write_phase2: false,
            }
        }
    }

    impl NfcBackend for FaultyMfcBackend {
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
        fn select_nfc_b(&mut self, afi: u8) -> Option<SelectedNfcB> {
            self.inner.select_nfc_b(afi)
        }
        fn select_nfc_f(&mut self, b: bool, p: &[u8]) -> Option<SelectedNfcF> {
            self.inner.select_nfc_f(b, p)
        }
        fn halt_nfc_a(&mut self) {
            self.inner.halt_nfc_a()
        }
        fn rats(&mut self) -> Result<(Vec<u8>, IsoDepState), Pn532Status> {
            self.inner.rats()
        }
        fn type2_transceive(&mut self, cmd: &[u8]) -> Result<Vec<u8>, Pn532Status> {
            self.inner.type2_transceive(cmd)
        }
        fn raw_crc_a_transceive(&mut self, c: &[u8], t: u64) -> Result<Vec<u8>, Pn532Status> {
            self.inner.raw_crc_a_transceive(c, t)
        }
        fn raw_nfc_a_bits_transceive(
            &mut self,
            req: RawNfcAFrame<'_>,
        ) -> Result<(Vec<u8>, u8), Pn532Status> {
            if req.raw_parity && req.tx_bits == 162 {
                self.writes_seen += 1;
                if self
                    .drop_after_writes
                    .is_some_and(|limit| self.writes_seen > limit)
                {
                    self.inner.nfc_a = None;
                    self.inner.mfc = None;
                    return Err(Pn532Status::Timeout);
                }
                self.pending_write_phase2 = true;
            }
            let res = self.inner.raw_nfc_a_bits_transceive(req);
            if self.pending_write_phase2 {
                self.pending_write_phase2 = false;
                if let (Some(blk), Some(mfc)) = (self.corrupt_readback_block, &mut self.inner.mfc) {
                    mfc.blocks[usize::from(blk)][0] ^= 0xFF;
                }
            }
            res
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
    }

    #[test]
    fn anti_brick_guards_reject_block0_trailers_passive_midwrite_drop_and_verify_mismatch() {
        let _g = crate::ENV_LOCK.lock().unwrap();
        std::env::remove_var("CZ_STEALTH");

        let mut backend = MockNfcBackend::classic_1k();
        let mut dummy_cipher = MfcCipher::new(FACTORY_KEY);

        assert_eq!(
            mfc_write_raw_block(&mut backend, &mut dummy_cipher, 0, &[0xAA; 16], 0, 1),
            Err(MfcWriteError::Block0Forbidden)
        );
        assert_eq!(
            write_mfc_data_block_on(&mut backend, None, 0, [0xAA; 16], &[], &|| false, &mut |_| {}),
            Err(MfcWriteError::Block0Forbidden)
        );

        for tr_blk in [3u8, 7, 63, 127, 143, 255] {
            assert!(
                matches!(
                    write_mfc_data_block_on(
                        &mut backend,
                        None,
                        tr_blk,
                        [0x11; 16],
                        &[],
                        &|| false,
                        &mut |_| {}
                    ),
                    Err(MfcWriteError::TrailerWriteForbidden { .. })
                ),
                "trailer block {tr_blk} must be rejected"
            );
        }

        std::env::set_var("CZ_STEALTH", "passive");
        assert_eq!(
            write_mfc_data_block_on(&mut backend, None, 4, [0x22; 16], &[], &|| false, &mut |_| {}),
            Err(MfcWriteError::PassiveBlocked)
        );
        let uri = encode_ndef_uri("https://kali.org").unwrap();
        assert_eq!(
            format_mfc_ndef_on(&mut backend, None, &uri, &[], &|| false, &mut |_| {}),
            Err(MfcWriteError::PassiveBlocked)
        );
        std::env::remove_var("CZ_STEALTH");

        let user_kb = [0x91, 0x82, 0x73, 0x64, 0x55, 0x46];
        backend.mfc.as_mut().unwrap().set_sector_trailer(
            1,
            [0x10, 0x20, 0x30, 0x40, 0x50, 0x60],
            MAD_ACCESS_BYTES,
            0x00,
            user_kb,
        );
        assert_eq!(
            write_mfc_data_block_on(&mut backend, None, 4, *b"SAFE-BLOCK-WRITE", &[], &|| false, &mut |_| {}),
            Err(MfcWriteError::AuthFailed { sector: 1 })
        );
        let rep = write_mfc_data_block_on(
            &mut backend,
            None,
            4,
            *b"SAFE-BLOCK-WRITE",
            &[user_kb],
            &|| false,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(rep.blocks_written, 1);
        assert_eq!(&backend.mfc.as_ref().unwrap().blocks[4], b"SAFE-BLOCK-WRITE");

        let mut faulty = FaultyMfcBackend::new(MockNfcBackend::classic_1k());
        faulty.corrupt_readback_block = Some(4);
        assert_eq!(
            write_mfc_data_block_on(&mut faulty, None, 4, [0x5A; 16], &[], &|| false, &mut |_| {}),
            Err(MfcWriteError::VerifyMismatch {
                sector: 1,
                block: 4
            })
        );

        let mut dropping = FaultyMfcBackend::new(MockNfcBackend::classic_1k());
        dropping.drop_after_writes = Some(2);
        let err = format_mfc_ndef_on(&mut dropping, None, &uri, &[], &|| false, &mut |_| {})
            .unwrap_err();
        assert_eq!(
            err,
            MfcWriteError::TagLost {
                sector: 1,
                block: 6,
                done_blocks: 2,
                total_blocks: 7
            }
        );
    }

    #[test]
    fn formats_and_reformats_ndef_on_1k_and_4k_mad_v2_and_preserves_block0() {
        let _g = crate::ENV_LOCK.lock().unwrap();
        std::env::remove_var("CZ_STEALTH");

        let mut backend_1k = MockNfcBackend::classic_1k();
        let orig_blk0 = backend_1k.mfc.as_ref().unwrap().blocks[0];
        let wifi = encode_ndef_wsc_wifi("CardputerLab", "kali2026!").unwrap();
        let r1 = format_mfc_ndef_on(&mut backend_1k, None, &wifi, &[], &|| false, &mut |_| {})
            .unwrap();
        assert!(r1.summary.contains("MAD v1"));
        assert_eq!(
            backend_1k.mfc.as_ref().unwrap().blocks[0],
            orig_blk0,
            "Block 0 untouched"
        );

        let read_1k = poll_nfc_a_with_keys(&mut backend_1k, &[], &|| false, &mut |_| {}).unwrap();
        assert_eq!(read_1k.ndef.len(), 1);
        assert_eq!(read_1k.ndef[0].kind, "Wi-Fi");
        assert!(decode_mfc_mad(&read_1k.mfc_blocks).unwrap().all_crc_ok());

        let url = encode_ndef_uri("https://kali.org/nfc").unwrap();
        format_mfc_ndef_on(&mut backend_1k, None, &url, &[], &|| false, &mut |_| {}).unwrap();
        let read_1k_v2 =
            poll_nfc_a_with_keys(&mut backend_1k, &[], &|| false, &mut |_| {}).unwrap();
        assert_eq!(read_1k_v2.ndef[0].summary, "https://kali.org/nfc");

        let uid4k = vec![0x04, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
        let mut vcard_4k = VirtualMfcCard::new_4k(&uid4k);
        let user_key = [0x42, 0x43, 0x44, 0x45, 0x46, 0x47];
        vcard_4k.set_sector_keys(17, user_key, user_key);
        let mut backend_4k = MockNfcBackend {
            nfc_a: Some(SelectedNfcA {
                atqa: [0x44, 0x00],
                sak: 0x18,
                uid: uid4k,
            }),
            mfc: Some(vcard_4k),
            ..Default::default()
        };
        let orig_4k_blk0 = backend_4k.mfc.as_ref().unwrap().blocks[0];
        let big_text = "M1-4K-PAYLOAD-".repeat(65);
        let big_msg = encode_ndef_text("en", &big_text).unwrap();
        let r4k = format_mfc_ndef_on(
            &mut backend_4k,
            None,
            &big_msg,
            &[user_key],
            &|| false,
            &mut |_| {},
        )
        .unwrap();
        assert!(r4k.summary.contains("MAD v2"));
        assert_eq!(backend_4k.mfc.as_ref().unwrap().blocks[0], orig_4k_blk0);

        let read_4k =
            poll_nfc_a_with_keys(&mut backend_4k, &[user_key], &|| false, &mut |_| {}).unwrap();
        assert_eq!(read_4k.card_type, "MIFARE Classic 4K");
        assert_eq!(read_4k.sectors_total, 40);
        assert_eq!(read_4k.ndef[0].summary, big_text);
        let mad_4k = decode_mfc_mad(&read_4k.mfc_blocks).unwrap();
        assert_eq!(mad_4k.version, 2);
        assert!(mad_4k.all_crc_ok());
        assert!(mad_4k.ndef_sectors().contains(&17));
    }
}
