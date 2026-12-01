//! ReaVoice, from the parameters it stores: every MIDI note it receives plays a copy of the
//! input shifted by the note's distance from the centre note, under an envelope.
//!
//! What REAPER 7.73 renders showed (probes in `examples/stock_ref.rs`): a voice's level is
//! `minvol + (1 - minvol) * velocity / 127`; it rises linearly over the attack, then holds, or
//! with a sustain time falls by 8 time constants over it, and falls linearly at full scale
//! over the release; the newest note takes the oldest voice once `Maxvox` play. The input
//! is delayed by 96 ms, which REAPER compensates as latency, so envelopes start 96 ms ahead
//! of the audio they shape and the centre note plays the input as it is. Shifted voices run
//! through Scythe's own grain shifter, its grains following the input's period, not REAPER's
//! shifter, so they do not null.

use super::params::{Params, Spec, Unit, spec};
use super::pitch::{DelayLine, Taps, Yin};
use crate::clap_host::ParamInfo;
use crate::fx::{Effect, ProcessContext};

const SPECS: &[Spec] = &[
    spec(0, "Wet", Unit::Gain, 2.0),
    spec(1, "Dry", Unit::Gain, 2.0),
    spec(2, "Minvol", Unit::Gain, 2.0),
    spec(3, "Maxvox", Unit::Linear(1.0, 8.0, 0), 1.0),
    spec(4, "Attack", Unit::Ms(1000.0), 1.0),
    spec(5, "Sustain", Unit::Ms(10000.0), 1.0),
    spec(6, "Release", Unit::Ms(4000.0), 1.0),
    spec(7, "MIDI Chan", Unit::Steps(16.0), 1.0),
    spec(8, "Center note", Unit::Steps(127.0), 1.0),
];

/// A fresh ReaVoice's parameters as REAPER 7.73 stores them.
pub const DEFAULTS: [f32; 9] = [1.0, 0.0, 1e-4, 0.0, 0.005, 0.0, 0.025, 0.0, 0.472_440_96];

/// How far the input is delayed, in seconds.
const LOOKAHEAD: f64 = 0.096;
/// Grain length of the shifted voices, in seconds.
const GRAIN: f64 = 0.05;

struct Voice {
    channel: u8,
    note: u8,
    gain: f64,
    level: f64,
    attacking: bool,
    releasing: bool,
    ratio: f64,
    taps: Taps,
}

pub struct Voices {
    /// The two words before the parameters (0 and -1).
    head: [u8; 8],
    params: Params,
    sample_rate: f64,
    line: DelayLine,
    voices: Vec<Voice>,
    events: Vec<(usize, [u8; 3])>,
    lookahead: usize,
    /// The input's pitch, read every `DETECT` frames, which the voices' grains follow.
    yin: Yin,
    history: Vec<f32>,
    filled: usize,
    grain: f64,
}

/// Frames between pitch detections.
const DETECT: usize = 1024;

impl Voices {
    /// Two words, the parameter count and the parameters as f32 in parameter order.
    pub fn from_reavoice(chunk: &[u8], sample_rate: u32) -> Option<Self> {
        let count = u32::from_le_bytes(chunk.get(8..12)?.try_into().ok()?) as usize;
        let values: Vec<f32> =
            chunk.get(12..12 + 4 * count)?.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        let lookahead = (LOOKAHEAD * sample_rate as f64).round() as usize;
        Some(Self {
            head: chunk[..8].try_into().ok()?,
            params: Params::new(values, SPECS, &DEFAULTS),
            sample_rate: sample_rate as f64,
            line: DelayLine::new(2, lookahead + (GRAIN * sample_rate as f64) as usize),
            voices: Vec::new(),
            events: Vec::new(),
            lookahead,
            yin: Yin::new(sample_rate, 1024, 50.0, 2000.0),
            history: Vec::new(),
            filled: 0,
            grain: GRAIN * sample_rate as f64,
        })
    }

    fn max_voices(&self) -> usize {
        (1.0 + 7.0 * self.params.get(3) as f64).round_ties_even().clamp(1.0, 8.0) as usize
    }

    fn per_frame(&self, index: usize, full: f64) -> f64 {
        let frames = self.params.get(index) as f64 * full / 1000.0 * self.sample_rate;
        if frames < 1.0 { 1.0 } else { 1.0 / frames }
    }

    fn note_on(&mut self, channel: u8, note: u8, velocity: u8) {
        if self.voices.len() >= self.max_voices() {
            self.voices.remove(0);
        }
        let minvol = self.params.get(2) as f64;
        let centre = (self.params.get(8) as f64 * 127.0).round();
        let grain = 2.0 * GRAIN * self.sample_rate;
        self.voices.push(Voice {
            channel,
            note,
            gain: minvol + (1.0 - minvol) * velocity as f64 / 127.0,
            level: 0.0,
            attacking: true,
            releasing: false,
            ratio: 2f64.powf((note as f64 - centre) / 12.0),
            taps: {
                let mut taps = Taps::new(grain, self.lookahead as f64);
                taps.set_grain(self.grain);
                taps
            },
        });
    }

    /// Grains of whole periods of the input's pitch keep a voice's two taps in phase.
    fn follow_pitch(&mut self) {
        self.filled = 0;
        let span = self.yin.span();
        let start = self.history.len() - span;
        if let Some(hz) = self.yin.detect(&self.history[start..]) {
            let period = self.sample_rate / hz;
            let half = (GRAIN * self.sample_rate / (2.0 * period)).round().max(1.0);
            self.grain = 2.0 * half * period;
            for v in &mut self.voices {
                v.taps.set_grain(self.grain);
            }
        }
        self.history.drain(..start);
    }

    fn handle(&mut self, msg: [u8; 3]) {
        let chan = (self.params.get(7) as f64 * 16.0).round() as u8;
        let (status, channel) = (msg[0] & 0xf0, msg[0] & 0x0f);
        if chan != 0 && channel + 1 != chan {
            return;
        }
        match status {
            0x90 if msg[2] > 0 => self.note_on(channel, msg[1], msg[2]),
            0x80 | 0x90 => self
                .voices
                .iter_mut()
                .filter(|v| v.channel == channel && v.note == msg[1])
                .for_each(|v| v.releasing = true),
            0xb0 if msg[1] == 123 || msg[1] == 120 => self.voices.iter_mut().for_each(|v| v.releasing = true),
            _ => {}
        }
    }
}

impl Effect for Voices {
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
        let mut chunk = self.head.to_vec();
        chunk.extend((self.params.values.len() as u32).to_le_bytes());
        chunk.extend(self.params.values.iter().flat_map(|v| v.to_le_bytes()));
        Some(chunk)
    }

    /// It plays the track's MIDI items, which the preview synth would otherwise play.
    fn is_instrument(&self) -> bool {
        true
    }

    fn latency(&mut self) -> usize {
        self.lookahead
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32], ctx: &ProcessContext) {
        let mut events = std::mem::take(&mut self.events);
        ctx.block_midi(left.len(), &mut events);
        let (wet, dry) = (self.params.get(0) as f64, self.params.get(1) as f64);
        let attack = self.per_frame(4, 1000.0);
        let sustain = self.params.get(5) as f64 * 10.0 * self.sample_rate;
        let decay = if sustain >= 1.0 { (-8.0 / sustain).exp() } else { 1.0 };
        let release = self.per_frame(6, 4000.0);
        let mut next = 0;
        let mut frame = [0.0f32; 2];
        for (i, (l, r)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
            while let Some(&(_, msg)) = events.get(next).filter(|e| e.0 <= i) {
                next += 1;
                self.handle(msg);
            }
            self.line.push(&[*l, *r]);
            self.history.push(0.5 * (*l + *r));
            self.filled += 1;
            if self.filled >= DETECT && self.history.len() >= self.yin.span() {
                self.follow_pitch();
            }
            let (mut sl, mut sr) = (0.0, 0.0);
            for v in &mut self.voices {
                if v.releasing {
                    v.level -= release;
                } else if v.attacking {
                    v.level += attack;
                    if v.level >= 1.0 {
                        v.level = 1.0;
                        v.attacking = false;
                    }
                } else {
                    v.level *= decay;
                }
                if v.level <= 0.0 {
                    continue;
                }
                v.taps.run(&self.line, v.ratio, &mut frame);
                let g = v.level * v.gain;
                sl += g * frame[0] as f64;
                sr += g * frame[1] as f64;
            }
            self.voices.retain(|v| v.level > 0.0 || (v.attacking && !v.releasing));
            let lag = self.lookahead as f64;
            *l = (wet * sl + dry * self.line.read(0, lag)) as f32;
            *r = (wet * sr + dry * self.line.read(1, lag)) as f32;
        }
        self.events = events;
    }

    fn reset(&mut self) {
        self.line.reset();
        self.voices.clear();
        self.history.clear();
        self.filled = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::MidiBlock;
    use crate::stock::testing::context;

    fn chunk(values: &[f32]) -> Vec<u8> {
        let mut c = vec![0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff];
        c.extend((values.len() as u32).to_le_bytes());
        c.extend(values.iter().flat_map(|v| v.to_le_bytes()));
        c
    }

    fn run(fx: &mut Voices, input: &[f32], midi: &[(usize, [u8; 3])]) -> Vec<f32> {
        let mut out = Vec::new();
        for (k, block) in input.chunks(512).enumerate() {
            let at = k * 512;
            let short = midi.iter().filter(|e| (at..at + 512).contains(&e.0)).map(|&(o, b)| (o - at, b)).collect();
            let m = MidiBlock { short, ..Default::default() };
            let (mut l, mut r) = (block.to_vec(), block.to_vec());
            let mut cx = context();
            cx.midi = Some(&m);
            fx.process(&mut l, &mut r, &cx);
            out.extend(l);
        }
        out
    }

    #[test]
    fn state_round_trips_with_reapers_defaults() {
        let state = chunk(&DEFAULTS);
        let mut fx = Voices::from_reavoice(&state, 48000).unwrap();
        assert_eq!(fx.save_state().unwrap(), state);
        assert_eq!(fx.max_voices(), 1);
        assert_eq!(fx.param(8).unwrap().0, 60.0);
        assert_eq!(fx.latency(), 4608);
    }

    /// The centre note plays the input delayed by the lookahead, at its velocity's level
    /// after a 5 ms attack, as REAPER renders it (to float precision).
    #[test]
    fn the_centre_note_plays_the_input() {
        let mut fx = Voices::from_reavoice(&chunk(&DEFAULTS), 48000).unwrap();
        let input: Vec<f32> = (0..30000).map(|i| (0.4 * (i as f64 * 0.0288).sin()) as f32).collect();
        let out = run(&mut fx, &input, &[(1000, [0x90, 60, 100]), (20000, [0x80, 60, 0])]);
        let g = 1e-4 + (1.0 - 1e-4) * 100.0 / 127.0;
        for i in [6000, 10000, 19999] {
            assert!((out[i] as f64 - g * input[i - 4608] as f64).abs() < 1e-6, "frame {i}");
        }
        assert!(out[..1000].iter().all(|v| *v == 0.0));
        assert!(out[20000 + 4800..].iter().all(|v| *v == 0.0));
    }

    #[test]
    fn voices_follow_their_notes() {
        let values = [1.0, 0.0, 1e-4, 1.0, 0.005, 0.0, 0.025, 0.0, 0.472_440_96];
        let mut fx = Voices::from_reavoice(&chunk(&values), 48000).unwrap();
        let input: Vec<f32> =
            (0..48000).map(|i| (0.4 * (std::f64::consts::TAU * 220.0 * i as f64 / 48000.0).sin()) as f32).collect();
        let out = run(&mut fx, &input, &[(0, [0x90, 67, 127])]);
        let hz = crate::stock::pitch::crossing_hz(&out[10000..], 48000.0);
        assert!((1200.0 * (hz / (220.0 * 2f64.powf(7.0 / 12.0))).log2()).abs() < 3.0, "{hz}");
    }
}
