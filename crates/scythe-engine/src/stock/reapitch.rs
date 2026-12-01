//! ReaPitch, from the state it stores: one or more pitch shifters run on the input, each with
//! its own shift, volume and pan, mixed with the dry signal.
//!
//! Its chunk: a mono flag (the channels' mean goes through every shifter), the pitch mode
//! (`-1` for the project's default, élastique), the shifter count and size in bytes, two words
//! kept as stored, wet and dry, then per shifter a word kept as stored and its ten parameters
//! as REAPER's `TrackFX_GetParam` reports them. The shift is the sum of the full-range (±24
//! semitones), cents (±200), semitone (±18, whole) and octave (±2, whole) parameters; pan is a
//! balance. With the simple windowed mode every shifter runs REAPER's own algorithm
//! (`pitch::Windowed`) and nulls; élastique, its default, passes a shifter with no shift
//! through as REAPER does and otherwise runs Scythe's grain shifter, as do SoundTouch, Rubber
//! Band and REAPER's other modes, and the formant parameters (élastique's) are kept but not
//! applied.

use super::params::{Spec, Unit, spec};
use super::pitch::{SIMPLE_WINDOWED, Shifter};
use crate::clap_host::ParamInfo;
use crate::fx::{Effect, ProcessContext};

/// A shifter's parameters after its own leading word, in REAPER's order.
const SHIFTER_SPECS: [Spec; 10] = [
    spec(0, "Enabled", Unit::Switch, 1.0),
    spec(1, "Shift (full range)", Unit::Linear(-24.0, 24.0, 2), 1.0),
    spec(2, "Shift (cents)", Unit::Linear(-200.0, 200.0, 0), 1.0),
    spec(3, "Shift (semitones)", Unit::Linear(-18.0, 18.0, 0), 1.0),
    spec(4, "Shift (oct)", Unit::Linear(-2.0, 2.0, 0), 1.0),
    spec(5, "Formant adjust (full range)", Unit::Linear(-24.0, 24.0, 2), 1.0),
    spec(6, "Formant adjust (cents)", Unit::Linear(-200.0, 200.0, 0), 1.0),
    spec(7, "Formant adjust (semitones)", Unit::Linear(-18.0, 18.0, 0), 1.0),
    spec(8, "Volume", Unit::Gain, 2.0),
    spec(9, "Pan", Unit::Linear(-1.0, 1.0, 3), 1.0),
];
const MIX_SPECS: [Spec; 2] = [spec(0, "Wet", Unit::Gain, 2.0), spec(1, "Dry", Unit::Gain, 2.0)];

/// A fresh shifter's parameters, as REAPER 7.73 stores them.
const SHIFTER_DEFAULTS: [f32; 10] = [1.0, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 1.0, 0.5];
const WORDS: usize = 8;
const PER_SHIFTER: usize = 11;
/// The project default pitch mode, élastique.
const DEFAULT_MODE: u32 = u32::MAX;
const ELASTIQUE: std::ops::RangeInclusive<u32> = 6..=11;

struct Voice {
    /// The word before the parameters, kept as stored.
    lead: f32,
    values: [f32; 10],
    shifter: Shifter,
}

impl Voice {
    fn semitones(&self) -> f64 {
        let v = |i: usize| self.values[i] as f64 - 0.5;
        48.0 * v(1) + (400.0 * v(2)).round() / 100.0 + (36.0 * v(3)).round() + 12.0 * (4.0 * v(4)).round()
    }
}

pub struct Pitch {
    words: [u32; 6],
    wet: f32,
    dry: f32,
    voices: Vec<Voice>,
}

fn grain(sample_rate: u32) -> f64 {
    0.05 * sample_rate as f64
}

impl Pitch {
    pub fn from_reapitch(chunk: &[u8], sample_rate: u32) -> Option<Self> {
        let word = |i: usize| chunk.get(i * 4..i * 4 + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
        let float = |i: usize| word(i).map(f32::from_bits);
        let mut words = [0u32; 6];
        for (i, w) in words.iter_mut().enumerate() {
            *w = word(i)?;
        }
        let (count, size) = (words[2] as usize, words[3] as usize / 4);
        if size < PER_SHIFTER || count > 64 {
            return None;
        }
        let mode = words[1];
        let mut voices = Vec::with_capacity(count);
        for k in 0..count {
            let at = WORDS + k * size;
            let mut values = SHIFTER_DEFAULTS;
            for (i, v) in values.iter_mut().enumerate() {
                *v = float(at + 1 + i)?;
            }
            voices.push(Voice {
                lead: float(at)?,
                values,
                shifter: Shifter::for_mode(mode, 2, sample_rate, grain(sample_rate)),
            });
        }
        Some(Self { words, wet: float(6)?, dry: float(7)?, voices })
    }

    fn mode(&self) -> u32 {
        self.words[1]
    }

    fn passes_unshifted(&self) -> bool {
        let mode = self.mode();
        mode == DEFAULT_MODE || ELASTIQUE.contains(&(mode >> 16))
    }

    /// The parameter at REAPER index `index`: its spec and value.
    fn slot(&mut self, index: usize) -> Option<(&'static Spec, &mut f32)> {
        match index {
            0 => Some((&MIX_SPECS[0], &mut self.wet)),
            1 => Some((&MIX_SPECS[1], &mut self.dry)),
            _ => {
                let (k, i) = ((index - 2) / 10, (index - 2) % 10);
                self.voices.get_mut(k).map(|v| (&SHIFTER_SPECS[i], &mut v.values[i]))
            }
        }
    }
}

impl Effect for Pitch {
    fn params(&mut self) -> Vec<ParamInfo> {
        let mut infos: Vec<ParamInfo> = MIX_SPECS
            .iter()
            .zip([1.0, 0.0])
            .enumerate()
            .map(|(i, (s, d))| ParamInfo { id: i as u32, ..s.info(d) })
            .collect();
        for k in 0..self.voices.len() {
            for (i, (s, d)) in SHIFTER_SPECS.iter().zip(SHIFTER_DEFAULTS).enumerate() {
                let info = s.info(d);
                infos.push(ParamInfo {
                    id: (2 + 10 * k + i) as u32,
                    name: format!("{}: {}", k + 1, info.name),
                    ..info
                });
            }
        }
        infos
    }

    fn param(&mut self, id: u32) -> Option<(f64, String)> {
        self.slot(id as usize).map(|(s, v)| s.display(*v))
    }

    fn set_param(&mut self, id: u32, value: f64) {
        if let Some((s, v)) = self.slot(id as usize) {
            *v = s.raw(value);
        }
    }

    fn set_normalized(&mut self, index: usize, value: f64) -> bool {
        match self.slot(index) {
            Some((s, v)) => {
                *v = (value.clamp(0.0, 1.0) * s.range as f64) as f32;
                true
            }
            None => false,
        }
    }

    fn save_state(&mut self) -> Option<Vec<u8>> {
        let mut chunk: Vec<u8> = self.words.iter().flat_map(|w| w.to_le_bytes()).collect();
        chunk.extend(self.wet.to_le_bytes());
        chunk.extend(self.dry.to_le_bytes());
        for v in &self.voices {
            chunk.extend(v.lead.to_le_bytes());
            chunk.extend(v.values.iter().flat_map(|x| x.to_le_bytes()));
        }
        Some(chunk)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32], _ctx: &ProcessContext) {
        let mono = self.words[0] != 0;
        let (wet, dry) = (self.wet as f64, self.dry as f64);
        let passes = self.passes_unshifted();
        let windowed = self.mode() >> 16 == SIMPLE_WINDOWED;
        let plan: Vec<(bool, f64, f64, f64)> = self
            .voices
            .iter()
            .map(|v| {
                let semis = v.semitones();
                let pan = 2.0 * v.values[9] as f64 - 1.0;
                let vol = v.values[8] as f64;
                (v.values[0] >= 0.5, semis, vol * (1.0 - pan).min(1.0), vol * (1.0 + pan).min(1.0))
            })
            .collect();
        let mut out = [0.0f32; 2];
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let input = if mono {
                let m = 0.5 * (*l + *r);
                [m, m]
            } else {
                [*l, *r]
            };
            let (mut sl, mut sr) = (0.0f64, 0.0f64);
            for (v, &(on, semis, gl, gr)) in self.voices.iter_mut().zip(&plan) {
                if !on {
                    continue;
                }
                if semis == 0.0 && passes && !windowed {
                    out = input;
                } else {
                    v.shifter.run(&input, 2f64.powf(semis / 12.0), &mut out);
                }
                sl += gl * out[0] as f64;
                sr += gr * out[1] as f64;
            }
            *l = (wet * sl + dry * *l as f64) as f32;
            *r = (wet * sr + dry * *r as f64) as f32;
        }
    }

    fn reset(&mut self) {
        for v in &mut self.voices {
            v.shifter.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stock::testing::context;

    /// A fresh ReaPitch's state as REAPER 7.73 writes it, with the semitone shift set.
    fn chunk(mode: u32, semis: f32) -> Vec<u8> {
        let mut c: Vec<u8> = [0u32, mode, 1, 44, 2, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
        for v in [1.0f32, 0.0, 0.0, 1.0, 0.5, 0.5, 0.5 + semis / 36.0, 0.5, 0.5, 0.5, 0.5, 1.0, 0.5] {
            c.extend(v.to_le_bytes());
        }
        c
    }

    #[test]
    fn state_round_trips_with_parameter_names() {
        let state = chunk(DEFAULT_MODE, 3.0);
        let mut fx = Pitch::from_reapitch(&state, 48000).unwrap();
        assert_eq!(fx.save_state().unwrap(), state);
        let names: Vec<String> = fx.params().into_iter().map(|p| p.name).collect();
        assert_eq!(names.len(), 12);
        assert_eq!(names[2], "1: Enabled");
        assert_eq!(names[11], "1: Pan");
        assert_eq!(fx.param(5).unwrap().1, "3");
        assert!((fx.voices[0].semitones() - 3.0).abs() < 1e-5);
    }

    /// The default (élastique) passes an unshifted signal as it is, as REAPER does (to 1e-7).
    #[test]
    fn no_shift_passes_through() {
        let mut fx = Pitch::from_reapitch(&chunk(DEFAULT_MODE, 0.0), 48000).unwrap();
        let input: Vec<f32> = (0..4800).map(|i| (i as f32 * 0.01).sin() * 0.3).collect();
        let (mut l, mut r) = (input.clone(), input.clone());
        fx.process(&mut l, &mut r, &context());
        assert_eq!(l, input);
    }

    #[test]
    fn shifts_by_its_semitones() {
        let mut fx = Pitch::from_reapitch(&chunk(SIMPLE_WINDOWED << 16, 3.0), 48000).unwrap();
        let input: Vec<f32> =
            (0..48000).map(|i| (0.4 * (std::f64::consts::TAU * 440.0 * i as f64 / 48000.0).sin()) as f32).collect();
        let (mut l, mut r) = (input.clone(), input.clone());
        for (l, r) in l.chunks_mut(512).zip(r.chunks_mut(512)) {
            fx.process(l, r, &context());
        }
        // REAPER's windowed shifter splices grains, so its zero crossings run a little slow.
        let hz = crate::stock::pitch::crossing_hz(&l[4800..], 48000.0);
        assert!((1200.0 * (hz / (440.0 * 2f64.powf(0.25))).log2()).abs() < 10.0, "{hz}");
    }
}
