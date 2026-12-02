//! The network stock effects in offline renders, against sockets and a fake server on the
//! loopback interface. REAPER 7.73 streams from ReaStream and ReaCast while it renders, at
//! render speed, and passes their input through. ReaNINJAM only connects when asked in its
//! window, so a render never does. Passes that only measure a mix stay off the network.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use scythe_core::{Item, Project, Take, TimeRange};
use scythe_engine::bounce::{BitDepth, Encoding, Finish, bounce_finished, render_blocks};
use scythe_engine::builtin::Builtin;
use scythe_engine::media::MediaPool;
use scythe_engine::stock::reacast;
use scythe_engine::stock::reastream::{self, Packet, Settings};

const SR: u32 = 48_000;

fn noise(frames: usize) -> Vec<f32> {
    let mut x = 0x2545_f491_4f6c_dd1du64;
    (0..frames)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ((x >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.8
        })
        .collect()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("scythe-network-render-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A project whose one track plays `seconds` of mono noise through `fx`, with its pool.
fn project(dir: &Path, seconds: f64, fx: scythe_core::FxSlot) -> (Project, MediaPool, Vec<f32>) {
    let signal = noise((seconds * SR as f64) as usize);
    let src = dir.join("noise.wav");
    let spec =
        hound::WavSpec { channels: 1, sample_rate: SR, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(&src, spec).unwrap();
    for s in &signal {
        w.write_sample(*s).unwrap();
    }
    w.finalize().unwrap();
    let mut p = Project::default();
    let t = p.add_track("t");
    let track = p.track_mut(t).unwrap();
    let mut item = Item::new(0.0, seconds, Take::from_file(src.clone()));
    item.fade_in = scythe_core::Fade::default();
    item.fade_out = scythe_core::Fade::default();
    track.items.push(item);
    track.fx.push(fx);
    let pool = MediaPool::default();
    pool.load(&src, SR).unwrap();
    (p, pool, signal)
}

/// What the track plays without effects (the item through the default pan law).
fn dry(dir: &Path, seconds: f64) -> Vec<(f32, f32)> {
    let (mut p, pool, _) = project(dir, seconds, Builtin::Eq.slot());
    p.tracks[0].fx.clear();
    render(dir, &p, &pool, seconds)
}

/// A render the user asked for, to a float WAV, read back.
fn render(dir: &Path, p: &Project, pool: &MediaPool, seconds: f64) -> Vec<(f32, f32)> {
    let path = dir.join("out.wav");
    let range = TimeRange::new(0.0, seconds);
    let finish = Finish { network: true, ..Finish::default() };
    bounce_finished(p, pool, range, SR, 2, Encoding::wav(BitDepth::Float32), &path, finish, |_| {}).unwrap();
    let s: Vec<f32> = hound::WavReader::open(&path).unwrap().samples::<f32>().map(Result::unwrap).collect();
    s.as_chunks::<2>().0.iter().map(|f| (f[0], f[1])).collect()
}

/// A mix analysis's pass over the project, which is not a render to a file.
fn analyse(p: &Project, pool: &MediaPool, seconds: f64) -> Vec<(f32, f32)> {
    let mut out = Vec::new();
    let sink = |l: &[f32], r: &[f32]| out.extend(l.iter().zip(r).map(|(&a, &b)| (a, b)));
    render_blocks(p, pool, TimeRange::new(0.0, seconds), SR, sink, |_| {}).unwrap();
    out
}

/// A UDP socket on an ephemeral loopback port, with room for a whole render's datagrams.
fn listener() -> (UdpSocket, u16) {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).unwrap();
    socket.set_recv_buffer_size(4 << 20).unwrap();
    socket.bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into()).unwrap();
    let socket: UdpSocket = socket.into();
    let port = socket.local_addr().unwrap().port();
    (socket, port)
}

fn stream_state(send: bool, identifier: &str, host: &str) -> Vec<u8> {
    let mut c = Vec::new();
    Settings { send, channels: 2, enabled: true, identifier: identifier.into(), host: host.into() }.write(&mut c);
    c
}

/// A render sends every block it renders, at render speed, and passes the audio through.
#[test]
fn a_rendered_reastream_sender_sends_the_whole_render() {
    let dir = scratch("send");
    let (socket, port) = listener();
    let seconds = 2.0;
    let fx = Builtin::NetworkStream.slot_with(&stream_state(true, "render", &format!("127.0.0.1:{port}")));
    let (p, pool, _) = project(&dir, seconds, fx);
    let out = render(&dir, &p, &pool, seconds);
    assert_eq!(out, dry(&dir, seconds), "the sender changed its input");

    socket.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 2048];
    while let Ok(n) = socket.recv(&mut buf) {
        let Some(Packet::Audio { identifier: b"render", channels: 2, rate: SR, samples }) =
            reastream::parse_packet(&buf[..n])
        else {
            panic!("not one of the render's datagrams")
        };
        let f: Vec<f32> = samples.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        let (l, r) = f.split_at(f.len() / 2);
        got.extend(l.iter().zip(r).map(|(&a, &b)| (a, b)));
        if got.len() >= out.len() {
            socket.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        }
    }
    assert_eq!(got.len(), out.len(), "frames sent");
    assert!(got == out, "the stream is not what the render played");
    std::fs::remove_dir_all(&dir).ok();
}

/// A mix analysis renders the project without streaming: nothing leaves the sender.
#[test]
fn an_analysis_pass_sends_nothing() {
    let dir = scratch("analyse");
    let (socket, port) = listener();
    let seconds = 1.0;
    let fx = Builtin::NetworkStream.slot_with(&stream_state(true, "analysis", &format!("127.0.0.1:{port}")));
    let (p, pool, _) = project(&dir, seconds, fx);
    assert_eq!(analyse(&p, &pool, seconds).len(), SR as usize);
    socket.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    assert!(socket.recv(&mut [0u8; 2048]).is_err(), "an analysis sent a datagram");
    std::fs::remove_dir_all(&dir).ok();
}

/// What a fake SHOUTcast server on `port` and the next one received: the source connection's
/// bytes after the password.
fn shoutcast_server() -> (u16, Arc<Mutex<Vec<u8>>>) {
    let (base, source) = loop {
        let base = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = base.local_addr().unwrap().port();
        if let Ok(source) = TcpListener::bind(("127.0.0.1", port + 1)) {
            break (base, source);
        }
    };
    let port = base.local_addr().unwrap().port();
    let got = Arc::new(Mutex::new(Vec::new()));
    let g = got.clone();
    std::thread::spawn(move || {
        let (mut c, _) = source.accept().unwrap();
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        while !line.ends_with(b"\r\n") && c.read(&mut b).is_ok_and(|n| n == 1) {
            line.push(b[0]);
        }
        c.write_all(b"OK2\r\nicy-caps:11\r\n\r\n").unwrap();
        let mut buf = [0u8; 8192];
        while let Ok(n) = c.read(&mut buf) {
            if n == 0 {
                break;
            }
            g.lock().unwrap().extend(&buf[..n]);
        }
    });
    std::thread::spawn(move || {
        while let Ok((mut c, _)) = base.accept() {
            let _ = c.read(&mut [0u8; 1024]);
            let _ = c.write_all(b"HTTP/1.0 200 OK\r\n\r\n");
        }
    });
    (port, got)
}

fn cast_state(port: u16) -> Vec<u8> {
    let mut chunk = Builtin::Shoutcast.default_state();
    let mut s = reacast::Settings::parse(&chunk).unwrap();
    s.host = format!("127.0.0.1:{port}");
    s.password = "secret".into();
    s.gain = 1.0;
    s.sample_rate = 44_100;
    s.channels = 2;
    s.bitrate = 128;
    s.broadcast = true;
    s.write(&mut chunk);
    chunk
}

/// A render connects, streams the whole render as MP3 at render speed, and has sent all of it
/// when the render returns; the audio passes through.
#[test]
fn a_rendered_reacast_streams_the_whole_render() {
    let dir = scratch("cast");
    let (port, got) = shoutcast_server();
    let seconds = 3.0;
    let (p, pool, _) = project(&dir, seconds, Builtin::Shoutcast.slot_with(&cast_state(port)));
    let out = render(&dir, &p, &pool, seconds);
    assert_eq!(out, dry(&dir, seconds), "the stream changed its input");
    std::thread::sleep(Duration::from_millis(300));
    let stream = got.lock().unwrap().clone();
    let at = stream.windows(4).position(|w| w == b"\r\n\r\n").expect("no login headers") + 4;
    let mp3 = &stream[at..];
    assert_eq!(&mp3[..2], &[0xff, 0xfb]);
    let path = dir.join("stream.mp3");
    std::fs::write(&path, mp3).unwrap();
    let decoded = scythe_decode::decode(&path, false).unwrap();
    let secs = decoded.channels[0].len() as f64 / decoded.sample_rate as f64;
    assert!((seconds..seconds + 0.2).contains(&secs), "{secs} s of {seconds} s streamed");
    let rms = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
    let level = rms(&decoded.channels[0][44_100..88_200]);
    let want = rms(&out[48_000..96_000].iter().map(|f| f.0).collect::<Vec<_>>());
    // MP3 at 128 kbps keeps little of the noise above 16 kHz.
    assert!((0.5..1.1).contains(&(level / want)), "stream level {level}, render {want}");
    std::fs::remove_dir_all(&dir).ok();
}

/// Without a server the render neither hangs nor changes the audio.
#[test]
fn a_rendered_reacast_without_a_server_passes_audio() {
    let dir = scratch("cast-nobody");
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let seconds = 6.0;
    let (p, pool, _) = project(&dir, seconds, Builtin::Shoutcast.slot_with(&cast_state(port)));
    assert_eq!(render(&dir, &p, &pool, seconds), dry(&dir, seconds));
    std::fs::remove_dir_all(&dir).ok();
}

/// ReaNINJAM connects only when asked, which a render never does: it passes the audio.
#[test]
fn a_rendered_reaninjam_passes_audio() {
    let dir = scratch("ninjam");
    let seconds = 1.0;
    let (p, pool, _) = project(&dir, seconds, Builtin::Ninjam.slot());
    assert_eq!(render(&dir, &p, &pool, seconds), dry(&dir, seconds));
    std::fs::remove_dir_all(&dir).ok();
}
