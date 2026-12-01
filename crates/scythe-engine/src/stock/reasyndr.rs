//! ReaSynDr, REAPER's drum synth. Its only parameter is "Multiout"; the four drums are fixed
//! and were measured from REAPER 7.73 renders of every key at several velocities, positions
//! and sample rates (`examples/stock_ref.rs`):
//!
//! - keys 0-3 of every octave of 16 keys play a kick, a snare, a tom and a hat; the other
//!   twelve are silent. A hit is a one-shot: note-offs are ignored, and hits overlap, also on
//!   the same drum;
//! - each drum is `env(t) (a sin(2π fc t + β(t) sin(2π fm t)) + (1 - a) noise)` times the
//!   velocity over 127, starting at 0 on the note-on frame; `env` rises linearly over the
//!   attack, is held at 1 while `top - t / decay` is above it and then falls linearly with it
//!   until the hit ends at 0 (all in seconds, so the drums keep their length at any rate);
//! - the noise is white and different on every hit (REAPER's own renders differ there too);
//! - without Multiout every drum plays on both outputs; with it the kick, snare, tom and hat
//!   play alone on outputs 1 to 4. The track's own audio passes through underneath.

use std::f64::consts::TAU;

use super::marked_params;
use super::params::{Params, Spec, Unit, spec};
use crate::clap_host::ParamInfo;
use crate::fx::{Effect, ProcessContext};

const SPECS: &[Spec] = &[spec(0, "Multiout", Unit::Switch, 1.0)];

/// A fresh ReaSynDr's parameters as REAPER 7.73 stores them.
pub(crate) const DEFAULTS: [f32; 1] = [0.0];

/// One of the four drums.
#[derive(Debug, Clone, Copy)]
struct Drum {
    carrier: f64,
    modulator: f64,
    /// The modulation index, `index + index_per_second × t`.
    index: f64,
    index_per_second: f64,
    attack: f64,
    top: f64,
    decay: f64,
    /// How much of it is the oscillator; the rest is noise.
    tone: f64,
}

impl Drum {
    fn length(&self) -> f64 {
        self.top * self.decay
    }

    fn envelope(&self, t: f64) -> f64 {
        (t / self.attack).min(self.top - t / self.decay).clamp(0.0, 1.0)
    }
}

const DRUMS: [Drum; 4] = [
    Drum {
        carrier: 50.0,
        modulator: 50.0,
        index: 0.3,
        index_per_second: 0.0,
        attack: 0.005,
        top: 1.16,
        decay: 0.05,
        tone: 1.0,
    },
    Drum {
        carrier: 80.0,
        modulator: 30.0,
        index: 0.0,
        index_per_second: 1.0,
        attack: 0.008,
        top: 1.48,
        decay: 0.1,
        tone: 0.9,
    },
    Drum {
        carrier: 500.0,
        modulator: 300.0,
        index: 0.3,
        index_per_second: 0.0,
        attack: 0.005,
        top: 1.16,
        decay: 0.05,
        tone: 1.0,
    },
    Drum {
        carrier: 120.0,
        modulator: 6000.0,
        index: 0.0,
        index_per_second: 1.0,
        attack: 0.002,
        top: 1.1,
        decay: 0.03,
        tone: 0.999,
    },
];

struct Hit {
    drum: usize,
    gain: f64,
    /// Frames since the note-on.
    frame: u64,
}

pub struct DrumSynth {
    params: Params,
    sample_rate: u32,
    hits: Vec<Hit>,
    events: Vec<(usize, [u8; 3])>,
    noise: u64,
}

impl DrumSynth {
    pub fn from_reasyndr(chunk: &[u8], sample_rate: u32) -> Option<Self> {
        Some(Self {
            params: Params::new(marked_params(chunk)?, SPECS, &DEFAULTS),
            sample_rate,
            hits: Vec::new(),
            events: Vec::new(),
            noise: 0x2545_f491_4f6c_dd1d,
        })
    }

    fn multiout(&self) -> bool {
        self.params.get(0) >= 0.5
    }

    fn white(&mut self) -> f64 {
        self.noise ^= self.noise << 13;
        self.noise ^= self.noise >> 7;
        self.noise ^= self.noise << 17;
        (self.noise >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }

    fn note(&mut self, msg: [u8; 3]) {
        let drum = (msg[1] % 16) as usize;
        if msg[0] & 0xf0 == 0x90 && msg[2] > 0 && drum < DRUMS.len() {
            self.hits.push(Hit { drum, gain: msg[2] as f64 / 127.0, frame: 0 });
        }
    }

    /// Adds `n` frames of the drums to `outs`: drum k to output k with Multiout (drums without
    /// an output are lost), else all of them to the first two.
    fn render(&mut self, outs: &mut [&mut [f32]], n: usize, ctx: &ProcessContext) {
        let mut events = std::mem::take(&mut self.events);
        ctx.block_midi(n, &mut events);
        let multi = self.multiout();
        let sr = self.sample_rate as f64;
        let mut next = 0;
        for i in 0..n {
            while let Some(&(_, msg)) = events.get(next).filter(|e| e.0 <= i) {
                next += 1;
                self.note(msg);
            }
            let mut sum = [0.0f64; 4];
            let mut k = 0;
            while k < self.hits.len() {
                let hit = &self.hits[k];
                let d = &DRUMS[hit.drum];
                let t = hit.frame as f64 / sr;
                if t >= d.length() {
                    self.hits.swap_remove(k);
                    continue;
                }
                let (gain, drum) = (hit.gain, hit.drum);
                let phase = TAU * d.carrier * t + (d.index + d.index_per_second * t) * (TAU * d.modulator * t).sin();
                let mut v = d.tone * phase.sin();
                if d.tone < 1.0 {
                    v += (1.0 - d.tone) * self.white();
                }
                sum[drum] += gain * d.envelope(t) * v;
                self.hits[k].frame += 1;
                k += 1;
            }
            if multi {
                for (out, s) in outs.iter_mut().zip(sum) {
                    out[i] += s as f32;
                }
            } else {
                let s: f64 = sum.iter().sum();
                for out in outs.iter_mut().take(2) {
                    out[i] += s as f32;
                }
            }
        }
        self.events = events;
    }
}

impl Effect for DrumSynth {
    fn is_instrument(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn pins(&self) -> (usize, usize) {
        (4, 4)
    }

    fn params(&mut self) -> Vec<ParamInfo> {
        self.params.infos()
    }

    fn param(&mut self, id: u32) -> Option<(f64, String)> {
        self.params.display(id)
    }

    fn set_param(&mut self, id: u32, value: f64) {
        self.params.set(id, value);
    }

    fn set_normalized(&mut self, index: usize, v: f64) -> bool {
        self.params.set_normalized(index, v)
    }

    fn save_state(&mut self) -> Option<Vec<u8>> {
        Some(self.params.chunk())
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32], ctx: &ProcessContext) {
        let n = left.len();
        self.render(&mut [left, right], n, ctx);
    }

    fn process_pins(&mut self, bufs: &mut [Vec<f32>], range: std::ops::Range<usize>, ctx: &ProcessContext) {
        let mut outs: Vec<&mut [f32]> = bufs.iter_mut().take(4).map(|b| &mut b[range.clone()]).collect();
        self.render(&mut outs, range.len(), ctx);
    }

    fn reset(&mut self) {
        self.hits.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::MidiBlock;
    use crate::stock::testing::{chunk, context};

    fn play(params: &[f32], notes: &[(usize, [u8; 3])], frames: usize) -> Vec<Vec<f32>> {
        let mut drums = DrumSynth::from_reasyndr(&chunk(params), 48000).unwrap();
        let midi = MidiBlock { short: notes.to_vec(), ..Default::default() };
        let mut ctx = context();
        ctx.midi = Some(&midi);
        let mut bufs = vec![vec![0.0f32; frames]; 4];
        drums.process_pins(&mut bufs, 0..frames, &ctx);
        bufs
    }

    /// Samples of REAPER 7.73's render of a full-velocity kick (key 0) and tom (key 2).
    #[test]
    fn kick_and_tom_follow_reaper() {
        let kick = play(&DEFAULTS, &[(0, [0x90, 0, 127])], 3000);
        for (i, want) in
            [(0, 0.0), (1, 3.545_151_4e-5), (240, 0.955_336_5), (1160, 0.676_401_85), (2783, -3.025_115e-4)]
        {
            assert!((kick[0][i] - want).abs() < 1e-6, "kick {i}: {} vs {want}", kick[0][i]);
        }
        assert_eq!(kick[0][2784], 0.0);
        assert_eq!(kick[0], kick[1]);
        let tom = play(&DEFAULTS, &[(0, [0x90, 34, 64])], 3000);
        let half = 64.0 / 127.0;
        for (i, want) in [(1, 3.214_627e-4), (270, -0.993_333_2), (435, 0.095_653_12)] {
            assert!((tom[0][i] - want * half).abs() < 1e-6, "tom {i}: {} vs {want}", tom[0][i]);
        }
    }

    #[test]
    fn multiout_puts_each_drum_on_its_own_output() {
        let notes: Vec<(usize, [u8; 3])> = (0..4).map(|k| (k * 8000, [0x90, k as u8, 100])).collect();
        let outs = play(&[1.0], &notes, 32000);
        for (k, out) in outs.iter().enumerate() {
            let loud = |range: std::ops::Range<usize>| out[range].iter().any(|v| v.abs() > 0.01);
            for (d, at) in (0..4).map(|d| (d, d * 8000)) {
                assert_eq!(loud(at..at + 1000), d == k, "drum {d} on output {k}");
            }
        }
    }

    #[test]
    fn other_keys_are_silent_and_hits_are_one_shots() {
        let outs = play(&DEFAULTS, &[(0, [0x90, 4, 127]), (10, [0x90, 0, 127]), (20, [0x80, 0, 0])], 4000);
        assert!(outs[0][..10].iter().all(|&v| v == 0.0));
        assert!(outs[0][1000].abs() > 0.1);
        assert!(outs[2].iter().all(|&v| v == 0.0));
    }

    #[test]
    fn state_round_trips() {
        let original = chunk(&[1.0]);
        let mut drums = DrumSynth::from_reasyndr(&original, 48000).unwrap();
        assert_eq!(drums.save_state().unwrap(), original);
        assert_eq!(drums.params()[0].name, "Multiout");
        drums.set_param(0, 0.0);
        assert_eq!(drums.save_state().unwrap(), chunk(&[0.0]));
    }
}
