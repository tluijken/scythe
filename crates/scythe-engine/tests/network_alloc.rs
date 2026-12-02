//! The network stock effects hand audio to their threads from the audio thread: their
//! `process` must neither allocate nor free while they stream, which a counting allocator
//! checks.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::{Duration, Instant};

use scythe_engine::fx::{Effect, MidiBlock, ProcessContext};
use scythe_engine::stock::ninjam::server::{Config, Server};
use scythe_engine::stock::ninjam::{self, Login, Status};
use scythe_engine::stock::reacast::{self, Cast};
use scythe_engine::stock::reaninjam::Ninjam;
use scythe_engine::stock::reastream::{Settings, Stream};

struct Counting;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

fn count() {
    if COUNTING.try_with(Cell::get).unwrap_or(false) {
        COUNT.with(|c| c.set(c.get() + 1));
    }
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count();
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn context(midi: Option<&MidiBlock>) -> ProcessContext<'_> {
    ProcessContext {
        midi,
        midi_from: 0,
        sample_rate: 48000,
        position: 0,
        playing: true,
        notes: None,
        live: &[],
        live_channel: None,
        aux: None,
        bpm: 120.0,
    }
}

/// Allocations while `f` runs on this thread.
fn counted(f: impl FnOnce()) -> usize {
    COUNT.with(|c| c.set(0));
    COUNTING.with(|c| c.set(true));
    f();
    COUNTING.with(|c| c.set(false));
    COUNT.with(Cell::get)
}

#[test]
fn reastream_streams_without_allocating() {
    let port = 58_791;
    let state = |send: bool| {
        let mut c = Vec::new();
        Settings { send, channels: 2, enabled: true, identifier: "alloc".into(), host: format!("127.0.0.1:{port}") }
            .write(&mut c);
        c
    };
    let mut rx = Stream::on_port(&state(false), 48000, true, port).unwrap();
    let mut tx = Stream::on_port(&state(true), 48000, true, port).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let notes = MidiBlock { short: vec![(3, [0x90, 60, 100]), (9, [0x80, 60, 0])], ..Default::default() };
    let mut out = MidiBlock { short: Vec::with_capacity(4096), ..Default::default() };
    let (mut l, mut r) = (vec![0.1f32; 256], vec![0.2f32; 256]);
    let mut allocations = 0;
    for _ in 0..60 {
        allocations += counted(|| {
            tx.process(&mut l, &mut r, &context(Some(&notes)));
            rx.process(&mut l, &mut r, &context(None));
        });
        out.short.clear();
        rx.take_midi(&mut out);
        std::thread::sleep(Duration::from_millis(3));
    }
    assert_eq!(allocations, 0);
}

#[test]
fn reacast_streams_without_allocating() {
    let mut chunk = vec![0u8; reacast::STATE_LEN];
    let mut s = reacast::Settings::parse(&chunk).unwrap();
    s.gain = 1.0;
    s.host = "127.0.0.1:1".into();
    s.sample_rate = 44100;
    s.channels = 2;
    s.bitrate = 128;
    s.broadcast = true;
    s.write(&mut chunk);
    let mut fx = Cast::new(&chunk, 48000, true).unwrap();
    let (mut l, mut r) = (vec![0.1f32; 512], vec![0.2f32; 512]);
    let allocations = counted(|| {
        for _ in 0..50 {
            fx.process(&mut l, &mut r, &context(None));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn reaninjam_plays_along_without_allocating() {
    let rate = 48000;
    let server = Server::start(Config { bpm: 240, bpi: 2, ..Default::default() }, 0).unwrap();
    let mut fx = Ninjam::new(&[0xef, 0xbe, 0xad, 0xde, 0x0d, 0xf0, 0xad, 0xde], rate, true);
    fx.connect(Login { host: server.addr.to_string(), user: "alloc".into(), anonymous: true, ..Default::default() })
        .unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while !(matches!(fx.status(), Status::Connected(_)) && fx.tempo() == (240, 2)) {
        assert!(Instant::now() < end, "no login");
        std::thread::sleep(Duration::from_millis(10));
    }
    let tone: Vec<f32> = (0..rate as usize).flat_map(|i| [(i as f32 * 0.03).sin() * 0.3; 2]).collect();
    let data = ninjam::encode(&tone, 2, rate, 4.0).unwrap();
    server.inject(0, data.clone());
    std::thread::sleep(Duration::from_millis(300));
    server.inject(0, data.clone());
    server.inject(0, data);
    std::thread::sleep(Duration::from_millis(300));
    let (mut l, mut r) = (vec![0.1f32; 512], vec![0.2f32; 512]);
    // Two seconds: three interval starts, each taking a remote interval.
    let allocations = counted(|| {
        for _ in 0..(2 * rate as usize / 512) {
            fx.process(&mut l, &mut r, &context(None));
        }
    });
    assert_eq!(allocations, 0);
}

/// A render's sender waits for room in its ring rather than dropping blocks, still without
/// allocating: 300 blocks at render speed fill the ring more than once.
#[test]
fn a_rendering_reastream_sends_without_allocating() {
    let target = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut c = Vec::new();
    Settings {
        send: true,
        channels: 8,
        enabled: true,
        identifier: "alloc".into(),
        host: target.local_addr().unwrap().to_string(),
    }
    .write(&mut c);
    let mut tx = Stream::render_on_port(&c, 48000, 58_793).unwrap();
    let mut bufs = vec![vec![0.1f32; 512]; 8];
    let allocations = counted(|| {
        for _ in 0..300 {
            tx.process_pins(&mut bufs, 0..512, &context(None));
        }
    });
    assert_eq!((allocations, tx.dropped()), (0, 0));
}

#[test]
fn a_rendering_reacast_streams_without_allocating() {
    let mut chunk = vec![0u8; reacast::STATE_LEN];
    let mut s = reacast::Settings::parse(&chunk).unwrap();
    s.gain = 1.0;
    s.host = "127.0.0.1:1".into();
    s.sample_rate = 44100;
    s.channels = 2;
    s.bitrate = 128;
    s.broadcast = true;
    s.write(&mut chunk);
    let mut fx = Cast::for_render(&chunk, 48000).unwrap();
    let (mut l, mut r) = (vec![0.1f32; 512], vec![0.2f32; 512]);
    let allocations = counted(|| {
        for _ in 0..500 {
            fx.process(&mut l, &mut r, &context(None));
        }
    });
    assert_eq!(allocations, 0);
}
