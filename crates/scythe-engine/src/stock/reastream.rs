//! ReaStream: sends a track's audio and MIDI to other computers on the local network over
//! UDP, or adds what another ReaStream sends to the track. The state REAPER 7.73 stores (172
//! bytes): `u32 mode (0 receive, 1 send), u32 audio channels (0-8), u32 enabled,
//! char[32] identifier, char[128] destination` (a host or address, empty or `* broadcast`
//! for the local network's broadcast address).
//!
//! On the wire (UDP port 58710) audio travels as `"MRSR", u32 datagram size, char[32]
//! identifier, u8 channels, u32 sample rate, u16 data bytes`, then at most 1200 bytes of f32
//! samples, one channel after the other: a 512-frame stereo block takes four datagrams of
//! 150, 150, 150 and 62 frames. A block's MIDI follows its audio as `"mRSR", u32 datagram
//! size, char[32] identifier` and 32-byte VST MIDI events (`u32 1, u32 24, u32 frame in the
//! block, u32 0, u32 0, u32 0, u8[4] message, u8[4] 0`).
//!
//! The sockets live on threads of their own: the audio thread hands blocks over through
//! lock-free rings and never touches the network. Offline renders stream too, as REAPER
//! 7.73's do at render speed: a sender there waits for room in its ring rather than losing a
//! block and has sent every block when the render ends; a receiver adds what has arrived by
//! then. Instances made only to read or show a state stay off the network.

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use super::param;
use crate::clap_host::ParamInfo;
use crate::fx::{Effect, MidiBlock, ProcessContext};

pub const PORT: u16 = 58710;
pub const STATE_LEN: usize = 172;
pub const MAX_CHANNELS: usize = 8;
const IDENT: usize = 32;
const MAX_DATA: usize = 1200;
const AUDIO_HEADER: usize = 47;
const MIDI_HEADER: usize = 40;
const MIDI_EVENT: usize = 32;

/// Parameter ids besides REAPER's `resv`.
pub const SEND: u32 = 10;
pub const ENABLED: u32 = 11;
pub const CHANNELS: u32 = 12;

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub send: bool,
    /// Channels a sender sends (0 for MIDI only).
    pub channels: usize,
    pub enabled: bool,
    pub identifier: String,
    /// Where a sender sends to: hosts or addresses (`host:port` for another port), separated
    /// by commas or semicolons; empty or `* broadcast` for the local broadcast address.
    pub host: String,
}

fn word(chunk: &[u8], at: usize) -> Option<u32> {
    chunk.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
}

fn c_str(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]
}

fn put_c_str(dst: &mut [u8], s: &str) {
    dst.fill(0);
    let n = s.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&s.as_bytes()[..n]);
}

impl Settings {
    pub fn parse(chunk: &[u8]) -> Option<Self> {
        let text = |r: std::ops::Range<usize>| {
            chunk.get(r).map(|b| String::from_utf8_lossy(c_str(b)).into_owned()).unwrap_or_default()
        };
        Some(Self {
            send: word(chunk, 0)? == 1,
            channels: (word(chunk, 4)? as usize).min(MAX_CHANNELS),
            enabled: word(chunk, 8)? != 0,
            identifier: text(12..12 + IDENT),
            host: text(12 + IDENT..STATE_LEN),
        })
    }

    pub fn write(&self, chunk: &mut Vec<u8>) {
        if chunk.len() < STATE_LEN {
            chunk.resize(STATE_LEN, 0);
        }
        chunk[0..4].copy_from_slice(&(self.send as u32).to_le_bytes());
        chunk[4..8].copy_from_slice(&(self.channels as u32).to_le_bytes());
        chunk[8..12].copy_from_slice(&(self.enabled as u32).to_le_bytes());
        put_c_str(&mut chunk[12..12 + IDENT], &self.identifier);
        put_c_str(&mut chunk[12 + IDENT..STATE_LEN], &self.host);
    }

    /// The addresses a sender sends to on `port` (resolving host names, so not on the audio
    /// thread).
    pub fn destinations(&self, port: u16) -> (Vec<SocketAddr>, bool) {
        let hosts: Vec<&str> =
            self.host.split([',', ';']).map(str::trim).filter(|h| !h.is_empty() && !h.starts_with('*')).collect();
        if hosts.is_empty() {
            return (vec![SocketAddr::from(([255, 255, 255, 255], port))], true);
        }
        let addrs = hosts
            .iter()
            .flat_map(|h| {
                let found = if h.contains(':') { h.to_socket_addrs() } else { (*h, port).to_socket_addrs() };
                found.into_iter().flatten().filter(SocketAddr::is_ipv4).take(1)
            })
            .collect();
        (addrs, false)
    }
}

/// One datagram as REAPER writes it.
#[derive(Debug, PartialEq)]
pub enum Packet<'a> {
    Audio { identifier: &'a [u8], channels: usize, rate: u32, samples: &'a [u8] },
    Midi { identifier: &'a [u8], events: &'a [u8] },
}

pub fn parse_packet(d: &[u8]) -> Option<Packet<'_>> {
    let identifier = c_str(d.get(8..8 + IDENT)?);
    match d.get(..4)? {
        b"MRSR" => {
            let channels = *d.get(40)? as usize;
            let rate = word(d, 41)?;
            let bytes = u16::from_le_bytes(d.get(45..47)?.try_into().unwrap()) as usize;
            let samples = d.get(AUDIO_HEADER..AUDIO_HEADER + bytes)?;
            (channels > 0).then_some(Packet::Audio { identifier, channels, rate, samples })
        }
        b"mRSR" => Some(Packet::Midi { identifier, events: d.get(MIDI_HEADER..)? }),
        _ => None,
    }
}

/// Frames of `channels` channels one datagram carries.
pub fn frames_per_packet(channels: usize) -> usize {
    (MAX_DATA / (4 * channels.max(1))).max(1)
}

/// Writes the datagrams for `frames` frames of planar `samples` into `out`, one at a time.
pub fn audio_packets(
    identifier: &str,
    channels: usize,
    rate: u32,
    frames: usize,
    sample: impl Fn(usize, usize) -> f32,
    buf: &mut Vec<u8>,
    mut out: impl FnMut(&[u8]),
) {
    let per = frames_per_packet(channels);
    let mut at = 0;
    while at < frames {
        let n = per.min(frames - at);
        buf.clear();
        buf.extend_from_slice(b"MRSR");
        buf.extend(((AUDIO_HEADER + n * channels * 4) as u32).to_le_bytes());
        let mut ident = [0u8; IDENT];
        put_c_str(&mut ident, identifier);
        buf.extend_from_slice(&ident);
        buf.push(channels as u8);
        buf.extend(rate.to_le_bytes());
        buf.extend(((n * channels * 4) as u16).to_le_bytes());
        for c in 0..channels {
            for i in at..at + n {
                buf.extend(sample(c, i).to_le_bytes());
            }
        }
        out(buf);
        at += n;
    }
}

/// The MIDI datagram for `events` (frame in the block, message).
pub fn midi_packet(identifier: &str, events: impl ExactSizeIterator<Item = (u32, [u8; 3])>, buf: &mut Vec<u8>) {
    buf.clear();
    buf.extend_from_slice(b"mRSR");
    buf.extend(((MIDI_HEADER + events.len() * MIDI_EVENT) as u32).to_le_bytes());
    let mut ident = [0u8; IDENT];
    put_c_str(&mut ident, identifier);
    buf.extend_from_slice(&ident);
    for (frame, m) in events {
        for w in [1u32, 24, frame, 0, 0, 0] {
            buf.extend(w.to_le_bytes());
        }
        buf.extend_from_slice(&[m[0], m[1], m[2], 0, 0, 0, 0, 0]);
    }
}

/// Words a block takes in a sender's ring: `AUDIO, channels, frames, rate`, then the samples
/// channel after channel; `MIDI, count`, then `frame, message` per event.
const AUDIO: u32 = 0x4155_4449;
const MIDI: u32 = 0x4d49_4449;
const RING_SECONDS: usize = 1;

fn pack(m: [u8; 3]) -> u32 {
    u32::from_le_bytes([m[0], m[1], m[2], 0])
}

fn unpack(w: u32) -> [u8; 3] {
    let b = w.to_le_bytes();
    [b[0], b[1], b[2]]
}

/// A sender's network side: a thread that turns the blocks in the ring into datagrams.
struct Outbox {
    ring: rtrb::Producer<u32>,
    stop: Arc<AtomicBool>,
    /// A render's sender thread, joined on drop so the blocks still in the ring leave first.
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Outbox {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Outbox {
    /// Whether the sender thread still takes blocks (it ends early when it cannot bind).
    fn running(&self) -> bool {
        Arc::strong_count(&self.stop) > 1
    }

    fn start(settings: &Settings, sample_rate: u32, port: u16, render: bool) -> Self {
        let (ring, consumer) = rtrb::RingBuffer::new(sample_rate as usize * RING_SECONDS * (MAX_CHANNELS + 1) + 4096);
        let stop = Arc::new(AtomicBool::new(false));
        let (s, flag) = (settings.clone(), stop.clone());
        let thread =
            std::thread::Builder::new().name("reastream send".into()).spawn(move || send_loop(s, port, consumer, flag));
        Self { ring, stop, thread: thread.ok().filter(|_| render) }
    }
}

fn send_loop(settings: Settings, port: u16, mut ring: rtrb::Consumer<u32>, stop: Arc<AtomicBool>) {
    let Ok(socket) = UdpSocket::bind(("0.0.0.0", 0)) else { return };
    let (targets, broadcast) = settings.destinations(port);
    if broadcast {
        let _ = socket.set_broadcast(true);
    }
    let mut buf = Vec::with_capacity(AUDIO_HEADER + MAX_DATA);
    let mut samples = Vec::new();
    let mut events = Vec::new();
    let send = |d: &[u8]| {
        for t in &targets {
            let _ = socket.send_to(d, t);
        }
    };
    loop {
        let Ok(tag) = ring.pop() else {
            if stop.load(Ordering::Acquire) && ring.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
            continue;
        };
        let mut next = || ring.pop().unwrap_or(0);
        match tag {
            AUDIO => {
                let (channels, frames, rate) = (next() as usize, next() as usize, next());
                samples.clear();
                if let Ok(chunk) = ring.read_chunk(channels * frames) {
                    let (a, b) = chunk.as_slices();
                    samples.extend(a.iter().chain(b).map(|&w| f32::from_bits(w)));
                    chunk.commit_all();
                }
                let id = &settings.identifier;
                audio_packets(id, channels, rate, frames, |c, i| samples[c * frames + i], &mut buf, send);
            }
            MIDI => {
                let count = next() as usize;
                events.clear();
                for _ in 0..count {
                    let (frame, m) = (next(), unpack(next()));
                    events.push((frame, m));
                }
                midi_packet(&settings.identifier, events.iter().copied(), &mut buf);
                send(&buf);
            }
            _ => {}
        }
    }
}

/// What a receiver gets from the port's thread: frames of `MAX_CHANNELS` interleaved
/// samples and MIDI as `frame, message` word pairs.
struct Inbox {
    id: u64,
    identifier: Vec<u8>,
    audio: rtrb::Producer<f32>,
    midi: rtrb::Producer<u32>,
    channels: Arc<AtomicU64>,
    heard: Arc<AtomicU64>,
}

/// The one socket listening on a port, shared by every receiver in the process.
struct Hub {
    port: u16,
    inboxes: Mutex<Vec<Inbox>>,
}

static HUBS: Mutex<Vec<Weak<Hub>>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl Hub {
    fn get(port: u16) -> Arc<Hub> {
        let mut hubs = HUBS.lock().unwrap_or_else(|e| e.into_inner());
        hubs.retain(|h| h.strong_count() > 0);
        if let Some(hub) = hubs.iter().filter_map(Weak::upgrade).find(|h| h.port == port) {
            return hub;
        }
        let hub = Arc::new(Hub { port, inboxes: Mutex::new(Vec::new()) });
        hubs.push(Arc::downgrade(&hub));
        let weak = Arc::downgrade(&hub);
        let _ = std::thread::Builder::new().name("reastream receive".into()).spawn(move || receive_loop(weak, port));
        hub
    }

    fn dispatch(&self, d: &[u8]) {
        let Some(packet) = parse_packet(d) else { return };
        let mut inboxes = self.inboxes.lock().unwrap_or_else(|e| e.into_inner());
        match packet {
            Packet::Audio { identifier, channels, samples, .. } => {
                let frames = samples.len() / (4 * channels);
                let at = |c: usize, i: usize| {
                    let k = (c * frames + i) * 4;
                    f32::from_le_bytes(samples[k..k + 4].try_into().unwrap())
                };
                for inbox in inboxes.iter_mut().filter(|b| b.identifier == identifier) {
                    inbox.channels.store(channels.min(MAX_CHANNELS) as u64, Ordering::Relaxed);
                    inbox.heard.fetch_add(frames as u64, Ordering::Relaxed);
                    let Ok(chunk) = inbox.audio.write_chunk_uninit(frames * MAX_CHANNELS) else { continue };
                    chunk.fill_from_iter(
                        (0..frames)
                            .flat_map(|i| (0..MAX_CHANNELS).map(move |c| (c, i)))
                            .map(|(c, i)| if c < channels { at(c, i) } else { 0.0 }),
                    );
                }
            }
            Packet::Midi { identifier, events } => {
                for inbox in inboxes.iter_mut().filter(|b| b.identifier == identifier) {
                    for e in events.as_chunks::<MIDI_EVENT>().0 {
                        if word(e, 0) != Some(1) || inbox.midi.slots() < 2 {
                            continue;
                        }
                        let _ = inbox.midi.push(word(e, 8).unwrap_or(0));
                        let _ = inbox.midi.push(pack([e[24], e[25], e[26]]));
                    }
                }
            }
        }
    }
}

fn receive_loop(weak: Weak<Hub>, port: u16) {
    use socket2::{Domain, Socket, Type};
    let bind = || -> std::io::Result<UdpSocket> {
        let s = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
        s.set_reuse_address(true)?;
        let _ = s.set_recv_buffer_size(4 << 20);
        s.bind(&SocketAddr::from(([0, 0, 0, 0], port)).into())?;
        s.set_read_timeout(Some(Duration::from_millis(100)))?;
        Ok(s.into())
    };
    let mut socket = None;
    let mut buf = vec![0u8; 65536];
    while let Some(hub) = weak.upgrade() {
        let Some(s) = &socket else {
            socket = bind().ok();
            if socket.is_none() {
                drop(hub);
                std::thread::sleep(Duration::from_secs(1));
            }
            continue;
        };
        if let Ok(n) = s.recv(&mut buf) {
            hub.dispatch(&buf[..n]);
        }
    }
}

/// A receiver's audio-thread side of its inbox.
struct Receiver {
    hub: Arc<Hub>,
    id: u64,
    audio: rtrb::Consumer<f32>,
    midi: rtrb::Consumer<u32>,
    channels: Arc<AtomicU64>,
    heard: Arc<AtomicU64>,
    playing: bool,
}

impl Receiver {
    fn start(identifier: &str, sample_rate: u32, port: u16) -> Self {
        let hub = Hub::get(port);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (audio, audio_out) = rtrb::RingBuffer::new(sample_rate as usize * RING_SECONDS * MAX_CHANNELS);
        let (midi, midi_out) = rtrb::RingBuffer::new(8192);
        let channels = Arc::new(AtomicU64::new(0));
        let heard = Arc::new(AtomicU64::new(0));
        let inbox = Inbox {
            id,
            identifier: identifier.as_bytes().to_vec(),
            audio,
            midi,
            channels: channels.clone(),
            heard: heard.clone(),
        };
        hub.inboxes.lock().unwrap_or_else(|e| e.into_inner()).push(inbox);
        Self { hub, id, audio: audio_out, midi: midi_out, channels, heard, playing: false }
    }

    /// Adds the next `n` frames of the stream to `out(channel, frame, sample)`. Playback
    /// starts once a block and a margin are buffered, and skips ahead when the backlog
    /// grows past half a second.
    fn play(&mut self, n: usize, sample_rate: u32, mut out: impl FnMut(usize, usize, f32)) -> usize {
        let margin = n + 1024;
        let available = self.audio.slots() / MAX_CHANNELS;
        if !self.playing && available >= margin {
            self.playing = true;
        }
        if !self.playing {
            return 0;
        }
        let backlog = sample_rate as usize / 2;
        if available > backlog + n
            && let Ok(chunk) = self.audio.read_chunk((available - margin) * MAX_CHANNELS)
        {
            chunk.commit_all();
        }
        let frames = n.min(self.audio.slots() / MAX_CHANNELS);
        if frames < n {
            self.playing = false;
        }
        let channels = self.channels.load(Ordering::Relaxed) as usize;
        if let Ok(chunk) = self.audio.read_chunk(frames * MAX_CHANNELS) {
            let (a, b) = chunk.as_slices();
            for (k, &v) in a.iter().chain(b).enumerate() {
                let c = k % MAX_CHANNELS;
                if c < channels {
                    out(c, k / MAX_CHANNELS, v);
                }
            }
            chunk.commit_all();
        }
        frames
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.hub.inboxes.lock().unwrap_or_else(|e| e.into_inner()).retain(|b| b.id != self.id);
    }
}

enum Link {
    Off,
    Send(Outbox),
    Receive(Receiver),
}

pub struct Stream {
    chunk: Vec<u8>,
    settings: Settings,
    resv: f64,
    sample_rate: u32,
    /// Whether this instance talks to the network (the live engine's or a render's).
    network: bool,
    /// An offline render's: a sender waits for room in its ring rather than dropping a block.
    render: bool,
    port: u16,
    link: Link,
    events: Vec<(usize, [u8; 3])>,
    long: Vec<(usize, Vec<u8>)>,
    sent: MidiBlock,
    dropped: u64,
}

impl Stream {
    pub fn new(chunk: &[u8], sample_rate: u32, network: bool) -> Option<Self> {
        Self::on_port(chunk, sample_rate, network, PORT)
    }

    /// A ReaStream listening on and sending to `port` (tests use others than REAPER's).
    pub fn on_port(chunk: &[u8], sample_rate: u32, network: bool, port: u16) -> Option<Self> {
        Self::build(chunk, sample_rate, network, false, port)
    }

    /// An offline render's ReaStream, which streams as REAPER's does while it renders.
    pub fn for_render(chunk: &[u8], sample_rate: u32) -> Option<Self> {
        Self::render_on_port(chunk, sample_rate, PORT)
    }

    pub fn render_on_port(chunk: &[u8], sample_rate: u32, port: u16) -> Option<Self> {
        Self::build(chunk, sample_rate, true, true, port)
    }

    fn build(chunk: &[u8], sample_rate: u32, network: bool, render: bool, port: u16) -> Option<Self> {
        let mut s = Self {
            settings: Settings::parse(chunk)?,
            chunk: chunk.to_vec(),
            resv: 0.0,
            sample_rate,
            network,
            render,
            port,
            link: Link::Off,
            events: Vec::with_capacity(1024),
            long: Vec::new(),
            sent: MidiBlock { short: Vec::with_capacity(1024), long: Vec::with_capacity(64), bused: Vec::new() },
            dropped: 0,
        };
        s.connect();
        Some(s)
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Takes new settings and restarts the network side to match; not for the audio thread.
    pub fn set_settings(&mut self, settings: Settings) {
        if settings != self.settings {
            self.settings = settings;
            self.connect();
        }
    }

    /// Blocks a sender could not hand to its thread because the ring was full.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// A receiver's count of frames that arrived for its identifier so far and the channels
    /// of the last datagram; `None` unless it listens.
    pub fn received(&self) -> Option<(u64, usize)> {
        match &self.link {
            Link::Receive(rx) => Some((rx.heard.load(Ordering::Relaxed), rx.channels.load(Ordering::Relaxed) as usize)),
            _ => None,
        }
    }

    /// Whether the network side runs: enabled, in the live engine or a render.
    pub fn linked(&self) -> bool {
        !matches!(self.link, Link::Off)
    }

    fn connect(&mut self) {
        self.link = Link::Off;
        let s = &self.settings;
        if !self.network || !s.enabled {
            return;
        }
        self.link = if s.send {
            Link::Send(Outbox::start(s, self.sample_rate, self.port, self.render))
        } else {
            Link::Receive(Receiver::start(&s.identifier, self.sample_rate, self.port))
        };
    }

    fn run(&mut self, chans: &mut [&mut [f32]], ctx: &ProcessContext) {
        let n = chans.first().map_or(0, |c| c.len());
        let from = ctx.midi_from;
        ctx.block_midi(n, &mut self.events);
        match &mut self.link {
            Link::Send(out) => {
                let channels = self.settings.channels.min(chans.len());
                let need = 4 + channels * n;
                let room = |out: &Outbox, words: usize| {
                    while self.render && out.ring.slots() < words && out.running() {
                        std::thread::sleep(Duration::from_micros(200));
                    }
                };
                if channels > 0 {
                    room(out, need);
                    match out.ring.write_chunk_uninit(need) {
                        Ok(chunk) => {
                            let head = [AUDIO, channels as u32, n as u32, ctx.sample_rate];
                            let body = chans[..channels].iter().flat_map(|c| c.iter().map(|v| v.to_bits()));
                            chunk.fill_from_iter(head.into_iter().chain(body));
                        }
                        Err(_) => self.dropped += 1,
                    }
                }
                if !self.events.is_empty() {
                    room(out, 2 + 2 * self.events.len());
                    match out.ring.write_chunk_uninit(2 + 2 * self.events.len()) {
                        Ok(chunk) => {
                            let body = self.events.iter().flat_map(|&(at, m)| [at as u32, pack(m)]);
                            chunk.fill_from_iter([MIDI, self.events.len() as u32].into_iter().chain(body));
                        }
                        Err(_) => self.dropped += 1,
                    }
                }
            }
            Link::Receive(rx) => {
                self.sent.short.extend(self.events.iter().map(|&(at, m)| (from + at, m)));
                ctx.block_long(n, &mut self.long);
                self.sent.long.extend(self.long.drain(..).map(|(at, d)| (from + at, d)));
                rx.play(n, ctx.sample_rate, |c, i, v| {
                    if let Some(ch) = chans.get_mut(c) {
                        ch[i] += v;
                    }
                });
                while rx.midi.slots() >= 2 {
                    let (at, m) = (rx.midi.pop().unwrap_or(0) as usize, unpack(rx.midi.pop().unwrap_or(0)));
                    self.sent.short.push((from + at.min(n.saturating_sub(1)), m));
                }
            }
            Link::Off => {}
        }
    }
}

impl Effect for Stream {
    fn pins(&self) -> (usize, usize) {
        (MAX_CHANNELS, MAX_CHANNELS)
    }

    fn params(&mut self) -> Vec<ParamInfo> {
        vec![
            param(0, "resv", 0.0, 1.0, 0.0, false),
            param(SEND, "Send audio/MIDI", 0.0, 1.0, 0.0, false),
            param(ENABLED, "Enabled", 0.0, 1.0, 1.0, false),
            param(CHANNELS, "Audio channels", 0.0, MAX_CHANNELS as f64, 2.0, false),
        ]
    }

    fn param(&mut self, id: u32) -> Option<(f64, String)> {
        let s = &self.settings;
        let switch = |on: bool, yes: &str, no: &str| (on as u8 as f64, if on { yes } else { no }.to_owned());
        Some(match id {
            0 => (self.resv, format!("{}", self.resv)),
            SEND => switch(s.send, "send", "receive"),
            ENABLED => switch(s.enabled, "on", "off"),
            CHANNELS => (s.channels as f64, s.channels.to_string()),
            _ => return None,
        })
    }

    fn set_param(&mut self, id: u32, value: f64) {
        let mut s = self.settings.clone();
        match id {
            0 => self.resv = value.clamp(0.0, 1.0),
            SEND => s.send = value >= 0.5,
            ENABLED => s.enabled = value >= 0.5,
            CHANNELS => s.channels = value.round().clamp(0.0, MAX_CHANNELS as f64) as usize,
            _ => {}
        }
        self.set_settings(s);
    }

    fn set_normalized(&mut self, index: usize, value: f64) -> bool {
        if index != 0 {
            return false;
        }
        self.resv = value.clamp(0.0, 1.0);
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

    fn take_midi(&mut self, out: &mut MidiBlock) -> bool {
        if !matches!(self.link, Link::Receive(_)) {
            return false;
        }
        out.short.append(&mut self.sent.short);
        out.long.append(&mut self.sent.long);
        true
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32], ctx: &ProcessContext) {
        self.run(&mut [left, right], ctx);
    }

    fn process_pins(&mut self, bufs: &mut [Vec<f32>], range: std::ops::Range<usize>, ctx: &ProcessContext) {
        let mut chans: [&mut [f32]; MAX_CHANNELS] = Default::default();
        let mut count = 0;
        for (slot, b) in chans.iter_mut().zip(bufs.iter_mut()) {
            *slot = &mut b[range.clone()];
            count += 1;
        }
        self.run(&mut chans[..count], ctx);
    }

    fn reset(&mut self) {
        if let Link::Receive(rx) = &mut self.link {
            rx.playing = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stock::testing::context;

    /// REAPER 7.73's fresh state: receiving, two channels, enabled, identifier `default`.
    const DEFAULT: &str = "AAAAAAIAAAABAAAAZGVmYXVsdAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";

    fn decode(b64: &str) -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.decode(b64).unwrap()
    }

    fn state(send: bool, channels: usize, identifier: &str, host: &str) -> Vec<u8> {
        let mut c = Vec::new();
        Settings { send, channels, enabled: true, identifier: identifier.into(), host: host.into() }.write(&mut c);
        c
    }

    #[test]
    fn reads_and_writes_reapers_state() {
        let chunk = decode(DEFAULT);
        assert_eq!(chunk.len(), STATE_LEN);
        let mut fx = Stream::new(&chunk, 48000, false).unwrap();
        assert_eq!(
            fx.settings,
            Settings { send: false, channels: 2, enabled: true, identifier: "default".into(), host: String::new() }
        );
        assert_eq!(fx.save_state().unwrap(), chunk);
        // REAPER's state after choosing send, 2 channels, identifier `abcdefghij` and the
        // broadcast entry of the address list.
        let mut want = chunk.clone();
        want[0] = 1;
        want[12..22].copy_from_slice(b"abcdefghij");
        want[22] = 0;
        want[44..55].copy_from_slice(b"* broadcast");
        fx.set_param(SEND, 1.0);
        let mut s = fx.settings().clone();
        s.identifier = "abcdefghij".into();
        s.host = "* broadcast".into();
        fx.set_settings(s);
        assert_eq!(fx.save_state().unwrap(), want);
        assert!(fx.settings().destinations(PORT).1);
        let back = Stream::new(&want, 48000, false).unwrap();
        assert_eq!(back.settings(), fx.settings());
    }

    /// Datagrams laid out as REAPER 7.73 sent a 512-frame stereo block (150, 150, 150 and 62
    /// frames, 1247 and 543 bytes), five channels in 60-frame datagrams.
    #[test]
    fn packets_match_reapers() {
        let mut sizes = Vec::new();
        let mut buf = Vec::new();
        let mut first = Vec::new();
        audio_packets(
            "scythe",
            2,
            48000,
            512,
            |c, i| (c * 1000 + i) as f32,
            &mut buf,
            |d| {
                if first.is_empty() {
                    first = d.to_vec();
                }
                sizes.push(d.len());
            },
        );
        assert_eq!(sizes, [1247, 1247, 1247, 543]);
        assert_eq!(&first[..4], b"MRSR");
        assert_eq!(&first[4..8], &1247u32.to_le_bytes());
        assert_eq!(&first[8..15], b"scythe\0");
        assert_eq!(&first[40..47], &[2, 0x80, 0xbb, 0, 0, 0xb0, 0x04]);
        let Some(Packet::Audio { identifier, channels: 2, rate: 48000, samples }) = parse_packet(&first) else {
            panic!("not an audio datagram")
        };
        assert_eq!(identifier, b"scythe");
        assert_eq!(&samples[150 * 4..150 * 4 + 4], &1000f32.to_le_bytes());
        assert_eq!(frames_per_packet(5), 60);
        assert_eq!(frames_per_packet(1), 300);

        midi_packet("scythe", [(368, [0xb0, 7, 0x50])].into_iter(), &mut buf);
        assert_eq!(buf.len(), 72);
        assert_eq!(&buf[..4], b"mRSR");
        assert_eq!(&buf[40..48], &[1, 0, 0, 0, 24, 0, 0, 0]);
        assert_eq!(&buf[48..52], &368u32.to_le_bytes());
        assert_eq!(&buf[64..72], &[0xb0, 7, 0x50, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn offline_it_neither_sends_nor_adds() {
        let mut tx = Stream::new(&state(true, 2, "x", "127.0.0.1"), 48000, false).unwrap();
        let (mut l, mut r) = (vec![0.5f32; 64], vec![0.25f32; 64]);
        tx.process(&mut l, &mut r, &context());
        assert!(l.iter().all(|&v| v == 0.5) && r.iter().all(|&v| v == 0.25));
        assert!(matches!(tx.link, Link::Off));
    }

    /// A render's receiver adds what arrives while it renders to its own input; on a port
    /// the system picked, so nothing else on the machine can take the datagrams.
    #[test]
    fn a_rendering_receiver_adds_what_arrives() {
        let port = UdpSocket::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        let mut rx = Stream::render_on_port(&state(false, 2, "render-rx", ""), 48000, port).unwrap();
        let socket = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        let mut buf = Vec::new();
        let (mut same, mut added) = (0, 0);
        for _ in 0..40 {
            audio_packets(
                "render-rx",
                2,
                48000,
                256,
                |_, _| 0.125,
                &mut buf,
                |d| {
                    let _ = socket.send_to(d, ("127.0.0.1", port));
                },
            );
            std::thread::sleep(Duration::from_millis(5));
            let (mut l, mut r) = (vec![0.25f32; 256], vec![-0.25f32; 256]);
            rx.process(&mut l, &mut r, &context());
            for (a, b) in l.iter().zip(&r) {
                match (*a, *b) {
                    (0.25, -0.25) => same += 1,
                    (0.375, -0.125) => added += 1,
                    other => panic!("{other:?} is neither the input nor the input plus the stream"),
                }
            }
        }
        assert!(added > 2048, "{added} frames of the stream added, {same} unchanged");
    }

    /// A switched-off receiver in the live engine leaves its port free; switching it on binds it.
    #[test]
    fn a_disabled_receiver_binds_no_socket() {
        let port = 58_791;
        let mut chunk = state(false, 2, "quiet", "");
        chunk[8..12].copy_from_slice(&0u32.to_le_bytes());
        let mut rx = Stream::on_port(&chunk, 48000, true, port).unwrap();
        assert!(!rx.linked() && rx.received().is_none());
        std::thread::sleep(Duration::from_millis(300));
        drop(UdpSocket::bind(("0.0.0.0", port)).expect("the port is free"));
        rx.set_param(ENABLED, 1.0);
        assert!(rx.linked());
        let bound = (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            UdpSocket::bind(("0.0.0.0", port)).is_err()
        });
        assert!(bound, "switched on, the receiver listens");
    }

    /// A sender and a receiver on a private port: the receiver adds what was sent, MIDI
    /// included, to its own input.
    #[test]
    fn a_receiver_plays_what_a_sender_sends() {
        let port = 58_790;
        let mut rx = Stream::on_port(&state(false, 2, "loop", ""), 48000, true, port).unwrap();
        let mut other = Stream::on_port(&state(false, 2, "other", ""), 48000, true, port).unwrap();
        let mut tx = Stream::on_port(&state(true, 2, "loop", &format!("127.0.0.1:{port}")), 48000, true, port).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let signal = |i: usize| ((i as f32) * 0.01).sin() * 0.5;
        let notes = crate::fx::MidiBlock { short: vec![(5, [0x90, 60, 100])], ..Default::default() };
        let mut heard = Vec::new();
        let mut midi = Vec::new();
        for block in 0..40 {
            let mut l: Vec<f32> = (0..256).map(|i| signal(block * 256 + i)).collect();
            let mut r: Vec<f32> = l.iter().map(|v| -v).collect();
            let mut ctx = context();
            if block == 3 {
                ctx.midi = Some(&notes);
            }
            tx.process(&mut l, &mut r, &ctx);
            std::thread::sleep(Duration::from_millis(5));
            let (mut l, mut r) = (vec![0.25f32; 256], vec![0f32; 256]);
            rx.process(&mut l, &mut r, &context());
            heard.extend(l.iter().zip(&r).map(|(a, b)| (a - 0.25, *b)));
            let mut out = MidiBlock::default();
            assert!(rx.take_midi(&mut out));
            midi.extend(out.short);
            let (mut l, mut r) = (vec![0f32; 256], vec![0f32; 256]);
            other.process(&mut l, &mut r, &context());
            assert!(l.iter().chain(&r).all(|&v| v == 0.0), "another identifier heard the stream");
        }
        let start = heard.iter().position(|s| s.0 != 0.0).expect("nothing arrived");
        let first = (0..10240).find(|&i| (signal(i) - heard[start].0).abs() < 1e-7).unwrap();
        for (k, &(l, r)) in heard[start..].iter().enumerate().take(2048) {
            assert!((l - signal(first + k)).abs() < 1e-7 && (r + signal(first + k)).abs() < 1e-7, "frame {k}");
        }
        assert_eq!(midi.iter().map(|m| (m.0, m.1)).collect::<Vec<_>>(), [(5, [0x90, 60, 100])]);
        let (frames, channels) = rx.received().unwrap();
        assert!(frames >= 2048 && channels == 2, "{frames} frames of {channels} channels");
        assert_eq!(other.received(), Some((0, 0)));
        assert_eq!(tx.received(), None);
    }
}
