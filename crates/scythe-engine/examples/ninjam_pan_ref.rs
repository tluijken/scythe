//! A NINJAM server whose own user plays a known signal, to measure how a client mixes a remote
//! channel: runs the test server on 127.0.0.1 and has its bot user play, every interval, a
//! stereo interval with a 440 Hz sine of amplitude 0.5 on the left and 660 Hz on the right, or
//! with `mono` a one-channel interval of the 440 Hz sine (a NINJAM channel is mono when its
//! Vorbis stream is).
//! REAPER's ReaNINJAM joins it (by hand, in its window) and its track output is recorded while
//! the remote channel's pan is moved.
//!
//! cargo run -p scythe-engine --example ninjam_pan_ref -- <port> <seconds> [bpm] [bpi] [mono]
//!
//! Run it in a network namespace with only the loopback interface (`unshare -rn`).

use std::time::{Duration, Instant};

use scythe_engine::stock::ninjam;
use scythe_engine::stock::ninjam::server::{Config, Server};

const SR: u32 = 48000;

fn main() {
    let mut args = std::env::args().skip(1);
    let port: u16 = args.next().expect("port").parse().unwrap();
    let seconds: f64 = args.next().expect("seconds").parse().unwrap();
    let bpm: u16 = args.next().map_or(240, |a| a.parse().unwrap());
    let bpi: u16 = args.next().map_or(8, |a| a.parse().unwrap());
    let channels = if args.next().as_deref() == Some("mono") { 1 } else { 2 };
    let server = Server::start(Config { bpm, bpi, ..Default::default() }, port).expect("server");
    println!("server on {}", server.addr);
    let frames = (bpi as f64 * 60.0 * SR as f64 / bpm as f64).round() as usize;
    let tau = 2.0 * std::f64::consts::PI;
    let interval: Vec<f32> = (0..frames)
        .flat_map(|i| {
            let t = i as f64 / SR as f64;
            [(0.5 * (tau * 440.0 * t).sin()) as f32, (0.5 * (tau * 660.0 * t).sin()) as f32].into_iter().take(channels)
        })
        .collect();
    let data = ninjam::encode(&interval, channels, SR, 10.0).expect("oggenc");
    let start = Instant::now();
    let mut k = 0u32;
    while start.elapsed().as_secs_f64() < seconds {
        server.inject(0, data.clone());
        k += 1;
        let due = start + Duration::from_secs_f64(k as f64 * frames as f64 / SR as f64);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    let log = server.log.lock().unwrap();
    println!("logins: {:?}", log.logins);
    println!("masks: {:?}", log.masks);
    println!("intervals played: {k}");
}
