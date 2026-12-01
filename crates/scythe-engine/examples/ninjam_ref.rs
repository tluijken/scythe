//! ReaNINJAM against REAPER on the local machine: runs the test NINJAM server on 127.0.0.1 and
//! a Scythe client in real time that plays a noise signal into its local channel, for REAPER's
//! ReaNINJAM to join (by hand, in its window). Writes what the Scythe client heard (the remote
//! channels) to `<work dir>/nj_scythe_heard.wav`, every interval REAPER uploaded to
//! `nj_reaper_<n>.ogg`, and prints what the server saw.
//!
//! cargo run -p scythe-engine --example ninjam_ref -- <work dir> <port> <seconds> [bpm] [bpi]
//!
//! Run it in a network namespace with only the loopback interface (`unshare -rn`), so neither
//! side can reach anything else.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use scythe_engine::fx::{Effect, ProcessContext};
use scythe_engine::stock::ninjam::server::{Config, Server};
use scythe_engine::stock::ninjam::{Login, Status};
use scythe_engine::stock::reaninjam::Ninjam;

const SR: u32 = 48000;
const BLOCK: usize = 512;

fn context() -> ProcessContext<'static> {
    ProcessContext {
        midi: None,
        midi_from: 0,
        sample_rate: SR,
        position: 0,
        playing: true,
        notes: None,
        live: &[],
        live_channel: None,
        aux: None,
        bpm: 120.0,
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("work dir"));
    let port: u16 = args.next().expect("port").parse().unwrap();
    let seconds: f64 = args.next().expect("seconds").parse().unwrap();
    let bpm: u16 = args.next().map_or(120, |a| a.parse().unwrap());
    let bpi: u16 = args.next().map_or(8, |a| a.parse().unwrap());
    let server = Server::start(Config { bpm, bpi, ..Default::default() }, port).expect("server");
    println!("server on {}", server.addr);
    let mut fx = Ninjam::new(&[0xef, 0xbe, 0xad, 0xde, 0x0d, 0xf0, 0xad, 0xde], SR, true);
    fx.metronome = 0.0;
    fx.channel_name = "scythe noise".into();
    fx.connect(Login { host: server.addr.to_string(), user: "scythe".into(), anonymous: true, ..Default::default() })
        .unwrap();
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let mut noise = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 40) as f32 / (1u64 << 24) as f32 - 0.5
    };
    let spec =
        hound::WavSpec { channels: 2, sample_rate: SR, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut sent = hound::WavWriter::create(dir.join("nj_scythe_sent.wav"), spec).unwrap();
    let mut heard = hound::WavWriter::create(dir.join("nj_scythe_heard.wav"), spec).unwrap();
    let start = Instant::now();
    let mut k = 0;
    let mut last = Status::Closed;
    while start.elapsed().as_secs_f64() < seconds {
        let mut l: Vec<f32> = (0..BLOCK).map(|_| noise() * 0.5).collect();
        let mut r = l.clone();
        for (a, b) in l.iter().zip(&r) {
            sent.write_sample(*a).unwrap();
            sent.write_sample(*b).unwrap();
        }
        let (before_l, before_r) = (l.clone(), r.clone());
        fx.process(&mut l, &mut r, &context());
        for i in 0..BLOCK {
            heard.write_sample(l[i] - before_l[i]).unwrap();
            heard.write_sample(r[i] - before_r[i]).unwrap();
        }
        k += 1;
        let status = fx.status();
        if status != last {
            println!("{:7.2} s: {status:?}", start.elapsed().as_secs_f64());
            last = status;
        }
        let due = start + Duration::from_secs_f64((k * BLOCK) as f64 / SR as f64);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    sent.finalize().unwrap();
    heard.finalize().unwrap();
    let log = server.log.lock().unwrap();
    println!("logins: {:?}", log.logins);
    println!("channels: {:?}", log.channels);
    println!("masks: {:?}", log.masks);
    let mut n = 0;
    for u in &log.uploads {
        println!(
            "upload from {} channel {} fourcc {:?} {} bytes{}",
            u.user,
            u.channel,
            String::from_utf8_lossy(&u.fourcc),
            u.data.len(),
            if u.complete { "" } else { " (incomplete)" }
        );
        if !u.user.starts_with("scythe") && !u.data.is_empty() {
            std::fs::write(dir.join(format!("nj_reaper_{n}.ogg")), &u.data).unwrap();
            n += 1;
        }
    }
}
