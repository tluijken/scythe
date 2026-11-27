//! Media streamed from disk for live playback, as REAPER reads media while it plays: a long
//! file is not decoded into memory when the project opens but read in pages around where it
//! plays. A prefetch thread reads the pages the graph will read in the next seconds (from the
//! playhead, the loop start, the edit cursor) and drops those nothing has wanted for a while.
//!
//! The audio thread only looks pages up: a page missing when it is due leaves that item
//! silent for those frames and is counted ([`StreamedAudio::underruns`]); the rest of the mix
//! plays on. A graph for an offline render reads a missing page itself instead.
//!
//! Pages are handed over through `ArcSwapOption`s. The prefetch thread never frees a page an
//! audio thread may still hold: it keeps every page it takes out until it holds the only
//! reference (swapping pays off the readers' borrowed references, so the count is exact).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;

use crate::media::{AudioData, MediaError};

/// Frames a page holds (and one more, the first of the next page, so interpolating between
/// two frames never needs two pages).
pub const PAGE: usize = 1 << 15;

/// Seconds read ahead of where the playhead (or the edit cursor) is, and behind it.
const AHEAD: f64 = 5.0;
const BEHIND: f64 = 0.5;
/// How long a page nothing wants stays in memory.
const KEEP: Duration = Duration::from_secs(3);
/// How often the prefetch thread looks again without being woken.
const TICK: Duration = Duration::from_millis(15);

/// One page of a streamed file: up to `PAGE + 1` frames per channel from `index * PAGE`.
#[derive(Debug)]
pub struct Page {
    pub channels: Vec<Vec<f32>>,
}

/// Where a streamed file's frames are read from.
enum Backing {
    /// An uncompressed file at the engine's rate.
    Pcm(scythe_decode::Reader),
    /// Planar 32-bit floats from `offset` (a decoded-media cache entry).
    Raw { file: std::fs::File, offset: u64, entry: PathBuf },
}

impl Backing {
    /// Another reader of the same frames.
    fn reopen(&self, path: &Path) -> Result<Backing, MediaError> {
        let open = |source| MediaError::Open { path: path.to_owned(), source };
        match self {
            Backing::Pcm(_) => match scythe_decode::Reader::open(path) {
                Ok(Some(r)) => Ok(Backing::Pcm(r)),
                Ok(None) => Err(open(std::io::Error::other("no longer readable in parts"))),
                Err(e) => Err(MediaError::Decode { path: path.to_owned(), message: e.to_string() }),
            },
            Backing::Raw { offset, entry, .. } => Ok(Backing::Raw {
                file: std::fs::File::open(entry).map_err(open)?,
                offset: *offset,
                entry: entry.clone(),
            }),
        }
    }

    fn read(&mut self, frames: usize, from: usize, out: &mut [Vec<f32>]) -> Result<(), MediaError> {
        match self {
            Backing::Pcm(r) => {
                r.read(from, out).map_err(|e| MediaError::Decode { path: PathBuf::new(), message: e.to_string() })?;
            }
            Backing::Raw { file, offset, .. } => {
                use std::io::{Read, Seek, SeekFrom};
                let mut bytes = Vec::new();
                for (c, dst) in out.iter_mut().enumerate() {
                    let n = dst.len().min(frames.saturating_sub(from));
                    dst.fill(0.0);
                    if n == 0 {
                        continue;
                    }
                    bytes.resize(n * 4, 0);
                    let at = *offset + ((c * frames + from) * 4) as u64;
                    file.seek(SeekFrom::Start(at))
                        .and_then(|_| file.read_exact(&mut bytes))
                        .map_err(|source| MediaError::Open { path: PathBuf::new(), source })?;
                    for (d, b) in dst.iter_mut().zip(bytes.as_chunks::<4>().0) {
                        *d = f32::from_le_bytes(*b);
                    }
                }
            }
        }
        Ok(())
    }
}

/// A file played from disk at the engine's rate.
pub struct StreamedAudio {
    path: PathBuf,
    sample_rate: u32,
    channels: usize,
    frames: usize,
    pages: Box<[ArcSwapOption<Page>]>,
    /// When each page was last wanted, in microseconds of [`clock`].
    wanted: Box<[AtomicU64]>,
    backing: Mutex<Backing>,
    underruns: Arc<AtomicU64>,
    /// A page failed to read (said once).
    failed: AtomicBool,
}

impl std::fmt::Debug for StreamedAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamedAudio").field("path", &self.path).field("frames", &self.frames).finish()
    }
}

/// Microseconds since the first call, for the pages' last use.
fn clock() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64 + 1
}

impl StreamedAudio {
    fn new(
        path: &Path,
        sample_rate: u32,
        channels: usize,
        frames: usize,
        backing: Backing,
        underruns: Arc<AtomicU64>,
    ) -> Self {
        let pages = frames.div_ceil(PAGE).max(1);
        Self {
            path: path.to_owned(),
            sample_rate,
            channels,
            frames,
            pages: (0..pages).map(|_| ArcSwapOption::empty()).collect(),
            wanted: (0..pages).map(|_| AtomicU64::new(0)).collect(),
            backing: Mutex::new(backing),
            underruns,
            failed: AtomicBool::new(false),
        }
    }

    /// Streams an uncompressed file at `rate` from where it lies; `None` when it is not one.
    pub fn open_pcm(path: &Path, rate: u32, underruns: Arc<AtomicU64>) -> Option<Self> {
        let reader = scythe_decode::Reader::open(path).ok()??;
        if reader.sample_rate() != rate {
            return None;
        }
        let (channels, frames) = (reader.channels(), reader.frames());
        Some(Self::new(path, rate, channels, frames, Backing::Pcm(reader), underruns))
    }

    /// Streams a decoded-media cache entry (`header` bytes, then planar floats) of `path`.
    pub fn open_raw(
        path: &Path,
        entry: &Path,
        header: u64,
        (rate, channels, frames): (u32, usize, usize),
        underruns: Arc<AtomicU64>,
    ) -> Option<Self> {
        let file = std::fs::File::open(entry).ok()?;
        let backing = Backing::Raw { file, offset: header, entry: entry.to_owned() };
        Some(Self::new(path, rate, channels, frames, backing, underruns))
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Pages in memory now.
    pub fn resident(&self) -> usize {
        self.pages.iter().filter(|p| p.load().is_some()).count()
    }

    /// Page `k`, when it is in memory. Lock-free and never allocates.
    #[inline]
    pub fn page(&self, k: usize) -> Option<arc_swap::Guard<Option<Arc<Page>>>> {
        let g = self.pages.get(k)?.load();
        g.is_some().then_some(g)
    }

    /// Notes frames the audio thread needed and did not find.
    #[inline]
    pub fn underrun(&self) {
        self.underruns.fetch_add(1, Ordering::Relaxed);
    }

    /// Frames of page `k`.
    fn page_len(&self, k: usize) -> usize {
        (PAGE + 1).min(self.frames.saturating_sub(k * PAGE))
    }

    fn read_page(&self, k: usize) -> Result<Arc<Page>, MediaError> {
        let len = self.page_len(k);
        let mut channels = vec![vec![0.0f32; len]; self.channels];
        let mut backing = self.backing.lock().unwrap_or_else(|e| e.into_inner());
        backing.read(self.frames, k * PAGE, &mut channels).map_err(|e| match e {
            MediaError::Decode { message, .. } => MediaError::Decode { path: self.path.clone(), message },
            MediaError::Open { source, .. } => MediaError::Open { path: self.path.clone(), source },
            e => e,
        })?;
        Ok(Arc::new(Page { channels }))
    }

    /// Reads page `k` into memory unless it is there; answers it. Blocks: not for the audio
    /// thread.
    pub fn ensure(&self, k: usize) -> Option<arc_swap::Guard<Option<Arc<Page>>>> {
        let slot = self.pages.get(k)?;
        if let Some(w) = self.wanted.get(k) {
            w.store(clock(), Ordering::Relaxed);
        }
        if slot.load().is_none() {
            match self.read_page(k) {
                Ok(page) => {
                    slot.rcu(|old| old.clone().or_else(|| Some(page.clone())));
                }
                Err(e) if !self.failed.swap(true, Ordering::Relaxed) => {
                    eprintln!("streaming {}: {e}", self.path.display());
                }
                Err(_) => {}
            }
        }
        self.page(k)
    }

    /// Marks page `k` as wanted now and answers whether it is in memory.
    fn want(&self, k: usize, now: u64) -> bool {
        if let Some(w) = self.wanted.get(k) {
            w.store(now, Ordering::Relaxed);
        }
        self.pages.get(k).is_some_and(|p| p.load().is_some())
    }

    /// Takes out the pages nothing wanted since `before`, into `retired`.
    fn evict(&self, before: u64, retired: &mut Vec<Arc<Page>>) {
        for (slot, wanted) in self.pages.iter().zip(&self.wanted) {
            if wanted.load(Ordering::Relaxed) < before
                && slot.load().is_some()
                && let Some(page) = slot.swap(None)
            {
                retired.push(page);
            }
        }
    }

    /// Every frame, read from disk (slow: for worker threads).
    pub fn read_whole(&self) -> Result<AudioData, MediaError> {
        let mut channels = vec![Vec::with_capacity(self.frames); self.channels];
        self.for_each_chunk(1 << 20, |chunk| {
            for (dst, src) in channels.iter_mut().zip(chunk) {
                dst.extend_from_slice(src);
            }
        })?;
        Ok(AudioData { sample_rate: self.sample_rate, channels })
    }

    /// Calls `f` with consecutive frames from the start, `step` at a time (the last call may
    /// have fewer), without keeping them. Reads through a reader of its own, so the pages the
    /// playhead needs are not held up meanwhile.
    pub fn for_each_chunk(&self, step: usize, mut f: impl FnMut(&[Vec<f32>])) -> Result<(), MediaError> {
        let mut backing = self.backing.lock().unwrap_or_else(|e| e.into_inner()).reopen(&self.path)?;
        let mut chunk = vec![Vec::new(); self.channels];
        for from in (0..self.frames).step_by(step.max(1)) {
            let n = step.min(self.frames - from);
            chunk.iter_mut().for_each(|c: &mut Vec<f32>| c.resize(n, 0.0));
            backing.read(self.frames, from, &mut chunk)?;
            f(&chunk);
        }
        Ok(())
    }
}

/// The streamed files of a pool, for the prefetch thread to drop what nothing wants.
#[derive(Debug, Default)]
pub struct Streams {
    list: Mutex<Vec<Weak<StreamedAudio>>>,
    pub(crate) underruns: Arc<AtomicU64>,
    /// Woken when there is something to read now (a seek, a new file).
    waker: Mutex<Option<std::thread::Thread>>,
}

impl Streams {
    pub(crate) fn register(&self, s: &Arc<StreamedAudio>) {
        let mut list = self.list.lock().unwrap();
        list.retain(|w| w.strong_count() > 0);
        list.push(Arc::downgrade(s));
        drop(list);
        self.wake();
    }

    pub fn underruns(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }

    pub fn wake(&self) {
        if let Some(t) = self.waker.lock().unwrap().as_ref() {
            t.unpark();
        }
    }

    fn all(&self) -> Vec<Arc<StreamedAudio>> {
        self.list.lock().unwrap().iter().filter_map(Weak::upgrade).collect()
    }
}

/// What the prefetch thread needs of the engine: the graph that plays and where it plays.
pub struct Demand {
    pub graph: Arc<arc_swap::ArcSwap<crate::render::RenderGraph>>,
    pub transport: Arc<crate::engine::Transport>,
}

/// Reads ahead of the playhead and drops what is no longer wanted; see the module docs.
pub struct Prefetcher {
    demand: Demand,
    streams: Arc<Streams>,
    retired: Vec<Arc<Page>>,
    wanted: Vec<(Arc<StreamedAudio>, usize)>,
    keep: Duration,
}

impl Prefetcher {
    pub fn new(demand: Demand, streams: Arc<Streams>) -> Self {
        Self { demand, streams, retired: Vec::new(), wanted: Vec::new(), keep: KEEP }
    }

    /// Keeps pages nothing wants for `keep` instead of a few seconds.
    pub fn keep_for(&mut self, keep: Duration) {
        self.keep = keep;
    }

    /// The project frame spans to have in memory, the most urgent first.
    fn windows(&self) -> Vec<(i64, i64)> {
        let (pos, loop_range, sr) = self.demand.transport.stream_position();
        let sr = sr as f64;
        let (ahead, behind) = ((AHEAD * sr) as i64, (BEHIND * sr) as i64);
        let soon = (0.5 * sr) as i64;
        let mut w = vec![(pos, pos + soon)];
        if let Some((ls, le)) = loop_range.filter(|(ls, le)| le > ls) {
            if pos >= ls && pos < le {
                // Playback wraps to the loop start: what follows it is due once the end is.
                let left = ahead - (le - pos).min(ahead);
                w.push((pos, pos.saturating_add(ahead).min(le)));
                w.push((ls, ls + left.max(soon)));
            } else {
                w.push((pos, pos + ahead));
                w.push((ls, ls + soon));
            }
        } else {
            w.push((pos, pos + ahead));
        }
        w.push((pos - behind, pos));
        w
    }

    /// One round: reads the pages wanted soon, then drops the stale ones. Answers how many
    /// pages it read.
    pub fn tick(&mut self) -> usize {
        let graph = self.demand.graph.load_full();
        let now = clock();
        let mut read = 0;
        for (from, to) in self.windows() {
            self.wanted.clear();
            let wanted = &mut self.wanted;
            graph.stream_demand(from, to, &mut |s, a, b| {
                for k in a / PAGE..=(b / PAGE).min(s.pages.len() - 1) {
                    if !s.want(k, now) {
                        wanted.push((s.clone(), k));
                    }
                }
            });
            for (s, k) in self.wanted.drain(..) {
                if s.page(k).is_none() {
                    s.ensure(k);
                    read += 1;
                }
            }
        }
        let before = now.saturating_sub(self.keep.as_micros() as u64);
        for s in self.streams.all() {
            s.evict(before, &mut self.retired);
        }
        self.retired.retain(|p| Arc::strong_count(p) > 1);
        read
    }
}

/// The prefetch thread; stops when dropped.
pub struct PrefetchThread {
    stop: Arc<AtomicBool>,
    streams: Arc<Streams>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PrefetchThread {
    pub fn start(demand: Demand, streams: Arc<Streams>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let mut prefetcher = Prefetcher::new(demand, streams.clone());
        let s = stop.clone();
        let thread = std::thread::Builder::new()
            .name("scythe-stream".into())
            .spawn(move || {
                while !s.load(Ordering::Relaxed) {
                    prefetcher.tick();
                    // Nothing streams (yet): a new file wakes the thread.
                    let idle = prefetcher.streams.list.lock().unwrap().is_empty();
                    std::thread::park_timeout(if idle { Duration::from_secs(1) } else { TICK });
                }
            })
            .expect("spawn media streaming thread");
        *streams.waker.lock().unwrap() = Some(thread.thread().clone());
        Self { stop, streams, thread: Some(thread) }
    }
}

impl Drop for PrefetchThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let mut waker = self.streams.waker.lock().unwrap();
        if waker.as_ref().is_some_and(|t| self.thread.as_ref().is_some_and(|h| h.thread().id() == t.id())) {
            *waker = None;
        }
        drop(waker);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}
