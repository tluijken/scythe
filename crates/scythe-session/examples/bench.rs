//! The benchmark suite `scripts/bench.sh` runs: device queries and switches, project parsing,
//! writing and cloning, render graph builds, block rendering, offline renders, decoding and
//! peaks, and opening a project in a session until its media has loaded. Each metric prints as
//! `METRIC <name> <value> <unit>`, the median of several runs; lower is better for all of them.
//!
//! cargo run --release -p scythe-session --example bench -- <out dir> <project.RPP>...
//!
//! The first project is the one rendered and opened; every project is parsed and written.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use scythe_core::rpp::{project_to_rpp, read_project, resolve_media_path};
use scythe_core::{Project, TimeRange};
use scythe_engine::devices::{self, DeviceRequest};
use scythe_engine::fx::FxRegistry;
use scythe_engine::media::{Peaks, decode_file};
use scythe_engine::render::{MeterRegistry, RenderGraph, RenderScratch};
use scythe_engine::{Engine, MediaPool};
use scythe_session::Session;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn time<T>(f: impl FnOnce() -> T) -> (f64, T) {
    let t = Instant::now();
    let out = f();
    (t.elapsed().as_secs_f64(), out)
}

/// Runs `f` `runs` times and reports the median in `unit` (`ms` or `us`).
fn metric(name: &str, unit: &str, runs: usize, mut f: impl FnMut()) {
    let scale = if unit == "us" { 1e6 } else { 1e3 };
    let samples: Vec<f64> = (0..runs).map(|_| time(&mut f).0 * scale).collect();
    report(name, median(samples), unit);
}

fn report(name: &str, value: f64, unit: &str) {
    println!("METRIC {name} {value:.4} {unit}");
}

fn media_files(project: &Project) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = project
        .tracks
        .iter()
        .flat_map(|t| &t.items)
        .flat_map(|i| &i.takes)
        .filter_map(|t| t.source.file().map(|f| resolve_media_path(project, f)))
        .filter(|p| p.exists())
        .collect();
    files.sort();
    files.dedup();
    files
}

fn devices_bench() {
    let default = DeviceRequest::default();
    let alsa = DeviceRequest { host: Some("ALSA".into()), ..Default::default() };
    metric("device.status_default", "us", 21, || {
        for _ in 0..10 {
            std::hint::black_box(devices::periods(&default));
        }
    });
    metric("device.status_alsa", "us", 21, || {
        for _ in 0..10 {
            std::hint::black_box(devices::periods(&alsa));
        }
    });
    metric("device.enumerate", "ms", 5, || {
        std::hint::black_box((devices::hosts(), devices::list()));
    });
    metric("device.capabilities_default", "ms", 5, || {
        std::hint::black_box((devices::capabilities(&default, false).ok(), devices::capabilities(&default, true).ok()));
    });
    metric("device.capabilities_alsa", "ms", 5, || {
        std::hint::black_box((devices::capabilities(&alsa, false).ok(), devices::capabilities(&alsa, true).ok()));
    });
    let pool = Arc::new(MediaPool::default());
    let request = DeviceRequest { no_input: true, ..Default::default() };
    match Engine::open(pool.clone(), &request) {
        Ok(engine) => {
            metric("device.health_open", "us", 21, || {
                for _ in 0..10 {
                    std::hint::black_box(engine.health());
                }
            });
            drop(engine);
            metric("device.open_default", "ms", 5, || {
                std::hint::black_box(Engine::open(pool.clone(), &request).ok());
            });
            reconnect_bench(&pool, &request);
            missing_device_bench();
            session_device_bench();
        }
        Err(e) => eprintln!("no default device ({e}); device.health_open and device.open_default skipped"),
    }
}

/// The device goes away and comes back while a driver takes half a second per host: the
/// longest the thread calling `maintain` (the session pump, which the window waits for) is
/// held, and how long until the device plays again.
fn reconnect_bench(pool: &Arc<MediaPool>, request: &DeviceRequest) {
    let Ok(mut engine) = Engine::open(pool.clone(), request) else { return };
    devices::simulate_slow_driver(Duration::from_millis(500));
    engine.simulate_device_loss();
    let t = Instant::now();
    let mut longest = 0.0f64;
    let mut restored = None;
    while t.elapsed() < Duration::from_secs(20) {
        let (took, event) = time(|| engine.maintain());
        longest = longest.max(took);
        if matches!(event, Some(scythe_engine::DeviceEvent::Restored(_))) {
            restored = Some(t.elapsed().as_secs_f64());
            break;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    devices::simulate_slow_driver(Duration::ZERO);
    report("device.reconnect_longest_maintain", longest * 1e3, "ms");
    match restored {
        Some(s) => report("device.reconnect_restored", s * 1e3, "ms"),
        None => eprintln!("device.reconnect_restored skipped: the device did not come back"),
    }
}

/// The device chosen at start is missing and is looked for again, through a driver that takes
/// half a second per host: the longest a session poll (the window's frame) is held.
fn missing_device_bench() {
    let pool = Arc::new(MediaPool::default());
    let mut session = Session::new(Engine::start_offline(pool, 48_000));
    session.no_input = true;
    let missing = DeviceRequest {
        host: Some("ALSA".into()),
        output: Some("scythe-bench-missing".into()),
        no_input: true,
        ..Default::default()
    };
    session.start_devices(missing);
    devices::simulate_slow_driver(Duration::from_millis(500));
    let t = Instant::now();
    let mut longest = 0.0f64;
    while t.elapsed() < Duration::from_millis(7500) {
        let (took, _) = time(|| session.poll());
        longest = longest.max(took);
        std::thread::sleep(Duration::from_millis(4));
    }
    devices::simulate_slow_driver(Duration::ZERO);
    report("switch.missing_device_longest_poll", longest * 1e3, "ms");
}

/// What the session's thread (which the window waits for) is held by while the device opens
/// again: a project asking for its own rate and the device opening again after an idle close,
/// both through a driver that takes half a second per host, and the master asking for more
/// output channels.
fn session_device_bench() {
    let pool = Arc::new(MediaPool::default());
    let request = DeviceRequest { no_input: true, ..Default::default() };
    let Ok(engine) = Engine::open(pool, &request) else { return };
    let mut session = Session::new(engine);
    session.no_input = true;
    let settle = |session: &mut Session| {
        let t = Instant::now();
        while (session.engine.health().silent || session.waiting_for_device()) && t.elapsed() < Duration::from_secs(20)
        {
            session.poll();
            std::thread::sleep(Duration::from_millis(2));
        }
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(200) {
            session.poll();
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    devices::simulate_slow_driver(Duration::from_millis(500));
    let rate = if session.engine.sample_rate() == 44_100 { 48_000 } else { 44_100 };
    let project = Project { sample_rate: Some(rate), force_sample_rate: true, ..Default::default() };
    let (t, _) = time(|| session.load(project));
    report("switch.project_rate_load_slow_driver", t * 1e3, "ms");
    settle(&mut session);
    session.change_preferences(|p| p.audio.close_stopped = Some(true));
    session.idle_audio(true);
    session.change_preferences(|p| p.audio.close_stopped = Some(false));
    let (t, _) = time(|| session.idle_audio(true));
    report("switch.idle_reopen_slow_driver", t * 1e3, "ms");
    settle(&mut session);
    devices::simulate_slow_driver(Duration::ZERO);
    session.project.master.channels = 6;
    let (t, _) = time(|| session.sync());
    report("switch.master_channels_sync", t * 1e3, "ms");
    settle(&mut session);
}

fn project_bench(paths: &[PathBuf]) {
    let projects: Vec<Project> = paths.iter().map(|p| read_project(p).expect("project")).collect();
    metric("project.parse_all", "ms", 5, || {
        for p in paths {
            std::hint::black_box(read_project(p).unwrap());
        }
    });
    metric("project.write_all", "ms", 5, || {
        for p in &projects {
            std::hint::black_box(project_to_rpp(p));
        }
    });
    let biggest = projects.iter().max_by_key(|p| p.tracks.iter().map(|t| t.items.len()).sum::<usize>()).unwrap();
    metric("project.clone_compare", "ms", 11, || {
        let c = biggest.clone();
        assert!(std::hint::black_box(c == *biggest));
    });
}

fn engine_bench(path: &Path, out: &Path) {
    let rate = 48_000;
    let project = read_project(path).unwrap();
    let files = media_files(&project);
    let pool = Arc::new(MediaPool::default());
    let (load, _) = time(|| {
        use rayon::prelude::*;
        files.par_iter().for_each(|f| {
            let _ = pool.load(f, rate);
        });
        pool.prepare_project(&project);
    });
    report("media.load_project", load * 1e3, "ms");
    let sample: Vec<&PathBuf> = files.iter().take(4).collect();
    metric("media.decode4", "ms", 3, || {
        for f in &sample {
            std::hint::black_box(decode_file(f).ok());
        }
    });
    let decoded: Vec<_> = sample.iter().filter_map(|f| decode_file(f).ok()).collect();
    metric("media.peaks4", "ms", 5, || {
        for d in &decoded {
            std::hint::black_box(Peaks::compute(d, Peaks::DEFAULT_RESOLUTION));
        }
    });

    let roots = scythe_engine::jsfx::search_paths();
    match scythe_engine::jsfx::find("analysis/loudness_meter", &roots) {
        Some(path) => metric("fx.jsfx_loudness_meter_create", "ms", 7, || {
            let script = scythe_engine::jsfx::Script::load(&path, &roots).unwrap();
            std::hint::black_box(scythe_engine::jsfx::JsfxEffect::new(script, &[], rate).unwrap());
        }),
        None => eprintln!("fx.jsfx_loudness_meter_create skipped: REAPER's loudness meter is not installed"),
    }
    let registry = || {
        let mut fx = FxRegistry::new(rate);
        fx.project_dir = project.path.as_deref().and_then(Path::parent).map(Into::into);
        fx
    };
    let mut meters = MeterRegistry::default();
    metric("graph.build_cold", "ms", 3, || {
        std::hint::black_box(RenderGraph::build(&project, &pool, &mut meters, &mut registry(), rate));
    });
    let mut fx = registry();
    let graph = RenderGraph::build(&project, &pool, &mut meters, &mut fx, rate);
    metric("graph.build", "ms", 11, || {
        std::hint::black_box(RenderGraph::build(&project, &pool, &mut meters, &mut fx, rate));
    });
    let block = 256usize;
    let mut scratch = RenderScratch::new(graph.tracks.len() + 8);
    let (mut l, mut r) = (vec![0.0f32; block], vec![0.0f32; block]);
    let start = (project.length() * 0.3 * rate as f64) as i64;
    let mut pos = start;
    for _ in 0..50 {
        graph.render(pos, &mut l, &mut r, &mut scratch);
        pos += block as i64;
    }
    let blocks = 10 * rate as usize / block;
    let mut times = Vec::with_capacity(blocks);
    for _ in 0..blocks {
        let t = Instant::now();
        graph.render(pos, &mut l, &mut r, &mut scratch);
        times.push(t.elapsed().as_secs_f64() * 1e6);
        pos += block as i64;
    }
    let total: f64 = times.iter().sum();
    report("render.block_mean", total / blocks as f64, "us");
    times.sort_by(f64::total_cmp);
    report("render.block_p99", times[blocks * 99 / 100], "us");
    drop(graph);

    let range = TimeRange::new(project.length() * 0.3, project.length() * 0.3 + 20.0);
    let wav = out.join("bench-render.wav");
    metric("render.offline_20s", "ms", 3, || {
        scythe_engine::bounce::bounce_to_wav(
            &project,
            &pool,
            range,
            rate,
            scythe_engine::bounce::BitDepth::Int24,
            &wav,
            |_| {},
        )
        .unwrap();
    });
    let _ = std::fs::remove_file(&wav);
}

/// Polls `session` as the window does every frame until `done`, returning the seconds taken
/// and the longest single poll.
fn poll_until(session: &mut Session, done: impl Fn(&Session) -> bool) -> (f64, f64) {
    let t = Instant::now();
    let mut longest = 0.0f64;
    while !done(session) && t.elapsed() < Duration::from_secs(120) {
        let (p, _) = time(|| session.poll());
        longest = longest.max(p);
        std::thread::sleep(Duration::from_millis(4));
    }
    (t.elapsed().as_secs_f64(), longest)
}

fn session_bench(path: &Path) {
    let open = || {
        let pool = Arc::new(MediaPool::with_resample(scythe_core::render_settings::ResampleMode::PLAYBACK));
        let mut session = Session::new(Engine::start_offline(pool, 48_000));
        session.no_input = true;
        let (opened, result) = time(|| session.open_path(path));
        result.expect("open");
        let (ready, longest) = poll_until(&mut session, |s| !s.media_loading());
        (session, opened, ready, longest)
    };
    let mut runs = Vec::new();
    for _ in 0..3 {
        let (s, opened, ready, longest) = open();
        runs.push((opened, ready, longest));
        drop(s);
    }
    report("session.open_call", median(runs.iter().map(|r| r.0 * 1e3).collect()), "ms");
    report("session.open_to_ready", median(runs.iter().map(|r| (r.0 + r.1) * 1e3).collect()), "ms");
    report("session.longest_poll_while_loading", median(runs.iter().map(|r| r.2 * 1e3).collect()), "ms");

    let (mut session, ..) = open();
    let dummy = |rate| DeviceRequest {
        host: Some(devices::DUMMY_HOST.into()),
        sample_rate: Some(rate),
        no_input: true,
        ..Default::default()
    };
    session.change_audio_device(dummy(48_000), false).unwrap();
    let mut same = Vec::new();
    let mut rate_change = Vec::new();
    let mut rate_ready = Vec::new();
    let mut rate_longest = Vec::new();
    for rate in [44_100, 48_000, 44_100, 48_000] {
        let current = session.engine.sample_rate();
        let (t, r) = time(|| session.change_audio_device(dummy(current), false));
        r.unwrap();
        poll_until(&mut session, |s| !s.media_loading());
        same.push(t * 1e3);
        let (t, r) = time(|| session.change_audio_device(dummy(rate), false));
        r.unwrap();
        let (ready, longest) = poll_until(&mut session, |s| !s.media_loading());
        rate_change.push(t * 1e3);
        rate_ready.push((t + ready) * 1e3);
        rate_longest.push(longest * 1e3);
    }
    report("switch.same_rate_call", median(same), "ms");
    report("switch.rate_change_call", median(rate_change), "ms");
    report("switch.rate_change_to_ready", median(rate_ready), "ms");
    report("switch.longest_poll_after", median(rate_longest), "ms");

    let real = DeviceRequest { no_input: true, ..Default::default() };
    let mut to_device = Vec::new();
    for _ in 0..3 {
        session.change_audio_device(dummy(48_000), false).unwrap();
        poll_until(&mut session, |s| !s.media_loading());
        let (t, r) = time(|| session.change_audio_device(real.clone(), false));
        if let Err(e) = r {
            eprintln!("switch.to_default_device skipped: {e}");
            return;
        }
        to_device.push(t * 1e3);
    }
    report("switch.to_default_device_call", median(to_device), "ms");
    let (frames, _) = time(|| {
        for _ in 0..50 {
            session.poll();
            std::hint::black_box(session.health());
        }
    });
    report("session.poll_and_health_device", frames * 1e3 / 50.0, "ms");
    session.change_audio_device(dummy(48_000), false).unwrap();
}

fn main() {
    let mut args = std::env::args().skip(1);
    let out = PathBuf::from(args.next().expect("output directory"));
    let projects: Vec<PathBuf> = args.map(PathBuf::from).collect();
    assert!(!projects.is_empty(), "name at least one project");
    std::fs::create_dir_all(&out).unwrap();
    let only = std::env::var("SCYTHE_BENCH_ONLY").unwrap_or_default();
    let run = |group: &str| only.is_empty() || only.split(',').any(|g| g == group);
    if run("device") {
        devices_bench();
    }
    if run("project") {
        project_bench(&projects);
    }
    if run("engine") {
        engine_bench(&projects[0], &out);
    }
    if run("session") {
        session_bench(&projects[0]);
    }
}
