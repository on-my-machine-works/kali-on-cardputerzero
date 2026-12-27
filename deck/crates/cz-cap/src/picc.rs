//! In-bridge ISO/IEC 14443-4A PICC (card emulation) parameter parsing and T=CL state machine
//! backing PN532 `TgInitAsTarget (0x8C)`, `TgGetData (0x86)`, `TgSetData (0x8E)`, and
//! `TgGetTargetStatus (0x8A)` over ST25R3916 passive target mode.

use std::time::{Duration, Instant};

use crate::st25::{fsc_from_code, NfcBackend, Pn532Status, TargetEvent};

/// Autonomous `S(WTX)` keep-alive threshold, well inside our advertised `FWI=8` (`77.3 ms` FWT).
pub const PICC_WTX_INTERVAL: Duration = Duration::from_millis(45);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TgInitParams {
    pub mode: u8,
    pub atqa: [u8; 2],
    pub nfcid1t: [u8; 3],
    pub sak: u8,
    pub tk: Vec<u8>,
}

impl TgInitParams {
    /// Parses UM0701-02 `TgInitAsTarget (0x8C)` arguments and validates that passive 106 kbps
    /// ISO 14443-4A PICC emulation is requested.
    pub fn parse_iso14443_4a(args: &[u8], set_parameters_flags: u8) -> Option<Self> {
        if args.len() < 36 {
            return None;
        }
        let mode = args[0];
        // Reject DEP_ONLY (bit 1).
        if (mode & 0x02) != 0 {
            return None;
        }
        let picc_flag = (mode & 0x04) != 0 || (set_parameters_flags & 0x20) != 0;
        if !picc_flag {
            return None;
        }

        let raw_atqa = [args[1], args[2]];
        let atqa = if raw_atqa == [0x00, 0x00] {
            [0x04, 0x00]
        } else {
            raw_atqa
        };
        let nfcid1t = [args[3], args[4], args[5]];
        let raw_sak = args[6];
        // Reject explicit Layer-3 non-ISO-DEP targets unless PICC_ONLY bit 0x04 is set.
        if (raw_sak & 0x20) == 0 && (mode & 0x04) == 0 {
            return None;
        }
        let sak = raw_sak | 0x20;

        let len_gt = usize::from(args[35]);
        if 36 + len_gt > args.len() {
            return None;
        }
        let tk = if 36 + len_gt < args.len() {
            let len_tk = usize::from(args[36 + len_gt]);
            if 37 + len_gt + len_tk > args.len() || len_tk > 48 {
                return None;
            }
            args[37 + len_gt..37 + len_gt + len_tk].to_vec()
        } else {
            Vec::new()
        };

        Some(Self {
            mode,
            atqa,
            nfcid1t,
            sak,
            tk,
        })
    }

    /// Builds the 15-byte ST25R3916 `PT_Memory` block (`0x08` random-UID prefix + 3-byte `NFCID1t`).
    pub fn build_pt_memory(&self) -> [u8; 15] {
        let mut pt = [0u8; 15];
        let uid = [0x08, self.nfcid1t[0], self.nfcid1t[1], self.nfcid1t[2]];
        pt[0..4].copy_from_slice(&uid);
        pt[4] = uid[0] ^ uid[1] ^ uid[2] ^ uid[3];
        pt[10] = self.atqa[0];
        pt[11] = self.atqa[1];
        pt[12] = self.sak | 0x20;
        pt
    }

    pub fn uid(&self) -> [u8; 4] {
        [0x08, self.nfcid1t[0], self.nfcid1t[1], self.nfcid1t[2]]
    }
}

/// Checks whether `frame` is a 106 kbps ISO 14443-4A `PPS` request matching `cid`.
pub fn is_pps_106k(frame: &[u8], cid: u8) -> bool {
    if frame.len() < 2 || (frame[0] & 0xF0) != 0xD0 || (frame[0] & 0x0F) != (cid & 0x0F) {
        return false;
    }
    let pps0 = frame[1];
    if (pps0 & 0x10) == 0 {
        frame.len() == 2
    } else {
        frame.len() == 3 && (frame[2] & 0x0F) == 0x00
    }
}

/// Builds `[TL, T0=0x78, TA1=0x80, TB1=0x81, TC1=0x02, Tk...]` bounded by `pcd_fsd`.
pub fn build_ats(tk: &[u8], pcd_fsd: usize) -> Vec<u8> {
    let max_tk = pcd_fsd.saturating_sub(2 + 5).min(tk.len());
    let tl = (5 + max_tk) as u8;
    let mut ats = Vec::with_capacity(usize::from(tl));
    ats.extend_from_slice(&[tl, 0x78, 0x80, 0x81, 0x02]);
    ats.extend_from_slice(&tk[..max_tk]);
    ats
}

#[derive(Clone, Debug)]
pub struct PiccSession {
    pub pcd_fsd: usize,
    pub cid: u8,
    pub pcd_uses_cid: bool,
    pub expected_pcd_bn: u8,
    pub reply_bn: u8,
    pub awaiting_host_tx: bool,
    pub awaiting_wtx_ack: bool,
    pub last_host_deadline_base: Instant,
    pub saw_first_iblock: bool,
    pub prefetched_frame: Option<Vec<u8>>,
    pub rx_chain_buf: Vec<u8>,
    pub last_tx: Option<(u8, Vec<u8>)>,
    pub released: bool,
}

impl PiccSession {
    pub fn from_rats(rats: &[u8], prefetched_frame: Option<Vec<u8>>, saw_pps: bool) -> Self {
        let param = rats.get(1).copied().unwrap_or(0x80);
        let pcd_fsd = fsc_from_code((param >> 4) & 0x0F);
        let cid = param & 0x0F;
        Self {
            pcd_fsd,
            cid,
            pcd_uses_cid: cid != 0,
            expected_pcd_bn: 0,
            reply_bn: 0,
            awaiting_host_tx: false,
            awaiting_wtx_ack: false,
            last_host_deadline_base: Instant::now(),
            saw_first_iblock: saw_pps,
            prefetched_frame,
            rx_chain_buf: Vec::new(),
            last_tx: None,
            released: false,
        }
    }

    pub fn next_keepalive_timeout_ms(&self) -> Option<i32> {
        if !self.awaiting_host_tx || self.released {
            return None;
        }
        let elapsed = self.last_host_deadline_base.elapsed();
        if elapsed >= PICC_WTX_INTERVAL {
            Some(0)
        } else {
            Some((PICC_WTX_INTERVAL - elapsed).as_millis().clamp(1, 45) as i32)
        }
    }

    pub fn build_s_wtx(&self) -> Vec<u8> {
        if self.pcd_uses_cid {
            vec![0xFA, self.cid & 0x0F, 0x01]
        } else {
            vec![0xF2, 0x01]
        }
    }

    fn build_r_ack(&self, bn: u8, with_cid: bool) -> Vec<u8> {
        if with_cid {
            vec![0xAA | (bn & 1), self.cid & 0x0F]
        } else {
            vec![0xA2 | (bn & 1)]
        }
    }

    fn build_s_deselect(&self, with_cid: bool) -> Vec<u8> {
        if with_cid {
            vec![0xCA, self.cid & 0x0F]
        } else {
            vec![0xC2]
        }
    }

    /// Services background `S(WTX)` keep-alive and external reader events while waiting on the PTY
    /// between `TgGetData (0x86)` completion and `TgSetData (0x8E)` arrival.
    pub fn service_keepalive<B: NfcBackend>(&mut self, backend: &mut B) {
        if !self.awaiting_host_tx || self.released {
            return;
        }

        loop {
            match backend.target_poll() {
                TargetEvent::Idle => break,
                TargetEvent::FieldLost => {
                    backend.target_stop();
                    self.released = true;
                    return;
                }
                TargetEvent::BadFrame | TargetEvent::Activated => {}
                TargetEvent::RxFrame(frame) => {
                    if frame.is_empty() {
                        backend.target_unmask_rx();
                        continue;
                    }
                    let pcb = frame[0];
                    if (pcb & 0xF7) == 0xF2 {
                        // PCD confirmed our S(WTX) extension; the 77.3 ms FWT timer restarted.
                        self.awaiting_wtx_ack = false;
                        self.last_host_deadline_base = Instant::now();
                    } else if (pcb & 0xF7) == 0xC2 {
                        let with_cid = (pcb & 0x08) != 0;
                        let resp = self.build_s_deselect(with_cid);
                        let _ = backend.target_tx_crc_a(&resp);
                        backend.target_sleep();
                        backend.target_stop();
                        self.released = true;
                        return;
                    } else {
                        backend.target_unmask_rx();
                    }
                }
            }
        }

        if !self.awaiting_wtx_ack && self.last_host_deadline_base.elapsed() >= PICC_WTX_INTERVAL {
            let wtx = self.build_s_wtx();
            if backend.target_tx_crc_a(&wtx) {
                self.awaiting_wtx_ack = true;
                self.last_host_deadline_base = Instant::now();
            } else {
                backend.target_stop();
                self.released = true;
            }
        }
    }

    /// Processes a single CRC-verified PCD frame during `TgGetData (0x86)`.
    /// Returns `Some(Ok(apdu))` when a complete APDU has been reassembled,
    /// `Some(Err(status))` if the target was deselected or lost field, or `None` to keep polling.
    pub fn on_pcd_frame<B: NfcBackend>(
        &mut self,
        backend: &mut B,
        frame: Vec<u8>,
    ) -> Option<Result<Vec<u8>, Pn532Status>> {
        if frame.is_empty() {
            backend.target_unmask_rx();
            return None;
        }
        let pcb = frame[0];

        // Optional 106 kbps PPS right after RATS before the first I-block.
        if !self.saw_first_iblock && is_pps_106k(&frame, self.cid) {
            self.saw_first_iblock = true;
            if !backend.target_tx_crc_a(&[pcb]) {
                backend.target_stop();
                self.released = true;
                return Some(Err(Pn532Status::TargetReleased));
            }
            return None;
        }

        let is_iblock = (pcb & 0xE2) == 0x02;
        let is_rblock = (pcb & 0xE6) == 0xA2;
        let is_sblock = (pcb & 0xC7) == 0xC2;
        if !(is_iblock || is_rblock || is_sblock) {
            backend.target_unmask_rx();
            return None;
        }

        let has_cid = (pcb & 0x08) != 0;
        if has_cid {
            let Some(&c) = frame.get(1) else {
                backend.target_unmask_rx();
                return None;
            };
            if (c & 0x0F) != self.cid {
                backend.target_unmask_rx();
                return None;
            }
        }
        self.pcd_uses_cid = has_cid;

        // S-block: S(DESELECT) or S(WTX)
        if is_sblock {
            if (pcb & 0xF7) == 0xC2 {
                let resp = self.build_s_deselect(has_cid);
                let _ = backend.target_tx_crc_a(&resp);
                backend.target_sleep();
                backend.target_stop();
                self.released = true;
                return Some(Err(Pn532Status::TargetReleased));
            }
            backend.target_unmask_rx();
            return None;
        }

        // R-block: R(NAK) retransmission / presence check, or R(ACK)
        if is_rblock {
            let is_nak = (pcb & 0x10) != 0;
            let req_bn = pcb & 1;
            if is_nak {
                if let Some((last_bn, ref last_frame)) = self.last_tx {
                    if req_bn == last_bn && (last_frame[0] & 0xE2) == 0x02 {
                        if !backend.target_tx_crc_a(last_frame) {
                            backend.target_stop();
                            self.released = true;
                            return Some(Err(Pn532Status::TargetReleased));
                        }
                        return None;
                    }
                }
                let ack = self.build_r_ack(self.expected_pcd_bn ^ 1, has_cid);
                if !backend.target_tx_crc_a(&ack) {
                    backend.target_stop();
                    self.released = true;
                    return Some(Err(Pn532Status::TargetReleased));
                }
                return None;
            }
            backend.target_unmask_rx();
            return None;
        }

        // I-block
        self.saw_first_iblock = true;
        let hdr_len = 1 + usize::from(has_cid) + usize::from((pcb & 0x04) != 0);
        if frame.len() < hdr_len {
            backend.target_unmask_rx();
            return None;
        }
        let pcd_bn = pcb & 1;
        if pcd_bn != self.expected_pcd_bn {
            // Duplicate block number: retransmit our previous frame (R(ACK) or I-block).
            if let Some((_, ref last_frame)) = self.last_tx {
                if !backend.target_tx_crc_a(last_frame) {
                    backend.target_stop();
                    self.released = true;
                    return Some(Err(Pn532Status::TargetReleased));
                }
            } else {
                let ack = self.build_r_ack(pcd_bn, has_cid);
                let _ = backend.target_tx_crc_a(&ack);
            }
            return None;
        }

        if self.rx_chain_buf.len() + (frame.len() - hdr_len) > 4096 {
            backend.target_stop();
            self.released = true;
            return Some(Err(Pn532Status::Framing));
        }
        self.rx_chain_buf.extend_from_slice(&frame[hdr_len..]);
        self.expected_pcd_bn ^= 1;

        if (pcb & 0x10) != 0 {
            // More chained PCD I-blocks follow: acknowledge received block number.
            let ack = self.build_r_ack(pcd_bn, has_cid);
            if !backend.target_tx_crc_a(&ack) {
                backend.target_stop();
                self.released = true;
                return Some(Err(Pn532Status::TargetReleased));
            }
            self.last_tx = Some((pcd_bn, ack));
            return None;
        }

        let apdu = std::mem::take(&mut self.rx_chain_buf);
        self.reply_bn = pcd_bn;
        self.awaiting_host_tx = true;
        self.awaiting_wtx_ack = false;
        self.last_host_deadline_base = Instant::now();
        Some(Ok(apdu))
    }

    /// Prepares one PICC I-block chunk (`(bn, frame, is_more)`) for `TgSetData (0x8E)`.
    pub fn max_inf_len(&self) -> usize {
        self.pcd_fsd
            .saturating_sub(3 + usize::from(self.pcd_uses_cid))
            .max(1)
    }

    pub fn build_iblock_chunk(&self, bn: u8, chunk: &[u8], more: bool) -> Vec<u8> {
        let pcb = 0x02
            | (bn & 1)
            | if self.pcd_uses_cid { 0x08 } else { 0x00 }
            | if more { 0x10 } else { 0x00 };
        let mut out = Vec::with_capacity(2 + chunk.len());
        out.push(pcb);
        if self.pcd_uses_cid {
            out.push(self.cid & 0x0F);
        }
        out.extend_from_slice(chunk);
        out
    }
}
