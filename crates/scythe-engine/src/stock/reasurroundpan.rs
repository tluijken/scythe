//! ReaSurroundPan, from the state it stores: its inputs (gain, LFE send, position, divergence,
//! delay, mute and solo, name and colour) and its speakers (gain, position, influence, flags,
//! name), the centre and side percentages and the pan law. The gains were measured from
//! REAPER 7.73 renders of grids of fixed positions on stereo, quad, 5.1 and 7.1 layouts
//! (`examples/stock_ref.rs`):
//!
//! - the speakers stand in rows of equal Y. A source pans between the rows above and below it
//!   by Y, and within each of those rows between the speakers left and right of it by X; each
//!   speaker's gain is the product of the two weights, each the pan law of the source's
//!   distance from the speaker as a fraction of the gap (0 at the speaker, 1 at the
//!   neighbour). Beyond the outermost row or speaker the nearest one takes it all;
//! - the pan law (dB at the middle) blends the 0 dB law (`min(1, 2w)`), the sine law (-3 dB)
//!   and the linear law (-6 dB) linearly in dB;
//! - a speaker's influence divides its own distances, so below 1 it falls off sooner;
//! - "center %" crossfades the pan with and without the front row's inner speakers, "side %"
//!   with and without the rows between the front and the back row;
//! - LFE speakers take each input times its LFE send; input and speaker gains, mutes and solos
//!   multiply in, and each input is delayed by its delay.
//!
//! Not matched: divergence, heights (Z) and the Z shape, speakers off a grid of rows (REAPER
//! then pans by another rule), centre and side percentages both under 100 % (within 3e-2), and
//! the glide REAPER makes into new settings over the next few hundred frames.

use crate::clap_host::ParamInfo;
use crate::fx::{Effect, ProcessContext};

const LFE: u32 = 4;
const MUTE: u32 = 1;
const SOLO: u32 = 2;

#[derive(Debug, Clone, PartialEq)]
struct Input {
    gain: f64,
    lfe: f64,
    x: f64,
    y: f64,
    z: f64,
    divergence: f64,
    delay: f64,
    flags: u32,
    name: Vec<u8>,
    colour: [u8; 4],
}

#[derive(Debug, Clone, PartialEq)]
struct Speaker {
    gain: f64,
    x: f64,
    y: f64,
    z: f64,
    influence: f64,
    flags: u32,
    name: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
struct State {
    header: [u32; 8],
    center: f64,
    side: f64,
    inputs: Vec<Input>,
    speakers: Vec<Speaker>,
    /// The gain at the middle between two speakers, in dB.
    law: f64,
    rest: Vec<u8>,
}

pub(super) struct Reader<'a> {
    pub(super) data: &'a [u8],
    pub(super) at: usize,
}

impl Reader<'_> {
    pub(super) fn bytes(&mut self, n: usize) -> Option<&[u8]> {
        let b = self.data.get(self.at..self.at + n)?;
        self.at += n;
        Some(b)
    }

    pub(super) fn word(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }

    pub(super) fn double(&mut self) -> Option<f64> {
        Some(f64::from_le_bytes(self.bytes(8)?.try_into().ok()?))
    }

    pub(super) fn text(&mut self) -> Option<Vec<u8>> {
        let n = self.word()? as usize;
        Some(self.bytes(n)?.to_vec())
    }
}

impl State {
    fn parse(data: &[u8]) -> Option<Self> {
        let mut r = Reader { data, at: 0 };
        let mut header = [0; 8];
        for h in &mut header {
            *h = r.word()?;
        }
        let (center, side) = (r.double()?, r.double()?);
        let (ins, outs) = (r.word()? as usize, r.word()? as usize);
        if ins > 64 || outs > 64 {
            return None;
        }
        let mut inputs = Vec::with_capacity(ins);
        for _ in 0..ins {
            let v: Vec<f64> = (0..7).map(|_| r.double()).collect::<Option<_>>()?;
            let flags = r.word()?;
            let name = r.text()?;
            let colour = r.bytes(4)?.try_into().ok()?;
            inputs.push(Input {
                gain: v[0],
                lfe: v[1],
                x: v[2],
                y: v[3],
                z: v[4],
                divergence: v[5],
                delay: v[6],
                flags,
                name,
                colour,
            });
        }
        let mut speakers = Vec::with_capacity(outs);
        for _ in 0..outs {
            let v: Vec<f64> = (0..5).map(|_| r.double()).collect::<Option<_>>()?;
            let flags = r.word()?;
            let name = r.text()?;
            speakers.push(Speaker { gain: v[0], x: v[1], y: v[2], z: v[3], influence: v[4], flags, name });
        }
        let law = r.double().unwrap_or(-3.0);
        let rest = data.get(r.at..).unwrap_or_default().to_vec();
        Some(Self { header, center, side, inputs, speakers, law, rest })
    }

    fn write(&self) -> Vec<u8> {
        let mut d = Vec::new();
        self.header.iter().for_each(|h| d.extend(h.to_le_bytes()));
        d.extend(self.center.to_le_bytes());
        d.extend(self.side.to_le_bytes());
        d.extend((self.inputs.len() as u32).to_le_bytes());
        d.extend((self.speakers.len() as u32).to_le_bytes());
        for i in &self.inputs {
            for v in [i.gain, i.lfe, i.x, i.y, i.z, i.divergence, i.delay] {
                d.extend(v.to_le_bytes());
            }
            d.extend(i.flags.to_le_bytes());
            d.extend((i.name.len() as u32).to_le_bytes());
            d.extend(&i.name);
            d.extend(i.colour);
        }
        for s in &self.speakers {
            for v in [s.gain, s.x, s.y, s.z, s.influence] {
                d.extend(v.to_le_bytes());
            }
            d.extend(s.flags.to_le_bytes());
            d.extend((s.name.len() as u32).to_le_bytes());
            d.extend(&s.name);
        }
        d.extend(self.law.to_le_bytes());
        d.extend(&self.rest);
        d
    }
}

/// The weight of a speaker `w` of the way from its neighbour to it (1 at the speaker).
fn law(db: f64, w: f64) -> f64 {
    let w = w.clamp(0.0, 1.0);
    let db = db.clamp(-6.0, 0.0);
    let (full, sine, linear) = ((2.0 * w).min(1.0), (std::f64::consts::FRAC_PI_2 * w).sin(), w);
    if db >= -3.0 {
        let t = -db / 3.0;
        (1.0 - t) * full + t * sine
    } else {
        let t = (-db - 3.0) / 3.0;
        (1.0 - t) * sine + t * linear
    }
}

/// The two neighbours of `v` among `coords` (equal when `v` is on one or beyond the ends),
/// and each coordinate's distance from `v` as a fraction of the gap between them.
fn neighbours(coords: impl Iterator<Item = f64> + Clone, v: f64) -> Option<(f64, f64)> {
    let below = coords.clone().filter(|&c| c <= v).fold(None, |m: Option<f64>, c| Some(m.map_or(c, |m| m.max(c))));
    let above = coords.filter(|&c| c >= v).fold(None, |m: Option<f64>, c| Some(m.map_or(c, |m| m.min(c))));
    match (below, above) {
        (Some(b), Some(a)) => Some((b, a)),
        (Some(b), None) => Some((b, b)),
        (None, Some(a)) => Some((a, a)),
        (None, None) => None,
    }
}

fn fraction((lo, hi): (f64, f64), c: f64, v: f64) -> Option<f64> {
    if c != lo && c != hi {
        return None;
    }
    Some(if lo == hi { 0.0 } else { (v - c).abs() / (hi - lo) })
}

impl State {
    fn is_center(&self, s: &Speaker) -> bool {
        let panned = || self.speakers.iter().filter(|s| s.flags & LFE == 0);
        let front = panned().map(|s| s.y).fold(f64::NEG_INFINITY, f64::max);
        let row = || panned().filter(|o| o.y == front).map(|o| o.x);
        let (lo, hi) = (row().fold(f64::INFINITY, f64::min), row().fold(f64::NEG_INFINITY, f64::max));
        s.y == front && lo < s.x && s.x < hi
    }

    fn is_side(&self, s: &Speaker) -> bool {
        let ys = || self.speakers.iter().filter(|s| s.flags & LFE == 0).map(|s| s.y);
        let (lo, hi) = (ys().fold(f64::INFINITY, f64::min), ys().fold(f64::NEG_INFINITY, f64::max));
        lo < s.y && s.y < hi
    }

    /// Each speaker's gain for a source at (`x`, `y`), with the centre and side speakers in
    /// use or left out.
    fn pan_with(&self, x: f64, y: f64, center: bool, side: bool, out: &mut [f64]) {
        let used: Vec<usize> = (0..self.speakers.len())
            .filter(|&k| {
                let s = &self.speakers[k];
                s.flags & LFE == 0 && (center || !self.is_center(s)) && (side || !self.is_side(s))
            })
            .collect();
        let Some(rows) = neighbours(used.iter().map(|&k| self.speakers[k].y), y) else { return };
        for &k in &used {
            let s = &self.speakers[k];
            let Some(uy) = fraction(rows, s.y, y) else { continue };
            let row = used.iter().map(|&o| &self.speakers[o]).filter(|o| o.y == s.y).map(|o| o.x);
            let Some(ux) = neighbours(row, x).and_then(|n| fraction(n, s.x, x)) else { continue };
            let reach = |u: f64| 1.0 - (u / s.influence).min(1.0);
            out[k] += law(self.law, reach(uy)) * law(self.law, reach(ux));
        }
    }

    /// Each speaker's gain for a source at (`x`, `y`).
    fn pan(&self, x: f64, y: f64) -> Vec<f64> {
        let mut gains = vec![0.0; self.speakers.len()];
        let mut part = vec![0.0; self.speakers.len()];
        for (center, wc) in [(true, self.center), (false, 1.0 - self.center)] {
            for (side, ws) in [(true, self.side), (false, 1.0 - self.side)] {
                if wc * ws == 0.0 {
                    continue;
                }
                part.fill(0.0);
                self.pan_with(x, y, center, side, &mut part);
                for (g, p) in gains.iter_mut().zip(&part) {
                    *g += wc * ws * p;
                }
            }
        }
        gains
    }

    /// The gain from every input to every speaker, inputs first.
    fn matrix(&self) -> Vec<Vec<f32>> {
        let solo_in = self.inputs.iter().any(|i| i.flags & SOLO != 0);
        let solo_out = self.speakers.iter().any(|s| s.flags & SOLO != 0);
        let heard = |flags: u32, solo: bool| flags & MUTE == 0 && (!solo || flags & SOLO != 0);
        self.inputs
            .iter()
            .map(|i| {
                let panned = self.pan(i.x, i.y);
                self.speakers
                    .iter()
                    .zip(panned)
                    .map(|(s, p)| {
                        if !heard(i.flags, solo_in) || !heard(s.flags, solo_out) {
                            return 0.0;
                        }
                        let send = if s.flags & LFE != 0 { i.lfe } else { p };
                        (i.gain * s.gain * send) as f32
                    })
                    .collect()
            })
            .collect()
    }
}

/// One input's delay line.
struct Delay {
    buf: Vec<f32>,
    at: usize,
}

impl Delay {
    fn new(frames: usize) -> Self {
        Self { buf: vec![0.0; frames], at: 0 }
    }

    fn run(&mut self, x: f32) -> f32 {
        if self.buf.is_empty() {
            return x;
        }
        let out = self.buf[self.at];
        self.buf[self.at] = x;
        self.at = (self.at + 1) % self.buf.len();
        out
    }
}

pub struct SurroundPan {
    state: State,
    sample_rate: u32,
    matrix: Vec<Vec<f32>>,
    delays: Vec<Delay>,
    frame: Vec<f32>,
}

/// Parameters per input and per speaker, after the six global ones.
const PER_INPUT: usize = 9;
const PER_SPEAKER: usize = 3;
const GLOBAL: usize = 6;

impl SurroundPan {
    pub fn from_chunk(chunk: &[u8], sample_rate: u32) -> Option<Self> {
        let state = State::parse(chunk)?;
        let mut pan = Self { state, sample_rate, matrix: Vec::new(), delays: Vec::new(), frame: Vec::new() };
        pan.configure();
        Some(pan)
    }

    fn configure(&mut self) {
        self.matrix = self.state.matrix();
        let sr = self.sample_rate as f64;
        self.delays = self.state.inputs.iter().map(|i| Delay::new((i.delay.max(0.0) * sr) as usize)).collect();
        self.frame = vec![0.0; self.state.inputs.len()];
    }

    /// (input or speaker number, field) of parameter `index`.
    fn locate(&self, index: usize) -> Option<(Option<usize>, Option<usize>, usize)> {
        let ins = self.state.inputs.len();
        if index < GLOBAL {
            return Some((None, None, index));
        }
        let at = index - GLOBAL;
        if at < ins * PER_INPUT {
            return Some((Some(at / PER_INPUT), None, at % PER_INPUT));
        }
        let at = at - ins * PER_INPUT;
        (at < self.state.speakers.len() * PER_SPEAKER).then_some((None, Some(at / PER_SPEAKER), at % PER_SPEAKER))
    }

    /// The normalised value of parameter `index`, as `TrackFX_GetParamNormalized` reports it.
    fn normal_value(&self, index: usize) -> Option<f64> {
        let flag = |flags: u32, bit: u32| (flags & bit != 0) as u8 as f64;
        Some(match self.locate(index)? {
            (None, None, 0) => self.state.center,
            (None, None, 1) => self.state.side,
            (None, None, _) => 0.0,
            (Some(i), _, f) => {
                let i = &self.state.inputs[i];
                match f {
                    0 => i.gain / 4.0,
                    1 => (1.0 - i.x) / 2.0,
                    2 => (i.y + 1.0) / 2.0,
                    3 => i.z,
                    4 => i.lfe / 4.0,
                    5 => i.divergence,
                    6 => (i.delay / 0.04).max(0.0).sqrt(),
                    7 => flag(i.flags, MUTE),
                    _ => flag(i.flags, SOLO),
                }
            }
            (None, Some(s), f) => {
                let s = &self.state.speakers[s];
                match f {
                    0 => s.gain / 4.0,
                    1 => flag(s.flags, MUTE),
                    _ => flag(s.flags, SOLO),
                }
            }
        })
    }

    fn set(&mut self, index: usize, v: f64) -> bool {
        let Some(place) = self.locate(index) else { return false };
        let v = v.clamp(0.0, 1.0);
        let set_flag = |flags: &mut u32, bit: u32| {
            if v >= 0.5 { *flags |= bit } else { *flags &= !bit }
        };
        match place {
            (None, None, 0) => self.state.center = v,
            (None, None, 1) => self.state.side = v,
            (None, None, _) => return false,
            (Some(i), _, f) => {
                let i = &mut self.state.inputs[i];
                match f {
                    0 => i.gain = v * 4.0,
                    1 => i.x = 1.0 - 2.0 * v,
                    2 => i.y = 2.0 * v - 1.0,
                    3 => i.z = v,
                    4 => i.lfe = v * 4.0,
                    5 => i.divergence = v,
                    6 => i.delay = 0.04 * v * v,
                    7 => set_flag(&mut i.flags, MUTE),
                    _ => set_flag(&mut i.flags, SOLO),
                }
            }
            (None, Some(s), f) => {
                let s = &mut self.state.speakers[s];
                match f {
                    0 => s.gain = v * 4.0,
                    1 => set_flag(&mut s.flags, MUTE),
                    _ => set_flag(&mut s.flags, SOLO),
                }
            }
        }
        self.configure();
        true
    }

    fn name(&self, index: usize) -> Option<String> {
        const GLOBALS: [&str; GLOBAL] = ["center %", "side %", "Z shape", "scene X", "scene Y", "scene Z"];
        const INPUT: [&str; PER_INPUT] = ["gain", "X", "Y", "Z", "LFE", "divergence", "delay", "mute", "solo"];
        const SPEAKER: [&str; PER_SPEAKER] = ["gain", "mute", "solo"];
        Some(match self.locate(index)? {
            (None, None, f) => GLOBALS[f].to_owned(),
            (Some(i), _, f) => format!("in {} {}", i + 1, INPUT[f]),
            (None, Some(s), f) => format!("out {} {}", s + 1, SPEAKER[f]),
        })
    }

    fn shown(&self, index: usize) -> Option<(f64, String)> {
        let v = self.normal_value(index)?;
        let db = |g: f64| {
            let d = if g <= 0.0 { -150.0 } else { 20.0 * g.log10() };
            (d, if g <= 0.0 { "-inf".to_owned() } else { format!("{d:.1}") })
        };
        let switch = |on: bool, yes: &str, no: &str| (on as u8 as f64, if on { yes.into() } else { no.into() });
        Some(match self.locate(index)? {
            (None, None, 0 | 1) => (v * 100.0, format!("{:.0}", v * 100.0)),
            (None, None, 2) => (0.0, "none".into()),
            (None, None, _) => (0.0, "0".into()),
            (Some(i), _, f) => {
                let i = &self.state.inputs[i];
                match f {
                    0 => db(i.gain),
                    1 => (i.x * 100.0, format!("{:.0}", i.x * 100.0)),
                    2 => (i.y * 100.0, format!("{:.0}", i.y * 100.0)),
                    3 => (i.z * 100.0, format!("{:.0}", i.z * 100.0)),
                    4 => db(i.lfe),
                    5 => (i.divergence * 100.0, format!("{:.0}", i.divergence * 100.0)),
                    6 => (i.delay * 1000.0, format!("{:.1}", i.delay * 1000.0)),
                    7 => switch(i.flags & MUTE != 0, "muted", "not muted"),
                    _ => switch(i.flags & SOLO != 0, "soloed", "not soloed"),
                }
            }
            (None, Some(s), f) => {
                let s = &self.state.speakers[s];
                match f {
                    0 => db(s.gain),
                    1 => switch(s.flags & MUTE != 0, "muted", "not muted"),
                    _ => switch(s.flags & SOLO != 0, "soloed", "not soloed"),
                }
            }
        })
    }

    fn run(&mut self, bufs: &mut [&mut [f32]], n: usize) {
        let (ins, outs) = (self.state.inputs.len(), self.state.speakers.len());
        for t in 0..n {
            for (k, d) in self.delays.iter_mut().enumerate() {
                self.frame[k] = d.run(bufs.get(k).map_or(0.0, |b| b[t]));
            }
            for (o, buf) in bufs.iter_mut().enumerate().take(outs) {
                buf[t] = (0..ins).map(|i| self.frame[i] * self.matrix[i][o]).sum();
            }
        }
    }
}

impl Effect for SurroundPan {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn pins(&self) -> (usize, usize) {
        (self.state.inputs.len(), self.state.speakers.len())
    }

    fn params(&mut self) -> Vec<ParamInfo> {
        let count = GLOBAL + self.state.inputs.len() * PER_INPUT + self.state.speakers.len() * PER_SPEAKER;
        (0..count)
            .filter_map(|k| {
                let name = self.name(k)?;
                let value = self.normal_value(k)?;
                Some(super::param(k as u32, &name, 0.0, 1.0, value, false))
            })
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

    fn reset(&mut self) {
        self.configure();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    /// States REAPER 7.73 writes for a fresh ReaSurroundPan on a stereo and a 5.1 track.
    const STEREO: &str = "BAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQAAAAIAAAAAAAAAAADwPwAAAAAAAPA/AgAAAAIAAAAAAAAAAADwPwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAJAAAAY2hhbm5lbCAx8PDw/wAAAAAAAPA/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAkAAABjaGFubmVsIDIgIP//AAAAAAAA8D8AAAAAAADwvwAAAAAAAPA/AAAAAAAAAAAAAAAAAADwPwAAAAAKAAAAbGVmdCBmcm9udAAAAAAAAPA/AAAAAAAA8D8AAAAAAADwPwAAAAAAAAAAAAAAAAAA8D8AAAAACwAAAHJpZ2h0IGZyb250AAAAAAAACMA=";
    const FIVE_ONE: &str = "BAAAAAAAAAAFAAAAAAAAAAAAAAAAAAAAAQAAAAIAAAAAAAAAAADwPwAAAAAAAPA/AgAAAAYAAAAAAAAAAADwPwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAJAAAAY2hhbm5lbCAx8PDw/wAAAAAAAPA/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAkAAABjaGFubmVsIDIgIP//AAAAAAAA8D8AAAAAAADwvwAAAAAAAPA/AAAAAAAAAAAAAAAAAADwPwAAAAAKAAAAbGVmdCBmcm9udAAAAAAAAPA/AAAAAAAA8D8AAAAAAADwPwAAAAAAAAAAAAAAAAAA8D8AAAAACwAAAHJpZ2h0IGZyb250AAAAAAAA8D8AAAAAAAAAAAAAAAAAAPA/AAAAAAAAAAAAAAAAAADwPwAAAAAMAAAAY2VudGVyIGZyb250AAAAAAAA8D8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADwPwQAAAADAAAATEZFAAAAAAAA8D8AAAAAAADwvwAAAAAAAPC/AAAAAAAAAAAAAAAAAADwPwAAAAANAAAAbGVmdCBzdXJyb3VuZAAAAAAAAPA/AAAAAAAA8D8AAAAAAADwvwAAAAAAAAAAAAAAAAAA8D8AAAAADgAAAHJpZ2h0IHN1cnJvdW5kAAAAAAAACMA=";

    fn decode(b64: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD.decode(b64).unwrap()
    }

    #[test]
    fn states_round_trip() {
        for b64 in [STEREO, FIVE_ONE] {
            let chunk = decode(b64);
            let mut pan = SurroundPan::from_chunk(&chunk, 48000).unwrap();
            assert_eq!(pan.save_state().unwrap(), chunk);
        }
        let mut pan = SurroundPan::from_chunk(&decode(FIVE_ONE), 48000).unwrap();
        assert_eq!(pan.pins(), (2, 6));
        let names: Vec<String> = pan.params().into_iter().map(|p| p.name).collect();
        assert_eq!(names.len(), 6 + 2 * 9 + 6 * 3);
        assert_eq!(&names[6..9], ["in 1 gain", "in 1 X", "in 1 Y"]);
        assert_eq!(names[24], "out 1 gain");
        pan.set_normalized(7, 0.3);
        pan.set_normalized(8, 0.75);
        assert_eq!(pan.param(7).unwrap().1, "40");
        let again = SurroundPan::from_chunk(&pan.save_state().unwrap(), 48000).unwrap();
        assert!((again.state.inputs[0].x - 0.4).abs() < 1e-12 && again.state.inputs[0].y == 0.5);
    }

    /// Gains REAPER 7.73 rendered for a source at these positions on its default 5.1 layout
    /// (left, right, centre, LFE, left and right surround), and with the centre at 50 %.
    #[test]
    fn gains_follow_reaper() {
        let mut state = State::parse(&decode(FIVE_ONE)).unwrap();
        let check = |state: &State, x: f64, y: f64, want: [f64; 6]| {
            let got = state.pan(x, y);
            for (g, w) in got.iter().zip(want) {
                assert!((g - w).abs() < 1e-6, "({x}, {y}): {got:?} vs {want:?}");
            }
        };
        check(&state, -0.5, 0.5, [0.653282, 0.0, 0.653282, 0.0, 0.353553, 0.146447]);
        check(&state, -0.25, 0.75, [0.375330, 0.0, 0.906127, 0.0, 0.162212, 0.108386]);
        check(&state, 0.45, -0.45, [0.0, 0.271898, 0.318351, 0.0, 0.380203, 0.824724]);
        check(&state, 1.5, 2.0, [0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        state.center = 0.5;
        check(&state, -0.5, 1.0, [0.815493, 0.191342, 0.353553, 0.0, 0.0, 0.0]);
        state.center = 1.0;
        state.law = -4.5;
        check(&state, -0.5, 1.0, [0.603553, 0.0, 0.603553, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn inputs_pan_onto_the_speakers() {
        let mut state = State::parse(&decode(FIVE_ONE)).unwrap();
        state.inputs[0].x = -1.0;
        state.inputs[0].y = 1.0;
        state.inputs[1].lfe = 0.5;
        state.inputs[1].gain = 2.0;
        let mut pan = SurroundPan::from_chunk(&state.write(), 48000).unwrap();
        let mut bufs = vec![vec![1.0f32; 4], vec![0.5f32; 4], vec![9.0; 4], vec![9.0; 4], vec![9.0; 4], vec![9.0; 4]];
        pan.process_pins(&mut bufs, 0..4, &crate::stock::testing::context());
        let want = [1.0, 0.0, std::f32::consts::FRAC_1_SQRT_2, 0.5, 0.5, 0.5];
        for (b, w) in bufs.iter().zip(want) {
            assert!(b.iter().all(|v| (v - w).abs() < 1e-6), "{b:?} vs {w}");
        }
    }
}
