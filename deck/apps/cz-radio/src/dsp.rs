//! Pure-Rust narrow/wideband FM and Airband AM demodulator (`960 kS/s` IQ -> `48 kHz` s16le).
//!
//! `960,000 Hz` is both an exact integer divisor of the RTL2832U `28.8 MHz` crystal (`28.8M / 30`,
//! avoiding internal fractional-resampler phase jitter) and `20 * 48,000 Hz` (matching PipeWire's
//! native `48 kHz` clock without secondary resampling).

use std::f32::consts::{FRAC_PI_2, PI};

use crate::audio::AudioDemod;

pub const CAPTURE_RATE_HZ: u32 = 960_000;
pub const IF_RATE_HZ: u32 = 192_000;
pub const AUDIO_RATE_HZ: u32 = 48_000;

const STAGE1_DECIM: usize = 5;
const STAGE1_TAPS: usize = 25;
const STAGE2_DECIM: usize = 4;
const STAGE2_TAPS: usize = 24;

#[inline]
fn fast_atan2(y: f32, x: f32) -> f32 {
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    let ax = x.abs();
    let ay = y.abs();
    let a = ax.min(ay) / ax.max(ay);
    let s = a * a;
    let mut r = ((-0.046_496_473 * s + 0.159_314_22) * s - 0.327_622_77) * s * a + a;
    if ay > ax {
        r = FRAC_PI_2 - r;
    }
    if x < 0.0 {
        r = PI - r;
    }
    if y < 0.0 {
        -r
    } else {
        r
    }
}

fn lowpass_taps<const N: usize>(cutoff_hz: f32, sample_rate_hz: f32) -> [f32; N] {
    let mut taps = [0.0f32; N];
    let center = (N as f32 - 1.0) * 0.5;
    let fc = cutoff_hz / sample_rate_hz;
    let mut sum = 0.0f32;
    for (i, slot) in taps.iter_mut().enumerate() {
        let n = i as f32 - center;
        let sinc = if n.abs() < 1e-6 {
            2.0 * fc
        } else {
            (2.0 * PI * fc * n).sin() / (PI * n)
        };
        let phase = (2.0 * PI * i as f32) / (N as f32 - 1.0);
        let win = 0.42 - 0.5 * phase.cos() + 0.08 * (2.0 * phase).cos();
        let v = sinc * win;
        *slot = v;
        sum += v;
    }
    if sum.abs() > 1e-9 {
        let inv = 1.0 / sum;
        for slot in &mut taps {
            *slot *= inv;
        }
    }
    taps
}

#[inline]
fn soft_limit(x: f32) -> f32 {
    let ax = x.abs();
    if ax <= 0.8 {
        x
    } else {
        x.signum() * (0.8 + 0.2 * ((ax - 0.8) / (1.0 + (ax - 0.8))))
    }
}

struct ComplexDecim25 {
    taps: [f32; STAGE1_TAPS],
    hist_i: [f32; STAGE1_TAPS * 2],
    hist_q: [f32; STAGE1_TAPS * 2],
    pos: usize,
    phase: usize,
}

impl ComplexDecim25 {
    fn new(cutoff_hz: f32, sample_rate_hz: f32) -> Self {
        Self {
            taps: lowpass_taps::<STAGE1_TAPS>(cutoff_hz, sample_rate_hz),
            hist_i: [0.0; STAGE1_TAPS * 2],
            hist_q: [0.0; STAGE1_TAPS * 2],
            pos: 0,
            phase: 0,
        }
    }

    fn reset(&mut self) {
        self.hist_i = [0.0; STAGE1_TAPS * 2];
        self.hist_q = [0.0; STAGE1_TAPS * 2];
        self.pos = 0;
        self.phase = 0;
    }

    #[inline]
    fn push(&mut self, i: f32, q: f32) -> Option<(f32, f32)> {
        self.pos = if self.pos == 0 {
            STAGE1_TAPS - 1
        } else {
            self.pos - 1
        };
        self.hist_i[self.pos] = i;
        self.hist_i[self.pos + STAGE1_TAPS] = i;
        self.hist_q[self.pos] = q;
        self.hist_q[self.pos + STAGE1_TAPS] = q;

        self.phase += 1;
        if self.phase < STAGE1_DECIM {
            return None;
        }
        self.phase = 0;
        let si = &self.hist_i[self.pos..self.pos + STAGE1_TAPS];
        let sq = &self.hist_q[self.pos..self.pos + STAGE1_TAPS];
        let mut acc_i = 0.0f32;
        let mut acc_q = 0.0f32;
        for k in 0..STAGE1_TAPS {
            let h = self.taps[k];
            acc_i += si[k] * h;
            acc_q += sq[k] * h;
        }
        Some((acc_i, acc_q))
    }
}

struct ComplexDecim24 {
    taps: [f32; STAGE2_TAPS],
    hist_i: [f32; STAGE2_TAPS * 2],
    hist_q: [f32; STAGE2_TAPS * 2],
    pos: usize,
    phase: usize,
}

impl ComplexDecim24 {
    fn new(cutoff_hz: f32, sample_rate_hz: f32) -> Self {
        Self {
            taps: lowpass_taps::<STAGE2_TAPS>(cutoff_hz, sample_rate_hz),
            hist_i: [0.0; STAGE2_TAPS * 2],
            hist_q: [0.0; STAGE2_TAPS * 2],
            pos: 0,
            phase: 0,
        }
    }

    fn reset(&mut self) {
        self.hist_i = [0.0; STAGE2_TAPS * 2];
        self.hist_q = [0.0; STAGE2_TAPS * 2];
        self.pos = 0;
        self.phase = 0;
    }

    #[inline]
    fn push(&mut self, i: f32, q: f32) -> Option<(f32, f32)> {
        self.pos = if self.pos == 0 {
            STAGE2_TAPS - 1
        } else {
            self.pos - 1
        };
        self.hist_i[self.pos] = i;
        self.hist_i[self.pos + STAGE2_TAPS] = i;
        self.hist_q[self.pos] = q;
        self.hist_q[self.pos + STAGE2_TAPS] = q;

        self.phase += 1;
        if self.phase < STAGE2_DECIM {
            return None;
        }
        self.phase = 0;
        let si = &self.hist_i[self.pos..self.pos + STAGE2_TAPS];
        let sq = &self.hist_q[self.pos..self.pos + STAGE2_TAPS];
        let mut acc_i = 0.0f32;
        let mut acc_q = 0.0f32;
        for k in 0..STAGE2_TAPS {
            let h = self.taps[k];
            acc_i += si[k] * h;
            acc_q += sq[k] * h;
        }
        Some((acc_i, acc_q))
    }
}

struct RealDecim24 {
    taps: [f32; STAGE2_TAPS],
    hist: [f32; STAGE2_TAPS * 2],
    pos: usize,
    phase: usize,
}

impl RealDecim24 {
    fn new(cutoff_hz: f32, sample_rate_hz: f32) -> Self {
        Self {
            taps: lowpass_taps::<STAGE2_TAPS>(cutoff_hz, sample_rate_hz),
            hist: [0.0; STAGE2_TAPS * 2],
            pos: 0,
            phase: 0,
        }
    }

    fn reset(&mut self) {
        self.hist = [0.0; STAGE2_TAPS * 2];
        self.pos = 0;
        self.phase = 0;
    }

    #[inline]
    fn push(&mut self, x: f32) -> Option<f32> {
        self.pos = if self.pos == 0 {
            STAGE2_TAPS - 1
        } else {
            self.pos - 1
        };
        self.hist[self.pos] = x;
        self.hist[self.pos + STAGE2_TAPS] = x;

        self.phase += 1;
        if self.phase < STAGE2_DECIM {
            return None;
        }
        self.phase = 0;
        let sx = &self.hist[self.pos..self.pos + STAGE2_TAPS];
        let mut acc = 0.0f32;
        for (&sample, &tap) in sx.iter().zip(&self.taps) {
            acc += sample * tap;
        }
        Some(acc)
    }
}

pub struct Demodulator {
    demod: AudioDemod,
    iq_lut: [f32; 256],
    dc_i: f32,
    dc_q: f32,
    carry_i: Option<u8>,
    stage1: ComplexDecim25,
    wbfm_audio_lpf: RealDecim24,
    narrow_if: ComplexDecim24,
    prev_i: f32,
    prev_q: f32,
    deemp: f32,
    deemp_alpha: f32,
    voice_hp_prev_in: f32,
    voice_hp_prev_out: f32,
    voice_lp: f32,
    am_carrier: f32,
    pwr_env: f32,
    sql_open: bool,
    sql_gate: f32,
    mute_remaining: usize,
}

impl Demodulator {
    pub fn new(demod: AudioDemod) -> Self {
        let mut iq_lut = [0.0f32; 256];
        for (b, slot) in iq_lut.iter_mut().enumerate() {
            *slot = (b as f32 - 127.4) * (1.0 / 128.0);
        }
        let mut d = Self {
            demod,
            iq_lut,
            dc_i: 0.0,
            dc_q: 0.0,
            carry_i: None,
            stage1: Self::make_stage1(demod),
            // 15 kHz cutoff strips 19 kHz pilot, 38 kHz stereo L-R sidebands, and 57 kHz RDS.
            wbfm_audio_lpf: RealDecim24::new(15_000.0, IF_RATE_HZ as f32),
            narrow_if: Self::make_narrow_if(demod),
            prev_i: 0.0,
            prev_q: 0.0,
            deemp: 0.0,
            // 75 us broadcast FM de-emphasis at 48 kHz.
            deemp_alpha: 1.0 - (-1.0 / (AUDIO_RATE_HZ as f32 * 75e-6)).exp(),
            voice_hp_prev_in: 0.0,
            voice_hp_prev_out: 0.0,
            voice_lp: 0.0,
            am_carrier: 0.05,
            pwr_env: 0.0,
            sql_open: true,
            sql_gate: 1.0,
            mute_remaining: 0,
        };
        d.reset_for_retune(demod);
        d
    }

    fn make_stage1(demod: AudioDemod) -> ComplexDecim25 {
        let cutoff = match demod {
            AudioDemod::Wbfm => 84_000.0,
            AudioDemod::AirbandAm | AudioDemod::VhfNbfm | AudioDemod::UhfNbfm => 24_000.0,
        };
        ComplexDecim25::new(cutoff, CAPTURE_RATE_HZ as f32)
    }

    fn make_narrow_if(demod: AudioDemod) -> ComplexDecim24 {
        let cutoff = match demod {
            AudioDemod::AirbandAm => 5_000.0,
            _ => 7_500.0,
        };
        ComplexDecim24::new(cutoff, IF_RATE_HZ as f32)
    }

    pub fn reset_for_retune(&mut self, demod: AudioDemod) {
        if demod != self.demod {
            self.demod = demod;
            self.stage1 = Self::make_stage1(demod);
            self.narrow_if = Self::make_narrow_if(demod);
        } else {
            self.stage1.reset();
            self.narrow_if.reset();
        }
        self.wbfm_audio_lpf.reset();
        self.carry_i = None;
        self.prev_i = 0.0;
        self.prev_q = 0.0;
        self.deemp = 0.0;
        self.voice_hp_prev_in = 0.0;
        self.voice_hp_prev_out = 0.0;
        self.voice_lp = 0.0;
        self.am_carrier = 0.05;
        self.pwr_env = 0.0;
        self.sql_gate = 0.0;
        // 15 ms mute covers R820T2 PLL settling without clicking.
        self.mute_remaining = (AUDIO_RATE_HZ as usize * 15) / 1000;
    }

    #[inline]
    fn update_squelch(&mut self, mag_sq: f32, squelch: u32) -> f32 {
        self.pwr_env += 0.004 * (mag_sq - self.pwr_env);
        if squelch == 0 {
            self.sql_open = true;
        } else {
            let rms_thresh = (squelch as f32) * 0.0014;
            let open_sq = rms_thresh * rms_thresh;
            let close_sq = open_sq * 0.64;
            if self.sql_open && self.pwr_env < close_sq {
                self.sql_open = false;
            } else if !self.sql_open && self.pwr_env > open_sq {
                self.sql_open = true;
            }
        }
        let target = if self.sql_open { 1.0 } else { 0.0 };
        let step = if self.sql_open { 0.006 } else { 0.002 };
        self.sql_gate += step * (target - self.sql_gate);
        self.sql_gate
    }

    #[inline]
    fn voice_bandpass(&mut self, x: f32) -> f32 {
        // 240 Hz high-pass strips DC and CTCSS/DCS sub-audible tones; 3.8 kHz low-pass shapes voice.
        let hp = x - self.voice_hp_prev_in + 0.969 * self.voice_hp_prev_out;
        self.voice_hp_prev_in = x;
        self.voice_hp_prev_out = hp;
        self.voice_lp += 0.39 * (hp - self.voice_lp);
        self.voice_lp
    }

    #[inline]
    fn emit_sample(&mut self, sample: f32, gate: f32, out: &mut Vec<i16>) {
        let mut s = sample * gate;
        if self.mute_remaining > 0 {
            self.mute_remaining -= 1;
            s = 0.0;
        }
        let pcm = (soft_limit(s) * 27_500.0).round().clamp(-32_767.0, 32_767.0) as i16;
        out.push(pcm);
    }

    pub fn process_iq(&mut self, mut bytes: &[u8], squelch: u32, out: &mut Vec<i16>) {
        if let Some(b0) = self.carry_i.take() {
            let Some((&b1, rest)) = bytes.split_first() else {
                self.carry_i = Some(b0);
                return;
            };
            self.feed_pair(b0, b1, squelch, out);
            bytes = rest;
        }
        let (pairs, rem) = bytes.as_chunks::<2>();
        for &[bi, bq] in pairs {
            self.feed_pair(bi, bq, squelch, out);
        }
        if let Some(&last) = rem.first() {
            self.carry_i = Some(last);
        }
    }

    #[inline]
    fn feed_pair(&mut self, bi: u8, bq: u8, squelch: u32, out: &mut Vec<i16>) {
        let raw_i = self.iq_lut[bi as usize];
        let raw_q = self.iq_lut[bq as usize];
        self.dc_i += 0.0005 * (raw_i - self.dc_i);
        self.dc_q += 0.0005 * (raw_q - self.dc_q);
        let Some((i1, q1)) = self.stage1.push(raw_i - self.dc_i, raw_q - self.dc_q) else {
            return;
        };

        match self.demod {
            AudioDemod::Wbfm => {
                let mag_sq = i1 * i1 + q1 * q1;
                let re = i1 * self.prev_i + q1 * self.prev_q;
                let im = q1 * self.prev_i - i1 * self.prev_q;
                self.prev_i = i1;
                self.prev_q = q1;
                let disc = if re * re + im * im < 1e-10 {
                    0.0
                } else {
                    // +/-75 kHz deviation at 192 kHz is +/-2.45437 rad/sample.
                    fast_atan2(im, re) * 0.407_436_65
                };
                if let Some(audio) = self.wbfm_audio_lpf.push(disc) {
                    let gate = self.update_squelch(mag_sq, squelch);
                    self.deemp += self.deemp_alpha * (audio - self.deemp);
                    self.emit_sample(self.deemp * 0.95, gate, out);
                }
            }
            AudioDemod::VhfNbfm | AudioDemod::UhfNbfm => {
                let Some((i2, q2)) = self.narrow_if.push(i1, q1) else {
                    return;
                };
                let mag_sq = i2 * i2 + q2 * q2;
                let gate = self.update_squelch(mag_sq, squelch);
                let re = i2 * self.prev_i + q2 * self.prev_q;
                let im = q2 * self.prev_i - i2 * self.prev_q;
                self.prev_i = i2;
                self.prev_q = q2;
                let disc = if re * re + im * im < 1e-10 {
                    0.0
                } else {
                    // +/-5 kHz deviation at 48 kHz is +/-0.6545 rad/sample.
                    fast_atan2(im, re) * 1.15
                };
                let shaped = self.voice_bandpass(disc);
                self.emit_sample(shaped * 0.9, gate, out);
            }
            AudioDemod::AirbandAm => {
                let Some((i2, q2)) = self.narrow_if.push(i1, q1) else {
                    return;
                };
                let mag_sq = i2 * i2 + q2 * q2;
                let gate = self.update_squelch(mag_sq, squelch);
                let env = mag_sq.sqrt();
                self.am_carrier += 0.002 * (env - self.am_carrier);
                let denom = self.am_carrier.max(0.02);
                let demod_am = (env - self.am_carrier) / denom;
                let shaped = self.voice_bandpass(demod_am);
                self.emit_sample(shaped * 0.85, gate, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_fm_iq(samples: usize, tone_hz: f32, dev_hz: f32, amp: f32) -> Vec<u8> {
        let mut out = Vec::with_capacity(samples * 2);
        let mut phase = 0.0f32;
        for n in 0..samples {
            let t = n as f32 / CAPTURE_RATE_HZ as f32;
            let inst_freq = dev_hz * (2.0 * PI * tone_hz * t).sin();
            phase += 2.0 * PI * inst_freq / CAPTURE_RATE_HZ as f32;
            if phase > PI {
                phase -= 2.0 * PI;
            }
            let i = (127.5 + amp * 120.0 * phase.cos()).round().clamp(0.0, 255.0) as u8;
            let q = (127.5 + amp * 120.0 * phase.sin()).round().clamp(0.0, 255.0) as u8;
            out.push(i);
            out.push(q);
        }
        out
    }

    fn synth_am_iq(samples: usize, tone_hz: f32, depth: f32, amp: f32) -> Vec<u8> {
        let mut out = Vec::with_capacity(samples * 2);
        for n in 0..samples {
            let t = n as f32 / CAPTURE_RATE_HZ as f32;
            let env = amp * (1.0 + depth * (2.0 * PI * tone_hz * t).sin());
            let carrier_phase = 2.0 * PI * 1_200.0 * t;
            let i = (127.5 + env * 80.0 * carrier_phase.cos())
                .round()
                .clamp(0.0, 255.0) as u8;
            let q = (127.5 + env * 80.0 * carrier_phase.sin())
                .round()
                .clamp(0.0, 255.0) as u8;
            out.push(i);
            out.push(q);
        }
        out
    }

    fn rms(pcm: &[i16]) -> f32 {
        let mean_sq = pcm
            .iter()
            .map(|&s| {
                let f = s as f32;
                f * f
            })
            .sum::<f32>()
            / pcm.len().max(1) as f32;
        mean_sq.sqrt()
    }

    #[test]
    fn wbfm_demodulates_1khz_broadcast_tone_at_exact_20_to_1_decimation_and_rejects_19khz_pilot() {
        let iq = synth_fm_iq(96_000, 1_000.0, 50_000.0, 0.7);
        let mut demod = Demodulator::new(AudioDemod::Wbfm);
        let mut pcm = Vec::new();
        // Feed across odd byte chunk boundaries to verify carry-byte handling.
        for chunk in iq.chunks(1023) {
            demod.process_iq(chunk, 0, &mut pcm);
        }
        assert_eq!(pcm.len(), 4_800, "96k IQ samples at 960 kS/s -> 4,800 PCM at 48 kHz");
        let steady = &pcm[1_200..];
        let tone_rms = rms(steady);
        assert!(tone_rms > 6_000.0 && tone_rms < 25_000.0, "tone_rms={tone_rms}");

        // A 38 kHz stereo subcarrier modulation is strongly attenuated by the 15 kHz audio FIR.
        let pilot_iq = synth_fm_iq(96_000, 38_000.0, 15_000.0, 0.7);
        let mut demod_p = Demodulator::new(AudioDemod::Wbfm);
        let mut pilot_pcm = Vec::new();
        demod_p.process_iq(&pilot_iq, 0, &mut pilot_pcm);
        let pilot_rms = rms(&pilot_pcm[1_200..]);
        assert!(pilot_rms < 400.0, "38 kHz stereo energy leaked: {pilot_rms}");
    }

    #[test]
    fn nbfm_and_airband_am_recover_voice_tone_and_squelch_mutes_noise_floor() {
        let nbfm_iq = synth_fm_iq(96_000, 1_000.0, 3_500.0, 0.6);
        let mut nbfm = Demodulator::new(AudioDemod::VhfNbfm);
        let mut pcm = Vec::new();
        nbfm.process_iq(&nbfm_iq, 30, &mut pcm);
        assert!(rms(&pcm[1_500..]) > 4_000.0);

        let weak_iq = synth_fm_iq(96_000, 1_000.0, 3_500.0, 0.005);
        let mut squelched = Demodulator::new(AudioDemod::VhfNbfm);
        let mut quiet_pcm = Vec::new();
        squelched.process_iq(&weak_iq, 80, &mut quiet_pcm);
        assert!(rms(&quiet_pcm[2_000..]) < 50.0, "squelch did not close");

        let am_iq = synth_am_iq(96_000, 1_000.0, 0.6, 0.5);
        let mut am = Demodulator::new(AudioDemod::AirbandAm);
        let mut am_pcm = Vec::new();
        am.process_iq(&am_iq, 20, &mut am_pcm);
        assert!(rms(&am_pcm[1_500..]) > 2_500.0);
    }
}
