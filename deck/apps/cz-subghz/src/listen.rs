//! Listens for OOK bursts. The slicer of the CC1101 never rests: an empty band is 26,000 edges
//! per second, so the loop sleeps between them until their timing looks like a signal.

use std::time::Duration;

use cz_cap::io::{GpioV2LineEvent, GPIO_EVENT_RISING};

use crate::ook::{OokSegmenter, PulsePair, MIN_TE_US};

/// Between two looks at an empty band. The kernel keeps up to 1,024 edges, which is 38 ms of it.
const IDLE_PAUSE: Duration = Duration::from_millis(5);
/// 2.6 ms together: a mark and the longest data gap of the usual remotes and sensors.
const RSSI_RETRIES: u32 = 13;
const RSSI_RETRY_PAUSE: Duration = Duration::from_micros(200);
/// The score of `signal_start` that noise does not get to: it had 4 at most in a recording.
const SIGNAL_EDGES: i32 = 6;

pub(crate) trait Air {
    fn now_ns(&self) -> u64;
    fn pause(&mut self, time: Duration);
    fn rssi_dbm(&mut self) -> i16;
    /// Whether edges wait, after up to 12 ms.
    fn wait_for_edges(&mut self) -> Result<bool, String>;
    /// Adds up to 64 edges to `out`. `false` when no more wait.
    fn read_edges(&mut self, out: &mut Vec<GpioV2LineEvent>) -> Result<bool, String>;
}

/// The bursts that ended, each with its best RSSI. `edges` belongs to `seg` and keeps the time
/// before a burst from one call to the next.
pub(crate) fn poll(
    air: &mut impl Air,
    seg: &mut OokSegmenter,
    edges: &mut Vec<GpioV2LineEvent>,
    squelch_dbm: i16,
) -> Result<Vec<(i16, Vec<PulsePair>)>, String> {
    let mut out = Vec::new();
    if seg.hold_dbm().is_none() {
        wait_for_signal(air, seg, edges, squelch_dbm, &mut out)?;
    } else if air.wait_for_edges()? {
        for _ in 0..32 {
            edges.clear();
            // The edges wait in the kernel, but the carrier that made them may be gone: every
            // chunk is judged by its own reading. So a burst is followed without a pause, or its
            // end and the noise after it would share one.
            let rssi_dbm = rssi_dbm(air, seg.hold_dbm());
            seg.observe_ambient(rssi_dbm, squelch_dbm);
            let has_more = air.read_edges(edges)?;
            push(seg, edges, rssi_dbm, squelch_dbm, &mut out);
            if !has_more {
                break;
            }
        }
        edges.clear();
    }
    if let Some(pulses) = seg.flush_idle(air.now_ns()) {
        out.push((seg.peak_rssi_dbm(), pulses));
    }
    Ok(out)
}

/// Sleeps, and opens a burst at its first edge when a carrier is there.
fn wait_for_signal(
    air: &mut impl Air,
    seg: &mut OokSegmenter,
    edges: &mut Vec<GpioV2LineEvent>,
    squelch_dbm: i16,
    out: &mut Vec<(i16, Vec<PulsePair>)>,
) -> Result<(), String> {
    let seen = edges.len();
    air.pause(IDLE_PAUSE);
    while air.read_edges(edges)? {}
    let first = air.rssi_dbm();
    seg.observe_ambient(first, squelch_dbm);
    let gate_dbm = seg.gate_dbm(squelch_dbm);
    let (start, score) = signal_start(edges);
    let rssi_dbm = if score >= SIGNAL_EDGES {
        first.max(rssi_dbm(air, Some(gate_dbm)))
    } else {
        first
    };
    if rssi_dbm < gate_dbm {
        // The next look needs what came since this one, and a signal that is too short to tell.
        let is_weak = score >= SIGNAL_EDGES;
        edges.drain(..if is_weak { seen } else { seen.min(start) });
    } else {
        push(seg, &edges[start..], rssi_dbm, squelch_dbm, out);
        edges.clear();
    }
    Ok(())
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

/// The first edge of the signal that goes on until the last one, and its score: the edges that
/// come a symbol or more after the one before, less the others. Nine of ten edges of noise come
/// sooner. Without a signal, the last edges.
fn signal_start(edges: &[GpioV2LineEvent]) -> (usize, i32) {
    let (mut score, mut best, mut start) = (0, 0, edges.len().saturating_sub(2));
    for (i, pair) in edges.windows(2).enumerate().rev() {
        let time_ns = pair[1].timestamp_ns.saturating_sub(pair[0].timestamp_ns);
        score += if time_ns >= u64::from(MIN_TE_US) * 1_000 {
            1
        } else {
            -1
        };
        if score > best {
            (best, start) = (score, i);
        } else if score < best - 2 * SIGNAL_EDGES {
            break;
        }
    }
    (start, best)
}

fn push(
    seg: &mut OokSegmenter,
    edges: &[GpioV2LineEvent],
    rssi_dbm: i16,
    squelch_dbm: i16,
    out: &mut Vec<(i16, Vec<PulsePair>)>,
) {
    for e in edges {
        let rising = e.id == GPIO_EVENT_RISING;
        if let Some(pulses) = seg.push_edge(rising, e.timestamp_ns, rssi_dbm, squelch_dbm) {
            out.push((seg.peak_rssi_dbm().max(rssi_dbm), pulses));
        }
    }
}

#[cfg(test)]
mod tests {
    use cz_cap::io::EVENTS_PER_READ;

    use super::*;
    use crate::ook::{synth_nexus_th_pulses, synth_pwm24_pulses};

    const SQUELCH: i16 = -78;
    const MS: u64 = 1_000_000;

    /// A receiver in simulated time.
    struct Sim {
        now: u64,
        edges: Vec<(u64, bool)>,
        next: usize,
        /// The marks of the signal, and how strong it is.
        marks: Vec<(u64, u64)>,
        dbm: i16,
        /// How much later than asked the loop wakes up.
        late: u64,
        random: u64,
        readings: u64,
    }

    impl Sim {
        /// The noise is away during a signal, and comes back `hush` after it.
        fn new(seed: u64, len: u64, start: u64, signal: &[PulsePair], dbm: i16, hush: u64) -> Self {
            let mut sim = Self {
                now: 0,
                edges: Vec::new(),
                next: 0,
                marks: Vec::new(),
                dbm,
                late: 70_000,
                random: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
                readings: 0,
            };
            sim.add_noise(0, start);
            let mut t = start;
            for p in signal {
                let end = t + u64::from(p.mark_us) * 1_000;
                sim.marks.push((t, end));
                sim.edges.extend([(t, true), (end, false)]);
                t = end + u64::from(p.gap_us) * 1_000;
            }
            let end = sim.marks.last().map_or(start, |mark| mark.1 + hush);
            sim.add_noise(end, len);
            sim
        }

        fn add_noise(&mut self, from: u64, to: u64) {
            let mut t = from;
            loop {
                let (rise, fall) = (t + self.interval(), t + 2 * self.interval());
                if rise.max(fall) + 1_000 >= to {
                    return;
                }
                self.edges
                    .extend([(rise, true), (rise.max(fall) + 1_000, false)]);
                t = rise.max(fall) + 1_000;
            }
        }

        fn unit(&mut self) -> f64 {
            self.random ^= self.random << 13;
            self.random ^= self.random >> 7;
            self.random ^= self.random << 17;
            (self.random >> 11) as f64 / (1u64 << 53) as f64
        }

        /// 33 us is the middle, one of nine is over 90 us, and one of 200 over 120 us.
        fn interval(&mut self) -> u64 {
            let us = match self.unit() {
                x if x < 0.886 => 5.0 + 85.0 * self.unit() * self.unit().max(0.3),
                x if x < 0.995 => 90.0 + 30.0 * self.unit(),
                _ => 120.0 + 200.0 * self.unit(),
            };
            (us * 1_000.0) as u64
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
            let at = self.now - 20_000;
            let i = self.marks.partition_point(|mark| mark.1 <= at);
            if self.marks.get(i).is_some_and(|mark| mark.0 <= at) {
                return self.dbm;
            }
            let sum: f64 = (0..6).map(|_| self.unit()).sum();
            (-86.0 + (sum - 3.0) * 3.8) as i16
        }

        fn wait_for_edges(&mut self) -> Result<bool, String> {
            let next = self.edges.get(self.next).map_or(u64::MAX, |e| e.0);
            if next > self.now {
                self.now = next.saturating_add(50_000).min(self.now + 12 * MS);
            }
            Ok(next <= self.now)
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
        let (mut seg, mut edges) = (OokSegmenter::new(), Vec::new());
        let mut out = Vec::new();
        while sim.now < until {
            out.extend(poll(sim, &mut seg, &mut edges, SQUELCH).unwrap());
        }
        out.into_iter().map(|(_, pulses)| pulses).collect()
    }

    /// Whether `got` is `sent` with its exact times, and a little noise around it at most. Noise
    /// can touch the first mark, and the last gap has no end.
    fn is_same(got: &[PulsePair], sent: &[PulsePair]) -> bool {
        let last = sent.len() - 1;
        let is_at = |first: usize| {
            got.get(first..first + sent.len()).is_some_and(|got| {
                got[1..last] == sent[1..last] && got[last].mark_us == sent[last].mark_us
            })
        };
        got.len() <= sent.len() + 6 && (0..=2).any(is_at)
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
            let len_us: u64 = sent.iter().map(|p| u64::from(p.mark_us + p.gap_us)).sum();
            for i in 0..150 {
                let start = 60 * MS + i * 57_313;
                let end = start + len_us * 1_000 + 60 * MS;
                let dbm = if i % 2 == 0 { -55 } else { -68 };
                let hush = [MS, 3 * MS, 30 * MS][i as usize % 3];
                let got = listen(&mut Sim::new(i + 1, end, start, &sent, dbm, hush), end);
                assert_eq!(got.len(), 1, "{name} {i}");
                assert!(is_same(&got[0], &sent), "{name} {i}: {:?}", got[0]);
            }
        }
    }

    #[test]
    fn a_busy_device_that_wakes_late_misses_nothing_of_a_remote() {
        let sent = synth_pwm24_pulses(0xA5C309, 350, 1);
        for i in 0..50 {
            let start = 100 * MS + i * 487_313;
            let mut sim = Sim::new(i + 1, start + 120 * MS, start, &sent, -60, 30 * MS);
            let (mut seg, mut edges, mut got) = (OokSegmenter::new(), Vec::new(), Vec::new());
            while sim.now < start + 120 * MS {
                sim.now += if seg.hold_dbm().is_none() { 20 * MS } else { 0 };
                got.extend(poll(&mut sim, &mut seg, &mut edges, SQUELCH).unwrap());
            }
            assert!(
                got.iter().any(|(_, pulses)| is_same(pulses, &sent)),
                "{i}: {got:?}"
            );
        }
    }

    #[test]
    fn noise_opens_no_burst_and_needs_few_looks() {
        let end = 20_000 * MS;
        let mut sim = Sim::new(3, end, end, &[], 0, 0);
        assert!(
            (20..32).contains(&(sim.edges.len() / 20_000)),
            "{} edges",
            sim.edges.len()
        );
        assert_eq!(listen(&mut sim, end), Vec::<Vec<PulsePair>>::new());
        assert!(sim.readings < 20 * 300, "{} readings", sim.readings);
    }
}
