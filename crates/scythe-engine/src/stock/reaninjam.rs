//! ReaNINJAM: plays along with other musicians through a NINJAM server (see
//! [`super::ninjam`]). REAPER 7.73 stores nothing but the two marker words
//! `0xdeadbeef 0xdeadf00d`: the server, login and channels are chosen each time in its window,
//! and nothing connects until someone does. So it is here: [`Ninjam::connect`] starts a
//! session, and only the live engine's instance may (renders stay off the network).
//!
//! Disconnected, the effect passes its input through, as REAPER's does. Connected, the track's
//! audio is the local channel: it is heard as it is and uploaded an interval at a time, while
//! the other users' channels play one interval later over it, with a metronome click on every
//! beat (the first of the interval higher).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::ninjam::{self, BOUNDARY, Interval, LOCAL, Login, SessionEnds, Shared, Status, channel_key};
use super::param;
use crate::clap_host::ParamInfo;
use crate::fx::{Effect, ProcessContext};

const MARKERS: [u8; 8] = [0xef, 0xbe, 0xad, 0xde, 0x0d, 0xf0, 0xad, 0xde];
/// Remote intervals waiting for their turn, per effect.
const QUEUE: usize = 256;
/// Seconds of the local channel the ring to the session holds.
const RING_SECONDS: usize = 8;
const CLICK_SECONDS: f64 = 0.01;
/// REAPER gives a remote channel it has not heard before -12 dB.
pub const NEW_CHANNEL_GAIN: f32 = 0.251_188_64;
/// Remote channels whose volume was set.
const GAINS: usize = 256;

/// Parameter ids (REAPER lists none of its own).
pub const METRONOME: u32 = 10;
pub const REMOTE: u32 = 11;

struct Link {
    shared: Arc<Shared>,
    local: rtrb::Producer<u32>,
    remote: rtrb::Consumer<Arc<Interval>>,
    queue: Vec<Arc<Interval>>,
    playing: Vec<Arc<Interval>>,
    /// Frames into the current interval and its length; `len` 0 until the first starts.
    pos: usize,
    len: usize,
    lost: u64,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

impl Link {
    /// Starts the next interval: tells the session, and takes the oldest waiting interval of
    /// each remote channel to play.
    fn boundary(&mut self, sample_rate: u32) -> bool {
        let (bpm, bpi) = (self.shared.bpm.load(Ordering::Relaxed), self.shared.bpi.load(Ordering::Relaxed));
        if bpm == 0 || bpi == 0 {
            return false;
        }
        if self.local.push(BOUNDARY).is_err() {
            self.lost += 1;
        }
        self.len = ((bpi as f64 * 60.0 * sample_rate as f64 / bpm as f64).round() as usize).max(1);
        self.pos = 0;
        while let Ok(i) = self.remote.pop() {
            if self.queue.len() < QUEUE {
                self.queue.push(i);
            }
        }
        self.playing.clear();
        let mut i = 0;
        while i < self.queue.len() {
            let key = self.queue[i].key;
            if self.playing.iter().any(|p| p.key == key) || self.playing.len() == self.playing.capacity() {
                i += 1;
            } else {
                let next = self.queue.remove(i);
                self.playing.push(next);
            }
        }
        true
    }
}

pub struct Ninjam {
    chunk: Vec<u8>,
    sample_rate: u32,
    network: bool,
    link: Option<Link>,
    /// The local channel's name as the other users see it.
    pub channel_name: String,
    /// Gains of the metronome and of the remote channels.
    pub metronome: f32,
    pub remote: f32,
    /// Volumes set for remote channels, by [`channel_key`]; others play at [`NEW_CHANNEL_GAIN`].
    gains: Vec<(u64, f32)>,
    login: Option<Login>,
}

impl Ninjam {
    pub fn new(chunk: &[u8], sample_rate: u32, network: bool) -> Self {
        Self {
            chunk: chunk.to_vec(),
            sample_rate,
            network,
            link: None,
            channel_name: "default channel".into(),
            metronome: 0.5,
            remote: 1.0,
            gains: Vec::with_capacity(GAINS),
            login: None,
        }
    }

    /// Logs in to a server and starts playing along; fails where this instance may not use
    /// the network (offline renders).
    pub fn connect(&mut self, login: Login) -> Result<(), String> {
        self.login = Some(login.clone());
        if !self.network {
            return Err("only the live engine connects to NINJAM servers".into());
        }
        self.disconnect();
        let shared = Arc::new(Shared::default());
        let words = self.sample_rate as usize * RING_SECONDS * 2 + 65536;
        let (local, local_out) = rtrb::RingBuffer::new(words);
        let (remote_in, remote) = rtrb::RingBuffer::new(QUEUE);
        let ends = SessionEnds { local: local_out, remote: remote_in };
        let (s, name, rate) = (shared.clone(), self.channel_name.clone(), self.sample_rate);
        std::thread::Builder::new()
            .name("reaninjam".into())
            .spawn(move || ninjam::run(login, name, rate, s, ends))
            .map_err(|e| e.to_string())?;
        self.link = Some(Link {
            shared,
            local,
            remote,
            queue: Vec::with_capacity(QUEUE),
            playing: Vec::with_capacity(64),
            pos: 0,
            len: 0,
            lost: 0,
        });
        Ok(())
    }

    pub fn disconnect(&mut self) {
        self.link = None;
    }

    /// What the last connect logged in with, while this instance runs.
    pub fn login(&self) -> Option<&Login> {
        self.login.as_ref()
    }

    /// The linear volume remote channel `index` of `user` plays at.
    pub fn channel_gain(&self, user: &str, index: u8) -> f32 {
        self.gain_of(channel_key(user, index))
    }

    fn gain_of(&self, key: u64) -> f32 {
        self.gains.iter().find(|g| g.0 == key).map_or(NEW_CHANNEL_GAIN, |g| g.1)
    }

    /// Sets a remote channel's volume; not for the audio thread.
    pub fn set_channel_gain(&mut self, user: &str, index: u8, gain: f32) {
        let key = channel_key(user, index);
        match self.gains.iter().position(|g| g.0 == key) {
            Some(i) => self.gains[i].1 = gain,
            None if self.gains.len() < GAINS => self.gains.push((key, gain)),
            None => {}
        }
    }

    pub fn status(&self) -> Status {
        self.link.as_ref().map_or(Status::Closed, |l| l.shared.status())
    }

    /// The session's shared state (tempo, remote channels, chat) while connected.
    pub fn session(&self) -> Option<Arc<Shared>> {
        self.link.as_ref().map(|l| l.shared.clone())
    }

    /// Tempo and interval length (beats) the server set, 0 before it did.
    pub fn tempo(&self) -> (u32, u32) {
        self.link
            .as_ref()
            .map_or((0, 0), |l| (l.shared.bpm.load(Ordering::Relaxed), l.shared.bpi.load(Ordering::Relaxed)))
    }

    /// Where the current interval stands: frames into it and its length.
    pub fn interval(&self) -> (usize, usize) {
        self.link.as_ref().map_or((0, 0), |l| (l.pos, l.len))
    }

    fn click(&self, frame: usize, len: usize, bpi: u32) -> f32 {
        let beat = len as f64 / bpi.max(1) as f64;
        let index = (frame as f64 / beat).floor();
        let t = (frame as f64 - index * beat) / self.sample_rate as f64;
        if t >= CLICK_SECONDS {
            return 0.0;
        }
        let freq = if index == 0.0 { 1600.0 } else { 800.0 };
        let env = 1.0 - t / CLICK_SECONDS;
        (self.metronome as f64 * env * (2.0 * std::f64::consts::PI * freq * t).sin()) as f32
    }
}

impl Effect for Ninjam {
    fn params(&mut self) -> Vec<ParamInfo> {
        vec![
            param(METRONOME, "Metronome", -60.0, 12.0, -6.0, false),
            param(REMOTE, "Remote channels", -60.0, 12.0, 0.0, false),
        ]
    }

    fn param(&mut self, id: u32) -> Option<(f64, String)> {
        match id {
            METRONOME => Some(super::db_value(self.metronome as f64)),
            REMOTE => Some(super::db_value(self.remote as f64)),
            _ => None,
        }
    }

    fn set_param(&mut self, id: u32, value: f64) {
        let gain = if value <= -59.9 { 0.0 } else { 10f64.powf(value.min(12.0) / 20.0) as f32 };
        match id {
            METRONOME => self.metronome = gain,
            REMOTE => self.remote = gain,
            _ => {}
        }
    }

    fn save_state(&mut self) -> Option<Vec<u8>> {
        Some(if self.chunk.is_empty() { MARKERS.to_vec() } else { self.chunk.clone() })
    }

    fn update_state(&mut self, chunk: &[u8]) -> bool {
        self.chunk = chunk.to_vec();
        true
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32], _ctx: &ProcessContext) {
        let sample_rate = self.sample_rate;
        let Some(mut link) = self.link.take() else { return };
        if !link.shared.connected.load(Ordering::Relaxed) {
            self.link = Some(link);
            return;
        }
        let bpi = link.shared.bpi.load(Ordering::Relaxed);
        let n = left.len();
        let mut done = 0;
        while done < n {
            if (link.len == 0 || link.pos >= link.len) && !link.boundary(sample_rate) {
                break;
            }
            let seg = (link.len - link.pos).min(n - done);
            let range = done..done + seg;
            match link.local.write_chunk_uninit(2 + 2 * seg) {
                Ok(chunk) => {
                    let frames = left[range.clone()].iter().zip(&right[range.clone()]);
                    let body = frames.flat_map(|(l, r)| [l.to_bits(), r.to_bits()]);
                    chunk.fill_from_iter([LOCAL, seg as u32].into_iter().chain(body));
                }
                Err(_) => link.lost += 1,
            }
            for interval in &link.playing {
                let Some(data) = interval.data.get() else { continue };
                let gain = self.gain_of(interval.key) * self.remote;
                for (k, (l, r)) in left[range.clone()].iter_mut().zip(&mut right[range.clone()]).enumerate() {
                    let at = 2 * (link.pos + k);
                    if let Some(s) = data.get(at..at + 2) {
                        *l += s[0] * gain;
                        *r += s[1] * gain;
                    }
                }
            }
            if self.metronome > 0.0 {
                for (k, (l, r)) in left[range.clone()].iter_mut().zip(&mut right[range]).enumerate() {
                    let c = self.click(link.pos + k, link.len, bpi);
                    *l += c;
                    *r += c;
                }
            }
            link.pos += seg;
            done += seg;
        }
        self.link = Some(link);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stock::ninjam::server::{BOT, Config, Server};
    use crate::stock::testing::context;
    use std::time::{Duration, Instant};

    fn wait(what: &str, mut ok: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !ok() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn keeps_reapers_state_and_passes_audio_through() {
        let mut fx = Ninjam::new(&MARKERS, 48000, false);
        assert_eq!(fx.save_state().unwrap(), MARKERS);
        assert!(fx.connect(Login { host: "127.0.0.1".into(), ..Default::default() }).is_err());
        let (mut l, mut r) = (vec![0.5f32; 64], vec![0.25f32; 64]);
        fx.process(&mut l, &mut r, &context());
        assert!(l.iter().all(|&v| v == 0.5) && r.iter().all(|&v| v == 0.25));
        assert_eq!(fx.status(), Status::Closed);
        assert_eq!(fx.login().map(|l| l.host.as_str()), Some("127.0.0.1"));
        assert_eq!(fx.channel_gain("x@10.0.0.2", 0), NEW_CHANNEL_GAIN);
        fx.set_channel_gain("x@10.0.0.2", 0, 0.5);
        assert_eq!(fx.channel_gain("x@10.0.0.2", 0), 0.5);
        assert_eq!(fx.channel_gain("x@10.0.0.2", 1), NEW_CHANNEL_GAIN);
        assert_eq!(fx.save_state().unwrap(), MARKERS, "REAPER keeps no login or channel volumes");
    }

    #[test]
    fn a_wrong_password_is_refused() {
        let server = Server::start(Config { password: Some("right".into()), ..Default::default() }, 0).unwrap();
        let mut fx = Ninjam::new(&MARKERS, 48000, true);
        let login =
            Login { host: server.addr.to_string(), user: "me".into(), password: "wrong".into(), ..Default::default() };
        fx.connect(login).unwrap();
        wait("the refusal", || matches!(fx.status(), Status::Failed(_)));
        let login =
            Login { host: server.addr.to_string(), user: "me".into(), password: "right".into(), ..Default::default() };
        fx.connect(login).unwrap();
        wait("the login", || matches!(fx.status(), Status::Connected(_)));
    }

    /// Two clients on a local server at 240 BPM and 4 beats per interval (one second): each
    /// uploads its intervals and plays the other's one interval later.
    #[test]
    fn two_clients_hear_each_other() {
        let rate = 48000;
        let server = Server::start(Config { bpm: 240, bpi: 4, ..Default::default() }, 0).unwrap();
        let login = |user: &str| Login {
            host: server.addr.to_string(),
            user: user.into(),
            anonymous: true,
            ..Default::default()
        };
        let mut a = Ninjam::new(&MARKERS, rate, true);
        let mut b = Ninjam::new(&MARKERS, rate, true);
        a.metronome = 0.0;
        b.metronome = 0.0;
        a.connect(login("a")).unwrap();
        b.connect(login("b")).unwrap();
        wait("both logins", || {
            matches!(a.status(), Status::Connected(_))
                && matches!(b.status(), Status::Connected(_))
                && a.tempo() == (240, 4)
                && b.tempo() == (240, 4)
        });
        wait("the subscriptions", || server.log.lock().unwrap().masks.len() >= 2);
        let block = 480;
        let tone = |i: usize| 0.3 * (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / rate as f32).sin();
        let mut heard = Vec::new();
        let start = Instant::now();
        for k in 0..(4 * rate as usize / block) {
            let (mut l, mut r) = ((0..block).map(|i| tone(k * block + i)).collect::<Vec<_>>(), vec![0.0; block]);
            a.process(&mut l, &mut r, &context());
            let (mut l, mut r) = (vec![0.0f32; block], vec![0.0f32; block]);
            b.process(&mut l, &mut r, &context());
            heard.extend(l);
            let due = start + Duration::from_secs_f64(((k + 1) * block) as f64 / rate as f64);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
        }
        let uploads = server.uploads();
        assert!(uploads.iter().any(|u| u.user.starts_with("a@") && u.complete && u.data.starts_with(b"OggS")));
        // b plays a's first interval during its own second or third, one interval later.
        let loud = |s: &[f32]| s.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(loud(&heard[..rate as usize / 2]) < 1e-6, "b heard something before a's first interval ended");
        assert!(loud(&heard[2 * rate as usize..3 * rate as usize]) > 0.25 * NEW_CHANNEL_GAIN, "b did not hear a");
        assert!(!uploads.iter().any(|u| u.user == BOT));
    }

    /// An interval the server plays as a user of its own comes out at the start of the next
    /// interval, sample-aligned with the interval grid.
    #[test]
    fn a_remote_interval_plays_on_the_grid() {
        let rate = 48000;
        let server = Server::start(Config { bpm: 240, bpi: 4, ..Default::default() }, 0).unwrap();
        let mut fx = Ninjam::new(&MARKERS, rate, true);
        fx.metronome = 0.0;
        fx.set_channel_gain(BOT, 0, 1.0);
        let login = Login { host: server.addr.to_string(), user: "me".into(), anonymous: true, ..Default::default() };
        fx.connect(login).unwrap();
        wait("the login", || matches!(fx.status(), Status::Connected(_)) && fx.tempo() == (240, 4));
        let tone: Vec<f32> =
            (0..rate as usize).flat_map(|i| [0.4 * (i as f32 * 0.03).sin(), -0.4 * (i as f32 * 0.03).sin()]).collect();
        server.inject(0, ninjam::encode(&tone, 2, rate, 8.0).unwrap());
        wait("the subscription", || server.log.lock().unwrap().masks.iter().any(|m| m.1 == BOT));
        server.inject(0, ninjam::encode(&tone, 2, rate, 8.0).unwrap());
        std::thread::sleep(Duration::from_millis(500));
        let mut out = Vec::new();
        for _ in 0..(3 * rate as usize / 512) {
            let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
            fx.process(&mut l, &mut r, &context());
            out.extend(l.into_iter().zip(r));
        }
        // The first interval plays the first injected one from its first frame.
        for (k, &(l, r)) in out.iter().enumerate().take(rate as usize).skip(2000).step_by(97) {
            let want = 0.4 * (k as f32 * 0.03).sin();
            assert!((l - want).abs() < 0.03 && (r + want).abs() < 0.03, "frame {k}: {l} {r} vs {want}");
        }
    }
}
