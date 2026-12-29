//! Listens for OOK bursts. The slicer of the CC1101 never rests: an empty band is 20,000 to
//! 26,000 edges per second, and they come back in each long gap of a signal. The RSSI only tells
//! whether the carrier is on right now, and OOK is off for half of the time. So the timing of
//! the edges says what belongs to a signal, and one strong reading near it opens a burst.
//!
//! Each access to the bus is noise for the receiver too. The gain follows it, and a quiet time
//! after many accesses then looks like long marks. So an empty band gets one reading per look.

use std::collections::VecDeque;
use std::time::Duration;

use cz_cap::io::{GpioV2LineEvent, GPIO_EVENT_RISING};

use crate::ook::{OokSegmenter, PulsePair, MIN_TE_US};

/// Between two looks. The kernel keeps up to 1,024 edges, which is 40 ms of noise.
const TICK: Duration = Duration::from_millis(4);
/// 2.6 ms together: a mark and the longest data gap of the usual remotes and sensors.
const RSSI_RETRIES: u32 = 13;
const RSSI_RETRY_PAUSE: Duration = Duration::from_micros(200);
/// What a burst gets from before the first strong reading, and from before the look that should
/// have made it, because a redraw of the display can keep the bus for 30 ms.
const EARLY_NS: u64 = 25_000_000;
const EARLY_PULSES: usize = 96;
/// A carrier without data does not keep a burst open.
const MAX_UNDECIDED_NS: u64 = 30_000_000;
/// A strong burst is this far above the gate.
const STRONG_DB: i16 = 4;

pub(crate) trait Air {
    fn now_ns(&self) -> u64;
    fn pause(&mut self, time: Duration);
    fn rssi_dbm(&mut self) -> i16;
    /// Adds up to 64 edges to `out`. `false` when no more wait.
    fn read_edges(&mut self, out: &mut Vec<GpioV2LineEvent>) -> Result<bool, String>;
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Edge {
    ns: u64,
    rising: bool,
}

/// Takes the edges of a signal out of the noise around it and in its gaps.
///
/// One of nine intervals of noise is `MIN_TE_US` or longer, and some last for milliseconds. But
/// in 12 s of it, no 10 of them came in a row. In a signal, only a glitch is shorter.
#[derive(Default)]
struct Sorter {
    in_signal: bool,
    /// How much the edges in `open` look like a change.
    sum: u32,
    open: Vec<Edge>,
    last_ns: Option<u64>,
    /// The start of a mark that has not ended yet.
    rise: Option<Edge>,
}

impl Sorter {
    /// So many long intervals more than three times the short ones.
    const TO_SIGNAL: u32 = 10;
    /// Three short intervals in a row.
    const TO_NOISE: u32 = 9;

    /// Adds the edges of whole marks to `out`.
    fn push(&mut self, edge: Edge, out: &mut Vec<Edge>) {
        let Some(last_ns) = self.last_ns.replace(edge.ns) else {
            self.open.push(edge);
            return;
        };
        let is_long = edge.ns.saturating_sub(last_ns) / 1_000 >= u64::from(MIN_TE_US);
        self.sum = match (self.in_signal, is_long) {
            (true, true) => self.sum.saturating_sub(2),
            (false, true) => self.sum + 1,
            (true, false) => self.sum + 3,
            (false, false) => self.sum.saturating_sub(3),
        };
        if self.sum == 0 {
            self.settle(out);
        }
        self.open.push(edge);
        if self.in_signal && self.sum >= Self::TO_NOISE {
            self.in_signal = false;
            self.sum = 0;
            self.rise = None;
            self.open.drain(..self.open.len() - 1);
        } else if !self.in_signal && self.sum >= Self::TO_SIGNAL {
            self.in_signal = true;
            self.sum = 0;
        }
        if self.in_signal && self.sum == 0 {
            self.settle(out);
        }
    }

    fn settle(&mut self, out: &mut Vec<Edge>) {
        for edge in self.open.drain(..).filter(|_| self.in_signal) {
            if edge.rising {
                self.rise.get_or_insert(edge);
            } else if let Some(rise) = self.rise.take() {
                out.extend([rise, edge]);
            }
        }
    }
}

pub(crate) struct Caught {
    pub peak_dbm: i16,
    /// Well above the gate, where no noise gets to.
    pub is_strong: bool,
    pub pulses: Vec<PulsePair>,
}

/// What one look leaves for the next.
#[derive(Default)]
pub struct Listener {
    seg: OokSegmenter,
    sorter: Sorter,
    events: Vec<GpioV2LineEvent>,
    /// Edges of a signal without a strong reading so far.
    early: VecDeque<Edge>,
    strong: Option<(u64, i16)>,
    last_look_ns: u64,
    last_dbm: Option<i16>,
}

impl Listener {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn poll(
        &mut self,
        air: &mut impl Air,
        squelch_dbm: i16,
    ) -> Result<Vec<Caught>, String> {
        air.pause(TICK);
        self.events.clear();
        while air.read_edges(&mut self.events)? {}
        let mut signal = Vec::new();
        for e in &self.events {
            let edge = Edge {
                ns: e.timestamp_ns,
                rising: e.id == GPIO_EVENT_RISING,
            };
            self.sorter.push(edge, &mut signal);
        }

        let gate_dbm = self.seg.gate_dbm(squelch_dbm);
        let is_quiet = signal.is_empty() && !self.sorter.in_signal;
        let want_dbm = self.seg.hold_dbm().unwrap_or(gate_dbm);
        let rssi_dbm = rssi_dbm(air, (!is_quiet).then_some(want_dbm));
        let now_ns = air.now_ns();
        if is_quiet {
            self.seg.observe_ambient(rssi_dbm, squelch_dbm);
        }
        if rssi_dbm >= gate_dbm {
            self.strong = Some((now_ns, rssi_dbm));
        }

        // These edges are from between two readings, and the signal can end there.
        let edge_dbm = rssi_dbm.max(self.last_dbm.replace(rssi_dbm).unwrap_or(rssi_dbm));
        let mut out = Vec::new();
        for edge in signal {
            if self.seg.hold_dbm().is_some() {
                self.feed(edge, edge_dbm, squelch_dbm, &mut out);
            } else {
                self.early.push_back(edge);
            }
        }
        let since_ns = self.last_look_ns.saturating_sub(EARLY_NS);
        self.last_look_ns = now_ns;
        while self.early.len() > 2 * EARLY_PULSES
            || self.early.front().is_some_and(|e| e.ns < since_ns)
        {
            self.early.pop_front();
        }
        if let Some((_, dbm)) = self.strong.filter(|&(at_ns, _)| at_ns >= since_ns) {
            for edge in std::mem::take(&mut self.early) {
                self.feed(edge, dbm, squelch_dbm, &mut out);
            }
        }
        // The next frame can be there already, but still too short to be told from noise.
        let undecided_ns = self.sorter.open.first().map_or(now_ns, |e| e.ns);
        let quiet_until_ns = undecided_ns.clamp(now_ns.saturating_sub(MAX_UNDECIDED_NS), now_ns);
        let ended = self.seg.flush_idle(quiet_until_ns);
        out.extend(ended.map(|pulses| self.caught(pulses)));
        Ok(out)
    }

    fn feed(&mut self, edge: Edge, rssi_dbm: i16, squelch_dbm: i16, out: &mut Vec<Caught>) {
        let ended = self.seg.push_edge(edge.rising, edge.ns, rssi_dbm, squelch_dbm);
        out.extend(ended.map(|pulses| self.caught(pulses)));
    }

    fn caught(&self, pulses: Vec<PulsePair>) -> Caught {
        let peak_dbm = self.seg.peak_rssi_dbm();
        Caught {
            peak_dbm,
            is_strong: peak_dbm >= self.seg.open_gate_dbm() + STRONG_DB,
            pulses,
        }
    }
}

/// OOK has no carrier in a gap, so a reading below `want_dbm` is repeated for the length of a
/// long symbol.
fn rssi_dbm(air: &mut impl Air, want_dbm: Option<i16>) -> i16 {
    let mut best = air.rssi_dbm();
    let Some(want) = want_dbm else {
        return best;
    };
    for _ in 0..RSSI_RETRIES {
        if best >= want {
            break;
        }
        air.pause(RSSI_RETRY_PAUSE);
        best = best.max(air.rssi_dbm());
    }
    best
}

#[cfg(test)]
mod tests {
    use cz_cap::io::EVENTS_PER_READ;

    use super::*;
    use crate::ook::{synth_nexus_th_pulses, synth_pwm24_pulses};

    const SQUELCH: i16 = -78;
    const MS: u64 = 1_000_000;
    const FLOOR_DBM: f64 = -89.0;
    /// Two looks with all their readings.
    const WEAK_NS: u64 = 12 * MS;

    /// A receiver in simulated time.
    struct Sim {
        now: u64,
        edges: Vec<(u64, bool)>,
        next: usize,
        /// The marks of the signal, and how strong it is.
        marks: Vec<(u64, u64)>,
        dbm: i16,
        /// The readings before this are those of a gap.
        weak_until: u64,
        /// How much later than asked the loop wakes up.
        late: u64,
        random: u64,
        readings: u64,
    }

    impl Sim {
        /// The noise is away during a signal. After a mark, the gain comes back by 6 dB per ms.
        fn new(seed: u64, len: u64, start: u64, signal: &[PulsePair], dbm: i16) -> Self {
            let hush = ((f64::from(dbm) - FLOOR_DBM) / 6.0 * MS as f64).max(0.0) as u64;
            let mut sim = Self {
                now: 0,
                edges: Vec::new(),
                next: 0,
                marks: Vec::new(),
                dbm,
                weak_until: 0,
                late: 70_000,
                random: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
                readings: 0,
            };
            sim.add_noise(0, start);
            let mut t = start;
            for (i, p) in signal.iter().enumerate() {
                let end = t + u64::from(p.mark_us) * 1_000;
                sim.marks.push((t, end));
                sim.edges.extend([(t, true), (end, false)]);
                t = end + u64::from(p.gap_us) * 1_000;
                // The gain of the receiver comes back in a long gap, and the noise with it.
                if i + 1 < signal.len() && end + hush < t {
                    sim.add_noise(end + hush, t);
                }
            }
            let end = sim.marks.last().map_or(start, |mark| mark.1 + hush);
            sim.add_noise(end, len);
            sim
        }

        /// 21,000 edges per second. One of nine intervals is `MIN_TE_US` or longer, more often after
        /// another long one. The level is read after the edge, so that two can be equal.
        fn add_noise(&mut self, from: u64, to: u64) {
            let (mut t, mut is_long, mut is_high) = (from, false, false);
            loop {
                is_long = self.unit() < if is_long { 0.24 } else { 0.093 };
                let wait = -(1.0 - self.unit()).ln();
                let us = if is_long {
                    f64::from(MIN_TE_US) + 97.0 * wait.powf(1.35)
                } else {
                    (9.0 + 19.0 * wait).min(89.0)
                };
                t += (us * 1_000.0) as u64;
                if t >= to {
                    return;
                }
                is_high ^= self.unit() < 0.57;
                self.edges.push((t, is_high));
            }
        }

        fn unit(&mut self) -> f64 {
            self.random ^= self.random << 13;
            self.random ^= self.random >> 7;
            self.random ^= self.random << 17;
            (self.random >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    impl Air for Sim {
        fn now_ns(&self) -> u64 {
            self.now
        }

        fn pause(&mut self, time: Duration) {
            self.now += time.as_nanos() as u64 + self.late;
        }

        /// -86 dBm in noise, and in one of 1,000 readings 8 dB more.
        fn rssi_dbm(&mut self) -> i16 {
            self.readings += 1;
            self.now += 11_000;
            if (self.weak_until.saturating_sub(WEAK_NS)..self.weak_until).contains(&self.now) {
                return -80;
            }
            let at = self.now - 20_000;
            let i = self.marks.partition_point(|mark| mark.1 <= at);
            if self.marks.get(i).is_some_and(|mark| mark.0 <= at) {
                return self.dbm;
            }
            let sum: f64 = (0..6).map(|_| self.unit()).sum();
            (FLOOR_DBM + (sum - 3.0) * 4.4) as i16
        }

        fn read_edges(&mut self, out: &mut Vec<GpioV2LineEvent>) -> Result<bool, String> {
            let waiting = self.edges.partition_point(|e| e.0 <= self.now);
            assert!(waiting - self.next <= 1_024, "the kernel dropped edges");
            let end = waiting.min(self.next + EVENTS_PER_READ);
            for &(time_ns, rising) in &self.edges[self.next..end] {
                let mut e = GpioV2LineEvent::default();
                e.timestamp_ns = time_ns;
                e.id = if rising { GPIO_EVENT_RISING } else { 2 };
                out.push(e);
            }
            let is_full = end - self.next == EVENTS_PER_READ;
            self.next = end;
            self.now += 5_000;
            Ok(is_full)
        }
    }

    fn listen(sim: &mut Sim, until: u64) -> Vec<Vec<PulsePair>> {
        let mut listener = Listener::default();
        let mut out = Vec::new();
        while sim.now < until {
            out.extend(listener.poll(sim, SQUELCH).unwrap());
        }
        out.into_iter().map(|b| b.pulses).collect()
    }

    fn len_ns(signal: &[PulsePair]) -> u64 {
        signal.iter().map(|p| u64::from(p.mark_us + p.gap_us) * 1_000).sum()
    }

    /// Whether `got` is `sent`, with two pulses of noise around it at most. A mark of noise can
    /// go over into the first mark after a long gap, and the last gap has no end.
    fn is_same(got: &[PulsePair], sent: &[PulsePair]) -> bool {
        let last = sent.len() - 1;
        let near = |a: u32, b: u32, open: bool| a.abs_diff(b) <= if open { 1_500 } else { 60 };
        let is_open = |i: usize| i == 0 || sent[i - 1].gap_us >= 2_000;
        let is_at = |first: usize| {
            got.get(first..=first + last).is_some_and(|got| {
                (0..=last).all(|i| {
                    near(got[i].mark_us, sent[i].mark_us, is_open(i))
                        && (i == last || near(got[i].gap_us, sent[i].gap_us, is_open(i + 1)))
                })
            })
        };
        got.len() <= sent.len() + 2 && (0..=2).any(is_at)
    }

    fn whole_frames(got: &[PulsePair], frame: &[PulsePair]) -> usize {
        got.windows(frame.len()).filter(|part| is_same(part, frame)).count()
    }

    #[test]
    fn a_signal_is_caught_whole_at_any_moment() {
        let short: Vec<_> = [(360, 120), (120, 360), (120, 360)]
            .into_iter()
            .cycle()
            .take(18)
            .map(|(mark_us, gap_us)| PulsePair { mark_us, gap_us })
            .collect();
        for (name, sent) in [
            ("remote", synth_pwm24_pulses(0xA5C309, 350, 1)),
            ("slow remote", synth_pwm24_pulses(0x5A3C02, 568, 1)),
            (
                "weather",
                synth_nexus_th_pulses(42, 1, 215, 58)[..37].to_vec(),
            ),
            ("8 ms", short),
        ] {
            let mut same = 0;
            for i in 0..150 {
                let start = 60 * MS + i * 57_313;
                let end = start + len_ns(&sent) + 120 * MS;
                let dbm = [-30, -55, -68, -74][i as usize % 4];
                let got = listen(&mut Sim::new(i + 1, end, start, &sent, dbm), end);
                assert_eq!(got.len(), 1, "{name} {i}");
                assert!(got[0].len().abs_diff(sent.len()) <= 3, "{name} {i}: {got:?}");
                // One mark before a long gap looks like noise when the signal is weak.
                let data = if sent[0].gap_us >= 4_000 { &sent[1..] } else { &sent[..] };
                same += u32::from(is_same(&got[0], &sent) || is_same(&got[0], data));
            }
            assert!(same >= 147, "{name}: {same} of 150");
        }
    }

    /// The readings of the first two looks fall into gaps, and noise fills the gaps between the
    /// frames.
    #[test]
    fn repeated_frames_stay_together_after_two_weak_readings() {
        let mut sensor = synth_nexus_th_pulses(42, 1, 215, 58);
        for frame in sensor.chunks_mut(37) {
            frame.last_mut().unwrap().gap_us = 29_000;
        }
        for (name, sent, frame) in [
            ("remote", synth_pwm24_pulses(0xA5C309, 350, 4), 0..25),
            ("sensor with 30 ms between its frames", sensor, 1..37),
        ] {
            let mut same = 0;
            for i in 0..100 {
                let start = 60 * MS + i * 57_313;
                let end = start + len_ns(&sent) + 120 * MS;
                let mut sim = Sim::new(i + 1, end, start, &sent, -60);
                sim.weak_until = start + WEAK_NS;
                let got = listen(&mut sim, end);
                assert_eq!(got.len(), 1, "{name} {i}");
                same += whole_frames(&got[0], &sent[frame.clone()]);
                let burst = crate::ook::OokBurst::from_pulses(
                    crate::bands::BandPreset::Mhz433,
                    433_920_000,
                    -60,
                    got[0].clone(),
                    String::new(),
                );
                assert!(burst.is_coherent(), "{name} {i}");
                if name == "remote" {
                    let code = burst.profile.fixed_code.expect("a code");
                    assert_eq!(code.code, 0xA5C309, "{i}");
                    assert!(code.repeats >= 2, "{i}: {} repeats", code.repeats);
                }
            }
            assert!(same >= 390, "{name}: {same} of 400 frames");
        }
    }

    /// A redraw of the display keeps the bus for 32 ms, at any moment around the start. If it
    /// ends in the gap after the first frame, only the second frame is whole.
    #[test]
    fn a_redraw_hides_no_remote() {
        let sent = synth_pwm24_pulses(0xA5C309, 350, 2);
        let mut same = 0;
        for i in 0..120 {
            let start = 100 * MS;
            let end = start + len_ns(&sent) + 80 * MS;
            let mut sim = Sim::new(i + 1, end, start, &sent, -60);
            let mut redraw = Some(start - 40 * MS + i * MS);
            let (mut listener, mut got) = (Listener::default(), Vec::new());
            while sim.now < end {
                if redraw.take_if(|at| *at <= sim.now).is_some() {
                    sim.now += 32 * MS;
                }
                got.extend(listener.poll(&mut sim, SQUELCH).unwrap());
            }
            let got: Vec<_> = got.into_iter().map(|b| b.pulses).collect();
            assert_eq!(got.len(), 1, "{i}");
            let second = got[0].len().saturating_sub(27);
            assert!(is_same(&got[0][second..], &sent[25..]), "{i}: {got:?}");
            same += u32::from(is_same(&got[0], &sent));
        }
        assert!(same >= 104, "{same} of 120");
    }

    #[test]
    fn noise_opens_no_burst_and_needs_few_looks() {
        let end = 20_000 * MS;
        let mut sim = Sim::new(3, end, end, &[], 0);
        assert!(
            (20..32).contains(&(sim.edges.len() / 20_000)),
            "{} edges",
            sim.edges.len()
        );
        assert_eq!(listen(&mut sim, end), Vec::<Vec<PulsePair>>::new());
        assert!(sim.readings < 20 * 300, "{} readings", sim.readings);
    }
}
