//! Null tests of the dynamics emulations (ReaComp, ReaGate, ReaLimit, ReaXcomp) against
//! REAPER: writes test signals, lets REAPER add each effect to a project, set parameters one
//! case at a time (`TrackFX_SetParam`, or a state chunk), save the project and render it; then
//! bounces every saved project with scythe and prints the largest difference per case and per
//! plugin.
//!
//! cargo run --release -p scythe-engine --example stock_ref -- <work dir> <reaper> [name filter]
//!
//! REAPER runs with `-cfgfile <work dir>/reaper-cfg/reaper.ini`, which must be a configuration
//! without an audio device. Cases already rendered are reused; delete the work dir to redo them.

use std::f64::consts::PI;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use scythe_core::render_settings::RenderSettings;
use scythe_engine::MediaPool;
use scythe_engine::bounce::{BitDepth, Encoding, Finish, bounce_finished};

const SR: usize = 48000;

struct Rng(u64);

impl Rng {
    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

fn write_wav(path: &Path, frames: &[[f64; 2]]) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: SR as u32,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for f in frames {
        w.write_sample(f[0] as f32).unwrap();
        w.write_sample(f[1] as f32).unwrap();
    }
    w.finalize().unwrap();
}

/// A second of tones whose channels step in level at different times.
fn tones() -> Vec<[f64; 2]> {
    (0..SR)
        .map(|i| {
            let t = i as f64 / SR as f64;
            let l = if (0.25..0.6).contains(&t) { 0.5 } else { 0.05 };
            let r = if (0.4..0.8).contains(&t) { 0.3 } else { 0.03 };
            [l * (2.0 * PI * 440.0 * t).sin(), r * (2.0 * PI * 660.0 * t + 0.3).sin()]
        })
        .collect()
}

fn noise(rng: &mut Rng) -> Vec<[f64; 2]> {
    (0..SR)
        .map(|i| {
            let t = i as f64 / SR as f64;
            let a = if t < 0.2 {
                0.02
            } else if t < 0.5 {
                0.4
            } else if t < 0.7 {
                0.1
            } else {
                0.01
            };
            [a * rng.uniform(), a * rng.uniform()]
        })
        .collect()
}

/// Two seconds of kick, snare and hat hits in eighths, the channels weighted differently.
fn drums(rng: &mut Rng) -> Vec<[f64; 2]> {
    let mut x = vec![[0.0; 2]; 2 * SR];
    for k in 0..16 {
        let start = k * SR / 8;
        let vel = [1.0, 0.3, 0.6, 0.3, 0.9, 0.25, 0.5, 0.4][k % 8];
        let len = (2 * SR - start).min(SR / 3);
        let mut phase = 0.0;
        for n in 0..len {
            let t = n as f64 / SR as f64;
            let (l, r) = match k % 4 {
                0 => {
                    phase += 2.0 * PI * (50.0 + 80.0 * (-t * 40.0).exp()) / SR as f64;
                    let v = vel * 0.9 * phase.sin() * (-t * 12.0).exp();
                    (v, 0.2 * v)
                }
                2 => {
                    let v = vel
                        * (rng.uniform() * (-t * 25.0).exp() * 0.5
                            + 0.4 * (2.0 * PI * 190.0 * t).sin() * (-t * 30.0).exp());
                    (v, 0.5 * v)
                }
                _ if n < SR / 20 => {
                    let v = vel * rng.uniform() * (-t * 90.0).exp() * 0.25;
                    (0.3 * v, v)
                }
                _ => (0.0, 0.0),
            };
            x[start + n][0] += l;
            x[start + n][1] += r;
        }
    }
    x
}

/// Five seconds for the pitch effects: an in-tune A4, harmonic notes off pitch (452 and 301
/// Hz), noise, silence and a glide with vibrato.
fn pitched(rng: &mut Rng) -> Vec<[f64; 2]> {
    let mut phase = 0.0;
    (0..5 * SR)
        .map(|i| {
            let t = i as f64 / SR as f64;
            let hz = match t {
                t if t < 1.0 => 440.0,
                t if t < 2.0 => 452.0,
                t if t < 3.0 => 301.0,
                t if t < 3.75 => return [0.1 * rng.uniform(); 2],
                t if t < 3.9 => return [0.0; 2],
                t => 200.0 * 2f64.powf((t - 3.9) / 1.1) * (1.0 + 0.01 * (2.0 * PI * 5.0 * t).sin()),
            };
            phase += 2.0 * PI * hz / SR as f64;
            let pure = t < 1.0;
            let v =
                if pure { 0.4 * phase.sin() } else { (1..6).map(|k| 0.3 * (k as f64 * phase).sin() / k as f64).sum() };
            [v, 0.8 * v]
        })
        .collect()
}

fn dc_steps() -> Vec<[f64; 2]> {
    (0..SR).map(|i| if (SR * 3 / 10..SR * 7 / 10).contains(&i) { [0.5; 2] } else { [0.1; 2] }).collect()
}

/// Every test input, by name, with its length in seconds.
fn signals() -> Vec<(&'static str, Vec<[f64; 2]>)> {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let main = [tones(), noise(&mut rng), drums(&mut rng), dc_steps()].concat();
    let key = [drums(&mut rng), tones(), noise(&mut rng), dc_steps()].concat();
    let ramp: Vec<[f64; 2]> =
        (0..5 * SR).map(|i| [10f64.powf((-48.0 + 48.0 * i as f64 / (5 * SR) as f64) / 20.0); 2]).collect();
    let mut lim = vec![[0.1; 2]; 5 * SR];
    lim[SR * 3 / 10][0] = 1.0;
    for f in &mut lim[SR * 6 / 10..SR * 6 / 10 + 10] {
        *f = [0.8; 2];
    }
    for f in &mut lim[SR * 13 / 10..SR * 15 / 10] {
        *f = [0.5; 2];
    }
    for (i, f) in lim.iter_mut().enumerate().take(5 * SR / 2).skip(2 * SR) {
        *f = [0.1 + 0.6 * (2.0 * PI * 1000.0 * i as f64 / SR as f64).sin(); 2];
    }
    for (i, f) in lim.iter_mut().enumerate().take(7 * SR / 2).skip(3 * SR) {
        *f = [0.7 * (2.0 * PI * 11025.0 * i as f64 / SR as f64 + 0.4).sin(); 2];
    }
    let mut bursts = vec![[0.1; 2]; 12 * SR];
    for (k, ms) in [5, 10, 20, 50, 100, 200, 400].into_iter().enumerate() {
        let start = ((0.5 + k as f64 * 1.6) * SR as f64) as usize;
        for f in &mut bursts[start..start + ms * SR / 1000] {
            *f = [0.5; 2];
        }
    }
    let mut steps = Vec::new();
    for base in [0.2, 0.26, 0.3, 0.4] {
        let mut s = vec![[base; 2]; SR];
        for f in &mut s[SR / 2..SR / 2 + SR * 3 / 10] {
            *f = [0.5; 2];
        }
        steps.extend(s);
    }
    for base in [0.2, 0.3] {
        let mut s = vec![[base; 2]; SR];
        s[SR / 2] = [0.9; 2];
        steps.extend(s);
    }
    let mut imp = vec![[0.0; 2]; SR];
    imp[SR / 10] = [0.5; 2];
    vec![
        ("main", main),
        ("key", key),
        ("ramp", ramp),
        ("lim", lim),
        ("bursts", bursts),
        ("steps", steps),
        ("imp", imp),
        ("pitched", pitched(&mut rng)),
    ]
}

fn template(dir: &Path, name: &str, seconds: usize, sidechain: bool) -> String {
    let item = |file: &str| {
        format!(
            "    <ITEM\n      POSITION 0\n      LENGTH {seconds}\n      FADEIN 1 0 0 1 0 0 0\n      FADEOUT 1 0 0 1 0 0 0\n      <SOURCE WAVE\n        FILE \"{}\"\n      >\n    >\n",
            dir.join(format!("in_{file}.wav")).display()
        )
    };
    let mut t = format!(
        "<REAPER_PROJECT 0.1 \"7.73/linux-x86_64\" 1762500000\n  SAMPLERATE {SR} 1 0\n  SELECTION 0 {seconds}\n  RENDER_FILE \"{}\"\n  RENDER_PATTERN \"\"\n  RENDER_FMT 0 2 {SR}\n  RENDER_1X 0\n  RENDER_RANGE 1 0 0 0 1000\n  RENDER_RESAMPLE 3 0 1\n  RENDER_ADDTOPROJ 0\n  RENDER_STEMS 0\n  RENDER_DITHER 0\n  <RENDER_CFG\n    ZXZhdyAAAQ==\n  >\n  MASTER_VOLUME 1 0 -1 -1 1\n",
        dir.display()
    );
    if sidechain {
        t += &format!("  <TRACK\n    NAME key\n    MAINSEND 0 0\n{}  >\n", item("key"));
    }
    t += "  <TRACK\n    NAME main\n    NCHAN 4\n";
    if sidechain {
        t += "    AUXRECV 0 0 1 0 0 0 0 0 2 -1:U 0 -1 ''\n";
    }
    t += &item(name);
    t += "  >\n>\n";
    t
}

/// Three seconds of `channels` channels, each a tone of its own whose level steps, with a click
/// on every channel at 0.5 s.
fn multichannel(channels: usize) -> Vec<Vec<f32>> {
    (0..3 * SR)
        .map(|i| {
            let t = i as f64 / SR as f64;
            (0..channels)
                .map(|c| {
                    let level = if ((t * 2.0 + c as f64 * 0.3) as usize).is_multiple_of(2) { 0.3 } else { 0.1 };
                    let click = if i == SR / 2 { 0.4 } else { 0.0 };
                    (level * (2.0 * PI * (220.0 + 110.0 * c as f64) * t).sin() + click) as f32
                })
                .collect()
        })
        .collect()
}

fn write_multichannel(path: &Path, frames: &[Vec<f32>]) {
    let spec = hound::WavSpec {
        channels: frames[0].len() as u16,
        sample_rate: SR as u32,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for f in frames {
        for &s in f {
            w.write_sample(s).unwrap();
        }
    }
    w.finalize().unwrap();
}

/// A ReaSurroundPan `<VST` block: inputs at (x, y) and speakers (name, x, y, flags: 4 for
/// LFE), with the centre and side amounts, the pan law in dB and each speaker's influence.
struct SurroundPan<'a> {
    inputs: &'a [(f64, f64)],
    speakers: &'a [(&'a str, f64, f64, u32)],
    center: f64,
    side: f64,
    law: f64,
    influence: &'a [f64],
}

impl SurroundPan<'_> {
    fn block(&self) -> String {
        let mut d = Vec::new();
        for w in [4u32, 0, 5, 0, 0, 0, 1, 2] {
            d.extend(w.to_le_bytes());
        }
        d.extend(self.center.to_le_bytes());
        d.extend(self.side.to_le_bytes());
        d.extend((self.inputs.len() as u32).to_le_bytes());
        d.extend((self.speakers.len() as u32).to_le_bytes());
        for (k, &(x, y)) in self.inputs.iter().enumerate() {
            for v in [1.0, 0.0, x, y, 0.0, 0.0, 0.0] {
                d.extend(f64::to_le_bytes(v));
            }
            d.extend(0u32.to_le_bytes());
            let name = format!("channel {}", k + 1);
            d.extend((name.len() as u32).to_le_bytes());
            d.extend(name.as_bytes());
            d.extend([0xf0, 0xf0, 0xf0, 0xff]);
        }
        for (k, &(name, x, y, flags)) in self.speakers.iter().enumerate() {
            for v in [1.0, x, y, 0.0, self.influence.get(k).copied().unwrap_or(1.0)] {
                d.extend(f64::to_le_bytes(v));
            }
            d.extend(flags.to_le_bytes());
            d.extend((name.len() as u32).to_le_bytes());
            d.extend(name.as_bytes());
        }
        d.extend(self.law.to_le_bytes());
        vst_block(
            "VST: ReaSurroundPan (Cockos)\" reasurround2.vst.so 0 \"\" 1920168498<56535472737232726561737572726F75> \"\"",
            b"2rsr",
            (self.inputs.len(), self.speakers.len()),
            &d,
        )
    }
}

/// A `<VST` block for the plugin `title` (the line's arguments after its opening quote) with id
/// `id`, `pins` inputs and outputs on the first channels, and state `data`.
fn vst_block(title: &str, id: &[u8; 4], pins: (usize, usize), data: &[u8]) -> String {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut h = id.to_vec();
    h.extend(0xfeed_5eee_u32.to_le_bytes());
    for n in [pins.0, pins.1] {
        h.extend((n as u32).to_le_bytes());
        for pin in 0..n {
            h.extend((1u64 << pin).to_le_bytes());
        }
    }
    for w in [data.len() as u32, 1, 0x0010_0000] {
        h.extend(w.to_le_bytes());
    }
    let lines = |bytes: &[u8]| {
        b64.encode(bytes).as_bytes().chunks(128).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>()
    };
    let mut out = vec![format!("<VST \"{title}")];
    out.extend(lines(&h));
    out.extend(lines(data));
    out.push("AAAQAAAA".into());
    out.push(">".into());
    out.join("\n")
}

const QUAD: &[(&str, f64, f64, u32)] = &[
    ("left front", -1.0, 1.0, 0),
    ("right front", 1.0, 1.0, 0),
    ("left rear", -1.0, -1.0, 0),
    ("right rear", 1.0, -1.0, 0),
];
const FIVE_ONE: &[(&str, f64, f64, u32)] = &[
    ("left front", -1.0, 1.0, 0),
    ("right front", 1.0, 1.0, 0),
    ("center front", 0.0, 1.0, 0),
    ("LFE", 0.0, 0.0, 4),
    ("left surround", -1.0, -1.0, 0),
    ("right surround", 1.0, -1.0, 0),
];
const SEVEN_ONE: &[(&str, f64, f64, u32)] = &[
    ("left front", -1.0, 1.0, 0),
    ("right front", 1.0, 1.0, 0),
    ("center front", 0.0, 1.0, 0),
    ("LFE", 0.0, 0.0, 4),
    ("left side", -1.0, 0.0, 0),
    ("right side", 1.0, 0.0, 0),
    ("left rear", -1.0, -1.0, 0),
    ("right rear", 1.0, -1.0, 0),
];

/// A ReaSurround `<VST` block: inputs at (x, y, z), speakers (name, x, y, flags) with their
/// influence, and the centre trim and room scale.
fn reasurround_block(
    inputs: &[(f64, f64, f64)],
    speakers: &[(&str, f64, f64, u32)],
    influence: &[f64],
    trim: f64,
    scale: [f64; 3],
) -> String {
    let mut d = Vec::new();
    for w in [4u32, 5, 0, 0, 0, 0, 6, 7, 0x10000] {
        d.extend(w.to_le_bytes());
    }
    for v in [trim, 0.48].iter().chain(&scale) {
        d.extend(v.to_le_bytes());
    }
    d.extend((inputs.len() as u32).to_le_bytes());
    d.extend((speakers.len() as u32).to_le_bytes());
    for (k, &(x, y, z)) in inputs.iter().enumerate() {
        for v in [1.0, 0.0, x, y, z, 0.0, 0.0, 0.0] {
            d.extend(f64::to_le_bytes(v));
        }
        let name = format!("channel {}", k + 1);
        d.extend(0u32.to_le_bytes());
        d.extend((name.len() as u32).to_le_bytes());
        d.extend(name.as_bytes());
    }
    for (k, &(name, x, y, flags)) in speakers.iter().enumerate() {
        for v in [1.0, x, y, 0.0, influence.get(k).copied().unwrap_or(1.0)] {
            d.extend(f64::to_le_bytes(v));
        }
        d.extend(flags.to_le_bytes());
        d.extend((name.len() as u32).to_le_bytes());
        d.extend(name.as_bytes());
    }
    vst_block(
        "VST: ReaSurround (Cockos)\" reasurround.vst.so 0 \"\" 1920168548<56535472737264726561737572726F75> \"\"",
        b"drsr",
        (inputs.len(), speakers.len()),
        &d,
    )
}

/// ReaSurroundPan and ReaSurround states for layouts and settings REAPER sets only in their
/// windows, as block files for the runner.
fn surround_blocks() -> Vec<(&'static str, String)> {
    let spread: &[(f64, f64)] =
        &[(-0.25, 0.75), (0.3, -0.8), (0.7, 0.2), (-0.9, -0.1), (0.1, 0.95), (-0.6, 0.35), (0.45, -0.45), (1.3, 0.0)];
    let plain = SurroundPan { inputs: spread, speakers: QUAD, center: 1.0, side: 1.0, law: -3.0, influence: &[] };
    vec![
        ("surpan_quad.vst", plain.block()),
        ("surpan_51.vst", SurroundPan { inputs: &spread[..6], speakers: FIVE_ONE, center: 0.4, ..plain }.block()),
        ("surpan_71.vst", SurroundPan { speakers: SEVEN_ONE, center: 0.7, side: 0.3, law: -4.5, ..plain }.block()),
        (
            "surpan_51_influence.vst",
            SurroundPan { inputs: &spread[..6], speakers: FIVE_ONE, law: -6.0, influence: &[0.6, 1.0, 0.8], ..plain }
                .block(),
        ),
        ("surpan_51_law0.vst", SurroundPan { inputs: &spread[..6], speakers: FIVE_ONE, law: -1.5, ..plain }.block()),
        (
            "sur_quad.vst",
            reasurround_block(
                &spread.iter().map(|&(x, y)| (x, y, 0.0)).collect::<Vec<_>>(),
                QUAD,
                &[0.6, 1.5, 1.0, 0.8],
                1.0,
                [1.0, 1.0, 1.0],
            ),
        ),
        (
            "sur_51.vst",
            reasurround_block(
                &[
                    (-0.25, 0.75, 0.3),
                    (0.3, -0.8, 0.0),
                    (0.7, 0.2, 0.0),
                    (-0.1, 0.9, 0.0),
                    (0.1, 0.95, 0.5),
                    (0.2, 0.4, 0.0),
                ],
                &[
                    ("front left", -1.0, 1.0, 0),
                    ("front right", 1.0, 1.0, 0),
                    ("front center", 0.2, 1.0, 0),
                    ("LFE", 0.0, 0.0, 4),
                    ("back left", -1.0, -1.0, 0),
                    ("back right", 1.0, -1.0, 0),
                ],
                &[1.0, 0.7],
                0.4,
                [1.2, 0.8, 1.0],
            ),
        ),
    ]
}

/// A project whose track, master and render have `channels` channels, playing `in_sur<n>.wav`.
fn multichannel_template(dir: &Path, channels: usize) -> String {
    template(dir, &format!("sur{channels}"), 3, false)
        .replace("RENDER_FMT 0 2", &format!("RENDER_FMT 0 {channels}"))
        .replace("  MASTER_VOLUME", &format!("  MASTER_NCH {channels} 2\n  MASTER_VOLUME"))
        .replace("NCHAN 4", &format!("NCHAN {channels}"))
}

/// Notes for the instruments as (start tick, length, key, velocity) at 960 ticks per quarter
/// and 120 bpm: a single long note, and a grid of chords, extremes of pitch and velocity, short
/// and overlapping notes.
type Notes = Vec<(u32, u32, u8, u8)>;
type RawEvents = Vec<(u32, &'static str)>;

fn note_grids() -> Vec<(&'static str, Notes, RawEvents)> {
    vec![
        ("note", vec![(192, 1920, 69, 100)], vec![]),
        ("bend", vec![(192, 1920, 69, 100)], vec![(960, "e0 00 60"), (1500, "e0 7f 20"), (1800, "e0 00 40")]),
        (
            "notes",
            vec![
                (192, 1920, 69, 100),
                (2400, 480, 48, 127),
                (2400, 480, 60, 64),
                (3360, 240, 84, 90),
                (3700, 900, 96, 30),
                (4800, 960, 36, 110),
                (5000, 300, 108, 100),
                (5200, 700, 69, 100),
                (6000, 1500, 57, 1),
                (7700, 100, 72, 80),
            ],
            vec![],
        ),
        ("drums", drum_notes(&[0, 1, 2, 3]), vec![]),
        ("drum0", drum_notes(&[0]), vec![]),
        ("drum1", drum_notes(&[1]), vec![]),
        ("drum2", drum_notes(&[2]), vec![]),
        ("drum3", drum_notes(&[3]), vec![]),
    ]
}

/// ReaSynDr hits on drum keys `drums` (0-3) in several octaves: velocities from 1 to 127,
/// overlapping and retriggered hits, a short note and a silent key between them.
fn drum_notes(drums: &[u8]) -> Notes {
    let mut notes = Vec::new();
    for (i, &d) in drums.iter().enumerate() {
        let at = i as u32 * 2200;
        notes.extend([
            (at, 480, d, 127),
            (at + 400, 20, d + 16, 64),
            (at + 410, 480, d + 48, 100),
            (at + 900, 480, d + 112, 1),
            (at + 1300, 480, d + 4, 127),
            (at + 1500, 300, d + 32, 90),
            (at + 1503, 300, d, 30),
        ]);
    }
    notes
}

/// A five-second project with one MIDI item holding `notes`.
fn midi_template(dir: &Path, notes: &[(u32, u32, u8, u8)], raw: &[(u32, &str)]) -> String {
    let mut events: Vec<(u32, String)> = raw.iter().map(|&(t, m)| (t, m.to_owned())).collect();
    for &(start, len, key, vel) in notes {
        events.push((start, format!("90 {key:02x} {vel:02x}")));
        events.push((start + len, format!("80 {key:02x} 00")));
    }
    events.sort_by_key(|e| (e.0, e.1.starts_with("90")));
    let mut body = String::new();
    let mut at = 0;
    for (tick, msg) in events {
        let _ = writeln!(body, "        E {} {msg}", tick - at);
        at = tick;
    }
    let _ = writeln!(body, "        E {} b0 7b 00", 9600 - at);
    let mut t = template(dir, "imp", 5, false);
    let item = t.find("    <ITEM").unwrap();
    t.truncate(item);
    t += &format!(
        "    <ITEM\n      POSITION 0\n      LENGTH 5\n      <SOURCE MIDI\n        HASDATA 1 960 QN\n{body}      >\n    >\n  >\n>\n"
    );
    t
}

/// A JSFX that plays each MIDI message it receives as one sample (status, data 1 and data 2
/// packed into 24 bits), one per frame in order, so MIDI effects can be compared as audio.
const MIDI_PROBE: &str = r#"desc:Scythe MIDI probe (one message per sample as audio)
@init
n = 0;
@block
k = 0;
while (k < n - rd) ( q[k*2] = 0; q[k*2+1] = q[(rd+k)*2+1]; k += 1; );
n = n - rd; rd = 0; s = 0;
while (midirecv(ofs, m1, m2, m3)) ( q[n*2] = ofs; q[n*2+1] = m1*65536 + m2*256 + m3; n += 1; );
@sample
rd < n && q[rd*2] <= s ? ( spl0 = q[rd*2+1] / 16777216; spl1 = (q[rd*2] + 1) / 1024; rd += 1; ) : ( spl0 = 0; spl1 = 0; );
s += 1;
"#;

/// Every pitch class from C4 and the extremes, two channels, a controller, the pitch wheel
/// and a program change, for the MIDI probe.
fn probe_events() -> (Notes, RawEvents) {
    let mut notes: Notes = (0..12).map(|k| (100 + k * 100, 50, 60 + k as u8, 100)).collect();
    notes.extend([(1500, 50, 127, 100), (1600, 50, 0, 100)]);
    (notes, vec![(400, "b0 07 50"), (500, "e0 00 50"), (1010, "91 40 30"), (1110, "81 40 00"), (1200, "c0 05 00")])
}

const RUNNER: &str = r#"local dir = os.getenv("WDIR")
local log = io.open(dir .. "/run.log", "a")
local function set_vst_data(tr, b64)
  local _, c = reaper.GetTrackStateChunk(tr, "", false)
  local lines = {}
  for l in (c .. "\n"):gmatch("([^\n]*)\n") do lines[#lines + 1] = l end
  local vst
  for i, l in ipairs(lines) do if l:match("^%s*<VST") then vst = i end end
  lines[vst + 2] = b64
  reaper.SetTrackStateChunk(tr, table.concat(lines, "\n"), false)
end
-- Replaces the header line as well, for states whose length differs from the fresh one.
local function set_vst_full(tr, b64)
  local _, c = reaper.GetTrackStateChunk(tr, "", false)
  local lines = {}
  for l in (c .. "\n"):gmatch("([^\n]*)\n") do lines[#lines + 1] = l end
  local vst
  for i, l in ipairs(lines) do if l:match("^%s*<VST") then vst = i end end
  local out = {}
  for i, l in ipairs(lines) do
    if i == vst + 1 then out[#out + 1] = b64 elseif i ~= vst + 2 then out[#out + 1] = l end
  end
  reaper.SetTrackStateChunk(tr, table.concat(out, "\n"), false)
end
-- Replaces every base64 line of the last VST but the program line after its state.
local function set_vst_state(tr, b64)
  local _, c = reaper.GetTrackStateChunk(tr, "", false)
  local lines = {}
  for l in (c .. "\n"):gmatch("([^\n]*)\n") do lines[#lines + 1] = l end
  local vst, close
  for i, l in ipairs(lines) do if l:match("^%s*<VST") then vst = i end end
  for i = vst + 1, #lines do if lines[i]:match("^%s*>%s*$") then close = i break end end
  local out = {}
  for i, l in ipairs(lines) do
    if i == vst + 1 then out[#out + 1] = b64 elseif i <= vst or i >= close - 1 then out[#out + 1] = l end
  end
  reaper.SetTrackStateChunk(tr, table.concat(out, "\n"), false)
end
-- Replaces the whole <VST block with the one in a file, for states whose header (pins) differs.
local function set_vst_block(tr, file)
  local f = io.open(dir .. "/" .. file)
  local block = f:read("a")
  f:close()
  local _, c = reaper.GetTrackStateChunk(tr, "", false)
  local lines = {}
  for l in (c .. "\n"):gmatch("([^\n]*)\n") do lines[#lines + 1] = l end
  local out, skipping = {}, false
  for _, l in ipairs(lines) do
    if l:match("^%s*<VST") then
      skipping = true
      out[#out + 1] = block
    elseif skipping then
      if l:match("^%s*>%s*$") then skipping = false end
    else
      out[#out + 1] = l
    end
  end
  reaper.SetTrackStateChunk(tr, table.concat(out, "\n"), false)
end
for line in io.lines(os.getenv("LIST")) do
  local name, fxname, tpl, spec = line:match("^([^;]+);([^;]+);([^;]+);?(.*)$")
  if name then
    local ok, err = pcall(function()
      reaper.Main_openProject("noprompt:" .. dir .. "/tpl_" .. tpl .. ".RPP")
      local tr = reaper.GetTrack(0, reaper.CountTracks(0) - 1)
      -- Probe templates already end in the MIDI probe; the effect goes in front of it.
      local fx = reaper.TrackFX_AddByName(tr, fxname, false, tpl:match("^probe") and -1000 or -1)
      for item in spec:gmatch("%S+") do
        local k, v = item:match("^([^=]+)=(.*)$")
        if k == "chunk" then set_vst_data(tr, v)
        elseif k == "block" then set_vst_block(tr, v)
        elseif k == "full" then set_vst_full(tr, v)
        elseif k == "state" then set_vst_state(tr, v)
        elseif k:sub(1, 1) == "e" then
          local env = reaper.GetFXEnvelope(tr, fx, tonumber(k:sub(2)), true)
          for t, val, shape in v:gmatch("([^:,]+):([^:,]+):([^:,]+)") do
            reaper.InsertEnvelopePoint(env, tonumber(t), tonumber(val), tonumber(shape), 0, false, true)
          end
          reaper.Envelope_SortPoints(env)
        else reaper.TrackFX_SetParam(tr, fx, tonumber(k:sub(2)), tonumber(v)) end
      end
      reaper.GetSetProjectInfo_String(0, "RENDER_FILE", dir, true)
      reaper.GetSetProjectInfo_String(0, "RENDER_PATTERN", name .. ".reaper", true)
      reaper.Main_SaveProjectEx(0, dir .. "/" .. name .. ".RPP", 0)
      reaper.Main_OnCommand(42230, 0)
    end)
    log:write((ok and "ok " or "FAIL ") .. name .. " " .. tostring(err or "") .. "\n")
    log:flush()
  end
end
log:close()
reaper.Main_openProject("noprompt:" .. dir .. "/tpl_imp.RPP")
reaper.Main_OnCommand(40004, 0)
"#;

/// ReaLimit's state: version 3, flags, threshold and ceiling in dB, two words, a double and the
/// release as `10^(-dB per second / 20)`.
fn realimit_chunk(flags: u32, threshold: f64, words: [u32; 2]) -> String {
    use base64::Engine as _;
    let mut b = Vec::new();
    b.extend(3u32.to_le_bytes());
    b.extend(flags.to_le_bytes());
    b.extend(threshold.to_le_bytes());
    b.extend(0f64.to_le_bytes());
    b.extend(words[0].to_le_bytes());
    b.extend(words[1].to_le_bytes());
    b.extend(0f64.to_le_bytes());
    b.extend(10f64.powf(-15.0 / 20.0).to_le_bytes());
    base64::engine::general_purpose::STANDARD.encode(b)
}

fn reaxcomp_chunk(output: f64) -> String {
    use base64::Engine as _;
    let mut b = Vec::new();
    b.extend(56u32.to_le_bytes());
    b.extend(4u32.to_le_bytes());
    for top in [200.0f64, 1000.0, 5000.0, 24000.0] {
        for v in [top, 1.0, 0.1, 2.0, 0.0] {
            b.extend(v.to_le_bytes());
        }
        for v in [15i32, 150, 5, 17] {
            b.extend(v.to_le_bytes());
        }
    }
    b.extend(1u32.to_le_bytes());
    b.extend(1u32.to_le_bytes());
    for v in [output, 0.0, 0.0] {
        b.extend(v.to_le_bytes());
    }
    b.extend(2u32.to_le_bytes());
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// A whole VST state for REAPER: the 60-byte header of a two-in, two-out effect whose id is
/// `id`, then `data`.
fn vst_state(id: &[u8; 4], data: &[u8]) -> String {
    use base64::Engine as _;
    let mut b = Vec::new();
    b.extend(id);
    for w in [0xfeed_5eee_u32, 2, 1, 0, 2, 0, 2, 1, 0, 2, 0, data.len() as u32, 1, 0x0010_0000] {
        b.extend(w.to_le_bytes());
    }
    b.extend(data);
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// ReaFIR's state for an EQ curve.
fn reafir_state(points: &[(f32, f32)], fft: u32, mode: u32, gain: f32) -> String {
    let mut b = Vec::new();
    for w in [0x129c, (-90f32).to_bits(), 24f32.to_bits(), fft, 1f32.to_bits(), 0] {
        b.extend(w.to_le_bytes());
    }
    b.extend((points.len() as u32).to_le_bytes());
    b.extend((points.len() as u32).to_le_bytes());
    for (hz, db) in points {
        b.extend(hz.to_le_bytes());
        b.extend(db.to_le_bytes());
    }
    b.extend(mode.to_le_bytes());
    for v in [0.0f32, 0.008_016_032, gain, 3.162_277_8e-5, 0.125] {
        b.extend(v.to_le_bytes());
    }
    for w in [0u32, 0, 0x0200_0002, 1f32.to_bits()] {
        b.extend(w.to_le_bytes());
    }
    vst_state(b"rfer", &b)
}

/// A VST state with the header REAPER writes for `header` (base64), its size set for `data`.
fn state_with_header(header: &str, data: &[u8]) -> String {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut b = b64.decode(header).unwrap();
    let at = b.len() - 12;
    b[at..at + 4].copy_from_slice(&(data.len() as u32).to_le_bytes());
    b.extend(data);
    b64.encode(b)
}

/// ReaTune's state: its default words with some replaced.
fn reatune_state(words: &[(usize, u32)]) -> String {
    let mut w = scythe_engine::stock::reatune::DEFAULTS;
    for &(i, v) in words {
        w[i] = v;
    }
    let data: Vec<u8> = w.iter().flat_map(|v| v.to_le_bytes()).collect();
    state_with_header(
        "bnRlcu5e7f4EAAAAAQAAAAAAAAACAAAAAAAAAAQAAAAAAAAACAAAAAAAAAACAAAAAQAAAAAAAAACAAAAAAAAAGgAAAABAAAAAAAQAA==",
        &data,
    )
}

/// One of ReaPitch's shifters: semitones, cents, full-range shift, octaves, volume and pan as
/// shown.
type PitchShifter = (f32, f32, f32, f32, f32, f32);

/// ReaPitch's state: the mono flag, pitch mode, wet, dry and shifters.
fn reapitch_state(mono: u32, mode: u32, wet: f32, dry: f32, shifters: &[PitchShifter]) -> String {
    let mut b: Vec<u8> = [mono, mode, shifters.len() as u32, 44, 2, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
    b.extend(wet.to_le_bytes());
    b.extend(dry.to_le_bytes());
    for &(semis, cents, full, oct, vol, pan) in shifters {
        let raw = [
            0.0,
            1.0,
            0.5 + full / 48.0,
            0.5 + cents / 400.0,
            0.5 + semis / 36.0,
            0.5 + oct / 4.0,
            0.5,
            0.5,
            0.5,
            vol,
            0.5 + pan / 2.0,
        ];
        b.extend(raw.iter().flat_map(|v: &f32| v.to_le_bytes()));
    }
    state_with_header("Y3Blcu5e7f4CAAAAAQAAAAAAAAACAAAAAAAAAAIAAAABAAAAAAAAAAIAAAAAAAAATAAAAAEAAAAAABAA", &b)
}

/// ReaVoice's state: two words, the parameter count, then its parameters.
fn reavoice_state(params: &[f32]) -> String {
    let mut b: Vec<u8> = [0u32, u32::MAX, params.len() as u32].iter().flat_map(|w| w.to_le_bytes()).collect();
    b.extend(params.iter().flat_map(|v| v.to_le_bytes()));
    state_with_header("Y3Zlcu5e7f4CAAAAAQAAAAAAAAACAAAAAAAAAAIAAAABAAAAAAAAAAIAAAAAAAAAMAAAAAEAAAAAABAA", &b)
}

/// ReaVocode's state: the parameter count, then wet, dry, band count, invert, stereo and
/// ModDry.
fn reavocode_state(params: &[f32; 6]) -> String {
    let mut b: Vec<u8> = 6u32.to_le_bytes().to_vec();
    b.extend(params.iter().flat_map(|v| v.to_le_bytes()));
    state_with_header(
        "ZHZlcu5e7f4EAAAAAQAAAAAAAAACAAAAAAAAAAQAAAAAAAAACAAAAAAAAAACAAAAAQAAAAAAAAACAAAAAAAAABwAAAABAAAAAAAQAA==",
        &b,
    )
}

/// The pitched material with notes for ReaVoice beside it on the same track: the centre note,
/// a fifth up, a chord, a quiet octave and a note on channel 2.
fn voice_template(dir: &Path) -> String {
    let notes: Notes = vec![
        (960, 1920, 60, 100),
        (4800, 1920, 67, 100),
        (6000, 1440, 55, 127),
        (6000, 1440, 64, 64),
        (7700, 700, 72, 1),
    ];
    let midi = midi_template(dir, &notes, &[(8800, "91 3c 50"), (9400, "81 3c 00")]);
    let item = midi.find("    <ITEM").unwrap();
    let end = midi.rfind("  >\n>").unwrap();
    let mut t = template(dir, "pitched", 5, false);
    let at = t.rfind("  >\n>").unwrap();
    t.insert_str(at, &midi[item..end]);
    t
}

/// ReaVerb's state: wet and dry gains, then modules as (tag, floats).
fn reaverb_state(wet: f32, dry: f32, modules: &[(&str, &[f32])]) -> String {
    let mut b: Vec<u8> =
        [-9.0f32, wet, dry, 0.0, 1.0, 1.0, 0.5, 1.0, 1.0, 2.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    for (tag, floats) in modules {
        let mut name = tag.as_bytes().to_vec();
        name.resize(8, 0);
        b.extend(name);
        b.extend(((floats.len() * 4) as u32).to_le_bytes());
        b.extend(floats.iter().flat_map(|v| v.to_le_bytes()));
    }
    vst_state(b"bver", &b)
}

/// `name;effect;template;p<index>=<raw value> …` lines for the Lua runner.
fn cases() -> Vec<String> {
    let mut c = Vec::new();
    let mut add = |name: &str, fx: &str, tpl: &str, spec: &str| c.push(format!("{name};{fx};{tpl};{spec}"));
    // ReaComp: one parameter at a time around a -12 dB threshold, then static curves on a ramp.
    let t = "p0=0.2512";
    for (name, spec) in [
        ("base", ""),
        ("ratio2", "p1=0.010101"),
        ("ratio8", "p1=0.070707"),
        ("ratio_inf", "p1=1"),
        ("ratio_98.5", "p1=0.985"),
        ("attack0", "p2=0"),
        ("attack0.5", "p2=0.001"),
        ("attack10", "p2=0.02"),
        ("attack50", "p2=0.1"),
        ("release0", "p3=0"),
        ("release10", "p3=0.002"),
        ("release500", "p3=0.1"),
        ("rms0", "p13=0"),
        ("rms1", "p13=0.01"),
        ("rms20", "p13=0.2"),
        ("rms100", "p13=1"),
        ("knee6", "p14=0.25"),
        ("knee12", "p14=0.5"),
        ("precomp5", "p4=0.02"),
        ("precomp20", "p4=0.08"),
        ("lowpass2k", "p6=0.1"),
        ("hipass500", "p7=0.025"),
        ("hipass2k", "p7=0.1"),
        ("dry", "p10=0.5"),
        ("wet", "p11=0.5"),
        ("automakeup", "p15=1"),
        ("autorelease10", "p16=1 p3=0.002"),
        ("autorelease500", "p16=1 p3=0.1"),
        ("autorelease_inf", "p16=1 p3=0.002 p1=1"),
        ("legacy0.1", "p14=0.5 p17=0.1"),
        ("legacy0.3", "p14=0.5 p17=0.3"),
        ("legacy0.6", "p14=0.5 p17=0.6"),
        ("legacy0.8", "p14=0.5 p17=0.8"),
        ("legacy1", "p14=0.5 p17=1"),
        ("preview", "p12=1 p6=0.1"),
    ] {
        add(&format!("comp_{name}"), "ReaComp", "main", &format!("{t} {spec}"));
    }
    for k in [0, 1, 2, 3, 8] {
        add(&format!("comp_sidechain{k}"), "ReaComp", "sc", &format!("{t} p8={:.9}", k as f64 / 1084.0));
    }
    for (knee, ratio) in [(0.0, 0.0303), (0.25, 0.0101), (0.5, 0.0303), (1.0, 1.0)] {
        for legacy in [0.0, 0.25] {
            let spec = format!("p0=0.2512 p2=0 p3=0 p13=0 p14={knee} p1={ratio} p17={legacy}");
            add(&format!("comp_curve_k{knee}_r{ratio}_l{legacy}"), "ReaComp", "ramp", &spec);
        }
    }
    add("comp_curve_makeup", "ReaComp", "ramp", "p0=0.0631 p2=0 p3=0 p13=0 p15=1");
    // ReaGate.
    for (name, spec) in [
        ("base", ""),
        ("attack0", "p1=0"),
        ("attack20", "p1=0.04"),
        ("release0", "p2=0"),
        ("release1s", "p2=0.2"),
        ("preopen5", "p3=0.02"),
        ("preopen20", "p3=0.08"),
        ("hold50", "p4=0.05"),
        ("lowpass2k", "p5=0.1"),
        ("hipass500", "p6=0.025"),
        ("dry", "p9=0.5"),
        ("wet", "p10=0.5"),
        ("hysteresis-6", "p12=0.5"),
        ("hysteresis-12", "p12=0.25"),
        ("hysteresis+3.5", "p12=1.5"),
        ("rms1", "p14=0.01"),
        ("rms20", "p14=0.2"),
        ("invert_legacy", "p18=1 p9=0.5"),
        ("invert", "p18=2 p9=0.25 p10=0.5"),
        ("preview", "p13=1 p5=0.1"),
        ("combo", "p0=0.05 p1=0.1 p2=0.1 p4=0.1 p3=0.04 p12=0.3 p14=0.1 p5=0.3 p6=0.005"),
    ] {
        add(&format!("gate_{name}"), "ReaGate", "main", &format!("p0=0.2512 {spec}"));
    }
    add("gate_sidechain", "ReaGate", "sc", "p0=0.2512 p7=0.00184502");
    // ReaLimit: threshold, ceiling and release, then isolated peaks, bursts and limited steps.
    for (name, spec) in [
        ("base", "p0=0.666667"),
        ("t-6", "p0=0.75"),
        ("t-24", "p0=0.5"),
        ("ceil-3", "p0=0.666667 p1=0.875"),
        ("ceil-12", "p0=0.666667 p1=0.5"),
        ("rel32", "p0=0.666667 p2=0.05"),
        ("rel6", "p0=0.666667 p2=1"),
        ("rel_inf", "p0=0.666667 p2=0"),
    ] {
        add(&format!("limit_{name}"), "ReaLimit", "main", spec);
    }
    for (name, spec) in [("base", "p0=0.666667"), ("rel6", "p0=0.666667 p2=1"), ("ceil-6", "p0=0.666667 p1=0.75")] {
        add(&format!("limit_peaks_{name}"), "ReaLimit", "lim", spec);
    }
    for r in [1.0, 0.354813, 0.05] {
        add(&format!("limit_bursts_{r}"), "ReaLimit", "bursts", &format!("p0=0.666667 p2={r}"));
    }
    add("limit_steps", "ReaLimit", "steps", "p0=0.666667");
    add("limit_words", "ReaLimit", "lim", &format!("chunk={}", realimit_chunk(0, -12.0, [3, 0])));
    // ReaXcomp: crossovers on an impulse, then every band compressing at -20 dB.
    let all = |p: u32, v: &str| (0..4).map(|b| format!("p{}={v}", b * 12 + p)).collect::<Vec<_>>().join(" ");
    add("xcomp_impulse", "ReaXcomp", "imp", "");
    for b in 0..4 {
        let others = (0..4).filter(|&o| o != b).map(|o| format!("p{}=0", o * 12 + 1)).collect::<Vec<_>>().join(" ");
        add(&format!("xcomp_band{}", b + 1), "ReaXcomp", "imp", &others);
    }
    let t = all(2, "0.025");
    for (name, spec) in [
        ("base", String::new()),
        ("no_makeup", all(8, "0")),
        ("ratio4", all(3, "0.174")),
        ("ratio100", all(3, "1")),
        ("expand", all(3, "-0.2")),
        ("knee", all(4, "0.25")),
        ("attack1", all(5, "0.004")),
        ("release100", all(6, "0.05")),
        ("rms0", all(7, "0")),
        ("autorelease", all(9, "1")),
        ("feedback", all(10, "1")),
        ("feedback_gain", format!("{} p1=0.5", all(10, "1"))),
        ("gains", "p1=0.5 p13=0.15".into()),
        ("band2_off", "p23=0 p13=0.5".into()),
        ("frequencies", "p0=0.3 p12=0.6".into()),
        (
            "mix",
            "p0=0.1 p2=0.05 p4=0.5 p5=0.01 p6=0.02 p7=0.1 p9=1 p12=0.35 p14=0.04 p16=0.2 p21=1 p24=0.8 p26=0.03 p27=0.4 p38=0.06 p43=0 p46=1".into(),
        ),
    ] {
        add(&format!("xcomp_{name}"), "ReaXcomp", "main", &format!("{t} {spec}"));
    }
    add("xcomp_output", "ReaXcomp", "main", &format!("chunk={}", reaxcomp_chunk(0.5)));
    // ReaVerbate: one parameter at a time on the impulse and on the program material.
    for (name, spec) in [
        ("base", ""),
        ("room0", "p2=0"),
        ("room1", "p2=1"),
        ("room0.73", "p2=0.73"),
        ("damp0", "p3=0"),
        ("damp1", "p3=1"),
        ("width0", "p4=0"),
        ("width0.3", "p4=0.3"),
        ("delay", "p5=0.12345"),
        ("lowpass", "p6=0.23"),
        ("highpass", "p7=0.05"),
        ("band", "p6=0.4 p7=0.01"),
        ("wet", "p0=1.7 p1=0.3"),
        ("combo", "p0=0.8 p1=0.6 p2=0.9 p3=0.2 p4=0.65 p5=0.031 p6=0.6 p7=0.004"),
    ] {
        add(&format!("verbate_{name}"), "ReaVerbate", "main", spec);
        add(&format!("verbate_imp_{name}"), "ReaVerbate", "imp", spec);
    }
    // ReaSynth: each parameter on one long note, then on the note grid.
    for (name, spec) in [
        ("base", ""),
        ("attack0", "p0=0 p1=0"),
        ("attack_long", "p0=0.8"),
        ("release", "p1=0.03"),
        ("decay", "p9=0.5 p6=0.01"),
        ("decay_to_0", "p9=0 p6=0.003"),
        ("sustain_up", "p9=0.7 p6=0.004"),
        ("square", "p2=1"),
        ("square_mix", "p2=0.6"),
        ("pulse", "p2=1 p10=0.3"),
        ("saw", "p3=1"),
        ("saw_mix", "p3=0.4"),
        ("triangle", "p4=1"),
        ("extra_sine", "p7=0.6"),
        ("extra_tuned", "p7=1 p8=0.7"),
        ("mix", "p2=0.5 p3=0.5 p4=0.5 p7=0.3 p8=0.45"),
        ("overmix", "p2=0.8 p3=0.9 p4=1"),
        ("detune", "p11=0.6"),
        ("volume", "p5=0.9"),
        ("legacy", "p12=1 p3=1"),
    ] {
        add(&format!("synth_{name}"), "ReaSynth", "note", spec);
        add(&format!("synth_grid_{name}"), "ReaSynth", "notes", spec);
    }
    add("synth_bend", "ReaSynth", "bend", "");
    // ReaSynDr: each drum alone (the snare and hat carry noise), all of them, and Multiout,
    // which leaves the kick on the left and the snare on the right of a stereo track.
    for (k, drum) in ["kick", "snare", "tom", "hat"].into_iter().enumerate() {
        add(&format!("syndr_{drum}"), "ReaSynDr", &format!("drum{k}"), "");
    }
    add("syndr_all", "ReaSynDr", "drums", "");
    add("syndr_multiout", "ReaSynDr", "drums", "p0=1");
    // ReaSurroundPan: the layout it takes on a stereo, 5.1 and 7.1 track with its parameters
    // set, then layouts and settings only its window sets, as whole states.
    for (name, tpl, spec) in [
        ("stereo", "sur2", ""),
        ("stereo_params", "sur2", "p7=0.2 p16=0.9 p15=0.3 p24=0.2"),
        ("stereo_delay", "sur2", "p7=0 p12=0.3 p21=0.1"),
        ("51", "sur6", "p7=0.8 p8=0.1 p10=0.25 p16=0.35 p17=0.6 p19=0.1 p15=0.2"),
        ("51_mute", "sur6", "p7=0.8 p8=0.9 p22=1 p28=1"),
        ("51_solo_in", "sur6", "p7=0.8 p8=0.9 p14=1"),
        ("51_solo_out", "sur6", "p7=0.8 p8=0.9 p29=1"),
        ("71", "sur8", "p7=0.3 p8=0.7 p16=0.6 p17=0.45"),
        ("quad_grid", "sur8", "block=surpan_quad.vst"),
        ("51_center", "sur6", "block=surpan_51.vst"),
        ("71_side_law", "sur8", "block=surpan_71.vst"),
        ("51_influence", "sur6", "block=surpan_51_influence.vst"),
        ("51_law", "sur6", "block=surpan_51_law0.vst"),
    ] {
        add(&format!("surpan_{name}"), "ReaSurroundPan", tpl, spec);
    }
    // ReaSurround: its stereo and 5.1 layouts with parameters set, then a quad and a 5.1 layout
    // with influences, centre trim and room scale as whole states.
    for (name, tpl, spec) in [
        ("stereo", "sur2", ""),
        ("stereo_params", "sur2", "p5=0.1 p6=0.5 p15=0.8 p16=0.6 p4=0.3 p24=0.2 p28=0.7"),
        ("51", "sur6", "p5=0.3 p6=0.9 p15=0.7 p16=0.2 p8=0.5 p3=0.15"),
        ("51_scale_z", "sur6", "p5=0.2 p6=0.8 p7=0.8 p0=0.7 p1=0.4 p2=0.5"),
        ("51_mute_solo", "sur6", "p5=0.3 p6=0.9 p15=0.7 p16=0.6 p22=1 p43=1"),
        ("quad", "sur8", "block=sur_quad.vst"),
        ("51_trim", "sur6", "block=sur_51.vst"),
    ] {
        add(&format!("sur_{name}"), "ReaSurround", tpl, spec);
    }
    // ReaControlMIDI: what reaches the MIDI probe after it.
    for (name, spec) in [
        ("base", ""),
        ("transpose", "p9=0.6"),
        ("transpose_max", "p9=1"),
        ("snap", "p10=1"),
        ("snap_d", "p10=1 p11=0.2"),
        ("snap_down", "p10=1 p11=0.2 p9=0.3"),
        ("program_all", "p13=1 p2=0.3"),
        ("program_ch3", "p13=1 p2=0.3 p0=0.1 p1=0.6 p8=0.2"),
        ("controls_all", "p14=1 p3=0.5 p4=0.3 p5=0.7"),
        ("controls_ch2", "p14=1 p3=0.5 p4=0.3 p5=0.7 p8=0.1"),
        ("controls_unset", "p14=1 p8=0.1"),
        ("both", "p13=1 p14=1 p8=0.1 p4=0.2"),
    ] {
        add(&format!("controlmidi_{name}"), "ReaControlMIDI", "probe", spec);
    }
    // ReaVerb's echo generator and reverse modules.
    let two: &[f32] = &[0.0, 30.0, 20.0, 1.0, 0.5, 0.0, 0.5];
    let late: &[f32] = &[10.0, 30.0, 20.0, 0.5, 0.5, 0.0, 0.5];
    for (name, modules) in [
        ("base", vec![("ECHOGEN", &[10.0, 200.0, 20.0, 1.0, 0.5, 0.0, 0.5][..])]),
        ("preset", vec![("ECHOGEN", &[20.0, 40.0, 30.0, 0.998, 0.922, 0.0, 0.5][..])]),
        ("fractions", vec![("ECHOGEN", &[33.3, 120.0, 7.3, 0.8, 0.0, 0.0, 0.5][..])]),
        ("sum", vec![("ECHOGEN", &[0.0, 100.0, 50.0, 1.0, 1.0, 0.0, 0.5][..]), ("ECHOGEN", late)]),
        ("reverse", vec![("ECHOGEN", two), ("REVERSE", &[1.0][..])]),
        ("reverse_half", vec![("ECHOGEN", two), ("ECHOGEN", late), ("REVERSE", &[0.5][..])]),
        ("dense", vec![("ECHOGEN", &[0.0, 900.0, 1.1, 0.7, 0.01, 0.0, 0.5][..])]),
    ] {
        let spec = format!("full={}", reaverb_state(0.25, 1.0, &modules));
        add(&format!("verbgen_{name}"), "ReaVerb", "main", &spec);
        add(&format!("verbgen_imp_{name}"), "ReaVerb", "imp", &spec);
    }
    // ReaFIR's EQ mode: straight segments, the two-point Bézier, FFT sizes and output gain.
    let fir = "ReaFir (FFT EQ+Dynamics Processor)";
    let lines: &[(f32, f32)] = &[(1000.0, 0.0), (2000.0, -3.0), (5000.0, -12.0)];
    let many: &[(f32, f32)] = &[
        (40.0, 6.0),
        (120.0, -4.0),
        (400.0, 2.0),
        (900.0, 2.0),
        (2500.0, -9.0),
        (6000.0, 3.0),
        (12000.0, -20.0),
        (18000.0, 0.0),
    ];
    for (name, points, fft, gain) in [
        ("flat", &[(382.45, 0.0), (3202.7, 0.0)][..], 4096, 1.0),
        ("lines", lines, 4096, 1.0),
        ("lines_gain", lines, 4096, 0.5),
        ("lines_1024", lines, 1024, 1.0),
        ("lines_2048", lines, 2048, 1.0),
        ("lines_8192", lines, 8192, 1.0),
        ("lines_16384", lines, 16384, 1.0),
        ("bump", &[(1000.0, 0.0), (2000.0, -6.0), (4000.0, 6.0), (8000.0, 0.0)], 4096, 1.0),
        ("many", many, 4096, 1.0),
        ("one_point", &[(1000.0, -6.0)], 4096, 1.0),
        ("tilt", &[(1000.0, 0.0), (5000.0, -12.0)], 4096, 1.0),
        ("shelf", &[(2000.0, -6.0), (8000.0, 6.0)], 4096, 1.0),
        ("wide", &[(100.0, 0.0), (10000.0, -12.0)], 4096, 1.0),
    ] {
        let spec = format!("full={}", reafir_state(points, fft, 0, gain));
        add(&format!("fir_{name}"), fir, "main", &spec);
        add(&format!("fir_imp_{name}"), fir, "imp", &spec);
    }
    // Output gain automated: a linear ramp down and back up, and a single square step. The
    // normalized value is half the linear gain.
    for (name, env) in [("ramp", "0:0.5:0 0.5:0.125:0 1:0.5:0"), ("step", "0:0.5:1 0.5:0.25:1")] {
        let env = env.replace(' ', ",");
        add(&format!("fir_env_{name}"), fir, "main", &format!("full={} e4={env}", reafir_state(lines, 4096, 0, 1.0)));
    }
    // ReaTune: correction off (the corpus's states), then on with each shifter, window,
    // attack and scale. Words: 2 window ms, 3 reference, 4 correct, 5 scale, 6 attack, 18 shifter.
    for (name, words) in [
        ("off", &[][..]),
        ("corpus", &[(2, 200), (23, 648), (24, 1059), (25, 16)][..]),
        ("reference432", &[(3, 432)][..]),
        ("correct", &[(4, 1)][..]),
        ("correct_soundtouch", &[(4, 1), (18, 0)][..]),
        ("correct_windowed", &[(4, 1), (18, 0x0002_0000)][..]),
        ("correct_fast", &[(4, 1), (18, 0x0002_0000), (2, 10), (6, 100)][..]),
        ("correct_slow", &[(4, 1), (18, 0x0002_0000), (2, 100), (6, 1000)][..]),
        ("correct_cmajor", &[(4, 1), (18, 0x0002_0000), (5, 0b0101_1010_1101)][..]),
    ] {
        add(&format!("tune_{name}"), "ReaTune", "pitched", &format!("state={}", reatune_state(words)));
    }
    // ReaPitch: no shift, then the simple windowed mode (REAPER's own) for each shift
    // parameter, sub-modes, two shifters with volume and pan, mono and wet/dry; élastique and
    // SoundTouch stand-ins last.
    let windowed = 0x0002_0000;
    let one = |semis: f32| vec![(semis, 0.0, 0.0, 0.0, 1.0, 0.0)];
    for (name, mono, mode, wet, dry, shifters) in [
        ("none", 0, u32::MAX, 1.0, 0.0, one(0.0)),
        ("windowed_none", 0, windowed, 1.0, 0.0, one(0.0)),
        ("windowed_up3", 0, windowed, 1.0, 0.0, one(3.0)),
        ("windowed_down5", 0, windowed, 1.0, 0.0, one(-5.0)),
        ("windowed_cents", 0, windowed, 1.0, 0.0, vec![(0.0, 37.0, 0.0, 0.0, 1.0, 0.0)]),
        ("windowed_full", 0, windowed, 1.0, 0.0, vec![(0.0, 0.0, 7.3, 0.0, 1.0, 0.0)]),
        ("windowed_octave", 0, windowed, 1.0, 0.0, vec![(0.0, 0.0, 0.0, 1.0, 1.0, 0.0)]),
        ("windowed_sub1", 0, windowed + 1, 1.0, 0.0, one(3.0)),
        ("windowed_sub5", 0, windowed + 5, 1.0, 0.0, one(-7.0)),
        ("windowed_sub13", 0, windowed + 13, 1.0, 0.0, one(5.0)),
        ("windowed_sub26", 0, windowed + 26, 1.0, 0.0, one(2.0)),
        (
            "windowed_two",
            0,
            windowed,
            1.0,
            0.0,
            vec![(4.0, 0.0, 0.0, 0.0, 0.5, -0.5), (-12.0, 0.0, 0.0, 0.0, 1.0, 0.3)],
        ),
        ("windowed_mono", 1, windowed, 1.0, 0.0, one(3.0)),
        ("windowed_mix", 0, windowed, 0.6, 0.7, one(3.0)),
        ("elastique_up3", 0, u32::MAX, 1.0, 0.0, one(3.0)),
        ("soundtouch_up3", 0, 0, 1.0, 0.0, one(3.0)),
    ] {
        let spec = format!("state={}", reapitch_state(mono, mode, wet, dry, &shifters));
        add(&format!("pitch_{name}"), "ReaPitch", "pitched", &spec);
    }
    // ReaVoice: wet, dry, minvol, maxvox, attack, sustain, release, MIDI channel, centre note.
    let voice = [1.0, 0.0, 1e-4, 0.0, 0.005, 0.0, 0.025, 0.0, 0.472_440_96];
    for (name, changes) in [
        ("base", &[][..]),
        ("voices8", &[(3, 1.0)][..]),
        ("dry", &[(1, 1.0), (0, 0.5)][..]),
        ("minvol", &[(2, 0.5), (3, 1.0)][..]),
        ("attack_release", &[(4, 0.1), (6, 0.1), (3, 1.0)][..]),
        ("sustain", &[(5, 0.05), (3, 1.0)][..]),
        ("channel2", &[(7, 0.125), (3, 1.0)][..]),
        ("centre67", &[(8, 67.0 / 127.0), (3, 1.0)][..]),
    ] {
        let mut p = voice;
        for &(i, v) in changes {
            p[i] = v;
        }
        add(&format!("voice_{name}"), "ReaVoice", "voice", &format!("state={}", reavoice_state(&p)));
    }
    // ReaVocode: the main material as the detector, the key material as the carrier on 3/4.
    for (name, changes) in [
        ("base", &[][..]),
        ("bands4", &[(2, 0.0)][..]),
        ("bands12", &[(2, 9.0 / 28.0)][..]),
        ("bands32", &[(2, 1.0)][..]),
        ("bands144", &[(2, 5.0)][..]),
        ("mono", &[(4, 0.0)][..]),
        ("invert", &[(3, 1.0)][..]),
        ("invert_mono", &[(3, 1.0), (4, 0.0)][..]),
        ("mix", &[(0, 0.5), (1, 0.7), (5, 0.3)][..]),
        ("invert_mix", &[(3, 1.0), (1, 0.5), (5, 0.25)][..]),
    ] {
        let mut p = scythe_engine::stock::reavocode::DEFAULTS;
        for &(i, v) in changes {
            p[i] = v;
        }
        add(&format!("vocode_{name}"), "ReaVocode", "sc", &format!("state={}", reavocode_state(&p)));
    }
    c
}

/// The frames of a float WAV file; a mono file counts as two equal channels.
fn read(path: &Path) -> Option<Vec<Vec<f32>>> {
    let mut r = hound::WavReader::open(path).ok()?;
    let ch = r.spec().channels as usize;
    let s: Vec<f32> = r.samples::<f32>().map(Result::unwrap).collect();
    Some(s.chunks(ch).map(|c| if ch == 1 { vec![c[0], c[0]] } else { c.to_vec() }).collect())
}

/// Scythe's render of a project REAPER saved and rendered, against REAPER's, from frame `from` on.
fn null(rpp: &Path, from: usize) -> Result<f32, String> {
    let project = scythe_core::rpp::read_project(rpp).map_err(|e| e.to_string())?;
    let settings = RenderSettings::from_project(&project);
    let selection = scythe_core::render_settings::RenderSelection::saved(&project);
    let jobs = settings.jobs(&project, &selection, 0).map_err(|e| format!("{e:?}"))?;
    let job = jobs.into_iter().next().ok_or("nothing to render")?;
    let (range, theirs_path) = (job.range, job.path);
    let theirs = read(&theirs_path).ok_or("no REAPER render")?;
    let pool = MediaPool::with_resample(settings.resample);
    for t in &project.tracks {
        for take in t.items.iter().flat_map(|i| &i.takes) {
            if let Some(f) = take.source.file() {
                let _ = pool.load(&scythe_core::rpp::resolve_media_path(&project, f), SR as u32);
            }
        }
    }
    pool.prepare_project(&project);
    let ours_path = theirs_path.with_extension("scythe.wav");
    let finish = Finish { dither: false, noise_shape: false, ..Finish::from_settings(&settings) };
    let channels = settings.channels.max(2);
    bounce_finished(
        &project,
        &pool,
        range,
        SR as u32,
        channels,
        Encoding::wav(BitDepth::Float32),
        &ours_path,
        finish,
        |_| {},
    )
    .map_err(|e| e.to_string())?;
    let ours = read(&ours_path).ok_or("no scythe render")?;
    let frames = ours.iter().zip(&theirs).skip(from);
    Ok(frames.flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| (a - b).abs())).fold(0.0, f32::max))
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("usage: stock_ref <work dir> <reaper> [filter]"));
    let reaper = args.next().expect("usage: stock_ref <work dir> <reaper> [filter]");
    let filter = args.next().unwrap_or_default();
    let dir = std::fs::canonicalize(&dir).expect("work dir");
    let mut lengths = Vec::new();
    for (name, frames) in signals() {
        let path = dir.join(format!("in_{name}.wav"));
        if !path.exists() {
            write_wav(&path, &frames);
        }
        lengths.push((name, frames.len().div_ceil(SR)));
    }
    for &(name, secs) in &lengths {
        std::fs::write(dir.join(format!("tpl_{name}.RPP")), template(&dir, name, secs, false)).unwrap();
    }
    std::fs::write(dir.join("tpl_sc.RPP"), template(&dir, "main", 5, true)).unwrap();
    std::fs::write(dir.join("tpl_voice.RPP"), voice_template(&dir)).unwrap();
    for channels in [2, 4, 6, 8] {
        let path = dir.join(format!("in_sur{channels}.wav"));
        if !path.exists() {
            write_multichannel(&path, &multichannel(channels));
        }
        std::fs::write(dir.join(format!("tpl_sur{channels}.RPP")), multichannel_template(&dir, channels)).unwrap();
    }
    for (name, block) in surround_blocks() {
        std::fs::write(dir.join(name), block).unwrap();
    }
    for (name, notes, raw) in note_grids() {
        std::fs::write(dir.join(format!("tpl_{name}.RPP")), midi_template(&dir, &notes, &raw)).unwrap();
    }
    let effects = dir.join("reaper-cfg").join("Effects");
    std::fs::create_dir_all(&effects).unwrap();
    std::fs::write(effects.join("scythe_midi_probe.jsfx"), MIDI_PROBE).unwrap();
    // SAFETY: set before any thread starts.
    unsafe { std::env::set_var("SCYTHE_JSFX_PATH", &effects) };
    let (notes, raw) = probe_events();
    let probe = midi_template(&dir, &notes, &raw)
        .replace("    <ITEM", "    <FXCHAIN\n      <JS scythe_midi_probe.jsfx \"\"\n      >\n    >\n    <ITEM");
    std::fs::write(dir.join("tpl_probe.RPP"), probe).unwrap();
    std::fs::write(dir.join("run.lua"), RUNNER).unwrap();

    let cases: Vec<String> = cases().into_iter().filter(|c| c.contains(&filter)).collect();
    let todo: Vec<&String> = cases
        .iter()
        .filter(|c| {
            let name = c.split(';').next().unwrap();
            !dir.join(format!("{name}.reaper.wav")).exists()
        })
        .collect();
    let cfg = dir.join("reaper-cfg").join("reaper.ini");
    for batch in todo.chunks(30) {
        let list = dir.join("cases.txt");
        std::fs::write(
            &list,
            batch.iter().fold(String::new(), |mut s, c| {
                let _ = writeln!(s, "{c}");
                s
            }),
        )
        .unwrap();
        let _ = scythe_engine::process::command(&reaper)
            .args(["-cfgfile", &cfg.display().to_string(), "-nosplash", "-new"])
            .arg(dir.join("run.lua"))
            .env("WDIR", &dir)
            .env("LIST", &list)
            .status();
    }

    let mut worst: Vec<(String, usize, f32, String)> = Vec::new();
    for case in &cases {
        let name = case.split(';').next().unwrap();
        let plugin = case.split(';').nth(1).unwrap().to_owned();
        // The surround panners glide into new settings over the first blocks after REAPER sets them.
        let from = if plugin.starts_with("ReaSurround") { 1024 } else { 0 };
        let result = null(&dir.join(format!("{name}.RPP")), from);
        match &result {
            Ok(d) => println!("{name:<36} {d:.2e}"),
            Err(e) => println!("{name:<36} {e}"),
        }
        let d = result.unwrap_or(f32::INFINITY);
        match worst.iter_mut().find(|w| w.0 == plugin) {
            Some(w) => {
                w.1 += 1;
                if d > w.2 {
                    (w.2, w.3) = (d, name.to_owned());
                }
            }
            None => worst.push((plugin, 1, d, name.to_owned())),
        }
    }
    println!();
    for (plugin, n, d, name) in worst {
        println!("{plugin:<10} {n:>3} cases, largest difference {d:.2e} ({name})");
    }
}
