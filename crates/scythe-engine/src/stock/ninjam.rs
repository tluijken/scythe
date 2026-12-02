//! The NINJAM protocol, which ReaNINJAM speaks to jam servers: TCP messages of `u8 type, u32
//! length` and a payload. The server challenges the client, which answers with
//! `SHA-1(SHA-1("user:password") ‖ challenge)`; the server then announces the tempo and
//! interval length, and who plays on which channel. Each client records an interval (a number
//! of beats) of its local channel, uploads it as Ogg Vorbis when it ends, and plays what the
//! others uploaded one interval later.
//!
//! [`run`] is a client's session, on a thread of its own; [`server`] is a minimal server for
//! tests on the local machine. Vorbis goes through `oggenc` (as renders do) and Symphonia.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 2049;
pub const PROTOCOL: u32 = 0x0002_0000;
pub const OGGV: [u8; 4] = *b"OGGv";
/// Bytes of encoded interval per upload message.
const WRITE_CHUNK: usize = 8192;
/// Messages larger than this are taken as a broken stream.
const MAX_MESSAGE: usize = 1 << 22;

pub mod kind {
    pub const AUTH_CHALLENGE: u8 = 0x00;
    pub const AUTH_REPLY: u8 = 0x01;
    pub const CONFIG_CHANGE: u8 = 0x02;
    pub const USERINFO_CHANGE: u8 = 0x03;
    pub const DOWNLOAD_BEGIN: u8 = 0x04;
    pub const DOWNLOAD_WRITE: u8 = 0x05;
    pub const AUTH_USER: u8 = 0x80;
    pub const SET_USERMASK: u8 = 0x81;
    pub const SET_CHANNEL_INFO: u8 = 0x82;
    pub const UPLOAD_BEGIN: u8 = 0x83;
    pub const UPLOAD_WRITE: u8 = 0x84;
    pub const CHAT: u8 = 0xc0;
    pub const KEEPALIVE: u8 = 0xfd;
}

pub fn write_message(w: &mut impl Write, kind: u8, data: &[u8]) -> io::Result<()> {
    let mut m = Vec::with_capacity(5 + data.len());
    m.push(kind);
    m.extend((data.len() as u32).to_le_bytes());
    m.extend_from_slice(data);
    w.write_all(&m)
}

/// Collects bytes from a socket and cuts them into messages.
#[derive(Default)]
pub struct Framer {
    buf: Vec<u8>,
}

impl Framer {
    /// Reads what the socket has; false once it closed. A read timeout counts as nothing read.
    pub fn fill(&mut self, s: &mut impl Read) -> io::Result<bool> {
        let mut tmp = [0u8; 16384];
        match s.read(&mut tmp) {
            Ok(0) => Ok(false),
            Ok(n) => {
                self.buf.extend_from_slice(&tmp[..n]);
                Ok(true)
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Ok(true),
            Err(e) => Err(e),
        }
    }

    pub fn message(&mut self) -> io::Result<Option<(u8, Vec<u8>)>> {
        if self.buf.len() < 5 {
            return Ok(None);
        }
        let len = u32::from_le_bytes(self.buf[1..5].try_into().unwrap()) as usize;
        if len > MAX_MESSAGE {
            return Err(io::Error::other("oversized NINJAM message"));
        }
        if self.buf.len() < 5 + len {
            return Ok(None);
        }
        let kind = self.buf[0];
        let data = self.buf[5..5 + len].to_vec();
        self.buf.drain(..5 + len);
        Ok(Some((kind, data)))
    }
}

/// Reads the fields of a payload in order.
pub struct Fields<'a> {
    d: &'a [u8],
    at: usize,
}

impl<'a> Fields<'a> {
    pub fn new(d: &'a [u8]) -> Self {
        Self { d, at: 0 }
    }

    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let b = self.d.get(self.at..self.at + n)?;
        self.at += n;
        Some(b)
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    pub fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_le_bytes(b.try_into().unwrap()))
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.bytes(4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    }

    pub fn guid(&mut self) -> Option<[u8; 16]> {
        self.bytes(16).map(|b| b.try_into().unwrap())
    }

    /// A NUL-terminated string (the rest of the payload when the NUL is missing).
    pub fn text(&mut self) -> Option<String> {
        let rest = self.d.get(self.at..)?;
        if rest.is_empty() {
            return None;
        }
        let end = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
        self.at += (end + 1).min(rest.len());
        Some(String::from_utf8_lossy(&rest[..end]).into_owned())
    }

    pub fn rest(&mut self) -> &'a [u8] {
        let r = &self.d[self.at.min(self.d.len())..];
        self.at = self.d.len();
        r
    }

    pub fn done(&self) -> bool {
        self.at >= self.d.len()
    }
}

fn text(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

/// The password proof a client sends for `challenge`.
pub fn pass_hash(user: &str, password: &str, challenge: &[u8; 8]) -> [u8; 20] {
    use sha1::{Digest, Sha1};
    let inner = Sha1::digest(format!("{user}:{password}").as_bytes());
    let mut h = Sha1::new();
    h.update(inner);
    h.update(challenge);
    h.finalize().into()
}

/// Sixteen bytes no other interval has; not cryptographic.
pub fn new_guid() -> [u8; 16] {
    use std::hash::{BuildHasher, Hasher};
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut out = [0u8; 16];
    for half in out.as_chunks_mut::<8>().0 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(COUNT.fetch_add(1, Ordering::Relaxed));
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        *half = h.finish().to_le_bytes();
    }
    out
}

/// Encodes interleaved samples as Ogg Vorbis with `oggenc` (quality 0-10).
pub fn encode(samples: &[f32], channels: usize, rate: u32, quality: f32) -> io::Result<Vec<u8>> {
    use std::process::Stdio;
    let mut child = crate::process::command("oggenc")
        .args(["--quiet", "-r", "-B", "16", "--raw-endianness", "0"])
        .args(["-C", &channels.to_string(), "-R", &rate.to_string(), "-q", &format!("{quality:.1}")])
        .args(["-o", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let pcm: Vec<u8> =
        samples.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()).collect();
    let mut stdin = child.stdin.take().ok_or_else(|| io::Error::other("no stdin"))?;
    let feeder = std::thread::spawn(move || stdin.write_all(&pcm));
    let mut out = Vec::new();
    child.stdout.take().ok_or_else(|| io::Error::other("no stdout"))?.read_to_end(&mut out)?;
    let _ = feeder.join();
    if !child.wait()?.success() {
        return Err(io::Error::other("oggenc failed"));
    }
    Ok(out)
}

/// Decodes an Ogg Vorbis interval to planar samples with its rate.
pub fn decode(data: &[u8]) -> Option<(u32, Vec<Vec<f32>>)> {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    let mss = MediaSourceStream::new(Box::new(io::Cursor::new(data.to_vec())), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("ogg");
    let mut format =
        symphonia::default::get_probe().probe(&hint, mss, FormatOptions::default(), MetadataOptions::default()).ok()?;
    let track = format.default_track(TrackType::Audio)?;
    let id = track.id;
    let params = track.codec_params.as_ref()?.audio()?.clone();
    let mut decoder =
        symphonia::default::get_codecs().make_audio_decoder(&params, &AudioDecoderOptions::default()).ok()?;
    let mut rate = params.sample_rate.unwrap_or(48000);
    let mut out: Vec<Vec<f32>> = Vec::new();
    let mut planes: Vec<Vec<f32>> = Vec::new();
    while let Ok(Some(packet)) = format.next_packet() {
        if packet.track_id != id {
            continue;
        }
        let Ok(buf) = decoder.decode(&packet) else { continue };
        rate = buf.spec().rate();
        let frames = buf.frames();
        buf.copy_to_vecs_planar::<f32>(&mut planes);
        if out.len() < planes.len() {
            out.resize_with(planes.len(), Vec::new);
        }
        for (o, p) in out.iter_mut().zip(&planes) {
            o.extend_from_slice(&p[..frames.min(p.len())]);
        }
    }
    (!out.is_empty()).then_some((rate, out))
}

/// Planar samples at `from` Hz as interleaved stereo at `to` Hz (linear interpolation; a mono
/// channel plays on both sides).
pub fn to_stereo(planes: &[Vec<f32>], from: u32, to: u32) -> Vec<f32> {
    let Some(l) = planes.first() else { return Vec::new() };
    let r = planes.get(1).unwrap_or(l);
    let frames = (l.len() as u64 * to as u64 / from.max(1) as u64) as usize;
    let step = from as f64 / to.max(1) as f64;
    let at = |ch: &Vec<f32>, x: f64| {
        let i = x.floor() as usize;
        let f = (x - i as f64) as f32;
        let a = ch.get(i).copied().unwrap_or(0.0);
        let b = ch.get(i + 1).copied().unwrap_or(a);
        a + (b - a) * f
    };
    let mut out = Vec::with_capacity(frames * 2);
    for k in 0..frames {
        let x = k as f64 * step;
        out.push(at(l, x));
        out.push(at(r, x));
    }
    out
}

/// What a client logs in with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Login {
    /// `host` or `host:port`.
    pub host: String,
    pub user: String,
    pub password: String,
    /// Log in as `anonymous:<user>` (servers that allow it ignore the password).
    pub anonymous: bool,
    /// Accept the server's license agreement when it shows one.
    pub agree: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Connecting,
    /// Logged in as this name (the server's spelling, with the address it adds).
    Connected(String),
    /// The server's license agreement, which [`Login::agree`] has to accept.
    License(String),
    Failed(String),
    Closed,
}

/// A remote user's channel as the server announced it.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteChannel {
    pub user: String,
    pub index: u8,
    pub name: String,
    pub active: bool,
}

/// What a session shares with the effect and its editor.
pub struct Shared {
    pub bpm: AtomicU32,
    pub bpi: AtomicU32,
    pub stop: AtomicBool,
    /// Whether the login went through, for the audio thread (which never takes `status`).
    pub connected: AtomicBool,
    pub status: Mutex<Status>,
    pub channels: Mutex<Vec<RemoteChannel>>,
    pub chat: Mutex<Vec<String>>,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            bpm: AtomicU32::new(0),
            bpi: AtomicU32::new(0),
            stop: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            status: Mutex::new(Status::Connecting),
            channels: Mutex::new(Vec::new()),
            chat: Mutex::new(Vec::new()),
        }
    }
}

impl Shared {
    pub fn status(&self) -> Status {
        self.status.lock().map(|s| s.clone()).unwrap_or(Status::Closed)
    }

    fn set_status(&self, s: Status) {
        self.connected.store(matches!(s, Status::Connected(_)), Ordering::Relaxed);
        if let Ok(mut st) = self.status.lock() {
            *st = s;
        }
    }
}

/// One remote interval of one channel. The session fills `data` (interleaved stereo at the
/// engine's rate) once all of it arrived; empty for an interval the channel left silent.
pub struct Interval {
    pub key: u64,
    pub data: OnceLock<Vec<f32>>,
}

pub fn channel_key(user: &str, index: u8) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    user.hash(&mut h);
    index.hash(&mut h);
    h.finish()
}

/// Words of the ring from the effect to its session: `LOCAL, frames` and that many stereo
/// frames as f32 bits, or `BOUNDARY` where a new interval starts.
pub const LOCAL: u32 = 0x4c4f_4341;
pub const BOUNDARY: u32 = 0x424f_554e;

/// The audio thread's ends of a session.
pub struct SessionEnds {
    pub local: rtrb::Consumer<u32>,
    pub remote: rtrb::Producer<Arc<Interval>>,
}

fn resolve(host: &str) -> io::Result<SocketAddr> {
    let found = if host.contains(':') { host.to_socket_addrs()? } else { (host, DEFAULT_PORT).to_socket_addrs()? };
    found.into_iter().next().ok_or_else(|| io::Error::other("no address for the server"))
}

/// A client's session: logs in, sends the local channel's intervals, and hands the remote
/// ones to the effect until `shared.stop` is set or the server closes.
pub fn run(login: Login, channel_name: String, rate: u32, shared: Arc<Shared>, mut ends: SessionEnds) {
    let mut session = match Session::open(&login, &shared) {
        Ok(s) => s,
        Err(e) => {
            shared.set_status(Status::Failed(e.to_string()));
            return;
        }
    };
    let end = session.serve(&login, &channel_name, rate, &shared, &mut ends);
    shared.set_status(match end {
        Ok(()) if !shared.stop.load(Ordering::Relaxed) => Status::Failed("the server closed the connection".into()),
        Ok(()) => Status::Closed,
        Err(Ended::Status(s)) => s,
        Err(Ended::Io(e)) => Status::Failed(e.to_string()),
    });
}

enum Ended {
    Status(Status),
    Io(io::Error),
}

impl From<io::Error> for Ended {
    fn from(e: io::Error) -> Self {
        Ended::Io(e)
    }
}

struct Download {
    interval: Arc<Interval>,
    data: Vec<u8>,
}

struct Session {
    stream: TcpStream,
    framer: Framer,
    downloads: HashMap<[u8; 16], Download>,
    /// Intervals the effect may still hold: freed here, never on the audio thread.
    held: Vec<Arc<Interval>>,
    subscribed: Vec<String>,
    recording: Vec<f32>,
    upload: Option<[u8; 16]>,
    keepalive: Duration,
    last_sent: Instant,
    last_heard: Instant,
}

impl Session {
    fn open(login: &Login, shared: &Shared) -> io::Result<Self> {
        shared.set_status(Status::Connecting);
        let addr = resolve(&login.host)?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_millis(5)))?;
        Ok(Self {
            stream,
            framer: Framer::default(),
            downloads: HashMap::new(),
            held: Vec::new(),
            subscribed: Vec::new(),
            recording: Vec::new(),
            upload: None,
            keepalive: Duration::from_secs(3),
            last_sent: Instant::now(),
            last_heard: Instant::now(),
        })
    }

    fn send(&mut self, kind: u8, data: &[u8]) -> io::Result<()> {
        self.last_sent = Instant::now();
        write_message(&mut self.stream, kind, data)
    }

    fn serve(
        &mut self,
        login: &Login,
        channel_name: &str,
        rate: u32,
        shared: &Shared,
        ends: &mut SessionEnds,
    ) -> Result<(), Ended> {
        let mut logged_in = false;
        while !shared.stop.load(Ordering::Relaxed) {
            if !self.framer.fill(&mut self.stream)? {
                return Ok(());
            }
            while let Some((kind, data)) = self.framer.message()? {
                self.last_heard = Instant::now();
                self.handle(kind, &data, login, channel_name, rate, shared, ends, &mut logged_in)?;
            }
            if logged_in {
                self.take_local(rate, ends)?;
            } else {
                while ends.local.pop().is_ok() {}
            }
            if self.last_sent.elapsed() >= self.keepalive {
                self.send(kind::KEEPALIVE, &[])?;
            }
            if self.last_heard.elapsed() > self.keepalive * 4 + Duration::from_secs(10) {
                return Err(Ended::Status(Status::Failed("the server stopped answering".into())));
            }
            self.held.retain(|i| Arc::strong_count(i) > 1);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn handle(
        &mut self,
        kind: u8,
        data: &[u8],
        login: &Login,
        channel_name: &str,
        rate: u32,
        shared: &Shared,
        ends: &mut SessionEnds,
        logged_in: &mut bool,
    ) -> Result<(), Ended> {
        let mut f = Fields::new(data);
        match kind {
            kind::AUTH_CHALLENGE => {
                let challenge: [u8; 8] =
                    f.bytes(8).ok_or_else(|| io::Error::other("short challenge"))?.try_into().unwrap();
                let caps = f.u32().unwrap_or(0);
                let _version = f.u32();
                let license = if caps & 1 != 0 { f.text() } else { None };
                if let Some(text) = license.filter(|_| !login.agree) {
                    return Err(Ended::Status(Status::License(text)));
                }
                let keepalive = (caps >> 8) & 0xff;
                if keepalive > 0 {
                    self.keepalive = Duration::from_secs(keepalive as u64);
                }
                let user = if login.anonymous { format!("anonymous:{}", login.user) } else { login.user.clone() };
                let mut m = pass_hash(&user, &login.password, &challenge).to_vec();
                text(&mut m, &user);
                m.extend((caps & 1).to_le_bytes());
                m.extend(PROTOCOL.to_le_bytes());
                self.send(kind::AUTH_USER, &m)?;
            }
            kind::AUTH_REPLY => {
                let flag = f.u8().unwrap_or(0);
                let message = f.text().unwrap_or_default();
                if flag & 1 == 0 {
                    return Err(Ended::Status(Status::Failed(if message.is_empty() {
                        "the server refused the login".into()
                    } else {
                        message
                    })));
                }
                let mut m = 4u16.to_le_bytes().to_vec();
                text(&mut m, channel_name);
                m.extend([0, 0, 0, 0]);
                self.send(kind::SET_CHANNEL_INFO, &m)?;
                *logged_in = true;
                shared.set_status(Status::Connected(message));
            }
            kind::CONFIG_CHANGE => {
                let (bpm, bpi) = (f.u16().unwrap_or(0), f.u16().unwrap_or(0));
                shared.bpm.store(bpm as u32, Ordering::Relaxed);
                shared.bpi.store(bpi as u32, Ordering::Relaxed);
            }
            kind::USERINFO_CHANGE => {
                let mut mask = Vec::new();
                while !f.done() {
                    let (Some(active), Some(index)) = (f.u8(), f.u8()) else { break };
                    let _volume = f.u16();
                    let _pan = f.u8();
                    let _flags = f.u8();
                    let (Some(user), name) = (f.text(), f.text().unwrap_or_default()) else { break };
                    if let Ok(mut channels) = shared.channels.lock() {
                        channels.retain(|c| !(c.user == user && c.index == index));
                        channels.push(RemoteChannel { user: user.clone(), index, name, active: active != 0 });
                    }
                    if active != 0 && !self.subscribed.contains(&user) {
                        text(&mut mask, &user);
                        mask.extend(u32::MAX.to_le_bytes());
                        self.subscribed.push(user);
                    }
                }
                if !mask.is_empty() {
                    self.send(kind::SET_USERMASK, &mask)?;
                }
            }
            kind::DOWNLOAD_BEGIN => {
                let (Some(guid), Some(_size), Some(fourcc), Some(index)) = (f.guid(), f.u32(), f.bytes(4), f.u8())
                else {
                    return Ok(());
                };
                let user = f.text().unwrap_or_default();
                let interval = Arc::new(Interval { key: channel_key(&user, index), data: OnceLock::new() });
                if guid == [0; 16] || fourcc != OGGV {
                    let _ = interval.data.set(Vec::new());
                } else {
                    self.downloads.insert(guid, Download { interval: interval.clone(), data: Vec::new() });
                }
                self.held.push(interval.clone());
                let _ = ends.remote.push(interval);
            }
            kind::DOWNLOAD_WRITE => {
                let (Some(guid), Some(flags)) = (f.guid(), f.u8()) else { return Ok(()) };
                let Some(d) = self.downloads.get_mut(&guid) else { return Ok(()) };
                d.data.extend_from_slice(f.rest());
                if flags & 1 != 0
                    && let Some(d) = self.downloads.remove(&guid)
                {
                    let samples = decode(&d.data).map(|(from, planes)| to_stereo(&planes, from, rate));
                    let _ = d.interval.data.set(samples.unwrap_or_default());
                }
            }
            kind::CHAT => {
                let parts: Vec<String> = std::iter::from_fn(|| f.text()).collect();
                if let Ok(mut chat) = shared.chat.lock() {
                    chat.push(parts.join(" "));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Takes the effect's recording; at an interval's end its audio goes to an encoder and
    /// the next interval's upload begins.
    fn take_local(&mut self, rate: u32, ends: &mut SessionEnds) -> io::Result<()> {
        while let Ok(tag) = ends.local.pop() {
            match tag {
                LOCAL => {
                    let frames = ends.local.pop().unwrap_or(0) as usize;
                    if let Ok(chunk) = ends.local.read_chunk(frames * 2) {
                        let (a, b) = chunk.as_slices();
                        self.recording.extend(a.iter().chain(b).map(|&w| f32::from_bits(w)));
                        chunk.commit_all();
                    }
                }
                BOUNDARY => {
                    // The interval's data has to be complete before the channel's next
                    // interval begins: REAPER drops a download once the next one starts.
                    if let Some(guid) = self.upload.take() {
                        let data = encode(&self.recording, 2, rate, 4.0).unwrap_or_default();
                        self.upload_data(guid, &data)?;
                    }
                    self.recording.clear();
                    let guid = new_guid();
                    let mut m = guid.to_vec();
                    m.extend(0u32.to_le_bytes());
                    m.extend(OGGV);
                    m.push(0);
                    self.send(kind::UPLOAD_BEGIN, &m)?;
                    self.upload = Some(guid);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn upload_data(&mut self, guid: [u8; 16], data: &[u8]) -> io::Result<()> {
        let mut chunks = data.chunks(WRITE_CHUNK).peekable();
        if chunks.peek().is_none() {
            let mut m = guid.to_vec();
            m.push(1);
            return self.send(kind::UPLOAD_WRITE, &m);
        }
        while let Some(c) = chunks.next() {
            let mut m = guid.to_vec();
            m.push(chunks.peek().is_none() as u8);
            m.extend_from_slice(c);
            self.send(kind::UPLOAD_WRITE, &m)?;
        }
        Ok(())
    }
}

/// A minimal NINJAM server for tests on the local machine: it logs anyone in (with the
/// password when one is set), relays uploads to the users who asked for them, keeps every
/// upload, and can play intervals as a user of its own.
pub mod server {
    use super::*;
    use std::net::TcpListener;

    #[derive(Debug, Clone)]
    pub struct Config {
        pub bpm: u16,
        pub bpi: u16,
        /// Every login needs this password, except anonymous ones.
        pub password: Option<String>,
        pub license: Option<String>,
    }

    impl Default for Config {
        fn default() -> Self {
            Self { bpm: 120, bpi: 8, password: None, license: None }
        }
    }

    /// An interval a client uploaded.
    #[derive(Debug, Clone, Default)]
    pub struct Upload {
        pub user: String,
        pub channel: u8,
        pub fourcc: [u8; 4],
        pub data: Vec<u8>,
        pub complete: bool,
    }

    /// What the server saw, for tests to look at.
    #[derive(Default)]
    pub struct Log {
        pub logins: Vec<String>,
        pub channels: Vec<(String, String)>,
        pub uploads: Vec<Upload>,
        pub masks: Vec<(String, String, u32)>,
    }

    pub const BOT: &str = "bot@server";

    /// A message for the clients `wants` picks (for one client when the kind is 0xff: its
    /// first view of who plays what).
    type Outgoing = (Option<usize>, Box<dyn Fn(&Client) -> bool>, u8, Vec<u8>);

    struct Client {
        stream: TcpStream,
        framer: Framer,
        challenge: [u8; 8],
        user: Option<String>,
        channels: Vec<(u8, String)>,
        masks: HashMap<String, u32>,
        uploads: HashMap<[u8; 16], usize>,
        alive: bool,
    }

    pub struct Server {
        pub addr: SocketAddr,
        pub log: Arc<Mutex<Log>>,
        stop: Arc<AtomicBool>,
        inject: mpsc::Sender<(u8, Vec<u8>)>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    impl Server {
        /// Listens on `127.0.0.1:port` (0 for any free port).
        pub fn start(config: Config, port: u16) -> io::Result<Server> {
            let listener = TcpListener::bind(("127.0.0.1", port))?;
            listener.set_nonblocking(true)?;
            let addr = listener.local_addr()?;
            let log = Arc::new(Mutex::new(Log::default()));
            let stop = Arc::new(AtomicBool::new(false));
            let (inject, injected) = mpsc::channel();
            let (l, s) = (log.clone(), stop.clone());
            let thread = std::thread::Builder::new()
                .name("ninjam test server".into())
                .spawn(move || serve(listener, config, l, s, injected))?;
            Ok(Server { addr, log, stop, inject, thread: Some(thread) })
        }

        /// Plays `data` (Ogg Vorbis) as the next interval of [`BOT`]'s channel `index`.
        pub fn inject(&self, index: u8, data: Vec<u8>) {
            let _ = self.inject.send((index, data));
        }

        pub fn uploads(&self) -> Vec<Upload> {
            self.log.lock().map(|l| l.uploads.clone()).unwrap_or_default()
        }
    }

    fn userinfo(entries: &[(bool, u8, &str, &str)]) -> Vec<u8> {
        let mut m = Vec::new();
        for &(active, index, user, name) in entries {
            m.extend([active as u8, index, 0, 0, 0, 0]);
            text(&mut m, user);
            text(&mut m, name);
        }
        m
    }

    fn serve(
        listener: TcpListener,
        config: Config,
        log: Arc<Mutex<Log>>,
        stop: Arc<AtomicBool>,
        injected: mpsc::Receiver<(u8, Vec<u8>)>,
    ) {
        let mut clients: Vec<Client> = Vec::new();
        let mut bot_channels: Vec<u8> = Vec::new();
        let mut last_keepalive = Instant::now();
        let mut count = 0u32;
        while !stop.load(Ordering::Relaxed) {
            while let Ok((stream, _)) = listener.accept() {
                let _ = stream.set_nonblocking(true);
                let _ = stream.set_nodelay(true);
                count += 1;
                let mut challenge = [0u8; 8];
                challenge.copy_from_slice(&new_guid()[..8]);
                let mut c = Client {
                    stream,
                    framer: Framer::default(),
                    challenge,
                    user: None,
                    channels: Vec::new(),
                    masks: HashMap::new(),
                    uploads: HashMap::new(),
                    alive: true,
                };
                let caps = (3u32 << 8) | config.license.is_some() as u32;
                let mut m = challenge.to_vec();
                m.extend(caps.to_le_bytes());
                m.extend(PROTOCOL.to_le_bytes());
                if let Some(l) = &config.license {
                    text(&mut m, l);
                }
                c.alive = write_message(&mut c.stream, kind::AUTH_CHALLENGE, &m).is_ok();
                clients.push(c);
            }
            let mut outgoing: Vec<Outgoing> = Vec::new();
            for (i, c) in clients.iter_mut().enumerate() {
                if !c.alive {
                    continue;
                }
                match c.framer.fill(&mut c.stream) {
                    Ok(true) => {}
                    _ => {
                        c.alive = false;
                        continue;
                    }
                }
                while let Ok(Some((k, data))) = c.framer.message() {
                    let mut f = Fields::new(&data);
                    match k {
                        kind::AUTH_USER => {
                            let hash = f.bytes(20).map(<[u8]>::to_vec).unwrap_or_default();
                            let user = f.text().unwrap_or_default();
                            let anonymous = user.starts_with("anonymous");
                            let ok = match &config.password {
                                Some(p) if !anonymous => hash == pass_hash(&user, p, &c.challenge),
                                _ => true,
                            };
                            let caps = f.u32().unwrap_or(0);
                            if !ok || (config.license.is_some() && caps & 1 == 0) {
                                let mut m = vec![0];
                                text(&mut m, "invalid login/password");
                                let _ = write_message(&mut c.stream, kind::AUTH_REPLY, &m);
                                c.alive = false;
                                break;
                            }
                            let name = user.strip_prefix("anonymous:").unwrap_or(&user);
                            let name = format!("{name}@127.0.0.{count}");
                            let mut m = vec![1];
                            text(&mut m, &name);
                            m.push(32);
                            let _ = write_message(&mut c.stream, kind::AUTH_REPLY, &m);
                            let mut cfg = config.bpm.to_le_bytes().to_vec();
                            cfg.extend(config.bpi.to_le_bytes());
                            let _ = write_message(&mut c.stream, kind::CONFIG_CHANGE, &cfg);
                            if let Ok(mut l) = log.lock() {
                                l.logins.push(name.clone());
                            }
                            c.user = Some(name);
                            outgoing.push((Some(i), Box::new(|_: &Client| true), 0xff, Vec::new()));
                        }
                        kind::SET_CHANNEL_INFO if c.user.is_some() => {
                            let size = f.u16().unwrap_or(4) as usize;
                            c.channels.clear();
                            let mut index = 0u8;
                            while let Some(name) = f.text() {
                                let _ = f.bytes(size);
                                if let Ok(mut l) = log.lock() {
                                    l.channels.push((c.user.clone().unwrap_or_default(), name.clone()));
                                }
                                c.channels.push((index, name));
                                index += 1;
                            }
                            let user = c.user.clone().unwrap_or_default();
                            let entries: Vec<(bool, u8, &str, &str)> =
                                c.channels.iter().map(|(i, n)| (true, *i, user.as_str(), n.as_str())).collect();
                            let m = userinfo(&entries);
                            outgoing.push((
                                None,
                                Box::new(move |o: &Client| o.user.as_deref() != Some(user.as_str())),
                                kind::USERINFO_CHANGE,
                                m,
                            ));
                        }
                        kind::SET_USERMASK => {
                            while let (Some(user), Some(mask)) = (f.text(), f.u32()) {
                                if let Ok(mut l) = log.lock() {
                                    l.masks.push((c.user.clone().unwrap_or_default(), user.clone(), mask));
                                }
                                c.masks.insert(user, mask);
                            }
                        }
                        kind::UPLOAD_BEGIN if c.user.is_some() => {
                            let (Some(guid), Some(size), Some(fourcc), Some(index)) =
                                (f.guid(), f.u32(), f.bytes(4), f.u8())
                            else {
                                continue;
                            };
                            let user = c.user.clone().unwrap_or_default();
                            if let Ok(mut l) = log.lock() {
                                l.uploads.push(Upload {
                                    user: user.clone(),
                                    channel: index,
                                    fourcc: fourcc.try_into().unwrap(),
                                    ..Default::default()
                                });
                                c.uploads.insert(guid, l.uploads.len() - 1);
                            }
                            let mut m = guid.to_vec();
                            m.extend(size.to_le_bytes());
                            m.extend_from_slice(fourcc);
                            m.push(index);
                            text(&mut m, &user);
                            let wants = move |o: &Client| o.masks.get(&user).is_some_and(|m| m & (1 << index) != 0);
                            outgoing.push((None, Box::new(wants), kind::DOWNLOAD_BEGIN, m));
                        }
                        kind::UPLOAD_WRITE if c.user.is_some() => {
                            let (Some(guid), Some(flags)) = (f.guid(), f.u8()) else { continue };
                            let rest = f.rest();
                            let Some(&at) = c.uploads.get(&guid) else { continue };
                            let (user, index) = match log.lock() {
                                Ok(mut l) => {
                                    let u = &mut l.uploads[at];
                                    u.data.extend_from_slice(rest);
                                    u.complete |= flags & 1 != 0;
                                    (u.user.clone(), u.channel)
                                }
                                Err(_) => continue,
                            };
                            let wants = move |o: &Client| o.masks.get(&user).is_some_and(|m| m & (1 << index) != 0);
                            outgoing.push((None, Box::new(wants), kind::DOWNLOAD_WRITE, data.clone()));
                        }
                        _ => {}
                    }
                }
            }
            while let Ok((index, data)) = injected.try_recv() {
                if !bot_channels.contains(&index) {
                    bot_channels.push(index);
                    let m = userinfo(&[(true, index, BOT, "bot")]);
                    outgoing.push((None, Box::new(|o: &Client| o.user.is_some()), kind::USERINFO_CHANGE, m));
                }
                let guid = new_guid();
                let mut begin = guid.to_vec();
                begin.extend((data.len() as u32).to_le_bytes());
                begin.extend(OGGV);
                begin.push(index);
                text(&mut begin, BOT);
                let wants = move |o: &Client| o.masks.get(BOT).is_some_and(|m| m & (1 << index) != 0);
                outgoing.push((None, Box::new(wants), kind::DOWNLOAD_BEGIN, begin));
                // In pieces as clients upload them: REAPER's ReaNINJAM drops the connection on
                // a message holding a whole interval.
                let mut pieces = data.chunks(WRITE_CHUNK).peekable();
                while let Some(piece) = pieces.next() {
                    let mut write = guid.to_vec();
                    write.push(pieces.peek().is_none() as u8);
                    write.extend_from_slice(piece);
                    outgoing.push((None, Box::new(wants), kind::DOWNLOAD_WRITE, write));
                }
            }
            for (only, wants, k, m) in outgoing {
                if k == 0xff {
                    // A new login: tell it who plays what.
                    let Some(i) = only else { continue };
                    let mut entries = Vec::new();
                    let names: Vec<(String, Vec<(u8, String)>)> = clients
                        .iter()
                        .enumerate()
                        .filter(|(j, o)| *j != i && o.user.is_some())
                        .map(|(_, o)| (o.user.clone().unwrap_or_default(), o.channels.clone()))
                        .collect();
                    for (user, chans) in &names {
                        for (ix, name) in chans {
                            entries.push((true, *ix, user.as_str(), name.as_str()));
                        }
                    }
                    for ix in &bot_channels {
                        entries.push((true, *ix, BOT, "bot"));
                    }
                    if !entries.is_empty() {
                        let m = userinfo(&entries);
                        let _ = write_message(&mut clients[i].stream, kind::USERINFO_CHANGE, &m);
                    }
                    continue;
                }
                for c in clients.iter_mut().filter(|c| c.alive && c.user.is_some()) {
                    if wants(c) {
                        c.alive = write_blocking(&mut c.stream, k, &m).is_ok();
                    }
                }
            }
            if last_keepalive.elapsed() > Duration::from_secs(3) {
                last_keepalive = Instant::now();
                for c in clients.iter_mut().filter(|c| c.alive) {
                    c.alive = write_blocking(&mut c.stream, kind::KEEPALIVE, &[]).is_ok();
                }
            }
            clients.retain(|c| c.alive);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Writes a whole message to a non-blocking socket, waiting while its buffer is full.
    fn write_blocking(s: &mut TcpStream, k: u8, data: &[u8]) -> io::Result<()> {
        let mut m = Vec::with_capacity(5 + data.len());
        m.push(k);
        m.extend((data.len() as u32).to_le_bytes());
        m.extend_from_slice(data);
        let mut at = 0;
        let deadline = Instant::now() + Duration::from_secs(5);
        while at < m.len() {
            match s.write(&m[at..]) {
                Ok(0) => return Err(io::Error::other("closed")),
                Ok(n) => at += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hash the NINJAM client computes: SHA-1 of the SHA-1 of `user:pass` and the
    /// challenge.
    #[test]
    fn password_hash() {
        use sha1::{Digest, Sha1};
        let challenge = [1, 2, 3, 4, 5, 6, 7, 8];
        let mut whole = Sha1::digest(b"me:secret").to_vec();
        whole.extend(challenge);
        let want: [u8; 20] = Sha1::digest(&whole).into();
        assert_eq!(pass_hash("me", "secret", &challenge), want);
    }

    #[test]
    fn framer_cuts_messages() {
        let mut wire = Vec::new();
        write_message(&mut wire, kind::CONFIG_CHANGE, &[120, 0, 8, 0]).unwrap();
        write_message(&mut wire, kind::KEEPALIVE, &[]).unwrap();
        let mut f = Framer::default();
        let mut half = &wire[..7];
        f.fill(&mut half).unwrap();
        assert_eq!(f.message().unwrap(), None);
        let mut rest = &wire[7..];
        f.fill(&mut rest).unwrap();
        assert_eq!(f.message().unwrap(), Some((kind::CONFIG_CHANGE, vec![120, 0, 8, 0])));
        assert_eq!(f.message().unwrap(), Some((kind::KEEPALIVE, vec![])));
    }

    #[test]
    fn vorbis_round_trip() {
        let rate = 48000;
        let samples: Vec<f32> =
            (0..rate as usize).flat_map(|i| [0.5 * (i as f32 * 0.05).sin(), 0.25 * (i as f32 * 0.02).sin()]).collect();
        let data = encode(&samples, 2, rate, 6.0).unwrap();
        assert_eq!(&data[..4], b"OggS");
        let (got_rate, planes) = decode(&data).unwrap();
        assert_eq!(got_rate, rate);
        let stereo = to_stereo(&planes, got_rate, rate);
        assert_eq!(stereo.len(), samples.len());
        let worst = stereo.iter().zip(&samples).skip(4000).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst < 0.05, "vorbis differs by {worst}");
    }
}
