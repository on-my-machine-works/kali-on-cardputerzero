//! What a reader and an emulated card said to each other, and how fast the card was.
//!
//! The memory is there before the reader comes, and the text is made after it has gone: a reader
//! waits only 4.4 ms for an answer.

use std::fmt;

use crate::io::monotonic_ns;

pub const EVENTS: usize = 256;
const SHOWN_BYTES: usize = 8;
/// How long a Flipper Zero waits for the answer of a Type 2 tag: 60000 / 13.56 MHz.
const READER_WAITS_US: u32 = 4_425;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    None,
    Selected,
    /// REQA or WUPA while the card was selected.
    Called,
    BadFrame,
    FieldLost,
    Sent,
    /// The reader did not wait, or the field was gone.
    NotSent,
}

/// Why the driver did not give a frame of the reader to the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    Empty,
    Crc,
    Parity,
    Framing,
    PartOfAByte,
    NotSelected,
    FieldGone,
}

impl Lost {
    fn label(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Crc => "crc",
            Self::Parity => "parity",
            Self::Framing => "framing",
            Self::PartOfAByte => "part of a byte",
            Self::NotSelected => "not selected",
            Self::FieldGone => "field gone",
        }
    }
}

/// Where the driver put the card after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rest {
    #[default]
    Stays,
    Idle,
    Halt,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Selected => "selected",
            Self::Called => "called again",
            Self::BadFrame => "bad frame",
            Self::FieldLost => "field lost",
            Self::Sent => "answered",
            Self::NotSent => "not sent",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Event {
    /// When the interrupt came, from the start of the trace.
    pub at_us: u32,
    /// The time until the driver had read the interrupt.
    pub woke_us: u32,
    pub irqs: u32,
    /// The two status registers of the FIFO, for each frame that the chip reported.
    pub fifo: Option<[u8; 2]>,
    pub lost: Option<Lost>,
    pub rx_len: u16,
    pub rx: [u8; SHOWN_BYTES],
    pub tx_len: u16,
    /// The time from the interrupt to the start of the answer, and to its end.
    pub answer_us: u32,
    pub done_us: u32,
    pub action: Action,
    pub rest: Rest,
}

pub struct Trace {
    start_ns: u64,
    seen: usize,
    /// The newest `EVENTS` of them.
    ring: Box<[Event; EVENTS]>,
}

impl Default for Trace {
    fn default() -> Self {
        Self {
            start_ns: monotonic_ns(),
            seen: 0,
            ring: Box::new([Event::default(); EVENTS]),
        }
    }
}

impl Trace {
    fn since_start(&self) -> u32 {
        (monotonic_ns().saturating_sub(self.start_ns) / 1000) as u32
    }

    /// `edge_ns` is when the kernel saw the interrupt. It is not known when the driver found the
    /// interrupt before it had to wait for one.
    pub(crate) fn interrupt(&mut self, edge_ns: Option<u64>, irqs: u32) {
        let now = self.since_start();
        let edge = edge_ns.map(|ns| (ns.saturating_sub(self.start_ns) / 1000) as u32);
        let at_us = edge.unwrap_or(now).min(now);
        self.ring[self.seen % EVENTS] = Event {
            at_us,
            woke_us: now - at_us,
            irqs,
            ..Event::default()
        };
        self.seen += 1;
    }

    fn last(&mut self) -> &mut Event {
        &mut self.ring[self.seen.saturating_sub(1) % EVENTS]
    }

    pub(crate) fn frame(&mut self, frame: &[u8], fifo: [u8; 2]) {
        let last = self.last();
        last.fifo = Some(fifo);
        last.rx_len = frame.len() as u16;
        let n = frame.len().min(SHOWN_BYTES);
        last.rx[..n].copy_from_slice(&frame[..n]);
    }

    pub(crate) fn action(&mut self, action: Action) {
        self.last().action = action;
    }

    pub(crate) fn lost(&mut self, why: Lost) {
        self.last().lost = Some(why);
    }

    pub(crate) fn rest(&mut self, rest: Rest) {
        self.last().rest = rest;
    }

    pub(crate) fn answer_starts(&mut self, len: usize) {
        let now = self.since_start();
        let last = self.last();
        last.tx_len = len as u16;
        last.answer_us = now.saturating_sub(last.at_us);
        last.action = Action::NotSent;
    }

    pub(crate) fn answer_ended(&mut self) {
        let now = self.since_start();
        let last = self.last();
        last.done_us = now.saturating_sub(last.at_us);
        last.action = Action::Sent;
    }

    pub fn seen(&self) -> usize {
        self.seen
    }

    /// From the oldest to the newest.
    pub fn events(&self) -> impl Iterator<Item = &Event> {
        let from = self.seen.saturating_sub(EVENTS);
        (from..self.seen).map(|i| &self.ring[i % EVENTS])
    }
}

fn irq_names(irqs: u32) -> String {
    let names = [
        (0x2000_0000, "RXS"),
        (0x1000_0000, "RXE"),
        (0x0800_0000, "TXE"),
        (0x0010_0000, "EON"),
        (0x0008_0000, "EOF"),
        (0x0000_8000, "CRC"),
        (0x0000_4000, "PAR"),
        (0x0000_2000, "ERR2"),
        (0x0000_1000, "ERR1"),
        (0x0000_0002, "WU_A*"),
        (0x0000_0001, "WU_A"),
    ];
    let known: Vec<_> = names.iter().filter(|(bit, _)| irqs & bit != 0).map(|n| n.1).collect();
    known.join("+")
}

fn ms(us: u32) -> String {
    format!("{}.{:03}", us / 1000, us % 1000)
}

impl fmt::Display for Trace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.seen == 0 {
            return write!(f, "No reader came.");
        }
        let skipped = self.seen.saturating_sub(EVENTS);
        if skipped > 0 {
            writeln!(f, "The first {skipped} events are not shown.")?;
        }
        writeln!(
            f,
            "{:>10}  {:<14} {:>4} {:<2} {:<26} {:<18} {:>6} {:>9} {:>9}",
            "at ms", "interrupts", "fifo", "s2", "reader sent", "card", "bytes", "after ms", "end ms"
        )?;
        for e in self.events() {
            let shown = usize::from(e.rx_len).min(SHOWN_BYTES);
            let mut rx: Vec<String> = e.rx[..shown].iter().map(|b| format!("{b:02X}")).collect();
            if usize::from(e.rx_len) > shown {
                rx.push("..".into());
            }
            let mut rx = rx.join(" ");
            let [s1, s2] = e.fifo.unwrap_or_default();
            if let Some(why) = e.lost {
                rx = match why {
                    Lost::Empty => format!("drop: empty s1={s1:02X} s2={s2:02X}"),
                    _ => format!("drop: {} [{rx}]", why.label()),
                };
            }
            let answered = e.tx_len > 0;
            let rest = match e.rest {
                Rest::Stays => "",
                Rest::Idle => " > IDLE",
                Rest::Halt => " > HALT",
            };
            writeln!(
                f,
                "{:>10}  {:<14} {:>4} {:<2} {rx:<26} {:<18} {:>6} {:>9} {:>9}",
                ms(e.at_us),
                irq_names(e.irqs),
                e.fifo.map_or(String::new(), |_| e.rx_len.to_string()),
                e.fifo.map_or(String::new(), |_| format!("{s2:02X}")),
                format!("{}{rest}", e.action.label()),
                if answered { e.tx_len.to_string() } else { String::new() },
                if answered { ms(e.answer_us) } else { String::new() },
                if e.done_us > 0 { ms(e.done_us) } else { String::new() },
            )?;
        }
        let answers = || self.events().filter(|e| e.tx_len > 0);
        let slowest = answers().map(|e| e.answer_us).max().unwrap_or(0);
        let late = answers().filter(|e| e.answer_us > READER_WAITS_US).count();
        write!(
            f,
            "{} events, {} answers. The slowest began after {} ms. {late} came after the {} ms that a Flipper Zero waits.",
            self.seen,
            answers().count(),
            ms(slowest),
            ms(READER_WAITS_US),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_events_and_says_what_is_late() {
        let mut trace = Trace::default();
        assert_eq!(trace.to_string(), "No reader came.");
        trace.start_ns -= 1_000_000_000;
        let start = trace.start_ns;
        for i in 0..EVENTS + 3 {
            trace.interrupt(Some(start + i as u64 * 1000), 0x1000_0000);
            trace.frame(&[0x30, i as u8], [2, 0]);
        }
        assert_eq!((trace.seen(), trace.events().count()), (259, EVENTS));
        assert_eq!(trace.events().next().unwrap().at_us, 3);
        trace.answer_starts(16);
        assert_eq!(trace.events().last().unwrap().action, Action::NotSent);
        trace.answer_ended();
        trace.last().answer_us = 4_600;
        let text = trace.to_string();
        assert!(text.starts_with("The first 3 events are not shown.\n"), "{text}");
        let line = text.lines().rfind(|l| l.contains("answered")).unwrap();
        assert!(line.contains("RXE") && line.contains("30 02") && line.contains("4.600"), "{line}");
        assert!(text.ends_with("1 came after the 4.425 ms that a Flipper Zero waits."), "{text}");
    }

    #[test]
    fn an_edge_that_nobody_saw_counts_from_the_read() {
        let mut trace = Trace::default();
        trace.interrupt(None, 0x1800_0001);
        let e = *trace.events().next().unwrap();
        assert_eq!(e.woke_us, 0);
        assert_eq!(irq_names(e.irqs), "RXE+TXE+WU_A");
        trace.frame(&[0; 9], [9, 0]);
        assert!(trace.to_string().contains("   9 00 00 00 00 00 00 00 00 00 .."), "{trace}");
    }
}
