//! ReaCast: streams the track's audio as MP3 to a SHOUTcast server while passing it through
//! unchanged. The state REAPER 7.73 stores (1564 bytes): `f64 gain` (the stream's amplitude,
//! 0 to 1), then 256-byte strings `host:port, password, server description, genre`, `u32
//! public` (whether the server lists the stream in its directory, sent as `icy-pub`), 256-byte
//! strings `URL, current title`, then `u32 sample rate, u32 channels, u32 bitrate (kbps), u32
//! broadcast`. Bytes REAPER leaves uninitialised past the end of each string are kept as they
//! are.
//!
//! On the wire (SHOUTcast 1): the source connects to the port after the one given, sends the
//! password and, once the server answers `OK2`, its `icy-` headers and then the MP3 stream
//! (constant bitrate, joint stereo, no Xing/Info frame). The title goes to the given port as
//! `GET /admin.cgi?pass=…&mode=updinfo&song=…`, when the stream starts and whenever it changes.
//!
//! The encoder is `lame` (as for MP3 renders), fed and read on threads of their own; the audio
//! thread only hands samples over a lock-free ring. Offline renders broadcast too, as REAPER
//! 7.73's do: the render connects, streams at render speed (waiting for the encoder rather
//! than losing audio) and ends once the whole render has reached the server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::param;
use crate::clap_host::ParamInfo;
use crate::fx::{Effect, ProcessContext};

pub const STATE_LEN: usize = 1564;
const TEXT: usize = 256;
/// Where the strings start: host, password, description, genre, URL, title.
const TEXTS: [usize; 6] = [8, 264, 520, 776, 1036, 1292];
const PUBLIC: usize = 1032;
pub const RATES: [u32; 9] = [8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000];
pub const BITRATES: [u32; 17] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
const RING_SECONDS: usize = 4;

/// Parameter ids besides REAPER's gain.
pub const BROADCAST: u32 = 10;

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub gain: f64,
    pub host: String,
    pub password: String,
    pub description: String,
    pub genre: String,
    pub public: bool,
    pub url: String,
    pub title: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub bitrate: u32,
    pub broadcast: bool,
}

fn word(chunk: &[u8], at: usize) -> Option<u32> {
    chunk.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
}

fn text_at(chunk: &[u8], i: usize) -> String {
    let b = &chunk[TEXTS[i]..TEXTS[i] + TEXT];
    String::from_utf8_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]).into_owned()
}

impl Settings {
    pub fn parse(chunk: &[u8]) -> Option<Self> {
        if chunk.len() < STATE_LEN {
            return None;
        }
        Some(Self {
            gain: f64::from_le_bytes(chunk[0..8].try_into().unwrap()),
            host: text_at(chunk, 0),
            password: text_at(chunk, 1),
            description: text_at(chunk, 2),
            genre: text_at(chunk, 3),
            public: word(chunk, PUBLIC)? != 0,
            url: text_at(chunk, 4),
            title: text_at(chunk, 5),
            sample_rate: word(chunk, 1548)?,
            channels: word(chunk, 1552)?,
            bitrate: word(chunk, 1556)?,
            broadcast: word(chunk, 1560)? != 0,
        })
    }

    /// Writes the settings over `chunk`, keeping what lies past each string's end.
    pub fn write(&self, chunk: &mut Vec<u8>) {
        if chunk.len() < STATE_LEN {
            chunk.resize(STATE_LEN, 0);
        }
        chunk[0..8].copy_from_slice(&self.gain.to_le_bytes());
        let texts = [&self.host, &self.password, &self.description, &self.genre, &self.url, &self.title];
        for (i, t) in texts.into_iter().enumerate() {
            let field = &mut chunk[TEXTS[i]..TEXTS[i] + TEXT];
            let old = field.iter().position(|&c| c == 0).unwrap_or(TEXT - 1);
            let n = t.len().min(TEXT - 1);
            field[..n].copy_from_slice(&t.as_bytes()[..n]);
            field[n..(old + 1).max(n + 1).min(TEXT)].fill(0);
        }
        for (at, v) in [
            (PUBLIC, self.public as u32),
            (1548, self.sample_rate),
            (1552, self.channels),
            (1556, self.bitrate),
            (1560, self.broadcast as u32),
        ] {
            chunk[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
    }

    /// The encoder's settings as `lame` takes them, snapped to what REAPER offers.
    fn encoder(&self) -> (u32, u32, u32) {
        let nearest = |v: u32, of: &[u32]| *of.iter().min_by_key(|&&o| o.abs_diff(v)).unwrap();
        (nearest(self.sample_rate, &RATES), self.channels.clamp(1, 2), nearest(self.bitrate, &BITRATES))
    }

    /// The server's address and its source port (the next one).
    fn addresses(&self) -> std::io::Result<(SocketAddr, SocketAddr)> {
        let host = self.host.trim();
        let (name, port) = match host.rsplit_once(':') {
            Some((h, p)) => (h, p.parse::<u16>().map_err(|_| std::io::Error::other("bad port"))?),
            None => (host, 8000),
        };
        let base =
            (name, port).to_socket_addrs()?.next().ok_or_else(|| std::io::Error::other("no address for the server"))?;
        let mut source = base;
        source.set_port(port.wrapping_add(1));
        Ok((base, source))
    }
}

/// The source login REAPER sends: the password, then (after `OK2`) these headers.
pub fn login_headers(s: &Settings) -> String {
    let (_, _, bitrate) = s.encoder();
    format!(
        "icy-name:{}\r\nicy-genre:{}\r\nicy-pub:{}\r\nicy-br:{bitrate}\r\nicy-url:{}\r\nicy-genre:{}\r\nicy-reset:1\r\n\r\n",
        s.description, s.genre, s.public as u8, s.url, s.genre
    )
}

fn escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The title update REAPER sends to the server's own port.
pub fn title_request(s: &Settings, host: &str) -> String {
    format!(
        "GET /admin.cgi?pass={}&mode=updinfo&song={} HTTP/1.0\r\nHost:{host}\r\nUser-Agent:Scythe ReaCast\r\nAccept:*/*\r\n\r\n",
        escape(&s.password),
        escape(&s.title)
    )
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    NotConnected,
    Connecting,
    Connected,
    Error(String),
}

struct Shared {
    stop: AtomicBool,
    /// The render ended: stream what is left in the ring, then close.
    finish: AtomicBool,
    status: Mutex<Status>,
    sent: AtomicU64,
    title: Mutex<Option<Settings>>,
}

impl Shared {
    fn set(&self, s: Status) {
        if let Ok(mut st) = self.status.lock() {
            *st = s;
        }
    }
}

struct Link {
    ring: rtrb::Producer<f32>,
    shared: Arc<Shared>,
    /// A render's stream thread, joined on drop so the render ends with the stream sent.
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Link {
    /// Whether the stream thread still takes samples (it ends when the connection fails).
    fn running(&self) -> bool {
        Arc::strong_count(&self.shared) > 1
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        match self.thread.take() {
            Some(t) => {
                self.shared.finish.store(true, Ordering::Release);
                let _ = t.join();
            }
            None => self.shared.stop.store(true, Ordering::Relaxed),
        }
    }
}

/// Linear interpolation of a stereo stream from one rate to another, block by block.
struct Linear {
    step: f64,
    t: f64,
    last: Option<[f32; 2]>,
}

impl Linear {
    fn push(&mut self, input: &[[f32; 2]], out: &mut Vec<[f32; 2]>) {
        let have = self.last.is_some() as usize;
        let n = input.len() + have;
        if n == 0 {
            return;
        }
        let at = |i: usize| if i < have { self.last.unwrap_or_default() } else { input[i - have] };
        while self.t + 1.0 < n as f64 {
            let i = self.t.floor() as usize;
            let f = (self.t - i as f64) as f32;
            let (a, b) = (at(i), at(i + 1));
            out.push([a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]);
            self.t += self.step;
        }
        self.last = Some(at(n - 1));
        self.t -= (n - 1) as f64;
    }
}

fn send_title(settings: &Settings, base: SocketAddr) {
    let host = settings.host.rsplit_once(':').map_or(settings.host.as_str(), |(h, _)| h).to_owned();
    let request = title_request(settings, &host);
    std::thread::spawn(move || {
        if let Ok(mut s) = TcpStream::connect_timeout(&base, Duration::from_secs(5)) {
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = s.write_all(request.as_bytes());
            let _ = s.read(&mut [0u8; 1024]);
        }
    });
}

fn stream(settings: Settings, engine_rate: u32, mut ring: rtrb::Consumer<f32>, shared: Arc<Shared>, render: bool) {
    shared.set(Status::Connecting);
    let fail = |e: String| shared.set(Status::Error(e));
    let (base, source) = match settings.addresses() {
        Ok(a) => a,
        Err(e) => return fail(e.to_string()),
    };
    let Ok(mut socket) = TcpStream::connect_timeout(&source, Duration::from_secs(5)) else {
        return fail("Error connecting to server".into());
    };
    let _ = socket.set_nodelay(true);
    let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
    if render {
        let _ = socket.set_write_timeout(Some(Duration::from_secs(5)));
    }
    if socket.write_all(format!("{}\r\n", settings.password).as_bytes()).is_err() {
        return fail("Error connecting to server".into());
    }
    let mut reply = String::new();
    let mut reader = BufReader::new(socket.try_clone().expect("socket"));
    while reader.read_line(&mut reply).is_ok_and(|n| n > 0) && !reply.ends_with("\r\n\r\n") && reply.len() < 4096 {}
    if !reply.starts_with("OK") {
        return fail(if reply.is_empty() { "No answer from server".into() } else { "Invalid password".into() });
    }
    if socket.write_all(login_headers(&settings).as_bytes()).is_err() {
        return fail("Error connecting to server".into());
    }
    send_title(&settings, base);
    let (rate, channels, bitrate) = settings.encoder();
    let lame = crate::process::command("lame")
        .args(["--quiet", "-r", "--bitwidth", "16", "--signed", "--little-endian", "-t", "--cbr"])
        .args(["-s", &format!("{}", rate as f64 / 1000.0), "--resample", &format!("{}", rate as f64 / 1000.0)])
        .args(["-m", if channels == 1 { "m" } else { "j" }, "-b", &bitrate.to_string(), "-", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn();
    let mut lame = match lame {
        Ok(l) => l,
        Err(e) => return fail(format!("lame: {e}")),
    };
    let (Some(mut pcm), Some(mut mp3)) = (lame.stdin.take(), lame.stdout.take()) else {
        return fail("lame did not start".into());
    };
    shared.set(Status::Connected);
    let writer = {
        let (shared, mut socket) = (shared.clone(), socket.try_clone().expect("socket"));
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = mp3.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if socket.write_all(&buf[..n]).is_err() {
                    shared.set(Status::Error("The server closed the connection".into()));
                    shared.stop.store(true, Ordering::Relaxed);
                    break;
                }
                shared.sent.fetch_add(n as u64, Ordering::Relaxed);
            }
        })
    };
    let mut resampler = Linear { step: engine_rate as f64 / rate as f64, t: 0.0, last: None };
    let (mut frames, mut out, mut bytes) = (Vec::new(), Vec::new(), Vec::new());
    while !shared.stop.load(Ordering::Relaxed) {
        if let Some(s) = shared.title.lock().ok().and_then(|mut t| t.take()) {
            send_title(&s, base);
        }
        let n = ring.slots() / 2;
        if n == 0 {
            if shared.finish.load(Ordering::Acquire) && ring.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        frames.clear();
        if let Ok(chunk) = ring.read_chunk(n * 2) {
            let (a, b) = chunk.as_slices();
            let all: Vec<f32> = a.iter().chain(b).copied().collect();
            frames.extend(all.as_chunks::<2>().0.iter().copied());
            chunk.commit_all();
        }
        out.clear();
        resampler.push(&frames, &mut out);
        bytes.clear();
        let sample = |v: f32| ((v.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes();
        for f in &out {
            if channels == 1 {
                bytes.extend(sample(0.5 * (f[0] + f[1])));
            } else {
                bytes.extend(sample(f[0]));
                bytes.extend(sample(f[1]));
            }
        }
        if pcm.write_all(&bytes).is_err() {
            break;
        }
    }
    drop(pcm);
    if shared.finish.load(Ordering::Acquire) && !shared.stop.load(Ordering::Relaxed) {
        let _ = lame.wait();
        let _ = writer.join();
        let _ = socket.shutdown(std::net::Shutdown::Both);
    } else {
        let _ = lame.kill();
        let _ = lame.wait();
        let _ = socket.shutdown(std::net::Shutdown::Both);
        let _ = writer.join();
    }
    if matches!(*shared.status.lock().unwrap_or_else(|e| e.into_inner()), Status::Connected) {
        shared.set(Status::NotConnected);
    }
}

pub struct Cast {
    chunk: Vec<u8>,
    settings: Settings,
    sample_rate: u32,
    network: bool,
    /// An offline render's: it waits for the encoder rather than dropping a block, and the
    /// stream ends with the render.
    render: bool,
    link: Option<Link>,
    dropped: u64,
}

impl Cast {
    pub fn new(chunk: &[u8], sample_rate: u32, network: bool) -> Option<Self> {
        Self::build(chunk, sample_rate, network, false)
    }

    /// An offline render's ReaCast, which streams the render as it runs, as REAPER's does.
    pub fn for_render(chunk: &[u8], sample_rate: u32) -> Option<Self> {
        Self::build(chunk, sample_rate, true, true)
    }

    fn build(chunk: &[u8], sample_rate: u32, network: bool, render: bool) -> Option<Self> {
        let mut c = Self {
            settings: Settings::parse(chunk)?,
            chunk: chunk.to_vec(),
            sample_rate,
            network,
            render,
            link: None,
            dropped: 0,
        };
        c.connect();
        Some(c)
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Takes new settings: a title change goes to the server, anything else about the stream
    /// starts it over. Not for the audio thread.
    pub fn set_settings(&mut self, settings: Settings) {
        if settings == self.settings {
            return;
        }
        let only_title = Settings { title: self.settings.title.clone(), gain: self.settings.gain, ..settings.clone() }
            == self.settings;
        self.settings = settings;
        match &self.link {
            Some(link) if only_title => {
                if let Ok(mut t) = link.shared.title.lock() {
                    *t = Some(self.settings.clone());
                }
            }
            _ if only_title => {}
            _ => self.connect(),
        }
    }

    pub fn status(&self) -> Status {
        self.link
            .as_ref()
            .map_or(Status::NotConnected, |l| l.shared.status.lock().map(|s| s.clone()).unwrap_or(Status::NotConnected))
    }

    /// Bytes of MP3 sent to the server since the stream started.
    pub fn bytes_sent(&self) -> u64 {
        self.link.as_ref().map_or(0, |l| l.shared.sent.load(Ordering::Relaxed))
    }

    /// Blocks the stream lost because the encoder fell behind.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    fn connect(&mut self) {
        self.link = None;
        if !self.network || !self.settings.broadcast {
            return;
        }
        let (ring, consumer) = rtrb::RingBuffer::new(self.sample_rate as usize * 2 * RING_SECONDS);
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            finish: AtomicBool::new(false),
            status: Mutex::new(Status::Connecting),
            sent: AtomicU64::new(0),
            title: Mutex::new(None),
        });
        let (s, rate, sh, render) = (self.settings.clone(), self.sample_rate, shared.clone(), self.render);
        if let Ok(t) =
            std::thread::Builder::new().name("reacast".into()).spawn(move || stream(s, rate, consumer, sh, render))
        {
            self.link = Some(Link { ring, shared, thread: render.then_some(t) });
        }
    }
}

impl Effect for Cast {
    fn params(&mut self) -> Vec<ParamInfo> {
        vec![param(0, "Gain", -150.0, 0.0, 0.0, false), param(BROADCAST, "Broadcast", 0.0, 1.0, 0.0, false)]
    }

    fn param(&mut self, id: u32) -> Option<(f64, String)> {
        match id {
            0 => {
                let db =
                    if self.settings.gain <= 0.0 { -150.0 } else { (20.0 * self.settings.gain.log10()).max(-150.0) };
                Some((db, format!("{db:+.2}")))
            }
            BROADCAST => {
                let on = self.settings.broadcast;
                Some((on as u8 as f64, if on { "on".into() } else { "off".into() }))
            }
            _ => None,
        }
    }

    fn set_param(&mut self, id: u32, value: f64) {
        let mut s = self.settings.clone();
        match id {
            0 => s.gain = if value <= -149.0 { 0.0 } else { 10f64.powf(value.min(0.0) / 20.0) as f32 as f64 },
            BROADCAST => s.broadcast = value >= 0.5,
            _ => return,
        }
        self.set_settings(s);
    }

    fn set_normalized(&mut self, index: usize, value: f64) -> bool {
        if index != 0 {
            return false;
        }
        self.settings.gain = value.clamp(0.0, 1.0) as f32 as f64;
        true
    }

    fn save_state(&mut self) -> Option<Vec<u8>> {
        let mut chunk = self.chunk.clone();
        self.settings.write(&mut chunk);
        Some(chunk)
    }

    fn update_state(&mut self, chunk: &[u8]) -> bool {
        let Some(settings) = Settings::parse(chunk) else { return false };
        self.chunk = chunk.to_vec();
        self.set_settings(settings);
        true
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32], _ctx: &ProcessContext) {
        let Some(link) = &mut self.link else { return };
        let gain = self.settings.gain as f32;
        while self.render && link.ring.slots() < left.len() * 2 && link.running() {
            std::thread::sleep(Duration::from_micros(200));
        }
        match link.ring.write_chunk_uninit(left.len() * 2) {
            Ok(chunk) => {
                chunk.fill_from_iter(left.iter().zip(right.iter()).flat_map(|(l, r)| [l * gain, r * gain]));
            }
            Err(_) => self.dropped += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stock::testing::context;
    use std::net::TcpListener;
    use std::time::Instant;

    /// REAPER 7.73's state after filling every text field (the fresh state holds stale memory
    /// after the strings, kept here as two marker bytes).
    fn reaper_state() -> Vec<u8> {
        let mut c = vec![0u8; STATE_LEN];
        c[0..8].copy_from_slice(&1f64.to_le_bytes());
        for (i, t) in ["127.0.0.1:18000", "PASSWORD2", "DESCRIPTION3", "GENRE4", "URL5", "TITLE7"].iter().enumerate() {
            c[TEXTS[i]..TEXTS[i] + t.len()].copy_from_slice(t.as_bytes());
        }
        c[8 + 100] = 0x26;
        c[TEXTS[5] + 200] = 0xff;
        for (at, v) in [(1548, 44100u32), (1552, 2), (1556, 128)] {
            c[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        c
    }

    #[test]
    fn reads_and_writes_reapers_state() {
        let chunk = reaper_state();
        let mut fx = Cast::new(&chunk, 48000, false).unwrap();
        let s = fx.settings().clone();
        assert_eq!(
            (s.host.as_str(), s.title.as_str(), s.sample_rate, s.channels, s.bitrate),
            ("127.0.0.1:18000", "TITLE7", 44100, 2, 128)
        );
        assert!(!s.broadcast);
        assert_eq!(fx.save_state().unwrap(), chunk);
        fx.set_param(BROADCAST, 1.0);
        fx.set_normalized(0, 0.1);
        let saved = fx.save_state().unwrap();
        assert_eq!(&saved[1560..1564], &1u32.to_le_bytes());
        // REAPER stores the f32 parameter value: 0.1 reads back as -20.00.
        assert_eq!(&saved[0..8], &(0.1f32 as f64).to_le_bytes());
        assert_eq!(fx.param(0).unwrap().1, "-20.00");
        assert_eq!(&saved[108..109], &[0x26]);
        assert!(fx.status() == Status::NotConnected, "an offline instance connected");
    }

    #[test]
    fn every_setting_round_trips_through_reapers_state() {
        let mut fx = Cast::new(&reaper_state(), 48000, false).unwrap();
        let s = Settings {
            host: "radio.example:8010".into(),
            password: "hunter2".into(),
            description: "Live set".into(),
            genre: "Rock".into(),
            public: true,
            url: "http://radio.example".into(),
            title: "Song".into(),
            sample_rate: 48000,
            channels: 1,
            bitrate: 192,
            broadcast: true,
            ..fx.settings().clone()
        };
        fx.set_settings(s.clone());
        let saved = fx.save_state().unwrap();
        assert_eq!(saved.len(), STATE_LEN);
        assert_eq!(&saved[8..27], b"radio.example:8010\0");
        assert_eq!(&saved[264..272], b"hunter2\0");
        assert_eq!(&saved[1292..1299], b"Song\0\0\0");
        assert_eq!(&saved[1032..1036], &1u32.to_le_bytes());
        assert_eq!(saved[1292 + 200], 0xff, "bytes past a string stay as REAPER left them");
        assert_eq!(&saved[1548..1564], &[0x80, 0xbb, 0, 0, 1, 0, 0, 0, 192, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(Cast::new(&saved, 48000, false).unwrap().settings(), &s);
    }

    /// States as REAPER 7.73 read them in a headless render to a fake server: one with the
    /// public flag, URL and title where REAPER keeps them, and one written as if the six strings
    /// were evenly spaced, whose `url` REAPER took for the public flag and whose title it read
    /// four bytes in (`song=e`).
    #[test]
    fn reads_the_fields_where_reaper_does() {
        let text = |s: &str| {
            let mut b = s.as_bytes().to_vec();
            b.resize(TEXT, 0);
            b
        };
        let tail = |words: [u32; 4]| words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        let mut placed = 1f64.to_le_bytes().to_vec();
        for t in ["127.0.0.1:18371", "secret", "Desc", "Genre"] {
            placed.extend(text(t));
        }
        placed.extend(1u32.to_le_bytes());
        placed.extend(text("http://a.example/radio"));
        placed.extend(text("Song Title"));
        placed.extend(tail([44100, 2, 128, 1]));
        let s = Settings::parse(&placed).unwrap();
        assert_eq!(
            login_headers(&s),
            "icy-name:Desc\r\nicy-genre:Genre\r\nicy-pub:1\r\nicy-br:128\r\nicy-url:http://a.example/radio\r\nicy-genre:Genre\r\nicy-reset:1\r\n\r\n"
        );
        assert!(
            title_request(&s, "127.0.0.1")
                .starts_with("GET /admin.cgi?pass=secret&mode=updinfo&song=Song%20Title HTTP/1.0\r\n")
        );
        let mut placed_out = placed.clone();
        s.write(&mut placed_out);
        assert_eq!(placed_out, placed);

        let mut even = 1f64.to_le_bytes().to_vec();
        for t in ["127.0.0.1:18350", "secret", "desc", "genre", "url", "title"] {
            even.extend(text(t));
        }
        even.extend(tail([0, 44100, 2, 128]));
        even.extend(1u32.to_le_bytes());
        let s = Settings::parse(&even).unwrap();
        assert!(s.public && s.url.is_empty() && s.title == "e", "{s:?}");
        assert!(login_headers(&s).contains("icy-pub:1\r\nicy-br:128\r\nicy-url:\r\n"));
    }

    #[test]
    fn requests_match_reapers() {
        let s = Settings::parse(&reaper_state()).unwrap();
        assert_eq!(
            login_headers(&s),
            "icy-name:DESCRIPTION3\r\nicy-genre:GENRE4\r\nicy-pub:0\r\nicy-br:128\r\nicy-url:URL5\r\nicy-genre:GENRE4\r\nicy-reset:1\r\n\r\n"
        );
        let s = Settings { title: "New Title".into(), ..s };
        assert!(
            title_request(&s, "127.0.0.1").starts_with(
                "GET /admin.cgi?pass=PASSWORD2&mode=updinfo&song=New%20Title HTTP/1.0\r\nHost:127.0.0.1\r\n"
            )
        );
    }

    /// A stream to a fake server on the loopback interface: the login, the title and an MP3
    /// stream that decodes to what was played.
    #[test]
    fn streams_mp3_to_a_local_server() {
        let base = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = base.local_addr().unwrap().port();
        let Ok(source) = TcpListener::bind(("127.0.0.1", port + 1)) else { return };
        let got = Arc::new(Mutex::new((Vec::<u8>::new(), String::new())));
        let g = got.clone();
        std::thread::spawn(move || {
            let (mut c, _) = source.accept().unwrap();
            c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut line = Vec::new();
            let mut b = [0u8; 1];
            while !line.ends_with(b"\r\n") && c.read(&mut b).is_ok_and(|n| n == 1) {
                line.push(b[0]);
            }
            g.lock().unwrap().0.extend(&line);
            c.write_all(b"OK2\r\nicy-caps:11\r\n\r\n").unwrap();
            let mut buf = [0u8; 8192];
            while let Ok(n) = c.read(&mut buf) {
                if n == 0 {
                    break;
                }
                g.lock().unwrap().0.extend(&buf[..n]);
            }
        });
        let g = got.clone();
        std::thread::spawn(move || {
            let (mut c, _) = base.accept().unwrap();
            let mut buf = [0u8; 1024];
            let n = c.read(&mut buf).unwrap();
            g.lock().unwrap().1 = String::from_utf8_lossy(&buf[..n]).into_owned();
            c.write_all(b"HTTP/1.0 200 OK\r\n\r\n").unwrap();
        });
        let mut s = Settings::parse(&reaper_state()).unwrap();
        s.host = format!("127.0.0.1:{port}");
        s.broadcast = true;
        let mut chunk = reaper_state();
        s.write(&mut chunk);
        let rate = 48000;
        let mut fx = Cast::new(&chunk, rate, true).unwrap();
        let tone = |i: usize| 0.5 * (i as f32 * 2.0 * std::f32::consts::PI * 441.0 / rate as f32).sin();
        let start = Instant::now();
        for k in 0..(3 * rate as usize / 480) {
            let mut l: Vec<f32> = (0..480).map(|i| tone(k * 480 + i)).collect();
            let mut r = l.clone();
            fx.process(&mut l, &mut r, &context());
            assert!((l[7] - tone(k * 480 + 7)).abs() < 1e-9, "the audio did not pass through");
            let due = start + Duration::from_secs_f64(((k + 1) * 480) as f64 / rate as f64);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
        }
        assert_eq!(fx.status(), Status::Connected);
        assert!(fx.bytes_sent() > 128_000 / 8, "{} bytes sent", fx.bytes_sent());
        drop(fx);
        std::thread::sleep(Duration::from_millis(500));
        let (stream, title) = got.lock().unwrap().clone();
        let login = b"PASSWORD2\r\nicy-name:DESCRIPTION3\r\nicy-genre:GENRE4\r\nicy-pub:0\r\nicy-br:128\r\nicy-url:URL5\r\nicy-genre:GENRE4\r\nicy-reset:1\r\n\r\n";
        assert!(stream.starts_with(login), "{:?}", String::from_utf8_lossy(&stream[..login.len().min(stream.len())]));
        assert!(title.starts_with("GET /admin.cgi?pass=PASSWORD2&mode=updinfo&song=TITLE7 HTTP/1.0\r\n"), "{title}");
        let mp3 = &stream[login.len()..];
        // MPEG-1 layer III, 128 kbps, 44.1 kHz, joint stereo: the frames REAPER sends.
        assert_eq!(&mp3[..3], &[0xff, 0xfb, 0x90]);
        assert_eq!(mp3[3] >> 6, 1);
        assert!(mp3.len() > 128_000 / 8 * 2, "only {} bytes in 3 s", mp3.len());
        let path = std::env::temp_dir().join(format!("scythe_reacast_{port}.mp3"));
        std::fs::write(&path, mp3).unwrap();
        let decoded = scythe_decode::decode(&path, false).unwrap();
        let _ = std::fs::remove_file(&path);
        let left = &decoded.channels[0];
        let peak = left[44100..88200].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!((peak - 0.5).abs() < 0.03, "peak {peak}");
    }
}
