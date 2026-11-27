//! Loads a project's media as a session does (four files at a time), decoded into memory or
//! streamed from disk, and reports how long that took and the memory the process holds. With
//! `--check` it renders the first seconds from the streamed media and from decoded media and
//! compares them sample by sample; with `--play` it plays on the silent clock from `--start`,
//! counting the media underruns.
//!
//! cargo run --release -p scythe-engine --example stream_probe -- x.RPP [--rate 48000]
//!     [--stream [--min-bytes N]] [--cache DIR] [--check SECONDS] [--play SECONDS] [--start SECONDS]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use scythe_core::render_settings::ResampleMode;
use scythe_core::rpp::{read_project, resolve_media_path};
use scythe_engine::MediaPool;
use scythe_engine::fx::FxRegistry;
use scythe_engine::render::{MeterRegistry, RenderGraph, RenderScratch};

fn memory() -> (f64, f64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let kb = |key: &str| {
        status.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
    };
    (kb("VmRSS:").unwrap_or(0.0) / 1024.0, kb("VmHWM:").unwrap_or(0.0) / 1024.0)
}

fn pool(stream: bool, cache: Option<&PathBuf>) -> MediaPool {
    let cache = cache.map(|d| scythe_engine::media_cache::DiskCache::new(d.clone(), 64 << 30));
    let pool = MediaPool::with_resample(ResampleMode::PLAYBACK).with_disk_cache(cache);
    pool.set_streaming(stream);
    pool
}

fn load(pool: &Arc<MediaPool>, files: &[PathBuf], rate: u32) {
    let queue = Arc::new(Mutex::new(files.to_vec()));
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let (queue, pool) = (queue.clone(), pool.clone());
            std::thread::spawn(move || {
                while let Some(f) = queue.lock().unwrap().pop() {
                    if let Err(e) = pool.load(&f, rate) {
                        eprintln!("{e}");
                    }
                }
            })
        })
        .collect();
    threads.into_iter().for_each(|t| t.join().unwrap());
}

fn render(project: &scythe_core::Project, pool: &MediaPool, rate: u32, seconds: f64) -> Vec<f32> {
    let mut fx = FxRegistry::new(rate);
    fx.project_dir = project.path.as_deref().and_then(std::path::Path::parent).map(Into::into);
    let graph = RenderGraph::build(project, pool, &mut MeterRegistry::default(), &mut fx, rate);
    let mut scratch = RenderScratch::new(graph.tracks.len() + 8);
    let (mut l, mut r) = (vec![0.0; 512], vec![0.0; 512]);
    let mut out = Vec::new();
    for start in (0..(seconds * rate as f64) as i64).step_by(512) {
        graph.render(start, &mut l, &mut r, &mut scratch);
        out.extend(l.iter().zip(&r).flat_map(|(a, b)| [*a, *b]));
    }
    out
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("project");
    let (mut rate, mut stream, mut cache, mut check, mut play, mut start) = (48_000u32, false, None, 0.0, 0.0, 0.0);
    let mut min_bytes = None;
    while let Some(a) = args.next() {
        let mut v = || args.next().expect("value");
        match a.as_str() {
            "--rate" => rate = v().parse().unwrap(),
            "--stream" => stream = true,
            "--min-bytes" => min_bytes = Some(v().parse().unwrap()),
            "--cache" => cache = Some(PathBuf::from(v())),
            "--check" => check = v().parse().unwrap(),
            "--play" => play = v().parse().unwrap(),
            "--start" => start = v().parse().unwrap(),
            other => panic!("unknown argument {other}"),
        }
    }
    let project = read_project(path.as_ref()).unwrap();
    let mut files: Vec<PathBuf> = project
        .tracks
        .iter()
        .flat_map(|t| &t.items)
        .flat_map(|i| &i.takes)
        .filter_map(|t| t.source.file().map(|f| resolve_media_path(&project, f)))
        .collect();
    files.sort();
    files.dedup();
    let (rss0, _) = memory();
    let pool = pool(stream, cache.as_ref());
    if let Some(min) = min_bytes.filter(|_| stream) {
        pool.set_stream_min_bytes(min);
    }
    let pool = Arc::new(pool);
    let t = Instant::now();
    load(&pool, &files, rate);
    let took = t.elapsed().as_secs_f64();
    let (rss, peak) = memory();
    let streamed = files.iter().filter(|f| pool.ready(f).is_some_and(|m| m.stream().is_some())).count();
    println!(
        "{} files ({streamed} streamed) loaded in {:.3} s; RSS {:.0} MB (+{:.0} MB), peak {:.0} MB",
        files.len(),
        took,
        rss,
        rss - rss0,
        peak
    );
    if check > 0.0 {
        let decoded = MediaPool::with_resample(ResampleMode::PLAYBACK);
        for f in &files {
            let _ = decoded.load(f, rate);
        }
        let (a, b) = (render(&project, &pool, rate, check), render(&project, &decoded, rate, check));
        let worst = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
        let differ = a.iter().zip(&b).filter(|(x, y)| x != y).count();
        println!("render of {check} s from streamed media: {differ} samples differ, worst {worst:e}");
    }
    if play > 0.0 {
        let mut engine = scythe_engine::Engine::start_null(pool.clone(), rate, None);
        engine.sync(&project);
        engine.seek(start);
        std::thread::sleep(Duration::from_millis(100));
        let before = engine.health().media_underruns;
        engine.block_times(true);
        engine.play();
        std::thread::sleep(Duration::from_secs_f64(play));
        let h = engine.health();
        let b = engine.block_times(false);
        let resident: usize = files.iter().filter_map(|f| pool.ready(f)?.stream().map(|s| s.resident())).sum();
        println!(
            "played {play} s: {} media underruns, blocks p50 {:.0} us p99 {:.0} us max {:.0} us, {} overloads; \
             {resident} pages in memory; RSS {:.0} MB",
            h.media_underruns - before,
            b.p50 * 1e6,
            b.p99 * 1e6,
            b.max * 1e6,
            h.overloads,
            memory().0
        );
    }
}
