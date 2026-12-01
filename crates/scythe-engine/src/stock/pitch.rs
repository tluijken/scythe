//! Pitch tools shared by the pitch effects (ReaTune, ReaPitch, ReaVoice): a YIN pitch detector,
//! REAPER's "simple windowed" shifter (reproduced from its renders sample for sample) and
//! Scythe's own grain shifter, which stands in for REAPER's other shifters.

use std::sync::Arc;

use realfft::num_complex::Complex64;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

/// Detects the fundamental of a mono signal with YIN (de Cheveigné and Kawahara 2002): the
/// cumulative mean normalised difference function and its first dip under a threshold, refined
/// by a parabola through the plain difference function there (which, unlike the normalised
/// one, has its minimum at the period). The difference function comes from an FFT
/// cross-correlation in double precision, so a detection costs two FFTs whatever the lag range.
pub(crate) struct Yin {
    window: usize,
    max_lag: usize,
    min_lag: usize,
    sample_rate: f64,
    forward: Arc<dyn RealToComplex<f64>>,
    inverse: Arc<dyn ComplexToReal<f64>>,
    a: Vec<f64>,
    b: Vec<f64>,
    fa: Vec<Complex64>,
    fb: Vec<Complex64>,
    diff: Vec<f64>,
    normal: Vec<f64>,
}

/// Below this cumulative normalised difference a dip counts as periodic.
const YIN_THRESHOLD: f64 = 0.15;

impl Yin {
    /// Fundamentals between `low` and `high` Hz over `window` frames compared with the
    /// following ones: a detection reads `window + sample_rate / low` frames.
    pub fn new(sample_rate: u32, window: usize, low: f64, high: f64) -> Self {
        let sr = sample_rate as f64;
        let max_lag = (sr / low).ceil() as usize;
        let min_lag = ((sr / high).floor() as usize).max(2);
        let size = (window + max_lag).next_power_of_two() * 2;
        let mut planner = RealFftPlanner::<f64>::new();
        let forward = planner.plan_fft_forward(size);
        let inverse = planner.plan_fft_inverse(size);
        Self {
            window,
            max_lag,
            min_lag,
            sample_rate: sr,
            fa: forward.make_output_vec(),
            fb: forward.make_output_vec(),
            forward,
            inverse,
            a: vec![0.0; size],
            b: vec![0.0; size],
            diff: vec![0.0; max_lag + 2],
            normal: vec![0.0; max_lag + 2],
        }
    }

    /// Frames a detection reads.
    pub fn span(&self) -> usize {
        self.window + self.max_lag + 1
    }

    /// The fundamental of `x` (at least [`Yin::span`] frames; the newest are used) in Hz, or
    /// `None` when it is not periodic enough.
    pub fn detect(&mut self, x: &[f32]) -> Option<f64> {
        let span = self.span();
        let x = &x[x.len().checked_sub(span)?..];
        let (w, size) = (self.window, self.a.len());
        if x.iter().all(|v| v.abs() < 1e-6) {
            return None;
        }
        self.a.fill(0.0);
        self.b.fill(0.0);
        for (a, v) in self.a.iter_mut().zip(x) {
            *a = *v as f64;
        }
        for (b, v) in self.b.iter_mut().zip(&x[..w]) {
            *b = *v as f64;
        }
        self.forward.process(&mut self.a, &mut self.fa).ok()?;
        self.forward.process(&mut self.b, &mut self.fb).ok()?;
        for (a, b) in self.fa.iter_mut().zip(&self.fb) {
            *a *= b.conj();
        }
        self.inverse.process(&mut self.fa, &mut self.a).ok()?;
        // a[t] is now size * sum_{j<w} x[j] x[j + t].
        let scale = 1.0 / size as f64;
        let mut energy: f64 = x[..w].iter().map(|v| (*v as f64).powi(2)).sum();
        let first = energy;
        let mut running = 0.0f64;
        self.normal[0] = 1.0;
        for t in 1..=self.max_lag {
            energy += (x[w + t - 1] as f64).powi(2) - (x[t - 1] as f64).powi(2);
            let d = (first + energy - 2.0 * self.a[t] * scale).max(0.0);
            self.diff[t] = d;
            running += d;
            self.normal[t] = if running > 0.0 { d * t as f64 / running } else { 1.0 };
        }
        let mut t = (self.min_lag..self.max_lag).find(|&t| self.normal[t] < YIN_THRESHOLD)?;
        while t + 1 < self.max_lag && self.normal[t + 1] < self.normal[t] {
            t += 1;
        }
        let (p, q, r) = (self.diff[t - 1], self.diff[t], self.diff[t + 1]);
        let bend = p - 2.0 * q + r;
        let lag = if bend.abs() > 1e-12 { t as f64 + 0.5 * (p - r) / bend } else { t as f64 };
        Some(self.sample_rate / lag)
    }
}

/// The input history the shifter's taps read, one ring per channel.
pub(crate) struct DelayLine {
    channels: Vec<Vec<f32>>,
    mask: usize,
    at: usize,
}

impl DelayLine {
    /// For `channels` channels and delays up to `longest` frames.
    pub fn new(channels: usize, longest: usize) -> Self {
        let size = (longest + 8).next_power_of_two();
        Self { channels: vec![vec![0.0; size]; channels], mask: size - 1, at: 0 }
    }

    pub fn push(&mut self, input: &[f32]) {
        self.at = (self.at + 1) & self.mask;
        for (ch, v) in self.channels.iter_mut().zip(input) {
            ch[self.at] = *v;
        }
    }

    /// Channel `c` `delay` frames back (0: the newest frame), interpolated linearly.
    pub fn read(&self, c: usize, delay: f64) -> f64 {
        let whole = delay.floor();
        let frac = delay - whole;
        let ch = &self.channels[c];
        let i = self.at.wrapping_sub(whole as usize) & self.mask;
        let j = i.wrapping_sub(1) & self.mask;
        ch[i] as f64 * (1.0 - frac) + ch[j] as f64 * frac
    }

    pub fn reset(&mut self) {
        self.channels.iter_mut().for_each(|c| c.fill(0.0));
    }
}

/// A delay-line pitch shifter's two read taps: each reads the input at the shifted speed,
/// faded in and out with a Hann window across a grain as its delay sweeps through it, half a
/// grain from the other so their windows sum to one. The grain can follow a known period,
/// which keeps the two taps in phase on a pitched signal. The taps sweep around `centre`
/// frames of delay; unshifted they read exactly there.
pub(crate) struct Taps {
    grain: f64,
    centre: f64,
    delays: [f64; 2],
}

impl Taps {
    /// `centre` is at least half a grain.
    pub fn new(grain: f64, centre: f64) -> Self {
        Self { grain, centre, delays: [0.0, grain / 2.0] }
    }

    /// The grain length from the next wrap of a tap on, at most twice the centre delay.
    pub fn set_grain(&mut self, grain: f64) {
        self.grain = grain.clamp(16.0, 2.0 * self.centre);
    }

    /// Reads one frame shifted by `ratio` into `out` after `line` took the newest input.
    pub fn run(&mut self, line: &DelayLine, ratio: f64, out: &mut [f32]) {
        if ratio == 1.0 {
            for (c, o) in out.iter_mut().enumerate() {
                *o = line.read(c, self.centre) as f32;
            }
            return;
        }
        let step = 1.0 - ratio;
        let g = self.grain;
        for k in 0..2 {
            let d = self.delays[k] + step;
            self.delays[k] = if d < 0.0 || d > g {
                // Wrap half a grain away from the other tap, where this one's window is zero.
                let other = self.delays[1 - k];
                let wrapped = if d < 0.0 { other + g / 2.0 } else { other - g / 2.0 };
                wrapped.clamp(0.0, g)
            } else {
                d
            };
        }
        let weights = self.delays.map(|d| 0.5 - 0.5 * (std::f64::consts::TAU * d / g).cos());
        let total = (weights[0] + weights[1]).max(1e-3);
        let base = self.centre - g / 2.0;
        for (c, o) in out.iter_mut().enumerate() {
            let sum: f64 = self.delays.iter().zip(weights).map(|(d, w)| w * line.read(c, base + d)).sum();
            *o = (sum / total) as f32;
        }
    }

    pub fn reset(&mut self) {
        self.delays = [0.0, self.grain / 2.0];
    }
}

/// REAPER's "simple windowed" pitch shifter. Read taps sit a hop apart in delay and all move
/// at `1 - ratio` frames per frame; each fades in linearly over the first `fade` frames of
/// delay and out over the last `fade` before `window`, where the hop is `window - fade`, so
/// neighbouring taps crossfade to one. Unshifted it is a pure delay of half a window. Measured
/// from REAPER 7.73 click and sine renders (`examples/stock_ref.rs`): a tap stands at half a
/// window of delay when playback starts and taps read with linear interpolation. Upward shifts
/// null within 1e-7; downward ones within 2e-4 for 50 ms windows, and longer windows part from
/// REAPER after a while in a way not understood.
pub(crate) struct Windowed {
    line: DelayLine,
    window: f64,
    fade: f64,
    hop: f64,
    /// Where the taps stand within a hop, 0..1, and where they start.
    phase: f64,
    start: f64,
}

/// Window and fade in ms of each of the simple windowed shifter's sub-modes: six window
/// lengths, then three short ones, each with fades of a half, third, fifth and seventh of it.
fn windowed_shape(sub: u32) -> (u32, u32) {
    const WINDOWS: [u32; 9] = [50, 75, 100, 150, 225, 300, 40, 30, 20];
    let window = WINDOWS.get(sub as usize / 4).copied().unwrap_or(50);
    let sub = if (sub as usize / 4) < WINDOWS.len() { sub } else { 0 };
    (window, window / [2, 3, 5, 7][sub as usize % 4])
}

impl Windowed {
    /// For `channels` channels with sub-mode `sub`.
    pub fn new(channels: usize, sub: u32, sample_rate: u32) -> Self {
        let (window, fade) = windowed_shape(sub);
        let ms = sample_rate as f64 / 1000.0;
        let (window, fade) = (window as f64 * ms, fade as f64 * ms);
        let hop = window - fade;
        let phase = (window / 2.0 / hop).fract();
        Self { line: DelayLine::new(channels, window as usize + 2), window, fade, hop, phase, start: phase }
    }

    pub fn run(&mut self, input: &[f32], ratio: f64, out: &mut [f32]) {
        self.line.push(input);
        // Taps are a hop apart and a window is at most two hops long. Shifting up, a tap
        // less than a frame from the input reads a hop further back.
        let up = ratio > 1.0;
        let mut taps = [(0.0, 0.0); 3];
        for (j, tap) in taps.iter_mut().enumerate() {
            let d = (self.phase + j as f64) * self.hop;
            if d >= self.window {
                break;
            }
            let w = if d < self.fade {
                d / self.fade
            } else if d > self.hop {
                (self.window - d) / self.fade
            } else {
                1.0
            };
            *tap = (w, if d < 1.0 && up { d + self.hop } else { d });
        }
        for (c, o) in out.iter_mut().enumerate() {
            *o = taps.iter().filter(|t| t.0 > 0.0).map(|&(w, at)| w * self.line.read(c, at)).sum::<f64>() as f32;
        }
        self.phase = (self.phase - (ratio - 1.0) / self.hop).rem_euclid(1.0);
    }

    pub fn reset(&mut self) {
        self.line.reset();
        self.phase = self.start;
    }
}

/// A delay line with one pair of taps.
pub(crate) struct GrainShifter {
    line: DelayLine,
    taps: Taps,
}

impl GrainShifter {
    /// For `channels` channels, grains of `grain` frames (at most `longest`), sweeping
    /// around half a grain of delay.
    pub fn new(channels: usize, grain: f64, longest: usize) -> Self {
        let grain = grain.min(longest as f64);
        Self { line: DelayLine::new(channels, longest), taps: Taps::new(grain, grain / 2.0) }
    }

    /// The grain length from the next wrap of a tap on; the taps keep sweeping around the
    /// first grain's centre.
    pub fn set_grain(&mut self, grain: f64) {
        self.taps.set_grain(grain);
    }

    /// Pushes one frame of input and returns the shifted frame in `out`, the pitch scaled by
    /// `ratio`.
    pub fn run(&mut self, input: &[f32], ratio: f64, out: &mut [f32]) {
        self.line.push(input);
        self.taps.run(&self.line, ratio, out);
    }

    pub fn reset(&mut self) {
        self.line.reset();
        self.taps.reset();
    }
}

/// REAPER's simple windowed shifter, in the high 16 bits of a pitch mode.
pub const SIMPLE_WINDOWED: u32 = 2;

/// The shifter a REAPER pitch mode asks for: simple windowed as REAPER runs it, Scythe's grain
/// shifter for every other (élastique, SoundTouch, Rubber Band, Rrreeeaaa, ReaReaRea).
pub(crate) enum Shifter {
    Windowed(Windowed),
    Grain(GrainShifter),
}

impl Shifter {
    /// For pitch mode `mode`, with grains of about `grain` frames for the grain shifter.
    pub fn for_mode(mode: u32, channels: usize, sample_rate: u32, grain: f64) -> Self {
        if mode >> 16 == SIMPLE_WINDOWED {
            return Self::Windowed(Windowed::new(channels, mode & 0xffff, sample_rate));
        }
        // Room for grains a little longer than the usual one, to follow a period.
        let mut shifter = GrainShifter::new(channels, 1.5 * grain, (2.0 * grain) as usize + 16);
        shifter.set_grain(grain);
        Self::Grain(shifter)
    }

    pub fn run(&mut self, input: &[f32], ratio: f64, out: &mut [f32]) {
        match self {
            Self::Windowed(w) => w.run(input, ratio, out),
            Self::Grain(g) => g.run(input, ratio, out),
        }
    }

    /// Grains of about `grain` frames, made of whole periods of `period` frames so the grain
    /// shifter's taps stay in phase.
    pub fn follow_period(&mut self, grain: f64, period: f64) {
        if let Self::Grain(g) = self {
            let half = (grain / (2.0 * period)).round().max(1.0);
            g.set_grain(2.0 * half * period);
        }
    }

    pub fn reset(&mut self) {
        match self {
            Self::Windowed(w) => w.reset(),
            Self::Grain(g) => g.reset(),
        }
    }
}

/// The 12-tone equal-tempered note of `hz` with A at `reference` Hz: MIDI note number and the
/// cents it lies above it (-50..50).
pub fn note_of(hz: f64, reference: f64) -> (i32, f64) {
    let semis = 12.0 * (hz / reference).log2() + 69.0;
    let note = semis.round();
    (note as i32, (semis - note) * 100.0)
}

/// `C4`, `F#2`: the name of MIDI note `note`.
pub fn note_name(note: i32) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", NAMES[note.rem_euclid(12) as usize], note.div_euclid(12) - 1)
}

/// The mean frequency of `x` from its first to its last upward zero crossing.
#[cfg(test)]
pub(crate) fn crossing_hz(x: &[f32], sample_rate: f64) -> f64 {
    let ups: Vec<f64> = x
        .windows(2)
        .enumerate()
        .filter(|(_, w)| w[0] < 0.0 && w[1] >= 0.0)
        .map(|(i, w)| i as f64 + (w[0] / (w[0] - w[1])) as f64)
        .collect();
    (ups.len() - 1) as f64 * sample_rate / (ups[ups.len() - 1] - ups[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f64, frames: usize) -> Vec<f32> {
        (0..frames).map(|i| (0.4 * (std::f64::consts::TAU * hz * i as f64 / 48000.0).sin()) as f32).collect()
    }

    #[test]
    fn yin_finds_the_fundamental() {
        let mut yin = Yin::new(48000, 1440, 60.0, 1500.0);
        for hz in [82.4, 110.0, 220.0, 440.0, 445.0, 1000.0] {
            let x = sine(hz, yin.span());
            let got = yin.detect(&x).unwrap();
            assert!((1200.0 * (got / hz).log2()).abs() < 0.05, "{hz}: {got}");
        }
        let mut seed = 1u32;
        let noise: Vec<f32> = (0..yin.span())
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
            })
            .collect();
        assert!(yin.detect(&noise).is_none());
        assert!(yin.detect(&vec![0.0; yin.span()]).is_none());
    }

    #[test]
    fn shifter_moves_the_pitch() {
        let x = sine(440.0, 48000);
        // Half a grain of whole periods, so the taps stay in phase.
        let mut s = GrainShifter::new(1, 10.0 * 48000.0 / 440.0, 4096);
        let ratio = 2f64.powf(3.0 / 12.0);
        let mut out = vec![0.0f32; x.len()];
        for (o, v) in out.iter_mut().zip(&x) {
            let mut f = [0.0];
            s.run(&[*v], ratio, &mut f);
            *o = f[0];
        }
        let got = crossing_hz(&out[8000..], 48000.0);
        assert!((1200.0 * (got / (440.0 * ratio)).log2()).abs() < 2.0, "{got}");
    }

    /// Where REAPER 7.73's simple windowed shifter puts a 0.5 click at frame 12000 an octave
    /// up (ReaPitch, 48 kHz): sub-mode 0 (50 ms window, 25 ms fades) and 1 (16 ms fades).
    #[test]
    fn windowed_matches_reapers_clicks() {
        for (sub, hits) in [
            (0, &[(12600, 0.25), (13200, 0.5), (13800, 0.25)][..]),
            (1, &[(12312, 0.203_125), (13128, 0.5), (13944, 0.296_875)][..]),
        ] {
            let mut w = Windowed::new(1, sub, 48000);
            let mut out = vec![0.0f32; 16000];
            for (i, o) in out.iter_mut().enumerate() {
                let mut f = [0.0];
                w.run(&[if i == 12000 { 0.5 } else { 0.0 }], 2.0, &mut f);
                *o = f[0];
            }
            for &(at, v) in hits {
                assert!((out[at] - v).abs() < 1e-6, "sub {sub} frame {at}: {}", out[at]);
            }
            let total: f32 = out.iter().map(|v| v.abs()).sum();
            assert!((total - 1.0).abs() < 1e-5, "sub {sub}: {total}");
        }
    }

    #[test]
    fn notes_are_named_from_the_reference() {
        assert_eq!(note_of(440.0, 440.0), (69, 0.0));
        let (n, c) = note_of(445.0, 440.0);
        assert_eq!(n, 69);
        assert!((c - 19.56).abs() < 0.01);
        assert_eq!(note_name(69), "A4");
        assert_eq!(note_name(61), "C#4");
        assert_eq!(note_name(0), "C-1");
    }
}
