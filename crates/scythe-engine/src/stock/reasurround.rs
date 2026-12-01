//! ReaSurround (REAPER's older surround panner), from the state it stores: the room scale,
//! the centre trim, its inputs (gain, LFE send, position, diffuse, bias, angle, mute and solo,
//! name) and its speakers (gain, position, influence, flags, name). The gains were measured
//! from REAPER 7.73 renders of grids of fixed positions on stereo and 5.1 layouts
//! (`examples/stock_ref.rs`):
//!
//! - each speaker hears a source by its own distance alone (no normalising across speakers):
//!   full within 0.02, then falling linearly to silence at 0.02 + 0.98 × its influence, the
//!   distance taken in three dimensions with the speakers' positions times the room scale;
//! - the centre trim scales speakers near the middle: fully at X = 0, fading to none at
//!   |X| = 0.5;
//! - LFE speakers take each input times a quarter of its LFE send; input and speaker gains,
//!   mutes and solos multiply in.
//!
//! Not matched: diffuse (REAPER then widens each speaker's reach by a rule not modelled), bias
//! and angle (no effect was found on single inputs).

use super::reasurroundpan::Reader;
use crate::clap_host::ParamInfo;
use crate::fx::{Effect, ProcessContext};

const LFE: u32 = 4;
const MUTE: u32 = 1;
const SOLO: u32 = 2;
/// The distance within which a speaker plays a source at full gain.
const CORE: f64 = 0.02;

#[derive(Debug, Clone, PartialEq)]
struct Input {
    /// Gain, LFE send, X, Y, Z, diffuse, bias, angle.
    values: [f64; 8],
    flags: u32,
    name: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
struct Speaker {
    /// Gain, X, Y, Z, influence.
    values: [f64; 5],
    flags: u32,
    name: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
struct State {
    header: [u32; 9],
    center_trim: f64,
    unknown: f64,
    scale: [f64; 3],
    inputs: Vec<Input>,
    speakers: Vec<Speaker>,
    rest: Vec<u8>,
}

impl State {
    fn parse(data: &[u8]) -> Option<Self> {
        let mut r = Reader { data, at: 0 };
        let mut header = [0; 9];
        for h in &mut header {
            *h = r.word()?;
        }
        let (center_trim, unknown) = (r.double()?, r.double()?);
        let scale = [r.double()?, r.double()?, r.double()?];
        let (ins, outs) = (r.word()? as usize, r.word()? as usize);
        if ins > 64 || outs > 64 {
            return None;
        }
        let mut inputs = Vec::with_capacity(ins);
        for _ in 0..ins {
            let mut values = [0.0; 8];
            for v in &mut values {
                *v = r.double()?;
            }
            inputs.push(Input { values, flags: r.word()?, name: r.text()? });
        }
        let mut speakers = Vec::with_capacity(outs);
        for _ in 0..outs {
            let mut values = [0.0; 5];
            for v in &mut values {
                *v = r.double()?;
            }
            speakers.push(Speaker { values, flags: r.word()?, name: r.text()? });
        }
        let rest = data.get(r.at..).unwrap_or_default().to_vec();
        Some(Self { header, center_trim, unknown, scale, inputs, speakers, rest })
    }

    fn write(&self) -> Vec<u8> {
        let mut d = Vec::new();
        self.header.iter().for_each(|h| d.extend(h.to_le_bytes()));
        for v in [self.center_trim, self.unknown].iter().chain(&self.scale) {
            d.extend(v.to_le_bytes());
        }
        d.extend((self.inputs.len() as u32).to_le_bytes());
        d.extend((self.speakers.len() as u32).to_le_bytes());
        for i in &self.inputs {
            i.values.iter().for_each(|v| d.extend(v.to_le_bytes()));
            d.extend(i.flags.to_le_bytes());
            d.extend((i.name.len() as u32).to_le_bytes());
            d.extend(&i.name);
        }
        for s in &self.speakers {
            s.values.iter().for_each(|v| d.extend(v.to_le_bytes()));
            d.extend(s.flags.to_le_bytes());
            d.extend((s.name.len() as u32).to_le_bytes());
            d.extend(&s.name);
        }
        d.extend(&self.rest);
        d
    }

    /// The gain of speaker `s` for a source at `at`.
    fn reach(&self, s: &Speaker, at: [f64; 3]) -> f64 {
        let [gain, x, y, z, influence] = s.values;
        let pos = [x * self.scale[0], y * self.scale[1], z * self.scale[2]];
        let d = pos.iter().zip(at).map(|(p, a)| (p - a) * (p - a)).sum::<f64>().sqrt();
        let near = if influence <= 0.0 { 0.0 } else { (1.0 - (d - CORE) / ((1.0 - CORE) * influence)).clamp(0.0, 1.0) };
        let middle = (1.0 - x.abs() / 0.5).max(0.0);
        gain * near * (1.0 - (1.0 - self.center_trim) * middle)
    }

    fn matrix(&self) -> Vec<Vec<f32>> {
        let solo_in = self.inputs.iter().any(|i| i.flags & SOLO != 0);
        let solo_out = self.speakers.iter().any(|s| s.flags & SOLO != 0);
        let heard = |flags: u32, solo: bool| flags & MUTE == 0 && (!solo || flags & SOLO != 0);
        self.inputs
            .iter()
            .map(|i| {
                let [gain, lfe, x, y, z, ..] = i.values;
                self.speakers
                    .iter()
                    .map(|s| {
                        if !heard(i.flags, solo_in) || !heard(s.flags, solo_out) {
                            return 0.0;
                        }
                        let g = if s.flags & LFE != 0 { s.values[0] * lfe * 0.25 } else { self.reach(s, [x, y, z]) };
                        (gain * g) as f32
                    })
                    .collect()
            })
            .collect()
    }
}

pub struct Surround {
    state: State,
    matrix: Vec<Vec<f32>>,
    frame: Vec<f32>,
}

const GLOBAL: usize = 4;
const PER_INPUT: usize = 10;
const PER_SPEAKER: usize = 7;

/// How a stored value maps to the 0..1 parameter REAPER shows.
#[derive(Clone, Copy)]
enum Map {
    /// An amplitude, 4 at full scale (+12 dB).
    Gain,
    /// -1..1.
    Signed,
    /// 0..2.
    Double,
    Plain,
    Flag(u32),
}

impl Map {
    fn normal(self, v: f64, flags: u32) -> f64 {
        match self {
            Self::Gain => v / 4.0,
            Self::Signed => (v + 1.0) / 2.0,
            Self::Double => v / 2.0,
            Self::Plain => v,
            Self::Flag(bit) => (flags & bit != 0) as u8 as f64,
        }
    }

    fn stored(self, n: f64) -> f64 {
        match self {
            Self::Gain => n * 4.0,
            Self::Signed => n * 2.0 - 1.0,
            Self::Double => n * 2.0,
            Self::Plain | Self::Flag(_) => n,
        }
    }
}

const INPUT_FIELDS: [(&str, Map, usize); PER_INPUT] = [
    ("gain", Map::Gain, 0),
    ("X", Map::Signed, 2),
    ("Y", Map::Signed, 3),
    ("Z", Map::Signed, 4),
    ("LFE send", Map::Gain, 1),
    ("diffuse", Map::Plain, 5),
    ("bias", Map::Signed, 6),
    ("angle", Map::Plain, 7),
    ("mute", Map::Flag(MUTE), 0),
    ("solo", Map::Flag(SOLO), 0),
];
const SPEAKER_FIELDS: [(&str, Map, usize); PER_SPEAKER] = [
    ("gain", Map::Gain, 0),
    ("X", Map::Signed, 1),
    ("Y", Map::Signed, 2),
    ("Z", Map::Signed, 3),
    ("influence", Map::Double, 4),
    ("mute", Map::Flag(MUTE), 0),
    ("solo", Map::Flag(SOLO), 0),
];

/// Where a parameter lives.
enum Slot {
    Scale(usize),
    CenterTrim,
    Input(usize, usize),
    Speaker(usize, usize),
}

impl Surround {
    pub fn from_chunk(chunk: &[u8]) -> Option<Self> {
        let state = State::parse(chunk)?;
        let mut s = Self { state, matrix: Vec::new(), frame: Vec::new() };
        s.configure();
        Some(s)
    }

    fn configure(&mut self) {
        self.matrix = self.state.matrix();
        self.frame = vec![0.0; self.state.inputs.len()];
    }

    fn slot(&self, index: usize) -> Option<Slot> {
        if index < 3 {
            return Some(Slot::Scale(index));
        }
        if index == 3 {
            return Some(Slot::CenterTrim);
        }
        let at = index - GLOBAL;
        let ins = self.state.inputs.len();
        if at < ins * PER_INPUT {
            return Some(Slot::Input(at / PER_INPUT, at % PER_INPUT));
        }
        let at = at - ins * PER_INPUT;
        (at < self.state.speakers.len() * PER_SPEAKER).then_some(Slot::Speaker(at / PER_SPEAKER, at % PER_SPEAKER))
    }

    fn normal_value(&self, index: usize) -> Option<f64> {
        Some(match self.slot(index)? {
            Slot::Scale(k) => self.state.scale[k] / 2.0,
            Slot::CenterTrim => self.state.center_trim / 4.0,
            Slot::Input(i, f) => {
                let (_, map, at) = INPUT_FIELDS[f];
                let i = &self.state.inputs[i];
                map.normal(i.values[at], i.flags)
            }
            Slot::Speaker(s, f) => {
                let (_, map, at) = SPEAKER_FIELDS[f];
                let s = &self.state.speakers[s];
                map.normal(s.values[at], s.flags)
            }
        })
    }

    fn set(&mut self, index: usize, n: f64) -> bool {
        let n = n.clamp(0.0, 1.0);
        let set_field = |map: Map, at: usize, values: &mut [f64], flags: &mut u32| match map {
            Map::Flag(bit) if n >= 0.5 => *flags |= bit,
            Map::Flag(bit) => *flags &= !bit,
            _ => values[at] = map.stored(n),
        };
        match self.slot(index) {
            None => return false,
            Some(Slot::Scale(k)) => self.state.scale[k] = n * 2.0,
            Some(Slot::CenterTrim) => self.state.center_trim = n * 4.0,
            Some(Slot::Input(i, f)) => {
                let (_, map, at) = INPUT_FIELDS[f];
                let i = &mut self.state.inputs[i];
                set_field(map, at, &mut i.values, &mut i.flags);
            }
            Some(Slot::Speaker(s, f)) => {
                let (_, map, at) = SPEAKER_FIELDS[f];
                let s = &mut self.state.speakers[s];
                set_field(map, at, &mut s.values, &mut s.flags);
            }
        }
        self.configure();
        true
    }

    fn name(&self, index: usize) -> Option<String> {
        Some(match self.slot(index)? {
            Slot::Scale(k) => format!("scale {}", ["X", "Y", "Z"][k]),
            Slot::CenterTrim => "ctr trim".into(),
            Slot::Input(i, f) => format!("in {} {}", i + 1, INPUT_FIELDS[f].0),
            Slot::Speaker(s, f) => {
                format!("{} {}", String::from_utf8_lossy(&self.state.speakers[s].name), SPEAKER_FIELDS[f].0)
            }
        })
    }

    fn shown(&self, index: usize) -> Option<(f64, String)> {
        let n = self.normal_value(index)?;
        let map = match self.slot(index)? {
            Slot::CenterTrim => Map::Gain,
            Slot::Scale(_) => Map::Plain,
            Slot::Input(_, f) => INPUT_FIELDS[f].1,
            Slot::Speaker(_, f) => SPEAKER_FIELDS[f].1,
        };
        Some(match map {
            Map::Gain => {
                let g = n * 4.0;
                let db = if g <= 0.0 { -150.0 } else { 20.0 * g.log10() };
                (db, if g <= 0.0 { "-inf".into() } else { format!("{db:.1}") })
            }
            _ => (n, format!("{n:.6}")),
        })
    }
}

impl Effect for Surround {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn pins(&self) -> (usize, usize) {
        (self.state.inputs.len(), self.state.speakers.len())
    }

    fn params(&mut self) -> Vec<ParamInfo> {
        let count = GLOBAL + self.state.inputs.len() * PER_INPUT + self.state.speakers.len() * PER_SPEAKER;
        (0..count)
            .filter_map(|k| Some(super::param(k as u32, &self.name(k)?, 0.0, 1.0, self.normal_value(k)?, false)))
            .collect()
    }

    fn param(&mut self, id: u32) -> Option<(f64, String)> {
        self.shown(id as usize)
    }

    fn set_param(&mut self, id: u32, value: f64) {
        self.set(id as usize, value);
    }

    fn normalized(&mut self, index: usize) -> Option<f64> {
        self.normal_value(index)
    }

    fn set_normalized(&mut self, index: usize, v: f64) -> bool {
        self.set(index, v)
    }

    fn save_state(&mut self) -> Option<Vec<u8>> {
        Some(self.state.write())
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32], _ctx: &ProcessContext) {
        let n = left.len();
        self.run(&mut [left, right], n);
    }

    fn process_pins(&mut self, bufs: &mut [Vec<f32>], range: std::ops::Range<usize>, _ctx: &ProcessContext) {
        let n = range.len();
        let mut views: Vec<&mut [f32]> = bufs.iter_mut().map(|b| &mut b[range.clone()]).collect();
        self.run(&mut views, n);
    }
}

impl Surround {
    fn run(&mut self, bufs: &mut [&mut [f32]], n: usize) {
        let (ins, outs) = (self.state.inputs.len(), self.state.speakers.len());
        for t in 0..n {
            for (k, f) in self.frame.iter_mut().enumerate() {
                *f = bufs.get(k).map_or(0.0, |b| b[t]);
            }
            for (o, buf) in bufs.iter_mut().enumerate().take(outs) {
                buf[t] = (0..ins).map(|i| self.frame[i] * self.matrix[i][o]).sum();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    /// States REAPER 7.73 writes for a fresh ReaSurround on a stereo and a 5.1 track.
    const STEREO: &str = "BAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAABgAAAAcAAAAAAAEAAAAAAAAA8D+4HoXrUbjePwAAAAAAAPA/AAAAAAAA8D8AAAAAAADwPwIAAAACAAAAAAAAAAAA8D8AAAAAAAAAAAAAAAAAANC/AAAAAAAA0D8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAJAAAAY2hhbm5lbCAxAAAAAAAA8D8AAAAAAAAAAAAAAAAAANA/AAAAAAAA0D8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAJAAAAY2hhbm5lbCAyAAAAAAAA8D8AAAAAAADwvwAAAAAAAAAAAAAAAAAAAAAAAAAAAADwPwAAAAAEAAAAbGVmdAAAAAAAAPA/AAAAAAAA8D8AAAAAAAAAAAAAAAAAAAAAAAAAAAAA8D8AAAAABQAAAHJpZ2h0";
    const FIVE_ONE: &str = "BAAAAAUAAAAAAAAAAAAAAAAAAAAAAAAABgAAAAcAAAAAAAEAAAAAAAAA8D+4HoXrUbjePwAAAAAAAPA/AAAAAAAA8D8AAAAAAADwPwIAAAAGAAAAAAAAAAAA8D8AAAAAAAAAAAAAAAAAANC/AAAAAAAA0D8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAJAAAAY2hhbm5lbCAxAAAAAAAA8D8AAAAAAAAAAAAAAAAAANA/AAAAAAAA0D8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAJAAAAY2hhbm5lbCAyAAAAAAAA8D8AAAAAAADwvwAAAAAAAPA/AAAAAAAAAAAAAAAAAADwPwAAAAAKAAAAZnJvbnQgbGVmdAAAAAAAAPA/AAAAAAAA8D8AAAAAAADwPwAAAAAAAAAAAAAAAAAA8D8AAAAACwAAAGZyb250IHJpZ2h0AAAAAAAA8D8AAAAAAAAAAAAAAAAAAPA/AAAAAAAAAAAAAAAAAADwPwAAAAAMAAAAZnJvbnQgY2VudGVyAAAAAAAA8D8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADwPwQAAAADAAAATEZFAAAAAAAA8D8AAAAAAADwvwAAAAAAAPC/AAAAAAAAAAAAAAAAAADwPwAAAAAJAAAAYmFjayBsZWZ0AAAAAAAA8D8AAAAAAADwPwAAAAAAAPC/AAAAAAAAAAAAAAAAAADwPwAAAAAKAAAAYmFjayByaWdodA==";

    fn decode(b64: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD.decode(b64).unwrap()
    }

    #[test]
    fn states_round_trip() {
        for b64 in [STEREO, FIVE_ONE] {
            let chunk = decode(b64);
            let mut s = Surround::from_chunk(&chunk).unwrap();
            assert_eq!(s.save_state().unwrap(), chunk);
        }
        let mut s = Surround::from_chunk(&decode(STEREO)).unwrap();
        let names: Vec<String> = s.params().into_iter().map(|p| p.name).collect();
        assert_eq!(names.len(), 38);
        assert_eq!(
            [&names[3], &names[8], &names[24], &names[28]],
            ["ctr trim", "in 1 LFE send", "left gain", "left influence"]
        );
        assert_eq!(s.param(5).unwrap().1, "0.375000");
        s.set_normalized(5, 0.3);
        let again = Surround::from_chunk(&s.save_state().unwrap()).unwrap();
        assert!((again.state.inputs[0].values[2] + 0.4).abs() < 1e-12);
    }

    /// Gains REAPER 7.73 rendered for a source at these positions on its default 5.1 layout,
    /// then with the centre trimmed to half and the front left speaker's influence halved.
    #[test]
    fn gains_follow_reaper() {
        let mut state = State::parse(&decode(FIVE_ONE)).unwrap();
        let check = |state: &State, x: f64, y: f64, want: [f64; 6]| {
            let mut s = Surround::from_chunk(&state.write()).unwrap();
            s.state.inputs[0].values[2..5].copy_from_slice(&[x, y, 0.0]);
            s.configure();
            for (g, w) in s.matrix[0].iter().zip(want) {
                assert!((*g as f64 - w).abs() < 1e-6, "({x}, {y}): {:?} vs {want:?}", s.matrix[0]);
            }
        };
        check(&state, -0.5, 1.0, [0.510204, 0.0, 0.510204, 0.0, 0.0, 0.0]);
        check(&state, -0.25, 0.75, [0.213705, 0.0, 0.659639, 0.0, 0.0, 0.0]);
        check(&state, 0.0, 0.0, [0.0; 6]);
        check(&state, -0.9, -0.1, [0.0, 0.0, 0.0, 0.0, 0.096389, 0.0]);
        state.center_trim = 0.5;
        check(&state, -0.5, 0.5, [0.298871, 0.0, 0.149435, 0.0, 0.0, 0.0]);
        state.center_trim = 1.0;
        state.speakers[0].values[4] = 0.5;
        check(&state, -1.0, 0.5, [0.020408, 0.0, 0.0, 0.0, 0.0, 0.0]);
    }
}
