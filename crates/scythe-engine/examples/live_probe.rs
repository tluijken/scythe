//! Plays a project on REAPER's "Dummy Audio" (a silent real-time clock) at several block
//! sizes, with and without anticipative FX, and reports the audio callback's render time per
//! block (p50/p99/max), the blocks that overran their period, the blocks that found nothing
//! rendered ahead, and the smallest block size that played without an overrun. Nothing is
//! heard.
//!
//! cargo run --release -p scythe-engine --example live_probe -- x.RPP [--rate 44100]
//!     [--seconds 10] [--start 30] [--blocks 64,128,256,512] [--cache DIR]
use std::sync::Arc;
use std::time::Duration;

use scythe_core::render_settings::ResampleMode;
use scythe_core::rpp::{read_project, resolve_media_path};
use scythe_engine::ahead::Buffering;
use scythe_engine::{DeviceRequest, Engine, MediaPool};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("project");
    let (mut rate, mut seconds, mut start, mut cache) = (44_100u32, 10.0f64, 30.0f64, None);
    let mut blocks = vec![64u32, 128, 256, 512, 1024];
    while let Some(a) = args.next() {
        let mut v = || args.next().expect("value");
        match a.as_str() {
            "--rate" => rate = v().parse().unwrap(),
            "--seconds" => seconds = v().parse().unwrap(),
            "--start" => start = v().parse().unwrap(),
            "--blocks" => blocks = v().split(',').map(|b| b.parse().unwrap()).collect(),
            "--cache" => cache = Some(std::path::PathBuf::from(v())),
            other => panic!("unknown argument {other}"),
        }
    }
    let project = read_project(path.as_ref()).unwrap();
    let cache = cache.map(|d| scythe_engine::media_cache::DiskCache::new(d, 64 << 30));
    let pool = Arc::new(MediaPool::with_resample(ResampleMode::PLAYBACK).with_disk_cache(cache));
    pool.set_streaming(true);
    for take in project.tracks.iter().flat_map(|t| &t.items).flat_map(|i| &i.takes) {
        if let Some(f) = take.source.file() {
            let _ = pool.load(&resolve_media_path(&project, f), rate);
        }
    }
    pool.prepare_project(&project);
    println!(
        "{:>6} {:>5} {:>9} {:>9} {:>9} {:>9} {:>7} {:>7} {:>5}",
        "block", "AF", "p50 us", "p99 us", "max us", "period", "overrun", "missed", "live"
    );
    let mut smallest = [None, None];
    for &block in &blocks {
        for (i, anticipative) in [false, true].into_iter().enumerate() {
            let request = DeviceRequest {
                host: Some(scythe_engine::devices::DUMMY_HOST.into()),
                sample_rate: Some(rate),
                buffer_size: Some(block),
                no_input: true,
                ..DeviceRequest::default()
            };
            let mut engine = Engine::open(pool.clone(), &request).expect("dummy audio");
            engine.set_buffering(Buffering { anticipative, ..Buffering::default() });
            engine.test_anticipative(Duration::ZERO);
            engine.sync(&project);
            engine.seek(start);
            std::thread::sleep(Duration::from_millis(300));
            engine.play();
            // The first second warms the effects up and fills the render-ahead.
            std::thread::sleep(Duration::from_secs(1));
            let (h0, a0) = (engine.health(), engine.ahead_stats());
            engine.block_times(true);
            std::thread::sleep(Duration::from_secs_f64(seconds));
            let b = engine.block_times(false);
            let (h, a) = (engine.health(), engine.ahead_stats());
            engine.stop();
            let overruns = h.overloads - h0.overloads;
            if overruns == 0 && smallest[i].is_none() {
                smallest[i] = Some(block);
            }
            println!(
                "{block:>6} {:>5} {:>9.0} {:>9.0} {:>9.0} {:>9.0} {overruns:>7} {:>7} {:>5}",
                if anticipative { "on" } else { "off" },
                b.p50 * 1e6,
                b.p99 * 1e6,
                b.max * 1e6,
                block as f64 / rate as f64 * 1e6,
                a.misses - a0.misses,
                a.live_tracks,
            );
        }
    }
    let show = |b: Option<u32>| b.map_or("none".to_owned(), |b| b.to_string());
    println!("smallest block without overruns: off {}, on {}", show(smallest[0]), show(smallest[1]));
}
