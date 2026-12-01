//! ReaTune, from the state it stores: a tuner that detects the pitch of its input and, with
//! automatic correction on, shifts it towards the nearest note of a scale.
//!
//! Its chunk is 26 little-endian words; what REAPER 7.73 renders showed each to do (probes
//! in `examples/stock_ref.rs`):
//! - 1: send the detected note as MIDI notes; 2: the detection window in ms, which is also how
//!   often the correction moves (a window grid from the start of playback);
//! - 3: the reference pitch of A4 in Hz; 4: automatic correction on;
//! - 5: the notes correction may land on, bit `k` the note `k` semitones above A;
//! - 6: the correction's attack in ms: each window the shift closes `1 - exp(-window/attack)`
//!   of its distance to the target, and starts over from no shift when the window holds no
//!   pitch;
//! - 18: the pitch shifter, as a take's pitch mode (élastique Soloist by default).
//!
//! The rest (UI words and options without an audible effect in the probes) is kept as stored.
//! With correction off the audio passes untouched, as REAPER passes it. With it on, REAPER's
//! élastique leaves the audio as it is until the correction first grows past 7.9 cents; its
//! other shifters process from the start. The simple windowed shifter is REAPER's own (see
//! `pitch::Windowed`); every other runs through Scythe's grain shifter, so those corrections
//! follow REAPER's pitch curve but not its waveform. Scythe's pitch detector is its own (YIN),
//! so where REAPER's hears a slightly different pitch the curves part.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::pitch::{Shifter, Yin, note_name, note_of};
use crate::fx::{Effect, ProcessContext};

const MIDI_OUT: usize = 1;
const WINDOW: usize = 2;
const REFERENCE: usize = 3;
const CORRECT: usize = 4;
const SCALE: usize = 5;
const ATTACK: usize = 6;
const SHIFTER: usize = 18;

/// A fresh ReaTune's words as REAPER 7.73 stores them.
pub const DEFAULTS: [u32; 26] = [
    0,
    0,
    30,
    440,
    0,
    0xfff,
    250,
    50,
    50,
    0,
    0,
    0,
    0x4280_0000,
    0x4140_0000,
    0,
    0x4220_0000,
    1,
    1,
    0x000b_0000,
    1,
    0,
    0,
    0,
    0,
    0,
    0,
];

/// The words of the state an editor changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TuneSettings {
    pub correct: bool,
    /// A4 in Hz.
    pub reference: u32,
    /// The notes correction may land on, bit `k` the note `k` semitones above A.
    pub scale: u32,
    pub attack_ms: u32,
    pub window_ms: u32,
    /// The pitch shifter, as a take's pitch mode.
    pub shifter: u32,
}

impl TuneSettings {
    pub fn parse(chunk: &[u8]) -> Self {
        Self {
            correct: word(chunk, CORRECT) != 0,
            reference: word(chunk, REFERENCE),
            scale: word(chunk, SCALE),
            attack_ms: word(chunk, ATTACK),
            window_ms: word(chunk, WINDOW),
            shifter: word(chunk, SHIFTER),
        }
    }

    /// Writes the settings over `chunk`, keeping its other words.
    pub fn write(&self, chunk: &mut Vec<u8>) {
        let have = chunk.len() / 4;
        if have < DEFAULTS.len() {
            chunk.truncate(have * 4);
            chunk.extend(DEFAULTS[have..].iter().flat_map(|w| w.to_le_bytes()));
        }
        for (i, v) in [
            (CORRECT, self.correct as u32),
            (REFERENCE, self.reference),
            (SCALE, self.scale),
            (ATTACK, self.attack_ms),
            (WINDOW, self.window_ms),
            (SHIFTER, self.shifter),
        ] {
            chunk[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
}

/// Lowest and highest fundamentals the tuner looks for.
const LOWEST: f64 = 50.0;
const HIGHEST: f64 = 2000.0;

/// REAPER runs élastique only once the correction has grown past this many cents, and from
/// then on until playback stops; until then the audio passes as it is. Its other shifters
/// process from the start.
const ELASTIQUE_ENGAGES: f64 = 7.9;

/// About how long the shifter's grains are; they follow the detected period.
const GRAIN_SECONDS: f64 = 0.03;

/// What the tuner heard last, for a tuner display: shared with whoever holds it, written by
/// the audio thread.
#[derive(Default)]
pub struct TuneReading {
    hz: AtomicU32,
    reference: AtomicU32,
}

/// A detected pitch.
#[derive(Debug, Clone, PartialEq)]
pub struct Detected {
    pub hz: f64,
    /// MIDI note number of the nearest note.
    pub note: i32,
    /// Cents above that note, -50..50.
    pub cents: f64,
    /// The note's name, `A4`.
    pub name: String,
}

impl TuneReading {
    /// The pitch of the last window, `None` while there is none.
    pub fn detected(&self) -> Option<Detected> {
        let hz = f32::from_bits(self.hz.load(Ordering::Relaxed)) as f64;
        let reference = f32::from_bits(self.reference.load(Ordering::Relaxed)) as f64;
        (hz > 0.0 && reference > 0.0).then(|| {
            let (note, cents) = note_of(hz, reference);
            Detected { hz, note, cents, name: note_name(note) }
        })
    }

    fn set(&self, hz: Option<f64>) {
        self.hz.store((hz.unwrap_or(0.0) as f32).to_bits(), Ordering::Relaxed);
    }
}

pub struct Tune {
    chunk: Vec<u8>,
    sample_rate: f64,
    window: usize,
    reference: f64,
    correct: bool,
    scale: u32,
    /// Fraction of the distance to the target the shift closes per window.
    approach: f64,
    yin: Yin,
    history: Vec<f32>,
    scratch: Vec<f32>,
    at: usize,
    counter: usize,
    /// The correction in cents.
    shift: f64,
    shifter: Shifter,
    ratio: f64,
    /// Whether the shifter runs; the audio passes as it is until it does.
    engaged: bool,
    /// The shift in cents that engages it.
    engage_at: f64,
    /// How much of the output is the shifted signal (0 dry, 1 shifted), ramped.
    mix: f32,
    reading: Arc<TuneReading>,
}

fn word(chunk: &[u8], i: usize) -> u32 {
    chunk.get(i * 4..i * 4 + 4).map_or(DEFAULTS[i], |b| u32::from_le_bytes(b.try_into().unwrap()))
}

impl Tune {
    pub fn from_reatune(chunk: &[u8], sample_rate: u32) -> Option<Self> {
        if chunk.len() < 4 * 19 {
            return None;
        }
        let ms = |v: u32| v.clamp(1, 10_000) as f64;
        let window_ms = ms(word(chunk, WINDOW));
        let window = ((window_ms * sample_rate as f64 / 1000.0).round() as usize).max(16);
        let reference = word(chunk, REFERENCE) as f64;
        let reference = if (100.0..=1000.0).contains(&reference) { reference } else { 440.0 };
        let attack_ms = word(chunk, ATTACK) as f64;
        let approach = if attack_ms <= 0.0 { 1.0 } else { 1.0 - (-window_ms / attack_ms).exp() };
        let analysis = window.max(sample_rate as usize / 50);
        let yin = Yin::new(sample_rate, analysis, LOWEST, HIGHEST);
        let span = yin.span();
        let grain = GRAIN_SECONDS * sample_rate as f64;
        let shifter = Shifter::for_mode(word(chunk, SHIFTER), 2, sample_rate, grain);
        let elastique = (6..=11).contains(&(word(chunk, SHIFTER) >> 16));
        let reading = Arc::new(TuneReading::default());
        reading.reference.store((reference as f32).to_bits(), Ordering::Relaxed);
        Some(Self {
            chunk: chunk.to_vec(),
            sample_rate: sample_rate as f64,
            window,
            reference,
            correct: word(chunk, CORRECT) != 0,
            scale: word(chunk, SCALE) & 0xfff,
            approach,
            yin,
            history: vec![0.0; span],
            scratch: vec![0.0; span],
            at: 0,
            counter: 0,
            shift: 0.0,
            shifter,
            ratio: 1.0,
            engaged: word(chunk, CORRECT) != 0 && !elastique,
            engage_at: if elastique { ELASTIQUE_ENGAGES } else { 0.0 },
            mix: 0.0,
            reading,
        })
    }

    /// The shared reading of the detected pitch.
    pub fn reading(&self) -> Arc<TuneReading> {
        self.reading.clone()
    }

    pub fn detected(&self) -> Option<Detected> {
        self.reading.detected()
    }

    pub fn settings(&self) -> TuneSettings {
        TuneSettings::parse(&self.chunk)
    }

    /// Takes new settings, starting the tuner over; not for the audio thread.
    pub fn set_settings(&mut self, settings: TuneSettings) {
        if settings != self.settings() {
            let mut chunk = self.chunk.clone();
            settings.write(&mut chunk);
            self.load(chunk);
        }
    }

    /// Rebuilds the tuner from `chunk`, keeping the reading its display holds.
    fn load(&mut self, chunk: Vec<u8>) -> bool {
        let Some(mut next) = Self::from_reatune(&chunk, self.sample_rate as u32) else { return false };
        next.reading = self.reading.clone();
        next.reading.reference.store((next.reference as f32).to_bits(), Ordering::Relaxed);
        *self = next;
        true
    }

    /// Whether the state sends the detected notes as MIDI (not emulated).
    pub fn sends_midi(&self) -> bool {
        word(&self.chunk, MIDI_OUT) != 0
    }

    /// The shift in cents that takes `hz` to the nearest note the scale allows.
    fn target(&self, hz: f64) -> Option<f64> {
        if self.scale == 0 {
            return None;
        }
        let cents = 1200.0 * (hz / self.reference).log2();
        let semis = cents / 100.0;
        let allowed = |n: i64| self.scale & (1 << n.rem_euclid(12)) != 0;
        let near = semis.round() as i64;
        let best = (0..=6)
            .flat_map(|k| [near - k, near + k])
            .filter(|&n| allowed(n))
            .min_by(|a, b| (*a as f64 - semis).abs().total_cmp(&(*b as f64 - semis).abs()))?;
        Some(best as f64 * 100.0 - cents)
    }

    fn analyse(&mut self) {
        let n = self.history.len();
        let (newer, older) = self.history.split_at(self.at);
        self.scratch[..n - self.at].copy_from_slice(older);
        self.scratch[n - self.at..].copy_from_slice(newer);
        let hz = self.yin.detect(&self.scratch);
        self.reading.set(hz);
        if !self.correct {
            return;
        }
        match hz.and_then(|hz| Some((hz, self.target(hz)?))) {
            Some((hz, target)) => {
                self.shift += (target - self.shift) * self.approach;
                self.shifter.follow_period(GRAIN_SECONDS * self.sample_rate, self.sample_rate / hz);
            }
            // Silence starts the correction over; a window without a clear pitch (a note change,
            // noise) keeps it where it is.
            None if self.silent() => self.shift = 0.0,
            None => {}
        }
        self.ratio = 2f64.powf(self.shift / 1200.0);
        self.engaged |= self.shift.abs() > self.engage_at;
    }

    /// Whether the last window is below -60 dB RMS.
    fn silent(&self) -> bool {
        let last = &self.scratch[self.scratch.len() - self.window.min(self.scratch.len())..];
        last.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() < 1e-6 * last.len() as f64
    }
}

impl Effect for Tune {
    fn process(&mut self, left: &mut [f32], right: &mut [f32], _ctx: &ProcessContext) {
        let fade = 1.0 / (0.005 * self.sample_rate) as f32;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            self.history[self.at] = 0.5 * (*l + *r);
            self.at = (self.at + 1) % self.history.len();
            if self.engaged {
                let mut out = [0.0f32; 2];
                self.shifter.run(&[*l, *r], self.ratio, &mut out);
                if self.mix < 1.0 {
                    self.mix = (self.mix + fade).min(1.0);
                    *l += (out[0] - *l) * self.mix;
                    *r += (out[1] - *r) * self.mix;
                } else {
                    [*l, *r] = out;
                }
            }
            self.counter += 1;
            if self.counter == self.window {
                self.counter = 0;
                self.analyse();
            }
        }
    }

    fn save_state(&mut self) -> Option<Vec<u8>> {
        Some(self.chunk.clone())
    }

    fn update_state(&mut self, chunk: &[u8]) -> bool {
        self.load(chunk.to_vec())
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn reset(&mut self) {
        self.history.fill(0.0);
        self.at = 0;
        self.counter = 0;
        self.shift = 0.0;
        self.ratio = 1.0;
        self.engaged = self.correct && self.engage_at == 0.0;
        self.mix = 0.0;
        self.shifter.reset();
        self.reading.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stock::testing::context;

    /// The state of the ReaTune in the corpus's Condolence live set.
    const CORPUS: &str = "AAAAAAAAAADIAAAAuAEAAAAAAAD/DwAA+gAAADIAAAAyAAAAAAAAAAAAAAAAAAAAAACAQgAAQEEAAAAAAAAgQgEAAAABAAAAAAALAAEAAAAAAAAAAAAAAAAAAACIAgAAIwQAABAAAAA=";

    fn chunk(words: &[(usize, u32)]) -> Vec<u8> {
        let mut w = DEFAULTS;
        for &(i, v) in words {
            w[i] = v;
        }
        w.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn sine(hz: f64, frames: usize) -> Vec<f32> {
        (0..frames).map(|i| (0.4 * (std::f64::consts::TAU * hz * i as f64 / 48000.0).sin()) as f32).collect()
    }

    fn run(tune: &mut Tune, input: &[f32]) -> Vec<f32> {
        let (mut l, mut r) = (input.to_vec(), input.to_vec());
        for (l, r) in l.chunks_mut(512).zip(r.chunks_mut(512)) {
            tune.process(l, r, &context());
        }
        l
    }

    #[test]
    fn state_round_trips() {
        use base64::Engine as _;
        let state = base64::engine::general_purpose::STANDARD.decode(CORPUS).unwrap();
        let mut tune = Tune::from_reatune(&state, 48000).unwrap();
        assert!(!tune.correct);
        assert_eq!(tune.window, 9600);
        assert_eq!(tune.save_state().unwrap(), state);
    }

    #[test]
    fn settings_round_trip_through_reapers_state() {
        use base64::Engine as _;
        let state = base64::engine::general_purpose::STANDARD.decode(CORPUS).unwrap();
        let mut tune = Tune::from_reatune(&state, 48000).unwrap();
        let reading = tune.reading();
        let s = tune.settings();
        assert_eq!(
            s,
            TuneSettings {
                correct: false,
                reference: 440,
                scale: 0xfff,
                attack_ms: 250,
                window_ms: 200,
                shifter: 0xb_0000
            }
        );
        let next = TuneSettings {
            correct: true,
            reference: 432,
            scale: 0b1010_1101_0101,
            attack_ms: 20,
            window_ms: 50,
            shifter: 2 << 16,
        };
        tune.set_settings(next);
        let saved = tune.save_state().unwrap();
        assert_eq!(saved.len(), state.len());
        let words: Vec<u32> = saved.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
        assert_eq!(
            [words[CORRECT], words[REFERENCE], words[SCALE], words[ATTACK], words[WINDOW], words[SHIFTER]],
            [1, 432, 0b1010_1101_0101, 20, 50, 2 << 16]
        );
        for (i, (a, b)) in saved.chunks(4).zip(state.chunks(4)).enumerate() {
            if ![CORRECT, REFERENCE, SCALE, ATTACK, WINDOW, SHIFTER].contains(&i) {
                assert_eq!(a, b, "word {i} kept");
            }
        }
        assert!(tune.correct && tune.window == 2400 && tune.reference == 432.0);
        assert!(Arc::ptr_eq(&reading, &tune.reading()), "the tuner display keeps its reading");
        let mut back = Tune::from_reatune(&state, 48000).unwrap();
        assert!(back.update_state(&saved));
        assert_eq!(back.settings(), next);
        assert_eq!(back.save_state().unwrap(), saved);
        let mut short = Vec::new();
        next.write(&mut short);
        assert_eq!(short.len(), 4 * DEFAULTS.len());
        assert_eq!(TuneSettings::parse(&short), next);
    }

    /// REAPER passes audio through untouched when correction is off, and when it is on but the
    /// input is in tune or has no pitch.
    #[test]
    fn passes_audio_it_does_not_correct() {
        let mut seed = 7u32;
        let noise: Vec<f32> = (0..48000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                0.2 * ((seed >> 8) as f32 / (1 << 24) as f32 - 0.5)
            })
            .collect();
        let off = &mut Tune::from_reatune(&chunk(&[]), 48000).unwrap();
        let tone = sine(451.0, 48000);
        assert_eq!(run(off, &tone), tone);
        let on = &mut Tune::from_reatune(&chunk(&[(CORRECT, 1)]), 48000).unwrap();
        assert_eq!(run(on, &noise), noise);
        let in_tune = sine(440.0, 48000);
        let on = &mut Tune::from_reatune(&chunk(&[(CORRECT, 1)]), 48000).unwrap();
        assert_eq!(run(on, &in_tune), in_tune);
    }

    #[test]
    fn reads_the_pitch_for_a_tuner() {
        let mut tune = Tune::from_reatune(&chunk(&[]), 48000).unwrap();
        let reading = tune.reading();
        assert!(reading.detected().is_none());
        run(&mut tune, &sine(445.0, 9600));
        let got = reading.detected().unwrap();
        assert_eq!((got.note, got.name.as_str()), (69, "A4"));
        assert!((got.cents - 19.56).abs() < 0.5, "{got:?}");
        let mut low = Tune::from_reatune(&chunk(&[(REFERENCE, 432)]), 48000).unwrap();
        run(&mut low, &sine(440.0, 9600));
        let got = low.detected().unwrap();
        assert!((got.cents - 31.77).abs() < 0.5, "{got:?}");
        run(&mut low, &vec![0.0; 4800]);
        assert!(low.detected().is_none());
    }

    /// 450 Hz corrected with a 100 ms window and attack: REAPER's shift closes 1 - 1/e of the
    /// way to A4 every window (-24.1, -33.0, -36.2 cents after one, two, three).
    #[test]
    fn correction_approaches_the_nearest_note() {
        let mut tune = Tune::from_reatune(&chunk(&[(CORRECT, 1), (WINDOW, 100), (ATTACK, 100)]), 48000).unwrap();
        let target = -1200.0 * (450.0f64 / 440.0).log2();
        let input = sine(450.0, 4800);
        for k in 1..=4 {
            run(&mut tune, &input);
            let want = target * (1.0 - (-(k as f64)).exp());
            assert!((tune.shift - want).abs() < 0.5, "window {k}: {} vs {want}", tune.shift);
        }
        let out = run(&mut tune, &sine(450.0, 48000));
        let hz = crate::stock::pitch::crossing_hz(&out[24000..], 48000.0);
        assert!((1200.0 * (hz / 440.0).log2()).abs() < 1.0, "{hz}");
    }

    /// Notes outside the scale are skipped: with only C allowed (bit 3, three semitones above
    /// A), A4 goes up to C5.
    #[test]
    fn the_scale_picks_the_target() {
        let tune = Tune::from_reatune(&chunk(&[(CORRECT, 1), (SCALE, 1 << 3)]), 48000).unwrap();
        assert!((tune.target(440.0).unwrap() - 300.0).abs() < 1e-9);
        let all = Tune::from_reatune(&chunk(&[(CORRECT, 1)]), 48000).unwrap();
        let got = all.target(301.0).unwrap();
        assert!((got + 42.712).abs() < 0.001, "{got}");
    }
}
