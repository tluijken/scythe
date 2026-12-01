//! Projects for comparing Scythe with REAPER (`scripts/bench-vs-reaper.sh`): copies of real
//! projects and synthetic stress projects that both render the same way, to the same kind of
//! file, with only effects both run.
//!
//! vs_reaper prepare <src.RPP> <dst.RPP> <render.wav> [--range START END] [--strip]
//!     Copies a project with its render settings made comparable: 32-bit float WAV of the master,
//!     mixed at the project's rate whatever the audio device's, full speed, over START-END
//!     seconds (default the whole project). Media outside the project folder is pointed at
//!     `ext/` beside the copy, and the files to copy there are printed (`copy <from> <to>`),
//!     so neither program writes beside the originals. `--strip`
//!     drops every effect that is not one of REAPER's own (NAM, setBfree, VST 3 …), which
//!     REAPER cannot run here.
//! vs_reaper synth <dst dir> <name> <tracks> <seconds> <chain> <a.RPP:b.RPP…> <render.wav>
//!     N tracks, each playing a different part of one generated stereo source through `chain`:
//!     a comma-separated list of stock effects (eq, comp, gate, delay, limit, verb, verblong) whose
//!     settings come from their first instance in the template projects; `none` for no effects.
use std::path::{Path, PathBuf};

use scythe_core::rpp::{Chunk, Node, parse, write};

const RATE: u32 = 48_000;
/// A float 32-bit WAV, as REAPER writes `RENDER_CFG` for it.
const FLOAT_WAV: &str = "ZXZhdyAAAQ==";

fn render_lines(render: &Path, range: Option<(f64, f64)>, rate: u32) -> Vec<Node> {
    let range = match range {
        Some((a, b)) => format!("RENDER_RANGE 0 {a} {b} 0 0"),
        None => "RENDER_RANGE 1 0 0 0 0".to_owned(),
    };
    [
        format!("RENDER_FILE \"{}\"", render.display()),
        "RENDER_PATTERN \"\"".to_owned(),
        format!("RENDER_FMT 0 2 {rate}"),
        "RENDER_1X 0".to_owned(),
        range,
        // The last field off: REAPER mixes at the render's rate. On, it mixes at the project's
        // rate, which for a project that does not force one is the audio device's: 48 kHz
        // here, where JACK is not running, so a 44.1 kHz project came out resampled from 48 kHz.
        "RENDER_RESAMPLE 3 0 0".to_owned(),
        "RENDER_ADDTOPROJ 0".to_owned(),
        "RENDER_STEMS 0".to_owned(),
        "RENDER_DITHER 0".to_owned(),
    ]
    .into_iter()
    .map(Node::Line)
    .collect()
}

fn cfg() -> Node {
    Node::Chunk(Chunk { header: "RENDER_CFG".into(), children: vec![Node::Line(FLOAT_WAV.into())] })
}

/// Replaces the project's render settings with comparable ones.
fn set_render(root: &mut Chunk, render: &Path, range: Option<(f64, f64)>) {
    root.children.retain(|n| match n {
        Node::Line(l) => !l.trim_start().starts_with("RENDER_"),
        Node::Chunk(c) => !c.name().starts_with("RENDER_"),
    });
    let at = root.children.iter().position(|n| matches!(n, Node::Line(l) if l.trim_start().starts_with("SAMPLERATE")));
    let at = at.map_or(0, |i| i + 1);
    let rate = root.find_line("SAMPLERATE").and_then(|t| t.first()?.parse().ok()).unwrap_or(RATE);
    let mut lines = render_lines(render, range, rate);
    lines.push(cfg());
    root.children.splice(at..at, lines);
}

/// REAPER's own effects, which it runs here, but for a ReaVerb built from REAPER's generator
/// modules rather than a file, which Scythe does not run yet (it would pass the audio through).
fn stock(chunk: &Chunk) -> bool {
    let header = &chunk.header;
    if header.contains("ReaVerb (Cockos)") {
        let state = state_bytes(chunk);
        return contains(&state, b"FILELDR") && !contains(&state, b"VERBGEN");
    }
    (chunk.name() == "VST" && header.contains("(Cockos)")) || chunk.name() == "JS"
}

/// A stock effect's state: its base64 lines decoded, in order.
fn state_bytes(chunk: &Chunk) -> Vec<u8> {
    use base64::Engine as _;
    chunk
        .children
        .iter()
        .filter_map(|n| match n {
            Node::Line(l) => base64::engine::general_purpose::STANDARD.decode(l.trim()).ok(),
            Node::Chunk(_) => None,
        })
        .flatten()
        .collect()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// `chunk` (a ReaVerb loading a file) loading `to` instead of the file it names, a path of the
/// same length, so the state's sizes stay right; the base64 lines keep their lengths.
fn swap_file(chunk: &Chunk, to: &str) -> Chunk {
    use base64::Engine as _;
    let engine = &base64::engine::general_purpose::STANDARD;
    let lines: Vec<Vec<u8>> = chunk
        .children
        .iter()
        .filter_map(|n| match n {
            Node::Line(l) => engine.decode(l.trim()).ok(),
            Node::Chunk(_) => None,
        })
        .collect();
    let mut state: Vec<u8> = lines.concat();
    let at = state.windows(7).position(|w| w == b"FILELDR").expect("a file loader") + 7;
    let start = at + state[at..].iter().position(|&b| b == b'/').expect("an absolute path");
    let end = start + state[start..].iter().position(|&b| b == 0).expect("a terminated path");
    assert_eq!(end - start, to.len(), "the new path has the old one's length");
    state[start..end].copy_from_slice(to.as_bytes());
    let mut children = Vec::new();
    let mut at = 0;
    for line in &lines {
        children.push(Node::Line(engine.encode(&state[at..at + line.len()])));
        at += line.len();
    }
    Chunk { header: chunk.header.clone(), children }
}

/// The path a ReaVerb in `chunk` loads.
fn loaded_file(chunk: &Chunk) -> Option<String> {
    let state = state_bytes(chunk);
    let at = state.windows(7).position(|w| w == b"FILELDR")? + 7;
    let start = at + state[at..].iter().position(|&b| b == b'/')?;
    let end = start + state[start..].iter().position(|&b| b == 0)?;
    Some(String::from_utf8_lossy(&state[start..end]).into_owned())
}

/// Drops the effects REAPER cannot run from every chain: each starts at its `BYPASS` line.
fn strip(chunk: &mut Chunk) {
    for node in &mut chunk.children {
        if let Node::Chunk(c) = node {
            strip(c);
        }
    }
    if chunk.name() != "FXCHAIN" && chunk.name() != "TAKEFX" {
        return;
    }
    let mut kept: Vec<Node> = Vec::new();
    let mut group: Vec<Node> = Vec::new();
    let mut keep_group = true;
    let mut in_groups = false;
    for node in std::mem::take(&mut chunk.children) {
        let starts = matches!(&node, Node::Line(l) if l.trim_start().starts_with("BYPASS"));
        if starts {
            if in_groups && keep_group {
                kept.append(&mut group);
            }
            group.clear();
            keep_group = true;
            in_groups = true;
        }
        if let Node::Chunk(c) = &node
            && in_groups
            && ["VST", "LV2", "CLAP", "VST3", "AU", "DX", "JS"].contains(&c.name())
            && !stock(c)
        {
            keep_group = false;
        }
        if in_groups { group.push(node) } else { kept.push(node) }
    }
    if keep_group {
        kept.append(&mut group);
    }
    chunk.children = kept;
}

/// Points media outside the project folder at `ext/`, returning what to copy where.
fn localise(chunk: &mut Chunk, dir: &Path, copies: &mut Vec<(PathBuf, PathBuf)>) {
    let source = chunk.name() == "SOURCE";
    for node in &mut chunk.children {
        match node {
            Node::Chunk(c) => localise(c, dir, copies),
            Node::Line(l) if source && l.trim_start().starts_with("FILE ") => {
                let toks = scythe_core::rpp::tokenize(l);
                let Some(file) = toks.get(1) else { continue };
                let path = Path::new(file);
                if !path.is_absolute() {
                    continue;
                }
                let Some(name) = path.file_name() else { continue };
                let local = Path::new("ext").join(name);
                copies.push((path.to_owned(), dir.join(&local)));
                *l = format!("FILE \"{}\"", local.display());
            }
            Node::Line(_) => {}
        }
    }
}

fn prepare(args: &[String]) {
    let (src, dst, render) = (Path::new(&args[0]), Path::new(&args[1]), Path::new(&args[2]));
    let mut range = None;
    let mut do_strip = false;
    let mut i = 3;
    while i < args.len() {
        match args[i].as_str() {
            "--range" => {
                range = Some((args[i + 1].parse().unwrap(), args[i + 2].parse().unwrap()));
                i += 3;
            }
            "--strip" => {
                do_strip = true;
                i += 1;
            }
            other => panic!("unknown argument {other}"),
        }
    }
    let mut root = parse(&std::fs::read_to_string(src).unwrap()).unwrap();
    set_render(&mut root, render, range);
    if do_strip {
        strip(&mut root);
    }
    let mut copies = Vec::new();
    localise(&mut root, dst.parent().unwrap(), &mut copies);
    std::fs::write(dst, write(&root)).unwrap();
    for (from, to) in copies {
        println!("copy\t{}\t{}", from.display(), to.display());
    }
}

/// The first instance of the stock effect `name` in `template` that both programs run, with the
/// lines around it. `verb` is a ReaVerb loading a file (a guitar cabinet's short impulse
/// response); `verblong` the same loading `long_ir`, a room's long one.
fn effect(template: &Chunk, name: &str, long_ir: &str) -> Option<String> {
    fn find<'a>(c: &'a Chunk, title: &str) -> Option<&'a Chunk> {
        c.children.iter().find_map(|n| match n {
            Node::Chunk(x) if x.name() == "VST" && x.header.contains(title) && stock(x) => Some(x),
            Node::Chunk(x) => find(x, title),
            Node::Line(_) => None,
        })
    }
    let title = match name {
        "eq" => "ReaEQ (Cockos)",
        "comp" => "ReaComp (Cockos)",
        "gate" => "ReaGate (Cockos)",
        "delay" => "ReaDelay (Cockos)",
        "limit" => "ReaLimit (Cockos)",
        "verb" | "verblong" => "ReaVerb (Cockos)",
        other => panic!("no stock effect named {other}"),
    };
    let chunk = find(template, title)?;
    let chunk = if name == "verblong" { swap_file(chunk, long_ir) } else { chunk.clone() };
    Some(format!("BYPASS 0 0 0\n{}FLOATPOS 0 0 0 0\nWAK 0 0\n", write(&chunk)))
}

/// A room's impulse response, `seconds` of decaying noise, at `path`.
fn room_ir(path: &Path, seconds: f64) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5
    };
    let frames = (seconds * RATE as f64) as usize;
    for i in 0..frames {
        let decay = (-6.9 * i as f64 / frames as f64).exp() as f32;
        w.write_sample(noise() * decay * 0.2).unwrap();
        w.write_sample(noise() * decay * 0.2).unwrap();
    }
    w.finalize().unwrap();
}

/// A path for a generated file in `dir` exactly `len` bytes long, which a ReaVerb chunk's file
/// can be swapped for.
fn padded_path(dir: &Path, len: usize) -> String {
    let base = format!("{}/room", dir.display());
    assert!(base.len() + 4 <= len, "{} is too long for a {len}-byte path", base);
    format!("{base}{}.wav", "_".repeat(len - base.len() - 4))
}

/// A stereo source with something in every band and some dynamics, so every effect works.
fn source(path: &Path, seconds: f64) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5
    };
    for i in 0..(seconds * RATE as f64) as usize {
        let t = i as f64 / RATE as f64;
        let env = (0.5 + 0.5 * (t * 2.0 * std::f64::consts::PI * 1.5).sin()) as f32;
        let tone = (t * 2.0 * std::f64::consts::PI * 110.0).sin() as f32 * 0.3;
        let high = (t * 2.0 * std::f64::consts::PI * 3520.0).sin() as f32 * 0.05;
        w.write_sample(env * (tone + high + 0.1 * noise())).unwrap();
        w.write_sample(env * (tone * 0.8 + high + 0.1 * noise())).unwrap();
    }
    w.finalize().unwrap();
}

fn synth(args: &[String]) {
    let dir = Path::new(&args[0]);
    let name = &args[1];
    let tracks: usize = args[2].parse().unwrap();
    let seconds: f64 = args[3].parse().unwrap();
    let chain: Vec<&str> = args[4].split(',').filter(|s| *s != "none").collect();
    let templates: Vec<Chunk> =
        args[5].split(':').map(|p| parse(&std::fs::read_to_string(p).unwrap()).unwrap()).collect();
    let render = Path::new(&args[6]);
    std::fs::create_dir_all(dir.join("Media")).unwrap();
    let wav = dir.join("Media").join("source.wav");
    let source_len = seconds + 4.0;
    if !wav.exists() {
        source(&wav, source_len);
    }
    let long_ir = if chain.contains(&"verblong") {
        fn file_verb(c: &Chunk) -> Option<String> {
            c.children.iter().find_map(|n| match n {
                Node::Chunk(x) if x.header.contains("ReaVerb (Cockos)") && stock(x) => loaded_file(x),
                Node::Chunk(x) => file_verb(x),
                Node::Line(_) => None,
            })
        }
        let original = templates.iter().find_map(file_verb).expect("a ReaVerb loading a file");
        let path = padded_path(dir, original.len());
        if !Path::new(&path).exists() {
            room_ir(Path::new(&path), 2.5);
        }
        path
    } else {
        String::new()
    };
    let fx: String = chain
        .iter()
        .map(|e| {
            templates.iter().find_map(|t| effect(t, e, &long_ir)).unwrap_or_else(|| panic!("no {e} in the templates"))
        })
        .collect();
    let mut text = format!("<REAPER_PROJECT 0.1 \"7.73/linux-x86_64\" 1762500000\n  SAMPLERATE {RATE} 1 0\n");
    for n in render_lines(render, None, RATE) {
        if let Node::Line(l) = n {
            text.push_str(&format!("  {l}\n"));
        }
    }
    text.push_str(&format!("  <RENDER_CFG\n    {FLOAT_WAV}\n  >\n  MASTER_VOLUME 1 0 -1 -1 1\n"));
    for k in 0..tracks {
        let offset = (k as f64 * 0.137) % 4.0;
        // Tracks summed at unity would clip: every track at -24 dB.
        text.push_str(&format!("  <TRACK\n    NAME t{k}\n    VOLPAN 0.063 0 -1 -1 1\n    NCHAN 2\n"));
        if !fx.is_empty() {
            text.push_str(&format!("    <FXCHAIN\n      SHOW 0\n      LASTSEL 0\n      DOCKED 0\n{fx}    >\n"));
        }
        text.push_str(&format!(
            "    <ITEM\n      POSITION 0\n      LENGTH {seconds}\n      FADEIN 1 0 0 1 0 0 0\n      FADEOUT 1 0 0 1 0 0 0\n      <SOURCE WAVE\n        FILE \"Media/source.wav\"\n      >\n      SOFFS {offset}\n    >\n  >\n"
        ));
    }
    text.push_str(">\n");
    std::fs::write(dir.join(format!("{name}.RPP")), text).unwrap();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("prepare") => prepare(&args[1..]),
        Some("synth") => synth(&args[1..]),
        _ => eprintln!("usage: vs_reaper prepare|synth …"),
    }
}
