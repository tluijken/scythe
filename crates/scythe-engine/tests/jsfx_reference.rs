//! Runs every installed JSFX twice, on its compiled code and on the tree interpreter, with
//! random sliders, audio and MIDI, and checks that both leave the same audio, MIDI, variables
//! and memory, bit for bit. Skipped when no REAPER `Effects` folder is found.

use std::path::{Path, PathBuf};

use scythe_engine::fx::{Effect, MidiBlock, ProcessContext};
use scythe_engine::jsfx::{JsfxEffect, Script, search_paths};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Audio as effects meet it, and the odd value that is not.
    fn sample(&mut self) -> f32 {
        match self.next() % 64 {
            0 => 0.0,
            1 => 1e-40,
            2 => 8.0,
            3 => -1.0,
            _ => (self.unit() * 2.0 - 1.0) as f32,
        }
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_none_or(|x| x == "jsfx") {
            out.push(p);
        }
    }
}

/// Effects whose state follows the clock (`time_precise`), so no two runs agree.
fn reads_the_clock(script: &Script) -> bool {
    script.sections.values().chain(script.imported.iter().flat_map(|s| s.values())).any(|s| s.contains("time_precise"))
}

fn slider_values(script: &Script, rng: &mut Rng) -> Vec<Option<f64>> {
    script
        .sliders
        .iter()
        .map(|s| {
            let v = s.min + rng.unit() * (s.max - s.min);
            Some(if s.step > 0.0 { s.min + ((v - s.min) / s.step).round() * s.step } else { v })
        })
        .collect()
}

/// The first difference between the runs, if any.
fn compare(path: &Path, roots: &[PathBuf], values: &[Option<f64>], seed: u64) -> Result<(), String> {
    let load = || Script::load(path, roots);
    let (Ok(a), Ok(b)) = (load(), load()) else { return Ok(()) };
    let (Ok(mut fast), Ok(mut tree)) = (JsfxEffect::new(a, values, 48000), JsfxEffect::new_reference(b, values, 48000))
    else {
        return Ok(());
    };
    let state = |fast: &JsfxEffect, tree: &JsfxEffect, when: &str| {
        let (f, t) = (fast.fingerprint(), tree.fingerprint());
        match f.iter().zip(&t).position(|(x, y)| x != y) {
            Some(i) => Err(format!("{when}: state differs at {i}: {:#x} vs {:#x}", f[i], t[i])),
            None if f.len() != t.len() => Err(format!("{when}: state sizes {} vs {}", f.len(), t.len())),
            None => Ok(()),
        }
    };
    state(&fast, &tree, "after loading")?;
    let mut rng = Rng(seed);
    let (ins, outs) = fast.pins();
    let channels = ins.max(outs).max(2);
    for block in 0..6 {
        let n = [512, 300, 1, 512, 77, 512][block];
        let input: Vec<Vec<f32>> = (0..channels).map(|_| (0..n).map(|_| rng.sample()).collect()).collect();
        let aux: Vec<Vec<f32>> = (0..2).map(|_| (0..n).map(|_| rng.sample()).collect()).collect();
        let mut midi = MidiBlock::default();
        for _ in 0..rng.next() % 4 {
            let note = (rng.next() % 128) as u8;
            let status = [0x90, 0x80, 0xb0, 0xe0][(rng.next() % 4) as usize] | (rng.next() % 16) as u8;
            midi.short.push(((rng.next() % n as u64) as usize, [status, note, (rng.next() % 128) as u8]));
        }
        midi.short.sort_by_key(|m| m.0);
        let ctx = ProcessContext {
            midi: Some(&midi),
            midi_from: 0,
            sample_rate: 48000,
            position: block as i64 * 512,
            playing: block != 4,
            notes: None,
            live: &[],
            live_channel: None,
            aux: (block % 2 == 1).then(|| (&aux[0][..], &aux[1][..])),
            bpm: 120.0 + block as f64,
        };
        let run = |fx: &mut JsfxEffect| {
            let mut bufs = input.clone();
            if channels > 2 {
                fx.process_pins(&mut bufs, 0..n, &ctx);
            } else {
                let [l, r] = &mut bufs[..] else { unreachable!() };
                fx.process(l, r, &ctx);
            }
            let mut out = MidiBlock::default();
            fx.take_midi(&mut out);
            (bufs, out)
        };
        let ((fast_audio, fast_midi), (tree_audio, tree_midi)) = (run(&mut fast), run(&mut tree));
        let bits = |a: &[Vec<f32>]| a.iter().flatten().map(|v| v.to_bits()).collect::<Vec<_>>();
        if bits(&fast_audio) != bits(&tree_audio) {
            return Err(format!("block {block}: audio differs"));
        }
        if fast_midi != tree_midi {
            return Err(format!("block {block}: MIDI differs"));
        }
        state(&fast, &tree, &format!("block {block}"))?;
    }
    Ok(())
}

#[test]
fn compiled_code_matches_the_tree_interpreter_on_every_installed_effect() {
    let roots = search_paths();
    let mut files = Vec::new();
    for r in &roots {
        walk(r, &mut files);
    }
    if files.is_empty() {
        eprintln!("no REAPER Effects folder; skipping");
        return;
    }
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut failures = Vec::new();
    let mut checked = 0;
    for path in &files {
        let Ok(script) = Script::load(path, &roots) else { continue };
        if reads_the_clock(&script) {
            continue;
        }
        let configs = [vec![], slider_values(&script, &mut rng), slider_values(&script, &mut rng)];
        for (k, values) in configs.iter().enumerate() {
            if let Err(e) = compare(path, &roots, values, rng.next() | 1) {
                failures.push(format!("{} (sliders {k}): {e}", path.display()));
            }
        }
        checked += 1;
    }
    eprintln!("{checked} effects checked");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
