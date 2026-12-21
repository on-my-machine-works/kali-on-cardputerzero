use std::io;
use std::thread;
use std::time::{Duration, Instant};

use cz_cap::io::{GpioLine, GpioV2LineEvent, LineMode, Spi};
use cz_cap::pins::{GPIO_NFC_IRQ, SPI_NFC};

use crate::an10833::{classify_nfc_a, ntag_page_count, parse_ndef_from_pages, NfcProtocol, NfcTag};

const SPI_HZ: u32 = 5_000_000;

const REG_IO_CONF1: u8 = 0x00;
const REG_OP_CONTROL: u8 = 0x02;
const REG_MODE: u8 = 0x03;
const REG_BIT_RATE: u8 = 0x04;
const REG_ISO14443A: u8 = 0x05;
const REG_PASSIVE_TARGET: u8 = 0x08;
const REG_AUX: u8 = 0x0A;
const REG_RX_CONF1: u8 = 0x0B;
const REG_MASK_RX_TIMER: u8 = 0x0F;
const REG_NRT1: u8 = 0x10;
const REG_TIMER_EMV: u8 = 0x12;
const REG_IRQ_MASK_MAIN: u8 = 0x16;
const REG_IRQ_MAIN: u8 = 0x1A;
const REG_FIFO_STATUS1: u8 = 0x1E;
const REG_NUM_TX1: u8 = 0x22;
const REG_ANT_TUNE1: u8 = 0x26;
const REG_TX_DRIVER: u8 = 0x28;
const REG_PT_MOD: u8 = 0x29;
const REG_EXT_FIELD_ON: u8 = 0x2A;
const REG_EXT_FIELD_OFF: u8 = 0x2B;
const REG_AUX_DISPLAY: u8 = 0x31;
const REG_IC_IDENTITY: u8 = 0x3F;

const REGB_EMD_SUPPRESSION: u8 = 0x05;
const REGB_CORR_CONF1: u8 = 0x0C;
const REGB_FIELD_ON_GT: u8 = 0x15;
const REGB_AUX_MOD: u8 = 0x28;
const REGB_RES_AM_MOD: u8 = 0x2A;
const REGB_OVERSHOOT1: u8 = 0x30;

const CMD_SET_DEFAULT: u8 = 0xC1;
const CMD_STOP_ALL: u8 = 0xC2;
const CMD_TRANSMIT_WITH_CRC: u8 = 0xC4;
const CMD_TRANSMIT_WITHOUT_CRC: u8 = 0xC5;
const CMD_TRANSMIT_WUPA: u8 = 0xC7;
const CMD_INITIAL_FIELD_ON: u8 = 0xC8;
const CMD_GOTO_SENSE: u8 = 0xCD;
const CMD_RESET_RX_GAIN: u8 = 0xD5;
const CMD_ADJUST_REGULATORS: u8 = 0xD6;
const CMD_CLEAR_FIFO: u8 = 0xDB;
const CMD_SPACE_B: u8 = 0xFB;
const CMD_TEST_ACCESS: u8 = 0xFC;

const OP_READ: u8 = 0x40;
const OP_FIFO_LOAD: u8 = 0x80;
const OP_FIFO_READ: u8 = 0x9F;
const OP_PT_A_LOAD: u8 = 0xA0;
const OP_PT_F_LOAD: u8 = 0xA8;

const OP_EN: u8 = 0x80;
const OP_RX_EN: u8 = 0x40;
const OP_TX_EN: u8 = 0x08;
const OP_WU: u8 = 0x04;
const OP_EN_FD_MASK: u8 = 0x03;
const OP_EN_FD_CA: u8 = 0x01;
const OP_EN_FD_AUTO: u8 = 0x03;

const MODE_INIT_A: u8 = 0x08;
const MODE_INIT_B: u8 = 0x10;
const MODE_INIT_F: u8 = 0x18;
const MODE_INIT_V: u8 = 0x30;
const MODE_TARGET_A: u8 = 0x88;
const MODE_TARGET_F: u8 = 0x98;

const PT_LISTEN: u8 = 0x5C;
const AUX_NFC_ID_MASK: u8 = 0x30;
const AUX_NFC_ID_7: u8 = 0x10;
const AUX_MOD_LM: u8 = 0x30;
const AUX_DISPLAY_EFD_O: u8 = 0x40;
const AUX_DISPLAY_OSC_OK: u8 = 0x10;
const AUX_DIS_CORR: u8 = 0x04;
const AUX_NO_CRC_RX: u8 = 0x80;
const ISO14443A_ANTCL: u8 = 0x01;
const TIMER_NRT_STEP_4096: u8 = 0x01;
const TIMER_NRT_EMV: u8 = 0x02;

const I_OSC: u32 = 0x8000_0000;
const I_RXE: u32 = 0x1000_0000;
const I_NRE: u32 = 0x0040_0000;
const I_EON: u32 = 0x0010_0000;
const I_EOF: u32 = 0x0008_0000;
const I_CAC: u32 = 0x0004_0000;
const I_CAT: u32 = 0x0002_0000;
const I_WU_A: u32 = 0x0000_0001;
const I_WU_A_X: u32 = 0x0000_0002;
const I_WU_F: u32 = 0x0000_0010;

const FC_HZ: u64 = 13_560_000;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ListenStatus {
    pub field_present: bool,
    pub activated: bool,
    pub field_changed: bool,
}

fn nrt_value(us: u64) -> (u16, bool) {
    let fc = us * FC_HZ / 1_000_000 + 1;
    if fc.div_ceil(64) <= 0xFFFF {
        (fc.div_ceil(64).max(1) as u16, false)
    } else {
        (fc.div_ceil(4096).min(0xFFFF) as u16, true)
    }
}

fn drain_events(line: &mut GpioLine, ms: i32) {
    let mut ev = Vec::<GpioV2LineEvent>::new();
    let mut wait = ms;
    loop {
        let mut p = libc::pollfd {
            fd: line.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `p` is a valid stack `pollfd`.
        if unsafe { libc::poll(&mut p, 1, wait) } <= 0 || p.revents & libc::POLLIN == 0 {
            return;
        }
        ev.clear();
        if !matches!(line.read_events(&mut ev), Ok(n) if n > 0) {
            return;
        }
        wait = 0;
    }
}

pub struct St25 {
    spi: Spi,
    irq: Option<GpioLine>,
    pending: u32,
    pub identity: u8,
    field: bool,
    listening: bool,
    was_active: bool,
}

impl St25 {
    pub fn open() -> io::Result<Self> {
        let spi = Spi::open(SPI_NFC, 1, SPI_HZ)?;
        let mut c = Self {
            spi,
            irq: None,
            pending: 0,
            identity: 0,
            field: false,
            listening: false,
            was_active: false,
        };
        for _ in 0..5 {
            c.identity = c.rd(REG_IC_IDENTITY);
            if c.identity & 0xF8 == 0x28 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        if c.identity & 0xF8 != 0x28 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no ST25R3916 answers (id=0x{:02x})", c.identity),
            ));
        }
        c.irq = GpioLine::request(GPIO_NFC_IRQ, LineMode::InputRising, "cz-nfc-irq").ok();
        Ok(c)
    }

    fn xfer(&self, b: &mut [u8]) {
        let _ = self.spi.xfer(b);
    }

    fn rd(&self, reg: u8) -> u8 {
        let mut b = [OP_READ | (reg & 0x3F), 0];
        self.xfer(&mut b);
        b[1]
    }

    fn rd_n(&self, reg: u8, out: &mut [u8]) {
        let mut b = vec![0u8; out.len() + 1];
        b[0] = OP_READ | (reg & 0x3F);
        self.xfer(&mut b);
        out.copy_from_slice(&b[1..]);
    }

    fn wr(&self, reg: u8, v: u8) {
        self.xfer(&mut [reg & 0x3F, v]);
    }

    fn wr_n(&self, reg: u8, v: &[u8]) {
        let mut b = Vec::with_capacity(v.len() + 1);
        b.push(reg & 0x3F);
        b.extend_from_slice(v);
        self.xfer(&mut b);
    }

    fn wr_b(&self, reg: u8, v: u8) {
        self.xfer(&mut [CMD_SPACE_B, reg & 0x3F, v]);
    }

    fn rd_b(&self, reg: u8) -> u8 {
        let mut b = [CMD_SPACE_B, OP_READ | (reg & 0x3F), 0];
        self.xfer(&mut b);
        b[2]
    }

    fn cmd(&self, c: u8) {
        self.xfer(&mut [c]);
    }

    fn modify(&self, reg: u8, set: u8, clear: u8) {
        let cur = self.rd(reg);
        let new = (cur & !clear) | set;
        if new != cur {
            self.wr(reg, new);
        }
    }

    fn read_irqs(&self) -> u32 {
        let mut m = [0u8; 4];
        self.rd_n(REG_IRQ_MAIN, &mut m);
        (m[0] as u32) << 24 | (m[1] as u32) << 16 | (m[2] as u32) << 8 | m[3] as u32
    }

    fn clear_irqs(&mut self) {
        self.pending = 0;
        let _ = self.read_irqs();
        if let Some(l) = self.irq.as_mut() {
            drain_events(l, 0);
        }
    }

    fn wait_irq(&mut self, mask: u32, timeout: Duration) -> u32 {
        let t0 = Instant::now();
        loop {
            self.pending |= self.read_irqs();
            let hit = self.pending & mask;
            if hit != 0 {
                self.pending &= !hit;
                return hit;
            }
            let left = timeout.saturating_sub(t0.elapsed());
            if left.is_zero() {
                return 0;
            }
            let slice = left.min(Duration::from_millis(2));
            match self.irq.as_mut() {
                Some(l) => drain_events(l, slice.as_millis().max(1) as i32),
                None => thread::sleep(slice.min(Duration::from_micros(500))),
            }
        }
    }

    /// Bring-up tuned for CardputerZero's level-shifted SPI bus and 5V supply.
    pub fn init(&mut self) -> io::Result<()> {
        self.cmd(CMD_STOP_ALL);
        self.modify(REG_OP_CONTROL, 0, OP_TX_EN | OP_RX_EN);
        thread::sleep(Duration::from_millis(2));
        self.cmd(CMD_SET_DEFAULT);
        self.xfer(&mut [CMD_TEST_ACCESS, 0x04, 0x10]);
        self.wr_n(REG_IO_CONF1, &[0x07, 0x24 | 0x08 | 0x10]);
        self.wr(REG_TX_DRIVER, 0xD0);
        self.wr_b(REGB_RES_AM_MOD, 0x80);
        self.wr_b(REGB_RES_AM_MOD, 0x00);
        self.wr(REG_EXT_FIELD_ON, 0x13);
        self.wr(REG_EXT_FIELD_OFF, 0x02);
        self.modify(REG_PASSIVE_TARGET, 0x50, 0xF0);
        self.wr(REG_PT_MOD, 0x5F);
        self.wr_b(REGB_EMD_SUPPRESSION, 0x40);
        self.wr_n(REG_ANT_TUNE1, &[0x82, 0x82]);
        self.cmd(CMD_CLEAR_FIFO);

        self.wr_n(REG_IRQ_MASK_MAIN, &[0x7F, 0xFF, 0xFF, 0xFF]);
        self.clear_irqs();
        self.modify(REG_OP_CONTROL, OP_EN, 0);
        self.wait_irq(I_OSC, Duration::from_millis(50));
        let t0 = Instant::now();
        while self.rd(REG_AUX_DISPLAY) & AUX_DISPLAY_OSC_OK == 0 {
            if t0.elapsed() > Duration::from_millis(20) {
                return Err(io::Error::other("ST25R3916 oscillator not stable"));
            }
            thread::sleep(Duration::from_millis(1));
        }
        self.wr_n(REG_IRQ_MASK_MAIN, &[0, 0, 0, 0]);
        self.cmd(CMD_ADJUST_REGULATORS);
        thread::sleep(Duration::from_millis(5));
        self.clear_irqs();
        self.field = false;
        self.listening = false;
        Ok(())
    }

    pub fn field_on(&mut self) -> bool {
        self.cmd(CMD_STOP_ALL);
        self.modify(
            REG_OP_CONTROL,
            OP_EN_FD_CA,
            OP_TX_EN | OP_RX_EN | OP_WU | OP_EN_FD_MASK,
        );
        self.wr_b(REGB_FIELD_ON_GT, 33);
        self.clear_irqs();
        self.cmd(CMD_INITIAL_FIELD_ON);
        let hit = self.wait_irq(I_CAT | I_CAC, Duration::from_millis(20));
        if hit & I_CAC != 0 || hit & I_CAT == 0 {
            self.field_off();
            return false;
        }
        self.modify(REG_OP_CONTROL, OP_RX_EN, OP_WU);
        self.field = self.rd(REG_OP_CONTROL) & OP_TX_EN != 0;
        self.field
    }

    pub fn field_off(&mut self) {
        self.cmd(CMD_STOP_ALL);
        self.modify(REG_OP_CONTROL, 0, OP_TX_EN | OP_RX_EN);
        self.field = false;
    }

    pub fn power_down(&mut self) {
        self.cmd(CMD_STOP_ALL);
        self.wr(REG_OP_CONTROL, 0);
        self.wr_n(REG_IRQ_MASK_MAIN, &[0xFF, 0xFF, 0xFF, 0xFF]);
        self.field = false;
        self.listening = false;
    }

    pub fn external_field_detected(&self) -> bool {
        self.rd(REG_AUX_DISPLAY) & AUX_DISPLAY_EFD_O != 0
    }

    fn set_nrt(&mut self, us: u64) {
        let (nrt, slow) = nrt_value(us);
        self.modify(
            REG_TIMER_EMV,
            if slow { TIMER_NRT_STEP_4096 } else { 0 },
            TIMER_NRT_EMV | if slow { 0 } else { TIMER_NRT_STEP_4096 },
        );
        self.wr_n(REG_NRT1, &nrt.to_be_bytes());
    }

    fn read_fifo(&self) -> Option<Vec<u8>> {
        let mut st = [0u8; 2];
        self.rd_n(REG_FIFO_STATUS1, &mut st);
        let bytes = st[0] as usize | ((st[1] as usize & 0xC0) << 2);
        if bytes == 0 {
            return None;
        }
        let mut rd = vec![0u8; bytes + 1];
        rd[0] = OP_FIFO_READ;
        self.xfer(&mut rd);
        rd.remove(0);
        Some(rd)
    }

    fn transceive(&mut self, tx: &[u8], with_crc: bool, nrt_us: u64) -> Option<Vec<u8>> {
        self.cmd(CMD_STOP_ALL);
        self.cmd(CMD_RESET_RX_GAIN);
        self.set_nrt(nrt_us);
        self.clear_irqs();
        self.cmd(CMD_CLEAR_FIFO);
        if !tx.is_empty() {
            let mut load = Vec::with_capacity(tx.len() + 1);
            load.push(OP_FIFO_LOAD);
            load.extend_from_slice(tx);
            self.xfer(&mut load);
            let nbits = tx.len() * 8;
            let num = ((nbits / 8) as u16) << 3 | (nbits % 8) as u16;
            self.wr_n(REG_NUM_TX1, &num.to_be_bytes());
        }
        self.cmd(if with_crc {
            CMD_TRANSMIT_WITH_CRC
        } else {
            CMD_TRANSMIT_WITHOUT_CRC
        });
        let hit = self.wait_irq(I_RXE | I_NRE, Duration::from_micros(nrt_us + 25_000));
        if hit & I_RXE == 0 {
            return None;
        }
        self.read_fifo()
    }

    fn configure_nfc_a(&mut self) {
        self.cmd(CMD_STOP_ALL);
        self.modify(REG_OP_CONTROL, 0, OP_WU);
        self.wr(REG_MODE, MODE_INIT_A);
        self.wr(REG_BIT_RATE, 0x00);
        self.wr(REG_ISO14443A, 0x00);
        self.modify(REG_AUX, 0, AUX_DIS_CORR | AUX_NO_CRC_RX);
        self.xfer(&mut [CMD_SPACE_B, REGB_OVERSHOOT1, 0x40, 0x03, 0x40, 0x03]);
        self.xfer(&mut [CMD_SPACE_B, REGB_CORR_CONF1, 0x47, 0x00]);
        self.wr_n(REG_RX_CONF1, &[0x08, 0x2D, 0xD8, 0x22]);
        self.cmd(CMD_RESET_RX_GAIN);
    }

    pub fn poll_nfc_a(&mut self) -> Option<NfcTag> {
        self.configure_nfc_a();
        if !self.field_on() {
            return None;
        }
        self.set_nrt(5_000);
        self.clear_irqs();
        self.cmd(CMD_CLEAR_FIFO);
        self.cmd(CMD_TRANSMIT_WUPA);
        let hit = self.wait_irq(I_RXE | I_NRE, Duration::from_millis(25));
        let Some(atqa_raw) = (hit & I_RXE != 0).then(|| self.read_fifo()).flatten() else {
            self.field_off();
            return None;
        };
        if atqa_raw.len() < 2 {
            self.field_off();
            return None;
        }
        let atqa = [atqa_raw[0], atqa_raw[1]];

        let mut uid = Vec::new();
        let mut sak = 0u8;
        for &sel in &[0x93u8, 0x95u8, 0x97u8] {
            self.wr(REG_ISO14443A, ISO14443A_ANTCL);
            self.modify(REG_AUX, AUX_NO_CRC_RX, 0);
            let Some(anticol) = self.transceive(&[sel, 0x20], false, 5_000) else {
                self.field_off();
                return None;
            };
            if anticol.len() < 5 {
                self.field_off();
                return None;
            }
            let bcc = anticol[0] ^ anticol[1] ^ anticol[2] ^ anticol[3];
            if bcc != anticol[4] {
                self.field_off();
                return None;
            }
            self.wr(REG_ISO14443A, 0x00);
            self.modify(REG_AUX, 0, AUX_NO_CRC_RX);
            let select_cmd = [
                sel, 0x70, anticol[0], anticol[1], anticol[2], anticol[3], bcc,
            ];
            let Some(sel_resp) = self.transceive(&select_cmd, true, 5_000) else {
                self.field_off();
                return None;
            };
            if sel_resp.is_empty() {
                self.field_off();
                return None;
            }
            sak = sel_resp[0];
            if anticol[0] == 0x88 {
                uid.extend_from_slice(&anticol[1..4]);
            } else {
                uid.extend_from_slice(&anticol[0..4]);
            }
            if (sak & 0x04) == 0 {
                break;
            }
        }

        let mut get_ver = None;
        let mut pages = Vec::new();
        let mut pages_total = 0usize;
        if sak == 0x00 {
            if let Some(ver) = self.transceive(&[0x60], true, 10_000) {
                if ver.len() >= 8 {
                    get_ver = Some(ver);
                }
            }
            pages_total = ntag_page_count(get_ver.as_deref());
            let mut page = 0usize;
            while page < pages_total.min(64) {
                let Some(block) = self.transceive(&[0x30, page as u8], true, 10_000) else {
                    break;
                };
                if block.len() < 16 {
                    break;
                }
                for chunk in block[..16].chunks_exact(4) {
                    if pages.len() < pages_total {
                        pages.push([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    }
                }
                page += 4;
            }
        }
        let _ = self.transceive(&[0x50, 0x00], true, 2_000);
        self.field_off();

        let card_type = classify_nfc_a(atqa, sak, get_ver.as_deref());
        let ndef = parse_ndef_from_pages(&pages);
        Some(NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type,
            uid,
            atqa: Some(atqa),
            sak: Some(sak),
            pupi: None,
            app_data: None,
            prot_info: None,
            idm: None,
            pmm: None,
            dsfid: None,
            pages,
            pages_total,
            ndef,
            source_file: None,
        })
    }

    pub fn poll_nfc_b(&mut self) -> Option<NfcTag> {
        self.cmd(CMD_STOP_ALL);
        self.wr(REG_MODE, MODE_INIT_B);
        self.wr(REG_BIT_RATE, 0x00);
        self.modify(REG_AUX, 0, AUX_NO_CRC_RX);
        self.cmd(CMD_RESET_RX_GAIN);
        if !self.field_on() {
            return None;
        }
        let resp = self.transceive(&[0x05, 0x00, 0x00], true, 10_000);
        self.field_off();
        let data = resp?;
        if data.len() < 12 || data[0] != 0x50 {
            return None;
        }
        let pupi = [data[1], data[2], data[3], data[4]];
        let app_data = [data[5], data[6], data[7], data[8]];
        let prot_info = [data[9], data[10], data[11]];
        Some(NfcTag {
            protocol: NfcProtocol::NfcB,
            card_type: "ISO14443-B".into(),
            uid: pupi.to_vec(),
            atqa: None,
            sak: None,
            pupi: Some(pupi),
            app_data: Some(app_data),
            prot_info: Some(prot_info),
            idm: None,
            pmm: None,
            dsfid: None,
            pages: Vec::new(),
            pages_total: 0,
            ndef: Vec::new(),
            source_file: None,
        })
    }

    pub fn poll_nfc_f(&mut self) -> Option<NfcTag> {
        self.cmd(CMD_STOP_ALL);
        self.wr(REG_MODE, MODE_INIT_F);
        self.wr(REG_BIT_RATE, 0x11);
        self.modify(REG_AUX, 0, AUX_NO_CRC_RX);
        self.cmd(CMD_RESET_RX_GAIN);
        if !self.field_on() {
            return None;
        }
        // SENSF_REQ: len=6, cmd=0x00, SC=0xFFFF, RC=0x01, TSN=0x00
        let resp = self.transceive(&[0x06, 0x00, 0xFF, 0xFF, 0x01, 0x00], true, 15_000);
        self.field_off();
        let data = resp?;
        if data.len() < 18 || data[1] != 0x01 {
            return None;
        }
        let idm: [u8; 8] = data[2..10].try_into().ok()?;
        let pmm: [u8; 8] = data[10..18].try_into().ok()?;
        Some(NfcTag {
            protocol: NfcProtocol::NfcF,
            card_type: "FeliCa".into(),
            uid: idm.to_vec(),
            atqa: None,
            sak: None,
            pupi: None,
            app_data: None,
            prot_info: None,
            idm: Some(idm),
            pmm: Some(pmm),
            dsfid: None,
            pages: Vec::new(),
            pages_total: 0,
            ndef: Vec::new(),
            source_file: None,
        })
    }

    pub fn poll_nfc_v(&mut self) -> Option<NfcTag> {
        self.cmd(CMD_STOP_ALL);
        self.wr(REG_MODE, MODE_INIT_V);
        self.wr(REG_BIT_RATE, 0x00);
        self.modify(REG_AUX, 0, AUX_NO_CRC_RX);
        self.cmd(CMD_RESET_RX_GAIN);
        if !self.field_on() {
            return None;
        }
        // ISO15693 single-slot Inventory
        let resp = self.transceive(&[0x26, 0x01, 0x00], true, 20_000);
        self.field_off();
        let data = resp?;
        if data.len() < 10 {
            return None;
        }
        let dsfid = data[1];
        let mut uid = data[2..10].to_vec();
        uid.reverse();
        Some(NfcTag {
            protocol: NfcProtocol::NfcV,
            card_type: "ISO15693".into(),
            uid,
            atqa: None,
            sak: None,
            pupi: None,
            app_data: None,
            prot_info: None,
            idm: None,
            pmm: None,
            dsfid: Some(dsfid),
            pages: Vec::new(),
            pages_total: 0,
            ndef: Vec::new(),
            source_file: None,
        })
    }

    pub fn poll_all(&mut self) -> Vec<NfcTag> {
        let mut found = Vec::new();
        if let Some(t) = self.poll_nfc_a() {
            found.push(t);
        }
        if let Some(t) = self.poll_nfc_b() {
            found.push(t);
        }
        if let Some(t) = self.poll_nfc_f() {
            found.push(t);
        }
        if let Some(t) = self.poll_nfc_v() {
            found.push(t);
        }
        found
    }

    pub fn listen_start_a(&mut self, id7: bool, pt: &[u8; 15]) -> bool {
        self.cmd(CMD_STOP_ALL);
        self.field = false;
        self.wr(REG_OP_CONTROL, OP_EN | OP_RX_EN | OP_EN_FD_AUTO);
        self.wr(REG_MODE, MODE_TARGET_A);
        self.wr(REG_BIT_RATE, 0x00);
        self.wr(REG_ISO14443A, 0x00);
        self.wr(REG_PASSIVE_TARGET, PT_LISTEN);
        self.wr(REG_PT_MOD, 0x0F);
        let aux_mod = self.rd_b(REGB_AUX_MOD);
        self.wr_b(REGB_AUX_MOD, aux_mod | AUX_MOD_LM);
        self.wr(REG_MASK_RX_TIMER, 0x02);
        self.modify(
            REG_AUX,
            if id7 { AUX_NFC_ID_7 } else { 0 },
            AUX_NFC_ID_MASK | AUX_NO_CRC_RX,
        );
        self.wr_n(REG_RX_CONF1, &[0x08, 0x2D, 0x00, 0x00]);
        self.xfer(&mut [CMD_SPACE_B, REGB_CORR_CONF1, 0x51, 0x00]);
        let mut load = [0u8; 16];
        load[0] = OP_PT_A_LOAD;
        load[1..].copy_from_slice(pt);
        self.xfer(&mut load);
        self.wr_n(REG_IRQ_MASK_MAIN, &[!0x10, !0x18, !0xF0, !0x13]);
        self.clear_irqs();
        self.cmd(CMD_GOTO_SENSE);
        self.listening = true;
        self.was_active = false;
        self.external_field_detected()
    }

    pub fn listen_start_f(&mut self, pt_f: &[u8; 21]) -> bool {
        self.cmd(CMD_STOP_ALL);
        self.field = false;
        self.wr(REG_OP_CONTROL, OP_EN | OP_RX_EN | OP_EN_FD_AUTO);
        self.wr(REG_MODE, MODE_TARGET_F);
        self.wr(REG_BIT_RATE, 0x11);
        self.wr(REG_PASSIVE_TARGET, PT_LISTEN);
        self.wr(REG_PT_MOD, 0x0F);
        let aux_mod = self.rd_b(REGB_AUX_MOD);
        self.wr_b(REGB_AUX_MOD, aux_mod | AUX_MOD_LM);
        let mut load = [0u8; 22];
        load[0] = OP_PT_F_LOAD;
        load[1..].copy_from_slice(pt_f);
        self.xfer(&mut load);
        self.wr_n(REG_IRQ_MASK_MAIN, &[!0x10, !0x18, !0xF0, !0x13]);
        self.clear_irqs();
        self.cmd(CMD_GOTO_SENSE);
        self.listening = true;
        self.was_active = false;
        self.external_field_detected()
    }

    pub fn poll_listen_status(&mut self) -> ListenStatus {
        if !self.listening {
            return ListenStatus::default();
        }
        if let Some(l) = self.irq.as_mut() {
            drain_events(l, 0);
        }
        let irqs = self.pending | self.read_irqs();
        self.pending = 0;
        let field_present =
            self.external_field_detected() || (irqs & I_EON != 0 && irqs & I_EOF == 0);
        let activated = irqs & (I_WU_A | I_WU_A_X | I_WU_F) != 0;
        if activated {
            self.was_active = true;
        }
        if self.was_active && !field_present {
            self.was_active = false;
            self.cmd(CMD_GOTO_SENSE);
        }
        ListenStatus {
            field_present,
            activated,
            field_changed: (irqs & (I_EON | I_EOF)) != 0,
        }
    }

    pub fn listen_stop(&mut self) {
        self.cmd(CMD_STOP_ALL);
        self.wr_n(REG_IRQ_MASK_MAIN, &[0xFF, 0xFF, 0xFF, 0xFF]);
        self.listening = false;
        self.was_active = false;
    }
}

impl Drop for St25 {
    fn drop(&mut self) {
        self.power_down();
    }
}
