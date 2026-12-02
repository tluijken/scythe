//! ReaStream against REAPER over the loopback interface: REAPER renders a project whose
//! ReaStream sends a noise signal to a plain socket (timing and decoding every datagram), then
//! to Scythe's receiver; Scythe sends the same signal to a REAPER project whose ReaStream
//! receives it, and a constant to a receiver on a track that plays the signal itself. Prints
//! how far each side's audio is from what was sent, in dBFS, after lining the streams up.
//! `speed` is the project's `RENDER_1X`: 1 (the default) renders at real-time speed, 0 at
//! full speed.
//!
//! cargo run -p scythe-engine --example reastream_ref -- <work dir> <reaper> [speed]
//!
//! REAPER runs with `-cfgfile <work dir>/reaper-cfg/reaper.ini`, which must be a configuration
//! without an audio device. Nothing leaves the machine: both sides use 127.0.0.1.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine as _;
use scythe_engine::fx::{Effect, ProcessContext};
use scythe_engine::stock::reastream::{PORT, Packet, Settings, Stream, parse_packet};

const SR: u32 = 48000;
const BLOCK: usize = 512;
const SECONDS: usize = 6;

fn signal(frames: usize) -> [Vec<f32>; 2] {
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let mut noise = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 40) as f32 / (1u64 << 24) as f32 - 0.5
    };
    let l: Vec<f32> = (0..frames).map(|_| noise()).collect();
    let r: Vec<f32> = (0..frames).map(|i| 0.25 * (i as f32 * 0.05).sin()).collect();
    [l, r]
}

fn state(send: bool, identifier: &str) -> Vec<u8> {
    let mut c = Vec::new();
    Settings { send, channels: 2, enabled: true, identifier: identifier.into(), host: "127.0.0.1".into() }
        .write(&mut c);
    c
}

fn vst_lines(chunk: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut h = Vec::new();
    for w in [1920169074u32, 0xfeed_5eee, 2, 1, 0, 2, 0, 2, 1, 0, 2, 0, chunk.len() as u32, 1, 0x0010_0000] {
        h.extend(w.to_le_bytes());
    }
    format!("        {}\n        {}\n        AAAQAAAA", b64.encode(&h), b64.encode(chunk))
}

fn write_wav(path: &Path, chans: &[Vec<f32>]) {
    let spec =
        hound::WavSpec { channels: 2, sample_rate: SR, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for (l, r) in chans[0].iter().zip(&chans[1]) {
        w.write_sample(*l).unwrap();
        w.write_sample(*r).unwrap();
    }
    w.finalize().unwrap();
}

fn read_wav(path: &Path) -> [Vec<f32>; 2] {
    let mut r = hound::WavReader::open(path).unwrap();
    let s: Vec<f32> = r.samples::<f32>().map(Result::unwrap).collect();
    [s.iter().step_by(2).copied().collect(), s.iter().skip(1).step_by(2).copied().collect()]
}

/// A project with one track holding `fx` (and the signal as an item on it, or on a muted
/// track when `item_muted`), rendered to `out` at `speed` (`RENDER_1X`).
fn project(dir: &Path, name: &str, fx: &str, wav: &Path, item_muted: bool, out: &Path, speed: u8) -> PathBuf {
    let item = format!(
        "    <ITEM\n      POSITION 0\n      LENGTH {SECONDS}\n      <SOURCE WAVE\n        FILE \"{}\"\n      >\n    >\n",
        wav.display()
    );
    let (own, other) = if item_muted { (String::new(), item) } else { (item, String::new()) };
    let rpp = format!(
        "<REAPER_PROJECT 0.1 \"7.73/linux-x86_64\" 0\n  SAMPLERATE {SR} 1 0\n  RENDER_FILE \"{}\"\n  RENDER_FMT 0 2 {SR}\n  \
         RENDER_1X {speed}\n  RENDER_RANGE 1 0 0 18 1000\n  <RENDER_CFG\n    ZXZhdyAAAQ==\n  >\n  <TRACK\n    NCHAN 2\n    <FXCHAIN\n      \
         SHOW 0\n      LASTSEL 0\n      DOCKED 0\n      BYPASS 0 0 0\n      <VST \"VST: ReaStream (Cockos) (8ch)\" reastream.vst.so 0 \"\" \
         1920169074<5653547273747272656173747265616D> \"\"\n{fx}\n      >\n      FLOATPOS 0 0 0 0\n      WAK 0 0\n    >\n{own}  >\n  \
         <TRACK\n    MUTESOLO 1 0 0\n{other}  >\n>\n",
        out.display()
    );
    let path = dir.join(format!("{name}.RPP"));
    std::fs::write(&path, rpp).unwrap();
    path
}

/// Where `part` (at least 64 frames) starts in `whole`, by exact samples.
fn locate(whole: &[f32], part: &[f32]) -> Option<usize> {
    let start = part.iter().position(|v| *v != 0.0)?;
    let probe = &part[start..start + 64];
    let at = whole.windows(64).position(|w| w == probe)?;
    at.checked_sub(start)
}

/// The largest difference between `got` and `sent` (repeating every `period` frames) over the
/// frames both have, lined up by the
/// first stretch of `got` that carries the stream, with how many frames that was and how many
/// were silent where the stream had sound.
fn residual(sent: &[Vec<f32>; 2], got: &[Vec<f32>; 2], period: usize) -> Option<(f32, usize, usize)> {
    let first = got[0].iter().position(|v| *v != 0.0)?;
    let offset = locate(&sent[0], &got[0][first..first + 256])?;
    let mut worst = 0.0f32;
    let mut frames = 0;
    let mut gaps = 0;
    for c in 0..2 {
        for (i, g) in got[c][first..].iter().enumerate() {
            let Some(s) = sent[c].get((offset + i) % period) else { break };
            if c == 0 && *g == 0.0 && *s != 0.0 {
                gaps += 1;
                continue;
            }
            worst = worst.max((g - s).abs());
            frames += (c == 0) as usize;
        }
    }
    Some((worst, frames, gaps))
}

fn db(x: f32) -> String {
    if x == 0.0 { "-inf dBFS".into() } else { format!("{:.1} dBFS", 20.0 * x.log10()) }
}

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
    let reaper = args.next().expect("reaper");
    let speed: u8 = args.next().map_or(1, |a| a.parse().unwrap());
    let cfg = dir.join("reaper-cfg").join("reaper.ini");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    if !cfg.exists() {
        std::fs::write(&cfg, "[REAPER]\nverchk=0\n").unwrap();
    }
    let frames = SR as usize * SECONDS;
    let sent = signal(frames);
    let wav = dir.join("rs_signal.wav");
    write_wav(&wav, &sent);
    let run_reaper = |rpp: &Path| {
        scythe_engine::process::command(&reaper)
            .args(["-cfgfile", &cfg.display().to_string(), "-nosplash", "-renderproject"])
            .arg(rpp)
            .env("JACK_NO_START_SERVER", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };

    // REAPER sends to a plain socket that keeps every datagram, timed against the render.
    let raw = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).unwrap();
    raw.set_recv_buffer_size(4 << 20).unwrap();
    raw.bind(&std::net::SocketAddr::from(([127, 0, 0, 1], PORT)).into()).unwrap();
    let raw: std::net::UdpSocket = raw.into();
    raw.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let out_raw = dir.join("rs_raw_reaper.wav");
    let rpp = project(&dir, "rs_raw", &vst_lines(&state(true, "scythe-ref-raw")), &wav, false, &out_raw, speed);
    let start = Instant::now();
    let mut child = run_reaper(&rpp);
    let mut got = [Vec::new(), Vec::new()];
    let (mut datagrams, mut first, mut last) = (0, None, Duration::ZERO);
    let mut buf = [0u8; 2048];
    let mut finished = None;
    while start.elapsed() < Duration::from_secs(120) {
        if finished.is_none() && child.try_wait().unwrap().is_some() {
            finished = Some(start.elapsed());
        }
        match raw.recv(&mut buf) {
            Ok(n) => {
                if let Some(Packet::Audio { channels, samples, .. }) = parse_packet(&buf[..n]) {
                    datagrams += 1;
                    first.get_or_insert(start.elapsed());
                    last = start.elapsed();
                    let per = samples.len() / 4 / channels;
                    for (c, chan) in got.iter_mut().enumerate().take(channels) {
                        chan.extend(
                            samples[c * per * 4..(c + 1) * per * 4]
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .map(|b| f32::from_le_bytes(*b)),
                        );
                    }
                }
            }
            Err(_) if finished.is_some() => break,
            Err(_) => {}
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    drop(raw);
    println!(
        "REAPER -> socket (RENDER_1X {speed}): {datagrams} audio datagrams, {} frames, first at {:?}, last at {:?}, \
         REAPER exited at {:?}",
        got[0].len(),
        first,
        last,
        finished
    );
    if !got[0].is_empty() {
        let n = got[0].len().min(frames);
        let same = (0..n).take_while(|&i| got[0][i] == sent[0][i] && got[1][i] == sent[1][i]).count();
        println!("  decoded stream equals the item for its first {same} of {n} frames");
    }
    let rendered = read_wav(&out_raw);
    let (d, ..) = residual(&sent, &rendered, usize::MAX).unwrap_or((f32::INFINITY, 0, 0));
    println!("  REAPER's rendered sender output vs its input: {}", db(d));

    // REAPER sends, Scythe receives.
    let mut rx = Stream::new(&state(false, "scythe-ref-a"), SR, true).unwrap();
    let out_a = dir.join("rs_a_reaper.wav");
    let rpp = project(&dir, "rs_a", &vst_lines(&state(true, "scythe-ref-a")), &wav, false, &out_a, speed);
    let mut child = run_reaper(&rpp);
    let mut heard = [Vec::new(), Vec::new()];
    let start = Instant::now();
    let mut k = 0;
    while child.try_wait().unwrap().is_none() || k * BLOCK < frames {
        let (mut l, mut r) = (vec![0f32; BLOCK], vec![0f32; BLOCK]);
        rx.process(&mut l, &mut r, &context());
        heard[0].extend(l);
        heard[1].extend(r);
        k += 1;
        let due = start + Duration::from_secs_f64((k * BLOCK) as f64 / SR as f64);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        if start.elapsed() > Duration::from_secs(120) {
            break;
        }
    }
    write_wav(&dir.join("rs_a_scythe.wav"), &heard);
    match residual(&sent, &heard, usize::MAX) {
        Some((d, n, gaps)) => {
            println!("REAPER -> Scythe: {n} frames compared, max residual {}, {gaps} frames missing", db(d))
        }
        None => println!("REAPER -> Scythe: the stream did not arrive"),
    }
    let rendered = read_wav(&out_a);
    let (d, ..) = residual(&sent, &rendered, usize::MAX).unwrap_or((f32::INFINITY, 0, 0));
    println!("REAPER's sender output vs its input: {}", db(d));

    // Scythe sends, REAPER receives. The receiver goes first: on one machine only one socket
    // bound to the port gets each datagram.
    drop(rx);
    std::thread::sleep(Duration::from_millis(500));
    let period = frames / BLOCK * BLOCK;
    let mut tx = Stream::new(&state(true, "scythe-ref-b"), SR, true).unwrap();
    let out_b = dir.join("rs_b_reaper.wav");
    let rpp = project(&dir, "rs_b", &vst_lines(&state(false, "scythe-ref-b")), &wav, true, &out_b, speed);
    let mut child = run_reaper(&rpp);
    let start = Instant::now();
    let mut k = 0;
    while child.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(120) {
        let at = (k * BLOCK) % period;
        let (mut l, mut r) = (sent[0][at..at + BLOCK].to_vec(), sent[1][at..at + BLOCK].to_vec());
        tx.process(&mut l, &mut r, &context());
        k += 1;
        let due = start + Duration::from_secs_f64((k * BLOCK) as f64 / SR as f64);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    let got = read_wav(&out_b);
    match residual(&sent, &got, period) {
        Some((d, n, gaps)) => {
            println!("Scythe -> REAPER: {n} frames compared, max residual {}, {gaps} frames missing", db(d))
        }
        None => println!("Scythe -> REAPER: the stream did not arrive"),
    }

    // A receiver on a track that plays the signal itself, first with nothing arriving, then
    // while Scythe sends a constant 0.125: does REAPER keep the track's own audio, add the
    // stream to it, or replace it?
    for sending in [false, true] {
        let mut tx = sending.then(|| Stream::new(&state(true, "scythe-ref-c"), SR, true).unwrap());
        let out_c = dir.join(format!("rs_c{}_reaper.wav", sending as u8));
        let rpp = project(&dir, "rs_c", &vst_lines(&state(false, "scythe-ref-c")), &wav, false, &out_c, speed);
        let mut child = run_reaper(&rpp);
        let start = Instant::now();
        let mut k = 0;
        while child.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(120) {
            if let Some(tx) = &mut tx {
                let (mut l, mut r) = (vec![0.125f32; BLOCK], vec![0.125f32; BLOCK]);
                tx.process(&mut l, &mut r, &context());
            }
            k += 1;
            let due = start + Duration::from_secs_f64((k * BLOCK) as f64 / SR as f64);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
        }
        let got = read_wav(&out_c);
        let (mut same, mut added, mut replaced, mut other) = (0, 0, 0, 0);
        for c in 0..2 {
            for (i, g) in got[c].iter().enumerate() {
                let s = sent[c].get(i).copied().unwrap_or(0.0);
                if *g == s {
                    same += 1;
                } else if (g - s - 0.125).abs() < 1e-6 {
                    added += 1;
                } else if (g - 0.125).abs() < 1e-6 {
                    replaced += 1;
                } else {
                    other += 1;
                }
            }
        }
        println!(
            "receiver holding the signal{}: {same} samples unchanged, {added} with the stream added, {replaced} replaced by it, \
             {other} other",
            if sending { ", Scythe sending" } else { ", nothing sent" }
        );
    }
}
