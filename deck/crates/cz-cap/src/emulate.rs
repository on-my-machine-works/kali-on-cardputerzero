//! The card that the Cap plays for a reader: the memory of a Type 2 tag, the NDEF file of a
//! Type 4 tag, or only an ID.
//!
//! The chip answers up to the selection of the card by itself. Everything after that comes from
//! here, out of a copy in RAM: a reader that writes changes no saved file.

use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::nfc_deep::type2_cfg_layout;
use crate::nfc_fmt::{build_pt_a_memory, tag_to_ndef};
use crate::picc::{build_ats, PiccSession};
use crate::st25::{fsc_from_code, NfcBackend, NfcProtocol, NfcTag, TargetEvent};

/// A stop takes no longer.
const IDLE_WAIT: Duration = Duration::from_millis(25);
/// A new number on the LCD takes the SPI bus away from the chip for 32 ms, and a reader waits only
/// 4.4 ms for a page. So nobody hears a number before the reader is quiet for this long.
const QUIET: Duration = Duration::from_millis(400);
/// For a phone that never stops to ask whether the card is still there.
pub const REPORT_AT_LATEST: Duration = Duration::from_secs(3);

static READER: AtomicBool = AtomicBool::new(false);

/// Whether a reader talks to a card of this program. The LCD must not change then.
pub fn reader_is_here() -> bool {
    READER.load(Ordering::Relaxed)
}

const ACK: u8 = 0x0A;
const NACK: u8 = 0x00;
const HLTA: [u8; 2] = [0x50, 0x00];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    Type2,
    Type4Ndef,
    /// ISO-DEP without an NDEF file: a smart card shows its ID and ATS.
    Type4Plain,
    /// MIFARE Classic: its reader checks go through Crypto1, which the chip cannot answer.
    ClassicId,
    TagId,
    FelicaId,
}

impl Mode {
    pub fn of(tag: &NfcTag) -> Self {
        if tag.protocol == NfcProtocol::NfcF {
            return Self::FelicaId;
        }
        let sak = tag.sak.unwrap_or(0);
        let ndef_file = tag
            .source_file
            .as_deref()
            .is_some_and(|f| f.to_ascii_lowercase().ends_with(".ndef"));
        if ndef_file || sak & 0x20 != 0 {
            return match tag_to_ndef(tag) {
                Ok(_) => Self::Type4Ndef,
                Err(_) => Self::Type4Plain,
            };
        }
        if sak & 0x08 != 0 {
            Self::ClassicId
        } else if tag.pages.len() >= 4 {
            Self::Type2
        } else {
            Self::TagId
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Type2 => "Full Type 2 Memory",
            Self::Type4Ndef => "Type 4A NDEF",
            Self::Type4Plain => "Type 4A ID + ATS (no NDEF)",
            Self::ClassicId => "UID Badge Only (no Crypto1 sectors)",
            Self::TagId => "UID Badge Only (no memory saved)",
            Self::FelicaId => "FeliCa ID Only",
        }
    }

    pub fn text(tag: &NfcTag) -> &'static str {
        if padded(tag) {
            "Type 2 Memory"
        } else {
            Self::of(tag).label()
        }
    }

    pub fn whole(self) -> bool {
        matches!(self, Self::Type2 | Self::Type4Ndef)
    }
}

/// How much of the memory of a Type 2 tag a dump has.
pub fn memory_text(tag: &NfcTag) -> Option<String> {
    let padded = if padded(tag) { " (padded)" } else { "" };
    let pages = || format!("{}/{} pages{padded}", tag.pages_read(), type2_pages(tag));
    (Mode::of(tag) == Mode::Type2).then(pages)
}

/// Whether a reader could see more of the tag than the dump has. The card gets the other pages
/// from `factory_page`.
pub fn padded(tag: &NfcTag) -> bool {
    if Mode::of(tag) != Mode::Type2 {
        return false;
    }
    let total = type2_pages(tag);
    // Nobody can read PWD and PACK.
    let readable = type2_cfg_layout(total).2.map_or(total, |cfg1| cfg1 + 1);
    let known = (0..readable).filter(|i| known_page(tag, *i).is_some()).count();
    known < readable
}

/// The NDEF message of a MIFARE Classic card as a Type 4 tag, which every phone can read.
pub fn as_type4(tag: &NfcTag) -> Option<NfcTag> {
    if Mode::of(tag) != Mode::ClassicId {
        return None;
    }
    let ndef_raw = tag_to_ndef(tag).ok()?;
    Some(NfcTag {
        protocol: NfcProtocol::NfcA,
        card_type: "Type 4 NDEF".into(),
        uid: tag.uid.clone(),
        sak: Some(0x20),
        ndef: tag.ndef.clone(),
        ndef_raw,
        ..NfcTag::default()
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Data(Vec<u8>),
    Ack,
    Nack,
}

struct Type2 {
    pages: Vec<[u8; 4]>,
    version: Option<[u8; 8]>,
    signature: Vec<u8>,
    counter: Option<u32>,
}

/// `GET_VERSION` and the number of pages. A dump keeps only the name of the chip, and some
/// keep only the name of the family. Then the size of the memory tells which one it is.
fn type2_chip(tag: &NfcTag) -> Option<([u8; 8], usize)> {
    let family = tag.card_type.to_ascii_lowercase();
    let by_size = ["ntag", "ultralight"].iter().any(|f| family.contains(f))
        && !family.contains("i2c");
    let (product, subtype, storage, pages) = match &tag.card_type {
        t if t.contains("EV1 (11)") => (0x03, 0x01, 0x0B, 20),
        t if t.contains("EV1 (21)") => (0x03, 0x01, 0x0E, 41),
        t if t.contains("NTAG210") => (0x04, 0x01, 0x0B, 20),
        t if t.contains("NTAG212") => (0x04, 0x01, 0x0E, 41),
        t if t.contains("NTAG213") => (0x04, 0x02, 0x0F, 45),
        t if t.contains("NTAG215") => (0x04, 0x02, 0x11, 135),
        t if t.contains("NTAG216") => (0x04, 0x02, 0x13, 231),
        _ if by_size => match tag.pages_total {
            20 => (0x03, 0x01, 0x0B, 20),
            41 => (0x03, 0x01, 0x0E, 41),
            45 => (0x04, 0x02, 0x0F, 45),
            135 => (0x04, 0x02, 0x11, 135),
            231 => (0x04, 0x02, 0x13, 231),
            _ => return None,
        },
        _ => return None,
    };
    Some(([0x00, 0x04, product, subtype, 0x01, 0x00, storage, 0x03], pages))
}

fn type2_pages(tag: &NfcTag) -> usize {
    // The lock bytes are in page 2.
    type2_chip(tag).map_or(tag.pages_total, |(_, pages)| pages).max(tag.pages.len()).max(4)
}

fn known_page(tag: &NfcTag, page: usize) -> Option<[u8; 4]> {
    let known = !tag.pages_missing.contains(&page);
    tag.pages.get(page).copied().filter(|_| known)
}

/// A page of a chip that nobody has configured. Zeros in `CFG0` would say that every page needs
/// a password.
fn factory_page(page: usize, total: usize, ntag21x: bool) -> [u8; 4] {
    let (lock, cfg0, cfg1) = type2_cfg_layout(total);
    match Some(page) {
        p if p == lock => [0x00, 0x00, 0x00, 0xBD],
        p if p == cfg0 => [if ntag21x { 0x04 } else { 0x00 }, 0x00, 0x00, 0xFF],
        p if p == cfg1 => [0x00, 0x05, 0x00, 0x00],
        _ => [0; 4],
    }
}

impl Type2 {
    fn new(tag: &NfcTag) -> Self {
        let version = type2_chip(tag).map(|(version, _)| version);
        let total = type2_pages(tag);
        let ntag21x = version.is_some_and(|v| v[2..4] == [0x04, 0x02]);
        let page = |i| known_page(tag, i).unwrap_or_else(|| factory_page(i, total, ntag21x));
        Self {
            pages: (0..total).map(page).collect(),
            version,
            // Each chip with a version has a signature. A Flipper Zero gives up without one.
            signature: tag.signature.clone().filter(|s| s.len() == 32).unwrap_or(vec![0; 32]),
            counter: tag.counter,
        }
    }

    fn counter(&self) -> Option<u32> {
        const NFC_CNT_EN: u8 = 0x10;
        let access = type2_cfg_layout(self.pages.len()).2.map(|cfg1| self.pages[cfg1][0]);
        self.counter.or(access.filter(|a| a & NFC_CNT_EN != 0).map(|_| 0))
    }

    /// Where `PWD` is. `PACK` is the page after it, the last one.
    fn password_page(&self) -> Option<usize> {
        self.version.and(self.pages.len().checked_sub(2))
    }

    /// A page as a reader sees it: a real tag never shows its password.
    fn shown(&self, page: usize) -> [u8; 4] {
        if self.password_page().is_some_and(|pwd| page >= pwd) {
            [0; 4]
        } else {
            self.pages[page]
        }
    }

    fn locked(&self, page: usize) -> bool {
        let lock = u16::from_le_bytes([self.pages[2][2], self.pages[2][3]]);
        page < 2 || (3..16).contains(&page) && lock & (1 << page) != 0
    }

    fn write(&mut self, page: usize, data: [u8; 4]) -> Answer {
        if page >= self.pages.len() || self.locked(page) {
            return Answer::Nack;
        }
        let old = self.pages[page];
        self.pages[page] = match page {
            // Lock bits and the capability container go only from 0 to 1.
            2 => [old[0], old[1], old[2] | data[2], old[3] | data[3]],
            3 => std::array::from_fn(|i| old[i] | data[i]),
            _ => data,
        };
        Answer::Ack
    }

    fn answer(&mut self, frame: &[u8]) -> Answer {
        let total = self.pages.len();
        let data = match *frame {
            [0x60] => self.version.map(|v| v.to_vec()),
            [0x30, first] if usize::from(first) < total => {
                // Past the end it goes on with page 0.
                let pages = (0..4).map(|i| (usize::from(first) + i) % total);
                Some(pages.flat_map(|p| self.shown(p)).collect())
            }
            [0x3A, first, last] => {
                let pages = usize::from(first)..usize::from(last) + 1;
                (!pages.is_empty() && pages.end <= total)
                    .then(|| pages.flat_map(|p| self.shown(p)).collect())
            }
            [0x39, 0x02] => self.counter().map(|n| n.to_le_bytes()[..3].to_vec()),
            [0x3C, 0x00] => self.version.map(|_| self.signature.clone()),
            [0x1B, a, b, c, d] => self.password_page().and_then(|pwd| {
                // A dump without the password holds zeros there. Then every password is right.
                let stored = self.pages[pwd];
                (stored == [0; 4] || stored == [a, b, c, d])
                    .then(|| self.pages[pwd + 1][..2].to_vec())
            }),
            [0xA2, page, a, b, c, d] => return self.write(usize::from(page), [a, b, c, d]),
            _ => None,
        };
        data.map_or(Answer::Nack, Answer::Data)
    }
}

const NDEF_APP: [u8; 7] = [0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x01];
const CC_FILE: [u8; 2] = [0xE1, 0x03];
const NDEF_FILE: [u8; 2] = [0xE1, 0x04];
const OK: [u8; 2] = [0x90, 0x00];
const NOT_FOUND: [u8; 2] = [0x6A, 0x82];

/// The read-only files of an NFC Forum Type 4 tag.
struct Type4 {
    cc: Vec<u8>,
    /// `None` for a card without an NDEF message: it has no such application.
    ndef: Option<Vec<u8>>,
    in_app: bool,
    file: Option<[u8; 2]>,
    reads: u32,
}

impl Type4 {
    fn new(message: Option<Vec<u8>>) -> Self {
        let ndef = message.map(|m| {
            let mut file = (m.len() as u16).to_be_bytes().to_vec();
            file.extend_from_slice(&m);
            file
        });
        let size = (ndef.as_ref().map_or(0, Vec::len) as u16).max(5).to_be_bytes();
        // Mapping 2.0, reads of up to 240 bytes so that each answer is one frame, no writes.
        let cc = vec![
            0x00, 0x0F, 0x20, 0x00, 0xF0, 0x00, 0xF0, 0x04, 0x06, 0xE1, 0x04, size[0], size[1],
            0x00, 0xFF,
        ];
        Self {
            cc,
            ndef,
            in_app: false,
            file: None,
            reads: 0,
        }
    }

    fn select(&mut self, by_name: bool, name: &[u8]) -> [u8; 2] {
        if by_name {
            self.in_app = self.ndef.is_some() && name == NDEF_APP;
            self.file = None;
            return if self.in_app { OK } else { NOT_FOUND };
        }
        match <[u8; 2]>::try_from(name) {
            Ok(id) if self.in_app && (id == CC_FILE || id == NDEF_FILE) => {
                self.file = Some(id);
                OK
            }
            _ => NOT_FOUND,
        }
    }

    fn answer(&mut self, apdu: &[u8]) -> Vec<u8> {
        let status = match *apdu {
            [0x00, 0xA4, how @ (0x00 | 0x04), _, len, ref rest @ ..]
                if rest.len() >= usize::from(len) =>
            {
                self.select(how == 0x04, &rest[..usize::from(len)])
            }
            [0x00, 0xA4, ..] => [0x6A, 0x86],
            [0x00, 0xB0, high, low, len] => {
                let file = match self.file {
                    Some(CC_FILE) => &self.cc[..],
                    Some(_) => self.ndef.as_deref().unwrap_or_default(),
                    None => return vec![0x69, 0x86],
                };
                let from = usize::from(u16::from_be_bytes([high, low]));
                let len = if len == 0 { 256 } else { usize::from(len) };
                if from >= file.len() {
                    [0x6B, 0x00]
                } else {
                    let mut out = file[from..file.len().min(from + len)].to_vec();
                    out.extend_from_slice(&OK);
                    self.reads += 1;
                    return out;
                }
            }
            [0x00, 0xB0, ..] => [0x67, 0x00],
            [0x00, 0xD6, ..] => [0x69, 0x82],
            [0x00, _, ..] => [0x6D, 0x00],
            _ => [0x6E, 0x00],
        };
        status.to_vec()
    }
}

/// The historical bytes of a captured ATS. The bytes before them tell what our chip can do.
fn historical(ats: &[u8]) -> &[u8] {
    let Some(&format) = ats.get(1) else {
        return &[];
    };
    let from = 2 + (format & 0x70).count_ones() as usize;
    ats.get(from..).unwrap_or_default()
}

/// An ISO-DEP link, with the part of an answer that the reader still has to ask for.
struct Link {
    session: PiccSession,
    rest: Vec<u8>,
    block: u8,
    chained: bool,
}

impl Link {
    fn send_next<B: NfcBackend>(&mut self, chip: &mut B) -> bool {
        let len = self.session.max_inf_len().min(self.rest.len());
        let part: Vec<u8> = self.rest.drain(..len).collect();
        self.chained = !self.rest.is_empty();
        let frame = self.session.build_iblock_chunk(self.block, &part, self.chained);
        let sent = chip.target_tx_crc_a(&frame);
        self.session.last_tx = Some((self.block, frame));
        if !self.chained {
            self.session.expected_pcd_bn = self.block ^ 1;
            self.session.awaiting_host_tx = false;
        }
        sent
    }

    /// False when the link is over.
    fn on_frame<B: NfcBackend>(&mut self, chip: &mut B, card: &mut Type4, frame: Vec<u8>) -> bool {
        let next_ack = 0xA2 | (self.block ^ 1);
        if self.chained && frame.first().is_some_and(|pcb| pcb & 0xF7 == next_ack) {
            self.block ^= 1;
            return self.send_next(chip);
        }
        match self.session.on_pcd_frame(chip, frame) {
            None => true,
            Some(Err(_)) => false,
            Some(Ok(apdu)) => {
                self.rest = card.answer(&apdu);
                self.block = self.session.reply_bn & 1;
                self.send_next(chip)
            }
        }
    }
}

enum Memory {
    Type2(Type2),
    Type4 { files: Type4, ats: Vec<u8> },
    None,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// A reader has selected the card.
    pub field: bool,
    /// How often a reader came. It can select the card many times while it is there.
    pub taps: u32,
    pub reads: u32,
    pub writes: u32,
}

pub struct Card {
    id7: bool,
    pt: [u8; 15],
    memory: Memory,
    link: Option<Link>,
    /// The reader has put the card to sleep, so only a wake-up call selects it again.
    halted: bool,
    broken_frames: u32,
    stats: Stats,
}

impl Card {
    /// `None` when the chip cannot show this ID.
    pub fn new(tag: &NfcTag) -> Option<Self> {
        let mode = Mode::of(tag);
        let atqa = if tag.uid.len() == 7 { [0x44, 0x00] } else { [0x04, 0x00] };
        let type4 = matches!(mode, Mode::Type4Ndef | Mode::Type4Plain);
        let sak = if type4 { 0x20 } else { tag.sak.unwrap_or(0) };
        let (id7, pt) = build_pt_a_memory(&tag.uid, tag.atqa.unwrap_or(atqa), sak)?;
        let memory = match mode {
            Mode::Type2 => Memory::Type2(Type2::new(tag)),
            Mode::Type4Ndef | Mode::Type4Plain => Memory::Type4 {
                files: Type4::new(tag_to_ndef(tag).ok()),
                ats: tag.ats.clone().unwrap_or_default(),
            },
            Mode::ClassicId | Mode::TagId | Mode::FelicaId => Memory::None,
        };
        Some(Self {
            id7,
            pt,
            memory,
            link: None,
            halted: false,
            broken_frames: 0,
            stats: Stats::default(),
        })
    }

    /// Back to where a real card goes after an error: to HALT if it came from there, and to IDLE
    /// if not (NTAG213/215/216, 8.4). The chip then answers a new selection by itself, and the
    /// field of the reader can stay on.
    fn deselect<B: NfcBackend>(&mut self, chip: &mut B) {
        self.link = None;
        if self.halted {
            chip.target_sleep();
        } else {
            chip.target_sense();
        }
    }

    fn on_frame<B: NfcBackend>(&mut self, chip: &mut B, frame: Vec<u8>) {
        if self.link.is_none() && frame == HLTA {
            self.halted = true;
            chip.target_note_halted();
            return;
        }
        match &mut self.memory {
            Memory::Type2(card) => {
                let (sent, count) = match card.answer(&frame) {
                    Answer::Data(data) => (chip.target_tx_crc_a(&data), &mut self.stats.reads),
                    Answer::Ack => (chip.target_tx_bits4(ACK), &mut self.stats.writes),
                    Answer::Nack => {
                        chip.target_tx_bits4(NACK);
                        self.deselect(chip);
                        return;
                    }
                };
                *count += u32::from(sent);
                if !sent {
                    // The end of an answer turns the receiver on again, and there was none.
                    chip.target_unmask_rx();
                }
            }
            Memory::Type4 { files, ats } => {
                let open = match (&mut self.link, &frame[..]) {
                    (Some(link), _) => {
                        let open = link.on_frame(chip, files, frame);
                        self.stats.reads = files.reads;
                        open
                    }
                    (None, &[0xE0, param]) => {
                        let mut session = PiccSession::from_rats(&frame, None, false);
                        session.stay = true;
                        (files.in_app, files.file) = (false, None);
                        self.link = Some(Link {
                            session,
                            rest: Vec::new(),
                            block: 0,
                            chained: false,
                        });
                        chip.target_tx_crc_a(&build_ats(historical(ats), fsc_from_code(param >> 4)))
                    }
                    _ => false,
                };
                if !open {
                    // The end of a link has already told the chip what to do.
                    let ended = self.link.take().is_some_and(|l| l.session.released);
                    if !ended {
                        self.deselect(chip);
                    }
                }
            }
            Memory::None => self.deselect(chip),
        }
    }

    fn on_event<B: NfcBackend>(&mut self, chip: &mut B, event: TargetEvent) {
        match event {
            TargetEvent::Idle => {}
            TargetEvent::Activated => {
                self.link = None;
                self.broken_frames = 0;
                self.stats.taps += u32::from(!self.stats.field);
                self.stats.field = true;
            }
            TargetEvent::FieldLost => {
                self.stats.field = false;
                self.halted = false;
                self.deselect(chip);
            }
            TargetEvent::Called => self.deselect(chip),
            TargetEvent::BadFrame => {
                // One is noise, and the reader can ask again.
                self.broken_frames += 1;
                if matches!(self.memory, Memory::None) || self.broken_frames > 1 {
                    self.deselect(chip);
                }
            }
            TargetEvent::RxFrame(frame) => {
                self.broken_frames = 0;
                self.on_frame(chip, frame);
            }
        }
    }

    /// Plays the card while `go` says so, or until Passive. `report` gets the numbers when the
    /// reader is quiet. False when the chip did not start.
    pub fn run<B: NfcBackend>(
        mut self,
        chip: &mut B,
        go: impl Fn() -> bool,
        report: impl Fn(Stats),
    ) -> bool {
        if !chip.target_start_a(self.id7, &self.pt) {
            return false;
        }
        let irq = chip.irq_fd();
        let mut shown = Stats::default();
        let mut heard = Instant::now();
        let mut changed = None;
        while go() && chip.target_listening() {
            match chip.target_poll() {
                TargetEvent::Idle => {
                    let quiet = heard.elapsed() >= QUIET;
                    if quiet {
                        READER.store(false, Ordering::Relaxed);
                    }
                    if self.stats != shown {
                        let since = *changed.get_or_insert_with(Instant::now);
                        if quiet || since.elapsed() >= REPORT_AT_LATEST {
                            report(self.stats);
                            (shown, changed) = (self.stats, None);
                        }
                    }
                    wait(irq);
                }
                event => {
                    heard = Instant::now();
                    READER.store(true, Ordering::Relaxed);
                    self.on_event(chip, event);
                    if self.stats != shown {
                        let since = *changed.get_or_insert_with(Instant::now);
                        if since.elapsed() >= REPORT_AT_LATEST {
                            report(self.stats);
                            (shown, changed) = (self.stats, None);
                        }
                    }
                }
            }
        }
        READER.store(false, Ordering::Relaxed);
        report(self.stats);
        chip.target_stop();
        true
    }
}

/// Until the chip has something to say, or for a short time.
fn wait(irq: Option<RawFd>) {
    let Some(fd) = irq else {
        thread::sleep(Duration::from_millis(2));
        return;
    };
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid `pollfd` that outlives the call.
    if unsafe { libc::poll(&mut p, 1, IDLE_WAIT.as_millis() as i32) } < 0 {
        thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pn532::{MockNfcBackend, MockTargetChannel};
    use crate::st25::target_tests::{on_sim, Reader, SimChip};
    use crate::ENV_LOCK;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::MutexGuard;

    /// Other tests turn Passive on, and that stops the chip.
    fn quiet() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn play(tag: &NfcTag, events: Vec<TargetEvent>) -> (Vec<Vec<u8>>, bool, Stats) {
        let _g = quiet();
        let reader = MockTargetChannel::new(false);
        let mut chip = MockNfcBackend {
            target: reader.clone(),
            ..MockNfcBackend::default()
        };
        for ev in events {
            reader.push_event(ev);
        }
        let last = Cell::new(Stats::default());
        let asleep = Cell::new(false);
        let go = || {
            let st = reader.state.lock().unwrap();
            asleep.set(st.sleeping);
            !st.rx_queue.is_empty()
        };
        let card = Card::new(tag).unwrap();
        assert!(card.run(&mut chip, go, |s| last.set(s)));
        let st = reader.state.lock().unwrap();
        assert!(!st.listening, "the chip stops at the end");
        (st.tx_frames.iter().cloned().collect(), asleep.get(), last.get())
    }

    fn rx(frame: &[u8]) -> TargetEvent {
        TargetEvent::RxFrame(frame.to_vec())
    }

    /// Leaves the channel as it is, for a look at what the card did with the chip.
    fn play_on(tag: &NfcTag, reader: &MockTargetChannel, events: Vec<TargetEvent>) -> usize {
        let _g = quiet();
        let mut chip = MockNfcBackend {
            target: reader.clone(),
            ..MockNfcBackend::default()
        };
        for ev in events {
            reader.push_event(ev);
        }
        let resets = Cell::new(0);
        let go = || {
            let st = reader.state.lock().unwrap();
            resets.set(st.resets);
            !st.rx_queue.is_empty()
        };
        assert!(Card::new(tag).unwrap().run(&mut chip, go, |_| {}));
        resets.get()
    }

    fn ask(tag: &NfcTag, frames: &[&[u8]]) -> Vec<Vec<u8>> {
        let events = frames.iter().flat_map(|f| [TargetEvent::Activated, rx(f)]);
        play(tag, events.collect()).0
    }

    fn ntag215() -> NfcTag {
        let mut pages: Vec<[u8; 4]> = (0..135).map(|i| [i as u8; 4]).collect();
        pages[0] = [0x04, 0xA1, 0xB2, 0x9F];
        pages[1] = [0xC3, 0xD4, 0xE5, 0xF6];
        pages[2] = [0; 4];
        pages[3] = [0xE1, 0x10, 0x3E, 0x00];
        pages[133] = [1, 2, 3, 4];
        pages[134] = [0x80, 0x81, 0, 0];
        NfcTag {
            card_type: "NTAG215".into(),
            uid: vec![0x04, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6],
            atqa: Some([0x44, 0x00]),
            sak: Some(0x00),
            pages,
            pages_total: 135,
            counter: Some(0x0102),
            signature: Some((0..32).collect()),
            ..NfcTag::default()
        }
    }

    #[test]
    fn a_type2_tag_serves_its_whole_memory() {
        let tag = ntag215();
        let got = ask(
            &tag,
            &[
                &[0x60],
                &[0x30, 0],
                &[0x30, 131],
                &[0x3A, 0, 134],
                &[0x39, 2],
                &[0x3C, 0],
                &[0x1B, 1, 2, 3, 4],
            ],
        );
        assert_eq!(got[0], [0x00, 0x04, 0x04, 0x02, 0x01, 0x00, 0x11, 0x03]);
        assert_eq!(got[1], tag.pages[..4].concat());
        // The password reads as zeros, and after the last page comes page 0.
        assert_eq!(got[2], [tag.pages[131], tag.pages[132], [0; 4], [0; 4]].concat());
        assert_eq!(got[3], [&tag.pages[..133].concat()[..], &[0; 8]].concat());
        assert_eq!(got[4], [0x02, 0x01, 0x00]);
        assert_eq!(got[5], (0..32).collect::<Vec<u8>>());
        assert_eq!(got[6], [0x80, 0x81]);
        assert_eq!(ask(&tag, &[&[0x30, 134]])[0][4..], tag.pages[..3].concat());
    }

    #[test]
    fn a_type2_tag_refuses_with_four_bits_and_can_be_selected_again() {
        let tag = ntag215();
        let refused: [&[u8]; 8] = [
            &[0x30, 135],
            &[0x3A, 5, 4],
            &[0x3A, 130, 135],
            &[0x39, 0],
            &[0x1B, 9, 9, 9, 9],
            &[0xA2, 1, 0, 0, 0, 0],
            &[0x1A, 0],
            &[0xE0, 0x80],
        ];
        for frame in refused {
            assert_eq!(ask(&tag, &[frame, &[0x30, 4]])[0], [NACK], "{frame:02X?}");
            assert_eq!(ask(&tag, &[frame, &[0x30, 4]])[1], tag.pages[4..8].concat());
        }
        // An old Ultralight has no version, and it says so.
        let mut old = tag.clone();
        old.card_type = "MIFARE Ultralight / NTAG".into();
        old.pages.truncate(16);
        old.pages_total = 16;
        let got = ask(&old, &[&[0x60], &[0x30, 14]]);
        assert_eq!(got[0], [NACK]);
        assert_eq!(got[1], [old.pages[14], old.pages[15], old.pages[0], old.pages[1]].concat());
    }

    #[test]
    fn a_reader_with_two_passes_gets_everything_and_the_chip_is_never_stopped() {
        let tag = ntag215();
        let reader = MockTargetChannel::new(false);
        let resets = play_on(
            &tag,
            &reader,
            vec![
                TargetEvent::Activated,
                rx(&HLTA),
                TargetEvent::Activated,
                rx(&[0x60]),
                rx(&[0x30, 0]),
                rx(&[0x3A, 0x00, 0x86]),
                rx(&[0x3C, 0x00]),
            ],
        );
        let st = reader.state.lock().unwrap();
        assert_eq!(resets, 0, "a stop would lose the second pass");
        let got: Vec<_> = st.tx_frames.iter().cloned().collect();
        assert_eq!(got.len(), 4);
        assert_eq!(got[0], [0x00, 0x04, 0x04, 0x02, 0x01, 0x00, 0x11, 0x03]);
        assert_eq!(got[1], tag.pages[..4].concat());
        assert_eq!((got[2].len(), &got[2][..532]), (540, &tag.pages[..133].concat()[..]));
        assert_eq!(got[3].len(), 32);
    }

    #[test]
    fn an_answer_that_did_not_go_out_leaves_the_receiver_on() {
        let reader = MockTargetChannel::new(false);
        reader.state.lock().unwrap().refuse_tx = 2;
        let write = [0xA2, 20, 9, 8, 7, 6];
        let events = vec![TargetEvent::Activated, rx(&[0x60]), rx(&write), rx(&[0x60])];
        play_on(&ntag215(), &reader, events);
        let st = reader.state.lock().unwrap();
        assert_eq!((st.unmasked, st.tx_frames.len()), (2, 1));
    }

    #[test]
    fn a_dump_with_only_the_family_name_still_has_a_version() {
        for (total, product, storage) in
            [(20, 3, 0x0B), (41, 3, 0x0E), (45, 4, 0x0F), (135, 4, 0x11), (231, 4, 0x13)]
        {
            let mut tag = ntag215();
            tag.card_type = "NTAG/Ultralight".into();
            tag.pages.resize(total, [0; 4]);
            tag.pages_total = total;
            let got = &ask(&tag, &[&[0x60]])[0];
            assert_eq!((got[2], got[6]), (product, storage), "{total} pages");
        }
        let mut other = ntag215();
        other.card_type = "NTAG I2C plus 1K".into();
        assert_eq!(ask(&other, &[&[0x60]])[0], [NACK]);
        other.card_type = "MIFARE Ultralight C".into();
        other.pages_total = 48;
        assert_eq!(ask(&other, &[&[0x60]])[0], [NACK]);
    }

    #[test]
    fn a_write_changes_only_the_copy() {
        let tag = ntag215();
        let got = ask(&tag, &[&[0xA2, 20, 9, 8, 7, 6], &[0x30, 20]]);
        assert_eq!(got[0], [ACK]);
        assert_eq!(got[1][..4], [9, 8, 7, 6]);
        assert_eq!(tag.pages[20], [20; 4]);

        // Lock bits can be set, and then the page keeps its value.
        let got = ask(
            &tag,
            &[&[0xA2, 2, 0xFF, 0xFF, 0x20, 0], &[0xA2, 5, 1, 1, 1, 1], &[0x30, 2]],
        );
        assert_eq!((&got[0][..], &got[1][..]), (&[ACK][..], &[NACK][..]));
        assert_eq!(got[2][..4], [0, 0, 0x20, 0]);
        assert_eq!(got[2][12..], tag.pages[5]);
    }

    #[test]
    fn a_reader_can_come_back_without_a_new_field() {
        let mut short = ntag215();
        short.uid.truncate(4);
        for tag in [ntag215(), short] {
            let id7 = tag.uid.len() == 7;
            let card = Card::new(&tag).unwrap();
            assert_eq!((card.id7, &card.pt[..tag.uid.len()]), (id7, &tag.uid[..]));

            let (_, asleep, _) = play(&tag, vec![TargetEvent::Activated, rx(&HLTA)]);
            assert!(asleep, "HLTA puts the card to sleep and the field stays on");
            let (got, _, stats) = play(
                &tag,
                vec![
                    TargetEvent::Activated,
                    rx(&[0x30, 0]),
                    rx(&HLTA),
                    TargetEvent::Activated,
                    rx(&[0x3A, 4, 5]),
                    TargetEvent::FieldLost,
                    TargetEvent::Activated,
                ],
            );
            assert_eq!(got.len(), 2);
            let want = Stats {
                field: true,
                taps: 2,
                reads: 2,
                writes: 0,
            };
            assert_eq!(stats, want, "one reader is one tap");
        }
    }

    fn badge() -> NfcTag {
        NfcTag {
            card_type: "MIFARE Classic 1K".into(),
            uid: vec![0xDE, 0xAD, 0xBE, 0xEF],
            atqa: Some([0x04, 0x00]),
            sak: Some(0x08),
            ..NfcTag::default()
        }
    }

    #[test]
    fn a_badge_stays_silent_and_waits_for_the_next_call() {
        // A Crypto1 login, a sleep, and a call that arrives while the card is selected.
        let (got, asleep, _) = play(&badge(), vec![TargetEvent::Activated, rx(&[0x60, 0x00])]);
        assert!(got.is_empty() && !asleep);
        let (got, asleep, stats) = play(
            &badge(),
            vec![TargetEvent::Activated, rx(&HLTA), TargetEvent::Activated, TargetEvent::BadFrame],
        );
        assert!(got.is_empty() && asleep, "it was asleep before, so it is again");
        assert_eq!((stats.taps, stats.reads), (1, 0));
    }

    fn type4(message: &[u8]) -> NfcTag {
        NfcTag {
            uid: vec![0x04, 1, 2, 3, 4, 5, 6],
            sak: Some(0x20),
            ats: Some(vec![0x06, 0x75, 0x77, 0x81, 0x02, 0x80]),
            ndef_raw: message.to_vec(),
            ..NfcTag::default()
        }
    }

    fn uri(len: usize) -> Vec<u8> {
        let mut msg = vec![0xC1, 0x01];
        msg.extend_from_slice(&(len as u32 + 1).to_be_bytes());
        msg.extend_from_slice(b"U\x04");
        msg.extend((0..len).map(|i| b'a' + (i % 26) as u8));
        msg
    }

    /// Sends APDUs in I-blocks of an ISO-DEP link, with the right block numbers.
    fn apdus(tag: &NfcTag, list: &[&[u8]]) -> Vec<Vec<u8>> {
        let mut events = vec![TargetEvent::Activated, rx(&[0xE0, 0x80])];
        for (i, apdu) in list.iter().enumerate() {
            events.push(rx(&[&[0x02 | (i as u8 & 1)], *apdu].concat()));
        }
        play(tag, events).0
    }

    const SELECT_APP: [u8; 13] =
        [0x00, 0xA4, 0x04, 0x00, 0x07, 0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x01, 0x00];

    #[test]
    fn a_type4_tag_serves_its_ndef_file() {
        let msg = uri(30);
        let got = apdus(
            &type4(&msg),
            &[
                &[0x00, 0xB0, 0, 0, 2],
                &SELECT_APP,
                &[0x00, 0xA4, 0x00, 0x0C, 2, 0xE1, 0x03],
                &[0x00, 0xB0, 0, 0, 15],
                &[0x00, 0xA4, 0x00, 0x0C, 2, 0xE1, 0x04],
                &[0x00, 0xB0, 0, 0, 2],
                &[0x00, 0xB0, 0, 2, 0xF0],
                &[0x00, 0xB0, 1, 0, 1],
                &[0x00, 0xD6, 0, 0, 1, 0],
                &[0x00, 0xA4, 0x00, 0x0C, 2, 0xE1, 0x05],
                &[0x90, 0x60, 0, 0, 0],
            ],
        );
        assert_eq!(got[0], [0x06, 0x78, 0x80, 0x81, 0x02, 0x80], "ATS with its historical byte");
        let block = |i: usize| (got[i + 1][0], &got[i + 1][1..]);
        assert_eq!(block(0), (0x02, &[0x69, 0x86][..]), "no file is open");
        assert_eq!(block(1), (0x03, &OK[..]));
        assert_eq!(block(2).1, OK);
        let size = (msg.len() + 2) as u8;
        let cc = [0, 15, 0x20, 0, 0xF0, 0, 0xF0, 4, 6, 0xE1, 4, 0, size, 0, 0xFF, 0x90, 0];
        assert_eq!(block(3).1, cc);
        assert_eq!(block(5).1, [0, msg.len() as u8, 0x90, 0x00]);
        assert_eq!(block(6).1, [&msg[..], &OK].concat());
        assert_eq!(block(7).1, [0x6B, 0x00]);
        assert_eq!(block(8).1, [0x69, 0x82], "read only");
        assert_eq!(block(9).1, NOT_FOUND);
        assert_eq!(block(10).1, [0x6E, 0x00]);
    }

    #[test]
    fn a_long_answer_goes_out_in_parts_and_a_lost_part_again() {
        let msg = uri(300);
        let events = vec![
            TargetEvent::Activated,
            // Frames of up to 64 bytes.
            rx(&[0xE0, 0x50]),
            rx(&[&[0x02][..], &SELECT_APP].concat()),
            rx(&[0x03, 0x00, 0xA4, 0x00, 0x0C, 2, 0xE1, 0x04]),
            rx(&[0x02, 0x00, 0xB0, 0, 2, 0x64]),
            rx(&[0xB2]),
            rx(&[0xA3]),
            rx(&[0x02, 0x00, 0xB0, 0, 0, 2]),
            rx(&[0xC2]),
        ];
        let (got, asleep, stats) = play(&type4(&msg), events);
        let (first, second) = (&got[3], &got[5]);
        assert_eq!((first[0], first.len()), (0x12, 62));
        assert_eq!(&got[4], first, "the reader did not get it");
        assert_eq!(second[0], 0x03);
        assert_eq!([&first[1..], &second[1..]].concat(), [&msg[..100], &OK].concat());
        // The next block number follows the last part.
        assert_eq!(got[6], [0x02, (msg.len() >> 8) as u8, msg.len() as u8, 0x90, 0x00]);
        assert_eq!(got[7], [0xC2]);
        assert!(asleep, "DESELECT leaves the chip ready for a wake-up");
        assert_eq!((stats.taps, stats.reads), (1, 2));
    }

    #[test]
    fn noise_does_not_end_a_link_but_a_new_call_does() {
        let start = [TargetEvent::Activated, rx(&[0xE0, 0x80])];
        let read = rx(&[&[0x02][..], &SELECT_APP].concat());
        let run = |between: &[TargetEvent]| {
            let events = start.iter().chain(between).chain([&read]).cloned();
            play(&type4(&uri(3)), events.collect()).0.len()
        };
        assert_eq!(run(&[TargetEvent::BadFrame]), 2);
        assert_eq!(run(&[TargetEvent::BadFrame, TargetEvent::BadFrame]), 1);
        assert_eq!(run(&[TargetEvent::Called]), 1);
    }

    /// The card on the real driver, with a simulated chip and reader.
    fn on_chip(tag: &NfcTag, script: Vec<Reader>) -> (Vec<Vec<u8>>, Rc<RefCell<SimChip>>) {
        let _g = quiet();
        let (chip, mut st25) = on_sim();
        let mut ready = Some(script);
        let start = Instant::now();
        let go = || {
            let mut chip = chip.borrow_mut();
            if let Some(script) = ready.take() {
                chip.play(script);
            }
            assert!(start.elapsed() < Duration::from_secs(5), "the reader waits: {chip:?}");
            !chip.finished()
        };
        let go = RefCell::new(go);
        assert!(Card::new(tag).unwrap().run(&mut st25, || go.borrow_mut()(), |_| {}));
        let answers = chip.borrow_mut().take_answers();
        (answers, chip)
    }

    fn sends(frames: impl IntoIterator<Item = Vec<u8>>) -> impl Iterator<Item = Reader> {
        frames.into_iter().map(Reader::Sends)
    }

    fn without_crc(answers: &[Vec<u8>]) -> Vec<&[u8]> {
        answers.iter().map(|a| if a.len() > 1 { &a[..a.len() - 2] } else { a }).collect()
    }

    /// The frames of `mf_ultralight_poller.c`: it asks for each page alone and keeps only the
    /// first one of an answer.
    fn flipper_reads(pages: u8) -> Vec<Reader> {
        let mut script = vec![Reader::Selects];
        script.extend(sends([vec![0x30, 0], HLTA.to_vec()]));
        script.push(Reader::Selects);
        script.extend(sends([vec![0x60], vec![0x3C, 0]]));
        script.extend(sends((0..pages).map(|page| vec![0x30, page])));
        // CHECK_TEARING_EVENT, which an NTAG does not have.
        script.extend(sends([vec![0x3E, 2]]));
        script.push(Reader::Selects);
        script.extend(sends([vec![0x1B, 0xFF, 0xFF, 0xFF, 0xFF], HLTA.to_vec()]));
        script
    }

    /// What a Flipper Zero shows after `flipper_reads`.
    fn flipper_got(answers: &[Vec<u8>], pages: usize) -> Vec<[u8; 4]> {
        let got = without_crc(answers);
        assert_eq!(got.len(), pages + 5);
        assert_eq!((got[1].len(), got[2].len()), (8, 32), "it stops without these two");
        assert_eq!((got[pages + 3], got[pages + 4]), (&[NACK][..], &[0, 0][..]));
        got[3..pages + 3].iter().map(|a| a[..4].try_into().unwrap()).collect()
    }

    #[test]
    fn a_flipper_zero_reads_every_page_though_each_command_comes_at_once() {
        let mut tag = ntag215();
        (tag.pages[133], tag.pages[134]) = ([0; 4], [0; 4]);
        let (answers, chip) = on_chip(&tag, flipper_reads(135));
        assert_eq!(flipper_got(&answers, 135), tag.pages);
        // Only the last answer before each HLTA or refusal has no command behind it.
        assert!(chip.borrow().together >= 135, "{}", chip.borrow().together);
    }

    #[test]
    fn two_passes_a_refusal_and_a_fast_read_lose_no_frame() {
        let tag = ntag215();
        let mut script = vec![Reader::Selects, Reader::Sends(HLTA.to_vec()), Reader::Selects];
        script.extend(sends([vec![0x60], vec![0x3C, 0], vec![0x39, 0]]));
        script.push(Reader::Selects);
        script.extend(sends([vec![0x39, 1]]));
        script.push(Reader::Selects);
        script.extend(sends([vec![0x39, 2]]));
        script.extend(sends((0..34).map(|i| vec![0x30, i * 4])));
        script.extend(sends([vec![0x3A, 0x00, 0x86], vec![0x30, 0]]));
        let (answers, _) = on_chip(&tag, script);
        let got = without_crc(&answers);
        assert_eq!(got.len(), 41);
        assert_eq!((got[2], got[3], got[4]), (&[NACK][..], &[NACK][..], &[2, 1, 0][..]));
        let seen = [&tag.pages[..133].concat()[..], &[0; 8]].concat();
        assert_eq!(got[5..39].concat()[..540], seen);
        assert_eq!(got[5..39].concat()[540..], tag.pages[0], "after the last page comes page 0");
        assert_eq!(got[39], seen);
        assert_eq!(got[40], tag.pages[..4].concat());
    }

    #[test]
    fn a_disturbed_command_can_be_sent_again_and_a_call_starts_again() {
        let tag = ntag215();
        let (answers, chip) = on_chip(
            &tag,
            vec![
                Reader::Selects,
                Reader::SendsBadly(vec![0x30, 4]),
                Reader::Sends(vec![0x30, 4]),
            ],
        );
        assert_eq!(without_crc(&answers), [tag.pages[4..8].concat()]);
        assert_eq!(chip.borrow().stops, 0);
        let again = vec![Reader::Selects, Reader::Calls, Reader::Selects, Reader::Sends(vec![0x60])];
        assert_eq!(on_chip(&tag, again).0.len(), 1);
    }

    const EIGHT_PAGES: &str = "Filetype: Flipper NFC device\nVersion: 4\n\
        Device type: NTAG/Ultralight\nUID: 04 A1 B2 C3 D4 E5 F6\nATQA: 44 00\nSAK: 00\n\
        NTAG/Ultralight type: NTAG215\nPages total: 135\nPages read: 8\n\
        Page 0: 04 A1 B2 9F\nPage 1: C3 D4 E5 F6\nPage 2: 04 48 00 00\nPage 3: E1 10 3E 00\n\
        Page 4: 01 02 03 04\nPage 5: 05 06 07 08\nPage 6: 09 0A 0B 0C\nPage 7: 0D 0E 0F 10\n";

    #[test]
    fn a_dump_of_eight_pages_makes_a_whole_tag_that_needs_no_password() {
        let short = crate::nfc_fmt::parse_flipper_nfc(EIGHT_PAGES).unwrap();
        assert_eq!((short.pages.len(), short.pages_total), (8, 135));
        // A Flipper Zero writes a line for each page that it did not get too, and makes up the
        // two pages that would say where a password is needed.
        let mut lines = EIGHT_PAGES.to_string();
        for page in 8..135 {
            let made_up = match page {
                131 => "00 00 00 08",
                132 => "80 00 00 00",
                _ => "00 00 00 00",
            };
            lines.push_str(&format!("Page {page}: {made_up}\n"));
        }
        let long = crate::nfc_fmt::parse_flipper_nfc(&lines).unwrap();
        assert_eq!((long.pages.len(), long.pages_read()), (135, 8));
        for tag in [short, long] {
            assert_eq!(memory_text(&tag).as_deref(), Some("8/135 pages (padded)"));
            let (answers, _) = on_chip(&tag, flipper_reads(135));
            let got = flipper_got(&answers, 135);
            assert_eq!(got[..8], tag.pages[..8]);
            assert_eq!(got[8..130], [[0; 4]; 122]);
            let end = [[0, 0, 0, 0xBD], [4, 0, 0, 0xFF], [0, 5, 0, 0], [0; 4], [0; 4]];
            assert_eq!(got[130..], end, "AUTH0 is FF: no page needs a password");
        }
    }

    #[test]
    fn every_chip_ends_like_a_new_one() {
        for (total, lock, cfg0) in [
            (20, None, 0x00),
            (41, Some(36), 0x00),
            (45, Some(40), 0x04),
            (135, Some(130), 0x04),
            (231, Some(226), 0x04),
        ] {
            let mut tag = ntag215();
            tag.card_type = if cfg0 == 4 { "NTAG" } else { "MIFARE Ultralight" }.into();
            tag.pages.truncate(5);
            tag.pages_total = total;
            (tag.signature, tag.counter) = (None, None);
            let Some((version, pages)) = type2_chip(&tag) else { panic!("{total}") };
            assert_eq!(pages, total);
            let mut card = Type2::new(&tag);
            assert_eq!((card.pages.len(), card.version), (total, Some(version)));
            assert_eq!(card.pages[total - 4], [cfg0, 0, 0, 0xFF], "{total}");
            assert_eq!(card.pages[total - 3], [0, 5, 0, 0]);
            let locks: Vec<_> = (0..total).filter(|p| card.pages[*p] == [0, 0, 0, 0xBD]).collect();
            assert_eq!(locks, Vec::from_iter(lock));
            assert_eq!(card.answer(&[0x3C, 0]), Answer::Data(vec![0; 32]));
            assert_eq!(card.answer(&[0x39, 2]), Answer::Nack, "the counter is off");
            card.pages[total - 3][0] = 0x10;
            assert_eq!(card.answer(&[0x39, 2]), Answer::Data(vec![0; 3]));
        }
        // A file with almost nothing in it.
        let mut tiny = ntag215();
        (tiny.card_type, tiny.pages_total) = ("MIFARE Ultralight".into(), 1);
        tiny.pages.truncate(1);
        assert_eq!(Type2::new(&tiny).answer(&[0xA2, 3, 1, 1, 1, 1]), Answer::Ack);
    }

    #[test]
    fn numbers_wait_until_the_reader_is_quiet() {
        let _g = quiet();
        let reader = MockTargetChannel::new(false);
        let mut chip = MockNfcBackend {
            target: reader.clone(),
            ..MockNfcBackend::default()
        };
        let start = Instant::now();
        let reads = Cell::new(0);
        let was_here = Cell::new(false);
        let go = || {
            was_here.set(was_here.get() || reader_is_here());
            // A command every 5 ms, and then none.
            let at = start.elapsed();
            if at < Duration::from_millis(200) && at.as_millis() / 5 >= u128::from(reads.get()) {
                reader.push_event(TargetEvent::Activated);
                reader.push_event(rx(&[0x30, 0]));
                reads.set(reads.get() + 1);
            }
            at < Duration::from_millis(700)
        };
        let told = RefCell::new(Vec::new());
        let report = |s: Stats| {
            assert!(was_here.get() && !reader_is_here());
            told.borrow_mut().push((start.elapsed(), s.reads));
        };
        assert!(Card::new(&ntag215()).unwrap().run(&mut chip, go, report));
        let told = told.into_inner();
        assert_eq!(told.len(), 2, "one time for the numbers, and at the end: {told:?}");
        assert!(told[0].0 >= Duration::from_millis(500), "{told:?}");
        assert!(reads.get() > 10 && told.iter().all(|t| t.1 == reads.get()), "{told:?}");
    }

    #[test]
    fn the_mode_says_what_a_reader_gets() {
        let says = |tag: &NfcTag| (Mode::text(tag), memory_text(tag).unwrap_or_default());
        assert_eq!(says(&ntag215()), ("Full Type 2 Memory", "135/135 pages".into()));
        let mut partly = ntag215();
        partly.pages.truncate(12);
        assert_eq!(says(&partly), ("Type 2 Memory", "12/135 pages (padded)".into()));
        let mut holes = ntag215();
        holes.pages_missing = (20..100).collect();
        assert_eq!(says(&holes), ("Type 2 Memory", "55/135 pages (padded)".into()));
        holes.pages_missing = vec![133, 134];
        // Nobody can read the password.
        assert_eq!(says(&holes), ("Full Type 2 Memory", "133/135 pages".into()));
        assert_eq!(memory_text(&badge()), None);
        let felica = NfcTag { protocol: NfcProtocol::NfcF, ..NfcTag::default() };
        assert_eq!(Mode::of(&felica), Mode::FelicaId);
        assert_eq!(Mode::of(&type4(&uri(3))), Mode::Type4Ndef);
        assert_eq!(Mode::of(&type4(&[])), Mode::Type4Plain);
        let mut file = crate::nfc_fmt::parse_ndef_bytes(&uri(3)).unwrap();
        file.source_file = Some("badge.NDEF".into());
        assert_eq!(Mode::of(&file), Mode::Type4Ndef);
        assert_eq!(Card::new(&file).unwrap().pt[13], 0x20);

        for sak in [0x08, 0x09, 0x18] {
            let mut card = badge();
            card.sak = Some(sak);
            assert_eq!(Mode::of(&card), Mode::ClassicId);
            assert_eq!(as_type4(&card), None, "it has no NDEF message");
            card.ndef_raw = uri(5);
            let t4 = as_type4(&card).unwrap();
            assert_eq!((Mode::of(&t4), &t4.uid), (Mode::Type4Ndef, &card.uid));
            assert_eq!(Card::new(&t4).unwrap().pt[10..13], [0x04, 0x00, 0x20]);
        }
        assert_eq!(as_type4(&ntag215()), None);
        let mut id = badge();
        id.uid.truncate(3);
        assert!(Card::new(&id).is_none());
    }
}
