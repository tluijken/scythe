//! Compiles every JSFX under the given folders (default: the JSFX search paths) and prints
//! the ones that do not compile, with the reason; effects with `@gfx` draw one view each.
//! `--bench name [--seconds n]` instead times n (default ten) seconds of stereo audio through
//! one effect.
//!
//! cargo run -p scythe-engine --example jsfx_check [-- dir …] [-- --bench sstillwell/1175]

use std::path::{Path, PathBuf};

use scythe_engine::jsfx::{JsfxEffect, Script, search_paths};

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

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if let Some(name) = raw.iter().position(|a| a == "--bench").and_then(|i| raw.get(i + 1)) {
        use scythe_engine::fx::{Effect, ProcessContext};
        let roots = search_paths();
        let path = scythe_engine::jsfx::find(name, &roots).expect("effect not found");
        let mut fx = JsfxEffect::new(Script::load(&path, &roots).unwrap(), &[], 48000).unwrap();
        let ctx = ProcessContext {
            midi: None,
            midi_from: 0,
            sample_rate: 48000,
            position: 0,
            playing: true,
            notes: None,
            live: &[],
            live_channel: None,
            aux: None,
            bpm: 120.0,
        };
        let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
        let started = std::time::Instant::now();
        let seconds: usize =
            raw.iter().position(|a| a == "--seconds").and_then(|i| raw.get(i + 1)?.parse().ok()).unwrap_or(10);
        for b in 0..(seconds * 48000 / 512) {
            for (i, (a, c)) in l.iter_mut().zip(r.iter_mut()).enumerate() {
                *a = ((b * 512 + i) as f32 * 0.03).sin() * 0.5;
                *c = *a * 0.7;
            }
            fx.process(&mut l, &mut r, &ctx);
        }
        let t = started.elapsed().as_secs_f64();
        println!("{name}: {seconds} s of audio in {:.1} ms ({:.0}x realtime)", t * 1000.0, seconds as f64 / t);
        return;
    }
    let args: Vec<PathBuf> = raw.iter().map(PathBuf::from).collect();
    let roots = if args.is_empty() { search_paths() } else { args };
    let mut files = Vec::new();
    for r in &roots {
        walk(r, &mut files);
    }
    let (mut ok, mut failed, mut views) = (0, 0, 0);
    let view =
        scythe_engine::eel::gfx::Input { w: 640.0, h: 400.0, mouse_x: 50.0, mouse_y: 50.0, ..Default::default() };
    for f in &files {
        let text = std::fs::read(f).unwrap_or_default();
        if !String::from_utf8_lossy(&text).lines().any(|l| l.trim_start().starts_with("desc:")) {
            continue;
        }
        // An effect runs without the sections that do not compile, as REAPER's does; they
        // still count as failures here.
        let effect = Script::load(f, &roots)
            .and_then(|s| JsfxEffect::new(s, &[], 48000))
            .and_then(|fx| if fx.compile_errors.is_empty() { Ok(fx) } else { Err(fx.compile_errors.join("; ")) });
        match effect {
            Ok(mut fx) => {
                ok += 1;
                if scythe_engine::fx::Effect::gfx_size(&fx).is_some() {
                    fx.run_gfx(&view).render();
                    views += 1;
                }
            }
            Err(e) => {
                failed += 1;
                println!("{}: {e}", f.display());
            }
        }
    }
    println!("{ok} compile, {failed} do not; {views} draw a view");
}
