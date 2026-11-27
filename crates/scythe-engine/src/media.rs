use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use scythe_core::Processing;
use scythe_core::render_settings::ResampleMode;

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("cannot open {path}: {source}")]
    Open { path: PathBuf, source: std::io::Error },
    #[error("unsupported or corrupt media {path}: {message}")]
    Decode { path: PathBuf, message: String },
    #[error("resampling failed: {0}")]
    Resample(String),
}

/// Decoded audio, planar, one `Vec` per channel.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioData {
    pub sample_rate: u32,
    pub channels: Vec<Vec<f32>>,
}

impl AudioData {
    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    pub fn duration(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }
}

/// Decodes a file the way a REAPER media item reads it.
pub fn decode_file(path: &Path) -> Result<AudioData, MediaError> {
    if crate::video::is_video_file(path) {
        return decode_with_ffmpeg(path).or_else(|_| decode(path, false));
    }
    decode_audio(path, false)
}

fn decode_audio(path: &Path, sampler: bool) -> Result<AudioData, MediaError> {
    match extension(path).as_deref() {
        Some("opus") => decode_opus(path),
        Some("wv") => decode_with_ffmpeg(path),
        Some("rpp") => decode_subproject(path),
        _ => {
            decode(path, sampler).or_else(|e| if scythe_decode::is_ogg_opus(path) { decode_opus(path) } else { Err(e) })
        }
    }
}

/// The proxy a subproject plays from: REAPER renders the project's master mix next to it as
/// `<file>-PROX`, a 32-bit float WAV at the subproject's sample rate.
pub fn subproject_proxy(path: &Path) -> PathBuf {
    let mut proxy = path.as_os_str().to_owned();
    proxy.push("-PROX");
    PathBuf::from(proxy)
}

/// A subproject (`RPP_PROJECT` source) plays its proxy, rendered first when it is missing, as
/// REAPER does on load. A proxy that exists is played as it is, even if the project changed
/// since: REAPER renders it again when the subproject is saved.
fn decode_subproject(path: &Path) -> Result<AudioData, MediaError> {
    let proxy = subproject_proxy(path);
    if !proxy.exists() {
        render_subproject(path)?;
    }
    decode(&proxy, false)
}

/// Renders the subproject at `path` to its proxy: the master mix from 0 to the project's end.
pub fn render_subproject(path: &Path) -> Result<(), MediaError> {
    static RENDERING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    let decode_err = |message: String| MediaError::Decode { path: path.to_owned(), message };
    let project = crate::upgrade::read_project(path).map_err(|e| decode_err(e.to_string()))?;
    let rate = project.sample_rate.unwrap_or(48_000);
    {
        let mut rendering = RENDERING.lock().unwrap();
        if rendering.iter().any(|p| p == path) {
            return Err(decode_err("the subproject contains itself".into()));
        }
        rendering.push(path.to_owned());
    }
    let pool = MediaPool::with_resample(scythe_core::render_settings::RenderSettings::from_project(&project).resample);
    for take in project.tracks.iter().flat_map(|t| &t.items).flat_map(|i| &i.takes) {
        if let Some(file) = take.source.file() {
            let _ = pool.load(&scythe_core::rpp::resolve_media_path(&project, file), rate);
        }
    }
    pool.prepare_project(&project);
    let range = scythe_core::TimeRange::new(0.0, project.length());
    let encoding = crate::bounce::Encoding::wav(crate::bounce::BitDepth::Float32);
    let result = crate::bounce::bounce(&project, &pool, range, rate, 2, encoding, &subproject_proxy(path), |_| {});
    RENDERING.lock().unwrap().retain(|p| p != path);
    result.map_err(|e| decode_err(format!("rendering the subproject: {e}")))
}

fn extension(path: &Path) -> Option<String> {
    path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase)
}

/// An Ogg Opus file decoded at 48 kHz the way REAPER plays it (`scythe_decode::decode_opus`).
fn decode_opus(path: &Path) -> Result<AudioData, MediaError> {
    from_decoded(path, scythe_decode::decode_opus(path))
}

/// The first audio stream of a video or WavPack file, decoded by the `ffmpeg` command-line tool.
/// REAPER reads video files with FFmpeg, which applies their edit lists (an AAC encoder's priming
/// samples left out); Symphonia does not. FFmpeg's WavPack decoder is lossless and matches
/// REAPER bit for bit, but it ignores a hybrid file's `.wvc` correction file, which REAPER applies.
fn decode_with_ffmpeg(path: &Path) -> Result<AudioData, MediaError> {
    let decode_err = |message: String| MediaError::Decode { path: path.to_owned(), message };
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let wav = std::env::temp_dir().join(format!("scythe-video-audio-{}-{n}.wav", std::process::id()));
    let output = crate::process::command("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-vn", "-c:a", "pcm_f32le", "-f", "wav"])
        .arg(&wav)
        .output()
        .map_err(|e| decode_err(format!("ffmpeg: {e}")));
    let decoded = output.and_then(|o| {
        if o.status.success() {
            decode(&wav, false)
        } else {
            Err(decode_err(String::from_utf8_lossy(&o.stderr).trim().to_owned()))
        }
    });
    let _ = std::fs::remove_file(&wav);
    decoded
}

/// Decodes a file the way ReaSamplOmatic5000 loads a sample: held to 16-bit range. MP3 plays
/// gapless, as in a media item.
pub fn decode_sample(path: &Path) -> Result<AudioData, MediaError> {
    decode_audio(path, true)
}

fn decode(path: &Path, sampler: bool) -> Result<AudioData, MediaError> {
    from_decoded(path, scythe_decode::decode(path, sampler))
}

fn from_decoded(
    path: &Path,
    decoded: Result<scythe_decode::Audio, scythe_decode::Error>,
) -> Result<AudioData, MediaError> {
    match decoded {
        Ok(audio) => Ok(AudioData { sample_rate: audio.sample_rate, channels: audio.channels }),
        Err(scythe_decode::Error::Open(source)) => Err(MediaError::Open { path: path.to_owned(), source }),
        Err(scythe_decode::Error::Decode(message)) => Err(MediaError::Decode { path: path.to_owned(), message }),
    }
}

/// Sample-rate conversion with REAPER's render default, the 192-point sinc.
pub fn resample(data: &AudioData, target_rate: u32) -> Result<AudioData, MediaError> {
    resample_with(data, target_rate, ResampleMode::default())
}

/// Sample-rate conversion the way REAPER's resample `mode` does it, measured from its renders
/// of impulses. Output frame `j` reads the input at `j * from / to`, so converted media stays
/// aligned with the original timeline.
pub fn resample_with(data: &AudioData, target_rate: u32, mode: ResampleMode) -> Result<AudioData, MediaError> {
    if data.sample_rate == target_rate || data.frames() == 0 {
        return Ok(AudioData { sample_rate: target_rate, channels: data.channels.clone() });
    }
    resample_rate(data, data.sample_rate as f64, target_rate, mode)
}
/// Converts `data` as if it ran at `from` Hz to `target_rate`: a take's rate change without
/// pitch preservation is a conversion from its file's rate times the play rate, with the same
/// resampler (REAPER's renders at play rates 0.5, 0.9 and 1.5 null against this).
pub fn resample_rate(
    data: &AudioData,
    from: f64,
    target_rate: u32,
    mode: ResampleMode,
) -> Result<AudioData, MediaError> {
    resample_parts(data, from, target_rate, mode, None)
}

/// How far around its position an output frame of `mode` reads the input, when that is a few
/// frames rather than the whole signal before it.
fn local_reach(mode: ResampleMode) -> Option<usize> {
    match mode {
        ResampleMode::Sinc { half, .. } => Some(half as usize + 1),
        ResampleMode::Linear => Some(2),
        ResampleMode::Point => Some(1),
        ResampleMode::LinearIir { .. } | ResampleMode::R8brain => None,
    }
}

/// Converts one channel's output frames from the given one on into the slice.
type FillRange<'a> = dyn Fn(&[f32], u64, &mut [f32]) + Sync + 'a;

/// [`resample_rate`] of input that holds the signal only in the frames `parts` names (the last
/// reaching the input's end when the flag says so) and silence elsewhere: only output frames
/// that read nothing but those are converted, the rest stay silent. `parts` needs a mode with a
/// [`local_reach`].
fn resample_parts(
    data: &AudioData,
    from: f64,
    target_rate: u32,
    mode: ResampleMode,
    parts: Option<(&[std::ops::Range<usize>], bool)>,
) -> Result<AudioData, MediaError> {
    if from.is_nan() || from <= 0.0 || target_rate == 0 {
        return Err(MediaError::Resample("zero sample rate".into()));
    }
    // Rates that are not whole numbers become a ratio of scaled integers, exact to well under a
    // sample over hours.
    let scale = if (from - from.round()).abs() < 1e-6 { 1 } else { 100_000 };
    let r8_from = if scale == 1 { from.round() } else { from };
    let (from, to) = ((from * scale as f64).round() as u64, target_rate as u64 * scale);
    let unit = gcd(from, to);
    let (from, to) = (from / unit, to / unit);
    if from == to || data.frames() == 0 {
        return Ok(AudioData { sample_rate: target_rate, channels: data.channels.clone() });
    }
    let out_frames = (data.frames() as f64 * to as f64 / from as f64).round() as usize;
    let ranges: Vec<std::ops::Range<usize>> = match parts {
        None => std::iter::once(0..out_frames).collect(),
        Some((read, to_end)) => {
            let reach = local_reach(mode).ok_or_else(|| MediaError::Resample("not a local resampler".into()))?;
            read.iter()
                .map(|r| {
                    let lo = if r.start == 0 { 0 } else { r.start + reach };
                    let hi = if to_end && r.end >= data.frames() {
                        out_frames
                    } else {
                        (r.end.saturating_sub(reach) as u64 * to / from) as usize
                    };
                    (lo as u64 * to).div_ceil(from) as usize..hi.min(out_frames)
                })
                .filter(|r| !r.is_empty())
                .collect()
        }
    };
    let step = from as f64 / to as f64;
    let each = |fill: &FillRange<'_>| -> Vec<Vec<f32>> {
        data.channels
            .iter()
            .map(|ch| {
                let mut out = vec![0.0; out_frames];
                for r in &ranges {
                    fill(ch, r.start as u64, &mut out[r.clone()]);
                }
                out
            })
            .collect()
    };
    let channels = match mode {
        ResampleMode::Sinc { half, tabled } => {
            let kernel = SincKernel::new(step, half as usize, tabled);
            let phases = PhaseTable::new(&kernel, from, to);
            each(&|ch, start, out| phases.convert_range(&kernel, ch, from, to, start, out))
        }
        ResampleMode::R8brain => data
            .channels
            .iter()
            .map(|ch| crate::r8brain::convert(ch, r8_from, target_rate as f64, out_frames))
            .collect(),
        // The frame before the read position, so a position landing exactly on a frame reads the
        // one before it.
        ResampleMode::Point => each(&|ch, start, out| {
            for (j, s) in (start..).zip(out.iter_mut()) {
                *s = ch.get((j * from).div_ceil(to).saturating_sub(1) as usize).copied().unwrap_or(0.0);
            }
        }),
        ResampleMode::Linear => each(&|ch, start, out| linear_into(ch, from, to, start, out)),
        ResampleMode::LinearIir { stages } => {
            // A 2-pole low-pass at 0.693 (one stage) or 0.792 (two stages) of the lower Nyquist
            // frequency, run at the higher of the two rates.
            let fraction = if stages > 1 { 0.792 } else { 0.693 };
            let w = std::f64::consts::PI * fraction * from.min(to) as f64 / from.max(to) as f64;
            let filter = |x: &mut [f64]| {
                for _ in 0..stages.max(1) {
                    lowpass(x, w);
                }
            };
            data.channels
                .iter()
                .map(|ch| {
                    if from < to {
                        let mut y: Vec<f64> = linear(ch, from, to, out_frames).into_iter().map(f64::from).collect();
                        filter(&mut y);
                        y.into_iter().map(|v| v as f32).collect()
                    } else {
                        let mut x: Vec<f64> = ch.iter().map(|&v| v as f64).collect();
                        filter(&mut x);
                        let x: Vec<f32> = x.into_iter().map(|v| v as f32).collect();
                        linear(&x, from, to, out_frames)
                    }
                })
                .collect()
        }
    };
    Ok(AudioData { sample_rate: target_rate, channels })
}

fn linear(input: &[f32], from: u64, to: u64, frames: usize) -> Vec<f32> {
    let mut out = vec![0.0; frames];
    linear_into(input, from, to, 0, &mut out);
    out
}

fn linear_into(input: &[f32], from: u64, to: u64, start: u64, out: &mut [f32]) {
    let at = |i: u64| input.get(i as usize).copied().unwrap_or(0.0) as f64;
    for (j, s) in (start..).zip(out.iter_mut()) {
        let (i, rem) = (j * from / to, j * from % to);
        let f = rem as f64 / to as f64;
        *s = (at(i) * (1.0 - f) + at(i + 1) * f) as f32;
    }
}
/// RBJ low-pass biquad with a Q of 0.707, in place.
fn lowpass(x: &mut [f64], w: f64) {
    let (sin, cos) = w.sin_cos();
    let alpha = sin / (2.0 * 0.707);
    let a0 = 1.0 + alpha;
    let b0 = (1.0 - cos) / 2.0 / a0;
    let (b1, b2) = (2.0 * b0, b0);
    let (a1, a2) = (-2.0 * cos / a0, (1.0 - alpha) / a0);
    let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
    for v in x {
        let y = b0 * *v + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
        (x2, x1, y2, y1) = (x1, *v, y1, y);
        *v = y;
    }
}

/// REAPER's sinc resamplers: a Blackman-Harris window over `half` input frames each side, cut
/// off at the input's Nyquist frequency or 1/1.03 of the output's. The 16-, 64- and 192-point
/// kernels are read from a table of 32 steps per input frame with linear interpolation; the
/// longer ones are computed exactly.
pub(crate) struct SincKernel {
    half: usize,
    cutoff: f64,
    /// The kernel from its centre outwards, `OVERSAMPLE` steps per input frame.
    table: Option<Vec<f64>>,
}

impl SincKernel {
    const OVERSAMPLE: usize = 32;

    /// A kernel for reading the input `step` frames apart.
    pub(crate) fn new(step: f64, half: usize, tabled: bool) -> Self {
        let cutoff = if step > 1.0 { 1.0 / (step * 1.03) } else { 1.0 };
        let mut kernel = Self { half, cutoff, table: None };
        if tabled {
            let steps = half * Self::OVERSAMPLE;
            let table = (0..=steps + 1)
                .map(|q| if q >= steps { 0.0 } else { kernel.exact(q as f64 / Self::OVERSAMPLE as f64) });
            kernel.table = Some(table.collect());
        }
        kernel
    }

    fn exact(&self, x: f64) -> f64 {
        use std::f64::consts::PI;
        let u = x / self.half as f64;
        if u.abs() >= 1.0 {
            return 0.0;
        }
        let window =
            0.35875 + 0.48829 * (PI * u).cos() + 0.14128 * (2.0 * PI * u).cos() + 0.01168 * (3.0 * PI * u).cos();
        let sinc = if x == 0.0 { 1.0 } else { (PI * self.cutoff * x).sin() / (PI * self.cutoff * x) };
        self.cutoff * sinc * window
    }

    fn tap(&self, distance: f64) -> f64 {
        let Some(table) = &self.table else { return self.exact(distance) };
        let t = distance.abs() * Self::OVERSAMPLE as f64;
        let lo = t as usize;
        if lo + 1 >= table.len() {
            return 0.0;
        }
        let f = t - lo as f64;
        table[lo] * (1.0 - f) + table[lo + 1] * f
    }

    /// The input frames read for position `base + frac` and their weights.
    fn taps(&self, frac: f64, weights: &mut Vec<f64>) {
        weights.clear();
        weights.extend((1 - self.half as i64..=self.half as i64).map(|k| self.tap(frac - k as f64)));
    }

    pub(crate) fn sample(&self, input: &[f32], pos: f64) -> f32 {
        let base = pos.floor() as i64;
        let first = (base - self.half as i64 + 1).max(0);
        let last = (base + self.half as i64).min(input.len() as i64 - 1);
        let mut acc = 0.0f64;
        for idx in first..=last {
            acc += input[idx as usize] as f64 * self.tap(pos - idx as f64);
        }
        acc as f32
    }
}

/// Kernel weights for every fractional position a conversion from `from` to `to` Hz visits,
/// when there are few enough of them to keep.
struct PhaseTable {
    /// `from / gcd`-spaced phases, `2 * half` weights each; empty when computed per sample.
    weights: Vec<f64>,
    unit: u64,
}

impl PhaseTable {
    const MAX_WEIGHTS: u64 = 1 << 22;

    fn new(kernel: &SincKernel, from: u64, to: u64) -> Self {
        let unit = gcd(from, to);
        let phases = to / unit;
        if phases * 2 * kernel.half as u64 > Self::MAX_WEIGHTS {
            return Self { weights: Vec::new(), unit };
        }
        let mut weights = Vec::with_capacity((phases as usize) * 2 * kernel.half);
        let mut row = Vec::new();
        for p in 0..phases {
            kernel.taps((p * unit) as f64 / to as f64, &mut row);
            weights.extend_from_slice(&row);
        }
        Self { weights, unit }
    }

    #[cfg(test)]
    fn convert(&self, kernel: &SincKernel, input: &[f32], from: u64, to: u64, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames];
        self.convert_range(kernel, input, from, to, 0, &mut out);
        out
    }

    /// Output frames `start..` into `out`, in chunks on every core.
    fn convert_range(&self, kernel: &SincKernel, input: &[f32], from: u64, to: u64, start: u64, out: &mut [f32]) {
        use rayon::prelude::*;
        const CHUNK: usize = 1 << 16;
        let block = self.lane_block(kernel, from, to).map_or(1, |(lanes, period)| lanes * period as usize);
        let chunk = (CHUNK / block).max(1) * block;
        out.par_chunks_mut(chunk).enumerate().for_each(|(i, chunk_out)| {
            self.convert_into(kernel, input, from, to, start + (i * chunk) as u64, chunk_out);
        });
    }

    /// How many frames [`Self::convert_lanes`] converts at once, and how far apart they are:
    /// `period` frames apart read the same kernel row, so a block is `lanes * period` frames.
    fn lane_block(&self, kernel: &SincKernel, from: u64, to: u64) -> Option<(usize, u64)> {
        const MAX_PERIOD: u64 = 8192;
        if self.weights.is_empty() {
            return None;
        }
        let rows = to / self.unit;
        let period = rows * (2 * kernel.half as u64).div_ceil(rows);
        let lanes = if has_avx2() { 32 } else { 16 };
        (period <= MAX_PERIOD && period * from / to <= MAX_PERIOD).then_some((lanes, period))
    }

    /// Output frames `start..` into `out`: whole blocks of [`Self::lane_block`] where they read
    /// only the input, the rest four frames at a time.
    fn convert_into(&self, kernel: &SincKernel, input: &[f32], from: u64, to: u64, start: u64, out: &mut [f32]) {
        let mut at = 0;
        if let Some((lanes, period)) = self.lane_block(kernel, from, to) {
            let block = lanes * period as usize;
            let mut columns = Vec::new();
            while at + block <= out.len() {
                let j = start + at as u64;
                let first = (j * from / to) as i64 - kernel.half as i64 + 1;
                let last = ((j + block as u64 - 1) * from / to) as i64 + kernel.half as i64;
                let target = &mut out[at..at + block];
                if first >= 0 && last < input.len() as i64 {
                    self.convert_lanes(kernel, input, from, to, j, period, lanes, &mut columns, target);
                } else {
                    self.convert_quads(kernel, input, from, to, j, target);
                }
                at += block;
            }
        }
        self.convert_quads(kernel, input, from, to, start + at as u64, &mut out[at..]);
    }

    /// One block of `lanes * period` output frames from `j` on, every frame's taps inside the
    /// input. Frame `j + p + l * period` is lane `l` of row `p`: the lanes of a row share its
    /// kernel weights and read inputs `l * period * from / to` apart, which `columns` lays side
    /// by side so a lane is a vector element. Each lane adds its taps in the order the other
    /// paths do, with the same products, so the samples are the same to the bit.
    #[allow(clippy::too_many_arguments)]
    fn convert_lanes(
        &self,
        kernel: &SincKernel,
        input: &[f32],
        from: u64,
        to: u64,
        j: u64,
        period: u64,
        lanes: usize,
        columns: &mut Vec<f64>,
        out: &mut [f32],
    ) {
        #[cfg(target_arch = "x86_64")]
        if lanes == 32 {
            // SAFETY: `lane_block` picks 32 lanes only where the CPU has AVX2.
            return unsafe { lanes_avx2(self, kernel, input, from, to, j, period, columns, out) };
        }
        debug_assert_eq!(lanes, 16);
        lanes_portable::<16>(self, kernel, input, from, to, j, period, columns, out);
    }

    /// Output frames `start..` into `out`. Away from the input's ends, frames go four at a
    /// time with an accumulator each: every sum still adds its taps in order, so the samples
    /// match converting one frame at a time, without each addition waiting on the last.
    fn convert_quads(&self, kernel: &SincKernel, input: &[f32], from: u64, to: u64, start: u64, out: &mut [f32]) {
        let width = 2 * kernel.half;
        let place = |j: u64| ((j * from / to) as i64 - kernel.half as i64 + 1, j * from % to);
        let row = |rem: u64| &self.weights[(rem / self.unit) as usize * width..][..width];
        let one = |j: u64| {
            let (first, rem) = place(j);
            if self.weights.is_empty() {
                return kernel.sample(input, (first + kernel.half as i64 - 1) as f64 + rem as f64 / to as f64);
            }
            let row = row(rem);
            let lo = (-first).max(0) as usize;
            let hi = (input.len() as i64 - first).clamp(0, width as i64) as usize;
            let mut acc = 0.0f64;
            for k in lo..hi {
                acc += input[(first + k as i64) as usize] as f64 * row[k];
            }
            acc as f32
        };
        let inside = |(first, _): (i64, u64)| first >= 0 && first as usize + width <= input.len();
        // Each input frame is read by many output frames; widening it once is cheaper.
        let span = place(start).0.clamp(0, input.len() as i64) as usize
            ..(place(start + out.len() as u64).0 + width as i64).clamp(0, input.len() as i64) as usize;
        let wide: Vec<f64> = input[span.clone()].iter().map(|&x| x as f64).collect();
        let mut j = start;
        let (quads, rest) = out.as_chunks_mut::<4>();
        for quad in quads {
            let places: [(i64, u64); 4] = std::array::from_fn(|l| place(j + l as u64));
            if self.weights.is_empty() || !places.into_iter().all(inside) {
                for (l, s) in quad.iter_mut().enumerate() {
                    *s = one(j + l as u64);
                }
            } else {
                let [r0, r1, r2, r3] = places.map(|(_, rem)| row(rem));
                let [x0, x1, x2, x3] = places.map(|(first, _)| &wide[first as usize - span.start..][..width]);
                let (mut a0, mut a1, mut a2, mut a3) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
                for k in 0..width {
                    a0 += x0[k] * r0[k];
                    a1 += x1[k] * r1[k];
                    a2 += x2[k] * r2[k];
                    a3 += x3[k] * r3[k];
                }
                *quad = [a0 as f32, a1 as f32, a2 as f32, a3 as f32];
            }
            j += 4;
        }
        for s in rest {
            *s = one(j);
            j += 1;
        }
    }
}

fn has_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    return std::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

#[cfg(target_arch = "x86_64")]
#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "avx2")]
unsafe fn lanes_avx2(
    table: &PhaseTable,
    kernel: &SincKernel,
    input: &[f32],
    from: u64,
    to: u64,
    j: u64,
    period: u64,
    columns: &mut Vec<f64>,
    out: &mut [f32],
) {
    lanes_portable::<32>(table, kernel, input, from, to, j, period, columns, out);
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn lanes_portable<const L: usize>(
    table: &PhaseTable,
    kernel: &SincKernel,
    input: &[f32],
    from: u64,
    to: u64,
    j: u64,
    period: u64,
    columns: &mut Vec<f64>,
    out: &mut [f32],
) {
    let width = 2 * kernel.half;
    let first = |j: u64| (j * from / to) as usize + 1 - kernel.half;
    let base = first(j);
    let stride = (period * from / to) as usize;
    let rows = first(j + period - 1) - base + width;
    columns.clear();
    columns.extend((0..rows).flat_map(|m| (0..L).map(move |l| input[base + m + l * stride] as f64)));
    let columns = columns.as_chunks::<L>().0;
    for p in 0..period {
        let at = j + p;
        let rem = at * from % to;
        let weights = &table.weights[(rem / table.unit) as usize * width..][..width];
        let x = &columns[first(at) - base..][..width];
        let mut acc = [0.0f64; L];
        for (x, &w) in x.iter().zip(weights) {
            for l in 0..L {
                acc[l] += x[l] * w;
            }
        }
        for (l, a) in acc.into_iter().enumerate() {
            out[p as usize + l * period as usize] = a as f32;
        }
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Reads `frames` output frames from `input`, `step` input frames apart (band-limited).
pub(crate) fn resample_by_step(input: &[f32], step: f64, frames: usize) -> Vec<f32> {
    let kernel = SincKernel::new(step, 96, true);
    (0..frames).map(|i| kernel.sample(input, i as f64 * step)).collect()
}

/// Min/max envelope of the channel-summed signal, used for waveform drawing.
#[derive(Debug, Clone, PartialEq)]
pub struct Peaks {
    pub frames_per_peak: usize,
    pub min: Vec<f32>,
    pub max: Vec<f32>,
    /// `min` and `max` over 2, 4, 8 … peaks, so a range spanning many peaks (a zoomed-out
    /// waveform reads thousands per pixel column) takes a few reads rather than all of them.
    coarser: Vec<(Vec<f32>, Vec<f32>)>,
}

impl Peaks {
    pub const DEFAULT_RESOLUTION: usize = 256;

    pub fn compute(data: &AudioData, frames_per_peak: usize) -> Self {
        let mut peaks = PeaksBuilder::new(frames_per_peak, data.channels.len(), data.frames());
        peaks.push(&data.channels);
        peaks.finish()
    }

    /// Min/max over the frame range `[from, to)` of the source.
    pub fn range(&self, from: f64, to: f64) -> (f32, f32) {
        let a = (from / self.frames_per_peak as f64).floor().max(0.0) as usize;
        let b = ((to / self.frames_per_peak as f64).ceil() as usize).min(self.min.len());
        if a >= b {
            return (0.0, 0.0);
        }
        // Peaks at the ends of the range one by one, the whole pairs between them from the
        // next level up.
        let (mut a, mut b) = (a, b);
        let (mut lo, mut hi) = (0f32, 0f32);
        let mut level = 0;
        while a < b {
            let (mins, maxs) = if level == 0 {
                (&self.min, &self.max)
            } else {
                (&self.coarser[level - 1].0, &self.coarser[level - 1].1)
            };
            if a % 2 == 1 {
                lo = lo.min(mins[a]);
                hi = hi.max(maxs[a]);
                a += 1;
            }
            if b % 2 == 1 && a < b {
                b -= 1;
                lo = lo.min(mins[b]);
                hi = hi.max(maxs[b]);
            }
            if a >= b {
                break;
            }
            if level == self.coarser.len() {
                lo = mins[a..b].iter().copied().fold(lo, f32::min);
                hi = maxs[a..b].iter().copied().fold(hi, f32::max);
                break;
            }
            a /= 2;
            b /= 2;
            level += 1;
        }
        (lo, hi)
    }
}

/// [`Peaks`] computed from consecutive chunks of the audio, each a whole number of peaks long
/// but the last, so a streamed file need not be in memory at once.
struct PeaksBuilder {
    frames_per_peak: usize,
    scale: f32,
    min: Vec<f32>,
    max: Vec<f32>,
    sum: Vec<f32>,
}

impl PeaksBuilder {
    fn new(frames_per_peak: usize, channels: usize, frames: usize) -> Self {
        let n = frames.div_ceil(frames_per_peak);
        Self {
            frames_per_peak,
            scale: 1.0 / channels.max(1) as f32,
            min: Vec::with_capacity(n),
            max: Vec::with_capacity(n),
            sum: vec![0f32; frames_per_peak.min(frames)],
        }
    }

    fn push(&mut self, channels: &[Vec<f32>]) {
        let (frames, fpp, scale) = (channels.first().map_or(0, Vec::len), self.frames_per_peak, self.scale);
        for block in 0..frames.div_ceil(fpp) {
            let (from, to) = (block * fpp, ((block + 1) * fpp).min(frames));
            let sum = &mut self.sum[..to - from];
            if let Some((first, rest)) = channels.split_first() {
                sum.copy_from_slice(&first[from..to]);
                for c in rest {
                    sum.iter_mut().zip(&c[from..to]).for_each(|(s, x)| *s += x);
                }
            }
            let (mut lo, mut hi) = (0f32, 0f32);
            for &s in sum.iter() {
                lo = lo.min(s * scale);
                hi = hi.max(s * scale);
            }
            self.min.push(lo);
            self.max.push(hi);
        }
    }

    fn finish(self) -> Peaks {
        let (min, max) = (self.min, self.max);
        let mut coarser: Vec<(Vec<f32>, Vec<f32>)> = Vec::new();
        loop {
            let (lo, hi) = coarser.last().map_or((&min, &max), |(l, h)| (l, h));
            if lo.len() <= 1 {
                break;
            }
            let halve =
                |v: &[f32], f: fn(f32, f32) -> f32| v.chunks(2).map(|p| p.iter().copied().fold(p[0], f)).collect();
            let level = (halve(lo, f32::min), halve(hi, f32::max));
            coarser.push(level);
        }
        Peaks { frames_per_peak: self.frames_per_peak, min, max, coarser }
    }
}

/// A file at the engine's sample rate, ready for the audio thread: decoded into memory, or
/// streamed from disk while it plays.
#[derive(Debug)]
pub struct Media {
    pub path: PathBuf,
    pub source_rate: u32,
    body: Body,
    /// Only the parts a render reads were decoded: the rest is silent, and the audio may end
    /// before the file does.
    pub partial: bool,
    /// The spans (seconds) decoded when `partial`.
    spans: Vec<(f64, f64)>,
    peaks: std::sync::OnceLock<Peaks>,
    peaks_started: std::sync::atomic::AtomicBool,
}

#[derive(Debug)]
enum Body {
    Memory(Arc<AudioData>),
    Stream(Arc<crate::stream::StreamedAudio>),
}

impl Media {
    pub fn new(path: PathBuf, source_rate: u32, audio: Arc<AudioData>) -> Self {
        Self::with_body(path, source_rate, Body::Memory(audio))
    }

    fn with_body(path: PathBuf, source_rate: u32, body: Body) -> Self {
        Self {
            path,
            source_rate,
            body,
            partial: false,
            spans: Vec::new(),
            peaks: std::sync::OnceLock::new(),
            peaks_started: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The audio, when it is decoded into memory.
    pub fn audio(&self) -> Option<&Arc<AudioData>> {
        match &self.body {
            Body::Memory(a) => Some(a),
            Body::Stream(_) => None,
        }
    }

    /// The file streamed from disk, when it is.
    pub fn stream(&self) -> Option<&Arc<crate::stream::StreamedAudio>> {
        match &self.body {
            Body::Memory(_) => None,
            Body::Stream(s) => Some(s),
        }
    }

    /// Every frame in memory: the audio when it is there, else read from disk (slow; for worker
    /// threads, and not kept).
    pub fn whole(&self) -> Result<Arc<AudioData>, MediaError> {
        match &self.body {
            Body::Memory(a) => Ok(a.clone()),
            Body::Stream(s) => s.read_whole().map(Arc::new),
        }
    }

    /// The engine's rate, which the audio runs at.
    pub fn sample_rate(&self) -> u32 {
        match &self.body {
            Body::Memory(a) => a.sample_rate,
            Body::Stream(s) => s.sample_rate(),
        }
    }

    pub fn frames(&self) -> usize {
        match &self.body {
            Body::Memory(a) => a.frames(),
            Body::Stream(s) => s.frames(),
        }
    }

    pub fn channel_count(&self) -> usize {
        match &self.body {
            Body::Memory(a) => a.channels.len(),
            Body::Stream(s) => s.channels(),
        }
    }

    pub fn duration(&self) -> f64 {
        self.frames() as f64 / self.sample_rate().max(1) as f64
    }

    /// Whether every one of `spans` (seconds) was decoded.
    fn holds(&self, spans: &[(f64, f64)]) -> bool {
        !self.partial
            || spans.iter().filter(|(a, b)| b > a).all(|&(a, b)| self.spans.iter().any(|&(c, d)| c <= a && b <= d))
    }

    /// The waveform, computed on first use (slow for a long file; the loaders compute it on
    /// their own threads once the audio is ready).
    pub fn peaks(&self) -> &Peaks {
        self.peaks.get_or_init(|| match &self.body {
            Body::Memory(a) => Peaks::compute(a, Peaks::DEFAULT_RESOLUTION),
            Body::Stream(s) => {
                let mut peaks = PeaksBuilder::new(Peaks::DEFAULT_RESOLUTION, s.channels(), s.frames());
                if let Err(e) = s.for_each_chunk(Peaks::DEFAULT_RESOLUTION << 12, |c| peaks.push(c)) {
                    eprintln!("waveform of {}: {e}", self.path.display());
                }
                peaks.finish()
            }
        })
    }

    /// The waveform once computed.
    pub fn peaks_ready(&self) -> Option<&Peaks> {
        self.peaks.get()
    }
}

#[derive(Debug, Clone)]
pub enum MediaState {
    Ready(Arc<Media>),
    Failed(String),
}

/// Files that take less memory than this decoded stay in memory rather than stream.
pub const STREAM_MIN_BYTES: u64 = 1 << 20;

/// The threads media decodes and converts on: one core is left free and they run at a lower
/// priority, so loading a set while it plays leaves the audio and the UI their time.
fn media_threads() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        rayon::ThreadPoolBuilder::new()
            .num_threads(cores.saturating_sub(1).max(1))
            .thread_name(|i| format!("scythe-media-{i}"))
            // Per thread on Linux and Windows; on macOS `setpriority` would lower the whole
            // process. On Windows a set loading at normal priority on every core but one kept
            // WASAPI's capture thread from reading in time ("buffer underrun or overrun").
            .start_handler(|_| {
                #[cfg(target_os = "linux")]
                unsafe {
                    libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                }
                #[cfg(windows)]
                unsafe {
                    use windows_sys::Win32::System::Threading::{
                        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                    };
                    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
            })
            .build()
            .expect("spawn media threads")
    })
}

/// Decoded media keyed by path. Decoding is slow, so `load` is meant for worker threads; the
/// audio thread only ever sees the audio, or the pages of a streamed file, handed over in a
/// render graph.
#[derive(Debug, Default)]
pub struct MediaPool {
    entries: Mutex<HashMap<PathBuf, MediaState>>,
    /// Each entry's file as it was when read, to notice it written anew under the same name.
    stamps: Mutex<HashMap<PathBuf, Stamp>>,
    /// Stretched, pitch-shifted or rate-changed copies, keyed by file and `Processing::key`.
    processed: Mutex<HashMap<ProcessedKey, Arc<AudioData>>>,
    /// Takes with stretch markers or a pitch envelope, rendered for their item, keyed by file
    /// and `Warp::key`.
    warped: Mutex<HashMap<(PathBuf, u64), Arc<AudioData>>>,
    /// How files at another rate are converted to the engine's, and how takes play at another
    /// rate without keeping their pitch.
    resample: ResampleMode,
    /// Where decoded and converted files are kept between sessions, when they are.
    disk: Option<crate::media_cache::DiskCache>,
    /// Waveforms are computed on the media threads as files load, for a window drawing them.
    background_peaks: bool,
    /// Called when a waveform computed on the media threads is ready, for a window to draw it.
    peaks_waker: Mutex<Option<PeaksWaker>>,
    /// Files at least this many bytes decoded are streamed from disk as they play instead of
    /// decoded into memory; 0 while nothing streams.
    stream_min: std::sync::atomic::AtomicU64,
    streams: Arc<crate::stream::Streams>,
    /// The project time partly decoded files were read for (`load_for_render`); `None` while
    /// every file is whole.
    window: Mutex<Option<Vec<(f64, f64)>>>,
}

/// What [`MediaPool::set_peaks_waker`] calls.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

struct PeaksWaker(Wake);

impl std::fmt::Debug for PeaksWaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PeaksWaker")
    }
}

type ProcessedKey = (PathBuf, (u64, u64, u64, i32));

/// A file's modification time and size; `None` while it does not exist.
type Stamp = Option<(std::time::SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len()))
}

impl MediaPool {
    /// A pool converting media with `mode`: the project's render mode for renders, the playback
    /// mode for playback.
    pub fn with_resample(mode: ResampleMode) -> Self {
        Self { resample: mode, ..Self::default() }
    }

    /// Keeps decoded and converted files in `cache`, and reads them from there when they have
    /// not changed: for the pools a session plays from, not for renders or tests.
    pub fn with_disk_cache(mut self, cache: Option<crate::media_cache::DiskCache>) -> Self {
        self.disk = cache;
        self
    }

    /// Streams long files from disk as they play, from now on: for the pool a session plays
    /// from. Uncompressed files at the engine's rate stream from where they lie, others from
    /// their entry in the disk cache (decoded once).
    pub fn set_streaming(&self, on: bool) {
        self.set_stream_min_bytes(if on { STREAM_MIN_BYTES } else { 0 });
    }

    /// Streams the files that take at least `bytes` decoded, from now on; 0 streams none.
    pub fn set_stream_min_bytes(&self, bytes: u64) {
        self.stream_min.store(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn streams(&self) -> &Arc<crate::stream::Streams> {
        &self.streams
    }

    /// The file streamed from disk, when that is what `path` plays from: from where it lies,
    /// or from its disk cache `entry`.
    fn open_stream(&self, path: &Path, rate: u32, entry: Option<&Path>) -> Option<Media> {
        use crate::stream::StreamedAudio;
        if crate::video::is_video_file(path) {
            return None;
        }
        let min = self.stream_min.load(std::sync::atomic::Ordering::Relaxed);
        let big = |frames: usize, channels: usize| (frames * channels * 4) as u64 >= min;
        let underruns = self.streams.underruns.clone();
        if let Some(s) = StreamedAudio::open_pcm(path, rate, underruns.clone()) {
            return big(s.frames(), s.channels())
                .then(|| Media::with_body(path.to_owned(), rate, Body::Stream(Arc::new(s))));
        }
        let entry = entry?;
        let header = self.disk.as_ref()?.header(entry)?;
        if header.rate != rate || !big(header.frames, header.channels) {
            return None;
        }
        let s = StreamedAudio::open_raw(
            path,
            entry,
            crate::media_cache::HEADER,
            (rate, header.channels, header.frames),
            underruns,
        )?;
        Some(Media::with_body(path.to_owned(), header.source_rate, Body::Stream(Arc::new(s))))
    }

    /// Computes each file's waveform on the media threads once its audio is ready.
    pub fn with_background_peaks(mut self) -> Self {
        self.background_peaks = true;
        self
    }

    /// Calls `wake` each time a waveform computed on the media threads is ready.
    pub fn set_peaks_waker(&self, wake: Wake) {
        *self.peaks_waker.lock().unwrap() = Some(PeaksWaker(wake));
    }

    /// The waveform of `media` once computed; until then it is computed on the media threads
    /// (once), and the waker called when it is ready.
    pub fn peaks_of<'m>(&self, media: &'m Arc<Media>) -> Option<&'m Peaks> {
        let ready = media.peaks_ready();
        if ready.is_none() {
            self.compute_peaks(media);
        }
        ready
    }

    fn compute_peaks(&self, media: &Arc<Media>) {
        if media.peaks_started.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let media = media.clone();
        let wake = self.peaks_waker.lock().unwrap().as_ref().map(|w| w.0.clone());
        media_threads().spawn(move || {
            media.peaks();
            if let Some(wake) = wake {
                wake();
            }
        });
    }

    pub fn resample_mode(&self) -> ResampleMode {
        self.resample
    }

    /// The copy of `path` that went through `processing`, once prepared. It runs on its own time
    /// axis, `processing.length_ratio()` times the source's, at the engine's rate.
    pub fn processed(&self, path: &Path, processing: &Processing) -> Option<Arc<AudioData>> {
        self.processed.lock().unwrap().get(&(path.to_owned(), processing.key())).cloned()
    }

    /// Computes the processed copy (slow; for worker threads). `None` until the file is loaded.
    pub fn prepare_processed(&self, path: &Path, processing: &Processing) -> Option<Arc<AudioData>> {
        if let Some(done) = self.processed(path, processing) {
            return Some(done);
        }
        let base = self.ready(path).filter(|m| !m.partial)?;
        let rate = base.sample_rate();
        let audio = media_threads().install(|| {
            if processing.shifts() {
                let shifted = crate::stretch::apply(&*base.whole().ok()?, processing);
                if processing.rate == 1.0 {
                    Some(shifted)
                } else {
                    resample_rate(&shifted, rate as f64 * processing.rate, rate, self.resample).ok()
                }
            } else if base.source_rate == rate {
                resample_rate(&*base.whole().ok()?, rate as f64 * processing.rate, rate, self.resample).ok()
            } else {
                // One conversion from the file's own rate, as REAPER does, rather than two.
                let raw = decode_file(path).ok()?;
                resample_rate(&raw, raw.sample_rate as f64 * processing.rate, rate, self.resample).ok()
            }
        })?;
        let audio = Arc::new(audio);
        self.processed.lock().unwrap().insert((path.to_owned(), processing.key()), audio.clone());
        Some(audio)
    }

    /// The take rendered as `warp` says, once prepared.
    pub fn warped(&self, path: &Path, warp: &crate::warp::Warp) -> Option<Arc<AudioData>> {
        self.warped.lock().unwrap().get(&(path.to_owned(), warp.key())).cloned()
    }

    /// Renders a warped take (slow; for worker threads). `None` until the file is loaded.
    pub fn prepare_warped(&self, path: &Path, warp: &crate::warp::Warp) -> Option<Arc<AudioData>> {
        if let Some(done) = self.warped(path, warp) {
            return Some(done);
        }
        let base = self.ready(path).filter(|m| !m.partial)?;
        let whole = base.whole().ok()?;
        let audio = Arc::new(media_threads().install(|| crate::warp::render(&whole, warp, self.resample)));
        self.warped.lock().unwrap().insert((path.to_owned(), warp.key()), audio.clone());
        Some(audio)
    }

    /// Prepares every processed copy the project's takes need; their files must be loaded.
    pub fn prepare_project(&self, project: &scythe_core::Project) {
        // Renders play the project at its play rate, which changes how takes are processed.
        let played = project.at_playrate();
        for project in [project, played.as_ref()] {
            for item in project.tracks.iter().flat_map(|t| &t.items) {
                for take in &item.takes {
                    let Some(file) = take.source.file() else { continue };
                    let path = scythe_core::rpp::resolve_media_path(project, file);
                    if let Some(processing) = take.processing(project.default_pitch_mode) {
                        self.prepare_processed(&path, &processing);
                    }
                    if let Some(warp) = crate::warp::Warp::of(item, take, project.default_pitch_mode) {
                        self.prepare_warped(&path, &warp);
                    }
                }
            }
        }
    }

    pub fn get(&self, path: &Path) -> Option<MediaState> {
        self.entries.lock().unwrap().get(path).cloned()
    }

    pub fn ready(&self, path: &Path) -> Option<Arc<Media>> {
        match self.get(path)? {
            MediaState::Ready(m) => Some(m),
            MediaState::Failed(_) => None,
        }
    }

    /// Decodes `path` (slow; for worker threads), or answers the audio read before when the file
    /// has not changed since.
    pub fn load(&self, path: &Path, engine_rate: u32) -> Result<Arc<Media>, MediaError> {
        self.refresh(path);
        if let Some(m) = self.ready(path).filter(|m| !m.partial) {
            return Ok(m);
        }
        let stamp = stamp(path);
        let streaming = self.stream_min.load(std::sync::atomic::Ordering::Relaxed) > 0;
        let result = media_threads().install(|| -> Result<_, MediaError> {
            let cached = self.disk.as_ref().and_then(|c| Some((c, c.entry_path(path, engine_rate, self.resample)?)));
            let entry = cached.as_ref().map(|(_, e)| e.as_path());
            if streaming && let Some(m) = self.open_stream(path, engine_rate, entry) {
                return Ok(Arc::new(m));
            }
            let (source_rate, audio) = match cached.as_ref().and_then(|(c, entry)| c.read(entry)) {
                Some(hit) => (hit.source_rate, hit.audio),
                None => {
                    let raw = decode_file(path)?;
                    let source_rate = raw.sample_rate;
                    let audio = if source_rate == engine_rate || raw.frames() == 0 {
                        AudioData { sample_rate: engine_rate, channels: raw.channels }
                    } else {
                        resample_with(&raw, engine_rate, self.resample)?
                    };
                    if let Some((cache, entry)) = &cached
                        && crate::media_cache::worth_keeping(path, source_rate, engine_rate)
                    {
                        match cache.write(entry, source_rate, &audio) {
                            // Decoded once, it plays from the cache from now on.
                            Ok(()) if streaming => {
                                if let Some(m) = self.open_stream(path, engine_rate, Some(entry)) {
                                    return Ok(Arc::new(m));
                                }
                            }
                            Ok(()) => {}
                            Err(e) => eprintln!("media cache: cannot keep {}: {e}", path.display()),
                        }
                    }
                    (source_rate, audio)
                }
            };
            Ok(Arc::new(Media::new(path.to_owned(), source_rate, Arc::new(audio))))
        });
        self.store(path, stamp, &result);
        if let Ok(m) = &result
            && let Some(s) = m.stream()
        {
            self.streams.register(s);
        }
        if self.background_peaks
            && let Ok(m) = &result
        {
            self.compute_peaks(m);
        }
        result
    }

    fn store(&self, path: &Path, stamp: Stamp, result: &Result<Arc<Media>, MediaError>) {
        let state = match result {
            Ok(m) => MediaState::Ready(m.clone()),
            Err(e) => MediaState::Failed(e.to_string()),
        };
        self.entries.lock().unwrap().insert(path.to_owned(), state);
        self.stamps.lock().unwrap().insert(path.to_owned(), stamp);
    }

    /// Decodes the `spans` (seconds) of `path` a render reads, silence around them; the whole
    /// file when it cannot be read in parts. Never kept in the disk cache.
    fn load_spans(
        &self,
        path: &Path,
        engine_rate: u32,
        spans: &[(f64, f64)],
        wraps: bool,
    ) -> Result<Arc<Media>, MediaError> {
        /// Source frames decoded around each span: more than any resampler reads around a frame.
        const PAD: usize = 1024;
        if let Some(m) = self.ready(path).filter(|m| m.holds(spans)) {
            return Ok(m);
        }
        let whole = || self.load(path, engine_rate);
        if crate::video::is_video_file(path) || matches!(extension(path).as_deref(), Some("opus" | "wv" | "rpp")) {
            return whole();
        }
        let stamp = stamp(path);
        let Ok(parts) = scythe_decode::decode_spans(path, spans, PAD) else { return whole() };
        let complete = parts.read.len() == 1 && parts.read[0].start == 0 && parts.to_end;
        if parts.read.is_empty() || (wraps && parts.to_end && !complete) {
            return whole();
        }
        let raw = AudioData { sample_rate: parts.audio.sample_rate, channels: parts.audio.channels };
        let audio = if raw.sample_rate == engine_rate || raw.frames() == 0 {
            AudioData { sample_rate: engine_rate, channels: raw.channels }
        } else if local_reach(self.resample).is_some() {
            let parts = Some((&parts.read[..], parts.to_end));
            media_threads()
                .install(|| resample_parts(&raw, raw.sample_rate as f64, engine_rate, self.resample, parts))?
        } else {
            return whole();
        };
        let mut media = Media::new(path.to_owned(), raw.sample_rate, Arc::new(audio));
        media.partial = !complete;
        if media.partial {
            media.spans = spans.to_vec();
        }
        let result = Ok(Arc::new(media));
        self.store(path, stamp, &result);
        result
    }

    /// Loads what rendering `ranges` of `project` at `rate` reads ([`crate::media_reads::plan`]),
    /// or every file whole without `ranges`, and prepares the processed copies. A render that
    /// reads outside what was loaded (`covers`) loads again without `ranges`. Answers the files
    /// that failed.
    pub fn load_for_render(
        &self,
        project: &scythe_core::Project,
        rate: u32,
        ranges: Option<&[scythe_core::TimeRange]>,
    ) -> Vec<MediaError> {
        use crate::media_reads::Reads;
        use rayon::prelude::*;
        let plan = ranges.filter(|_| project.playrate.is_normal()).map(|r| crate::media_reads::plan(project, r));
        let (window, mut files): (_, Vec<(PathBuf, Reads)>) = match plan {
            Some((window, files)) => (Some(window), files.into_iter().collect()),
            None => {
                let files = project
                    .tracks
                    .iter()
                    .flat_map(|t| &t.items)
                    .flat_map(|i| &i.takes)
                    .filter_map(|t| t.source.file().map(|f| scythe_core::rpp::resolve_media_path(project, f)))
                    .map(|p| (p, Reads::Whole))
                    .collect();
                (None, files)
            }
        };
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files.dedup_by(|a, b| a.0 == b.0);
        let errors = files
            .par_iter()
            .filter_map(|(path, reads)| match reads {
                Reads::Whole => self.load(path, rate).err(),
                Reads::Spans { spans, wraps } => self.load_spans(path, rate, spans, *wraps).err(),
            })
            .collect();
        *self.window.lock().unwrap() = window;
        self.prepare_project(project);
        errors
    }

    /// Whether what `load_for_render` loaded holds everything a render reads from `from` to `to`
    /// seconds of project time.
    pub fn covers(&self, from: f64, to: f64) -> bool {
        self.window.lock().unwrap().as_ref().is_none_or(|w| w.iter().any(|&(a, b)| a <= from && to <= b))
    }

    /// Forgets a file whose modification time or size changed since it was read (written anew
    /// under the same name, or appeared or vanished), so the next load reads it again. Answers
    /// whether it did.
    pub fn refresh(&self, path: &Path) -> bool {
        let Some(read) = self.stamps.lock().unwrap().get(path).copied() else { return false };
        if read == stamp(path) {
            return false;
        }
        self.forget(path);
        true
    }

    /// Drops a file's decoded audio and its processed copies, so the next load reads it again
    /// (a subproject whose proxy was rendered anew).
    pub fn forget(&self, path: &Path) {
        self.entries.lock().unwrap().remove(path);
        self.stamps.lock().unwrap().remove(path);
        self.processed.lock().unwrap().retain(|k, _| k.0 != path);
        self.warped.lock().unwrap().retain(|k, _| k.0 != path);
    }

    /// Forgets every file, handing back their audio: freeing a set's takes tens of
    /// milliseconds, which a caller on the window's thread can leave to another.
    pub fn clear(&self) -> Released {
        let entries = std::mem::take(&mut *self.entries.lock().unwrap());
        let processed = std::mem::take(&mut *self.processed.lock().unwrap());
        let warped = std::mem::take(&mut *self.warped.lock().unwrap());
        self.stamps.lock().unwrap().clear();
        *self.window.lock().unwrap() = None;
        Released { _entries: entries, _processed: processed, _warped: warped }
    }
}

/// Audio a pool let go of ([`MediaPool::clear`]), freed when dropped.
pub struct Released {
    _entries: HashMap<PathBuf, MediaState>,
    _processed: HashMap<ProcessedKey, Arc<AudioData>>,
    _warped: HashMap<(PathBuf, u64), Arc<AudioData>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, freq: f32, secs: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize)
            .map(|i| (i as f32 / rate as f32 * freq * std::f32::consts::TAU).sin() * 0.5)
            .collect()
    }

    pub(crate) fn write_wav(path: &Path, rate: u32, channels: &[Vec<f32>]) {
        let spec = hound::WavSpec {
            channels: channels.len() as u16,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        for i in 0..channels[0].len() {
            for c in channels {
                w.write_sample(c[i]).unwrap();
            }
        }
        w.finalize().unwrap();
    }

    #[test]
    fn decodes_wav() {
        let dir = std::env::temp_dir().join(format!("scythe-media-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.wav");
        let tone = sine(48000, 440.0, 0.5);
        write_wav(&path, 48000, &[tone.clone(), tone.iter().map(|s| -s).collect()]);

        let data = decode_file(&path).unwrap();
        assert_eq!(data.sample_rate, 48000);
        assert_eq!(data.channels.len(), 2);
        assert_eq!(data.frames(), tone.len());
        assert!((data.channels[0][100] - tone[100]).abs() < 1e-6);
        assert!((data.channels[1][100] + tone[100]).abs() < 1e-6);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn decodes_ogg_opus_without_its_pre_skip() {
        use opus_pure::{Application, MAX_PACKET_BYTES, OggOpusWriter, OpusEncoder, OpusHead};
        let dir = std::env::temp_dir().join(format!("scythe-opus-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.opus");
        let tone = sine(48000, 440.0, 0.4);
        let mut encoder = OpusEncoder::new(48000, 1, Application::Audio).unwrap();
        let mut head = OpusHead::for_encoder(&encoder, 48000);
        head.output_gain_q8 = -1536;
        let pre_skip = usize::from(head.pre_skip);
        let mut writer = OggOpusWriter::new(std::fs::File::create(&path).unwrap(), head).unwrap();
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        for block in tone.as_chunks::<960>().0 {
            let n = encoder.encode(block, 960, &mut packet).unwrap();
            writer.write_packet(&packet[..n]).unwrap();
        }
        writer.finish().unwrap();

        let data = decode_file(&path).unwrap();
        assert_eq!(data.sample_rate, 48000);
        assert_eq!(data.frames(), tone.len() - pre_skip);
        let half = 10f32.powf(-6.0 / 20.0);
        let err = data.channels[0][4800..14400]
            .iter()
            .zip(&tone[4800..])
            .map(|(a, b)| (a - b * half).abs())
            .fold(0.0, f32::max);
        assert!(err < 0.05, "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_subproject_plays_its_proxy_and_renders_a_missing_one() {
        let dir = std::env::temp_dir().join(format!("scythe-subproject-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tone = sine(44100, 440.0, 0.5);
        write_wav(&dir.join("tone.wav"), 44100, &[tone.clone(), tone.clone()]);
        let sub = dir.join("sub.RPP");
        let text = "<REAPER_PROJECT 0.1 \"7.73\" 0\n  SAMPLERATE 44100 1 0\n  MASTER_VOLUME 0.5 0 -1 -1 1\n  <TRACK\n    <ITEM\n      POSITION 0.25\n      LENGTH 0.5\n      FADEIN 1 0 0 1 0 0 0\n      FADEOUT 1 0 0 1 0 0 0\n      <SOURCE WAVE\n        FILE \"tone.wav\"\n      >\n    >\n  >\n>\n";
        std::fs::write(&sub, text).unwrap();

        let data = decode_file(&sub).unwrap();
        assert!(subproject_proxy(&sub).exists());
        assert_eq!((data.sample_rate, data.frames()), (44100, 33075));
        assert_eq!(data.channels[0][..11025].iter().fold(0.0f32, |m, s| m.max(s.abs())), 0.0);
        assert!((data.channels[0][11025 + 100] - tone[100] * 0.5).abs() < 1e-6);

        write_wav(&subproject_proxy(&sub), 44100, &[vec![0.25; 10], vec![0.25; 10]]);
        assert_eq!(decode_file(&sub).unwrap().frames(), 10);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_file_is_an_error() {
        assert!(matches!(decode_file(Path::new("/nonexistent/x.wav")), Err(MediaError::Open { .. })));
    }

    #[test]
    fn sinc_conversion_matches_one_frame_at_a_time() {
        let input: Vec<f32> =
            (0..150_001u32).map(|i| ((i.wrapping_mul(2_654_435_761) >> 8) as f32 / 8e6) - 1.0).collect();
        for (half, from, to) in [(32, 441, 480), (96, 480, 441), (8, 3, 7)] {
            let kernel = SincKernel::new(from as f64 / to as f64, half, true);
            let phases = PhaseTable::new(&kernel, from, to);
            let frames = input.len() * to as usize / from as usize;
            let whole = phases.convert(&kernel, &input, from, to, frames);
            for j in (0..frames).step_by(7).chain(frames - 300..frames) {
                let mut one = [0.0];
                phases.convert_into(&kernel, &input, from, to, j as u64, &mut one);
                assert_eq!(whole[j].to_bits(), one[0].to_bits(), "frame {j} of {from} to {to}");
            }
        }
    }

    #[test]
    fn lane_blocks_match_one_frame_at_a_time() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
        };
        let cases = [
            (96, 441, 480),
            (96, 480, 441),
            (96, 441, 960),
            (96, 960, 441),
            (96, 1, 2),
            (96, 2, 1),
            (32, 147, 160),
            (8, 3, 7),
            (192, 7, 3),
            (384, 999, 1000),
            (16, 1000, 999),
        ];
        for (half, from, to) in cases {
            let input: Vec<f32> =
                (0..120_000).map(|i| (noise() * if i % 5000 < 50 { 1e-40 } else { 1.0 }) as f32).collect();
            let kernel = SincKernel::new(from as f64 / to as f64, half, half <= 96);
            let phases = PhaseTable::new(&kernel, from, to);
            let frames = input.len() * to as usize / from as usize;
            let one = |j: usize| {
                let mut s = [0.0];
                phases.convert_quads(&kernel, &input, from, to, j as u64, &mut s);
                s[0]
            };
            let whole = phases.convert(&kernel, &input, from, to, frames);
            let (lanes, period) = phases.lane_block(&kernel, from, to).expect("a lane block");
            for lanes in [16, lanes] {
                let block = lanes * period as usize;
                let mut columns = Vec::new();
                let mut out = vec![0.0; block];
                let lo = (half as u64 * to).div_ceil(from) as usize + 3;
                for j in [lo, frames / 3, frames - block - lo] {
                    phases.convert_lanes(&kernel, &input, from, to, j as u64, period, lanes, &mut columns, &mut out);
                    for (k, s) in out.iter().enumerate() {
                        assert_eq!(
                            s.to_bits(),
                            one(j + k).to_bits(),
                            "{lanes} lanes, frame {} of {from} to {to}",
                            j + k
                        );
                    }
                }
            }
            for (j, s) in whole.iter().enumerate() {
                assert_eq!(s.to_bits(), one(j).to_bits(), "frame {j} of {from} to {to}");
            }
        }
    }

    #[test]
    fn resample_keeps_duration_and_pitch() {
        let data = AudioData { sample_rate: 44100, channels: vec![sine(44100, 1000.0, 1.0)] };
        let out = resample(&data, 48000).unwrap();
        assert_eq!(out.sample_rate, 48000);
        assert!((out.frames() as i64 - 48000).abs() < 64, "frames {}", out.frames());
        let crossings = out.channels[0].windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        assert!((crossings as i64 - 1000).abs() <= 2, "crossings {crossings}");
    }

    #[test]
    fn every_mode_keeps_level_and_pitch() {
        let data = AudioData { sample_rate: 44100, channels: vec![sine(44100, 1000.0, 1.0)] };
        for mode in 0..=10 {
            let out = resample_with(&data, 48000, ResampleMode::from_reaper(mode)).unwrap();
            let ch = &out.channels[0][4800..43200];
            let crossings = ch.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
            assert!((crossings as i64 - 800).abs() <= 1, "mode {mode}: crossings {crossings}");
            let peak = ch.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!((peak - 0.5).abs() < 0.02, "mode {mode}: peak {peak}");
        }
    }

    #[test]
    fn play_rates_resample_in_every_mode() {
        let data = AudioData { sample_rate: 48000, channels: vec![sine(48000, 1000.0, 1.0)] };
        for mode in 0..=10 {
            // 0.8734 is not a whole number of hertz at 48 kHz.
            for rate in [0.5, 0.8734, 1.5] {
                let out = resample_rate(&data, 48000.0 * rate, 48000, ResampleMode::from_reaper(mode)).unwrap();
                assert_eq!(out.frames(), (48000.0 / rate).round() as usize);
                let ch = &out.channels[0][4800..out.frames() - 4800];
                let crossings = ch.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f64;
                let expected = 1000.0 * rate * ch.len() as f64 / 48000.0;
                assert!((crossings - expected).abs() <= 1.5, "mode {mode} rate {rate}: {crossings} vs {expected}");
            }
        }
    }

    #[test]
    fn point_sampling_reads_the_frame_before_an_exact_hit() {
        let data = AudioData { sample_rate: 2, channels: vec![vec![1.0, 2.0, 3.0, 4.0]] };
        let out = resample_with(&data, 3, ResampleMode::Point).unwrap();
        assert_eq!(out.channels[0], [1.0, 1.0, 2.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn peaks_track_envelope() {
        let data = AudioData { sample_rate: 1000, channels: vec![vec![0.0, 0.5, -0.25, 1.0, 0.0, 0.0]] };
        let p = Peaks::compute(&data, 2);
        assert_eq!(p.max, [0.5, 1.0, 0.0]);
        assert_eq!(p.min, [0.0, -0.25, 0.0]);
        assert_eq!(p.range(0.0, 4.0), (-0.25, 1.0));
    }

    #[test]
    fn peak_ranges_read_from_coarser_levels_match_every_peak() {
        let samples: Vec<f32> = (0..9973).map(|i| ((i * 7919 % 2003) as f32 / 1001.5) - 1.0).collect();
        let data = AudioData { sample_rate: 1000, channels: vec![samples] };
        let p = Peaks::compute(&data, 3);
        let n = p.min.len();
        for (a, b) in [(0, n), (1, n), (0, n - 1), (5, 6), (7, 300), (1000, 3001), (n - 2, n), (4, 4), (17, 1024)] {
            let lo = p.min[a..b].iter().copied().fold(0.0, f32::min);
            let hi = p.max[a..b].iter().copied().fold(0.0, f32::max);
            let got = p.range((a * 3) as f64, (b * 3) as f64);
            let want = if a < b { (lo, hi) } else { (0.0, 0.0) };
            assert_eq!(got, want, "peaks {a}..{b}");
        }
    }

    fn noise(frames: usize, seed: u64) -> Vec<f32> {
        let mut s = seed | 1;
        (0..frames)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s >> 40) as f32 / (1u64 << 24) as f32 - 0.5
            })
            .collect()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("scythe-media-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The frames a render reads come out as decoding and converting the whole file gives them,
    /// in every mode that converts frame by frame; the rest of the file is not decoded.
    #[test]
    fn spans_decode_the_samples_a_whole_load_gives() {
        let dir = scratch("spans");
        let path = dir.join("long.wav");
        write_wav(&path, 48_000, &[noise(6 * 48_000, 1), noise(6 * 48_000, 2)]);
        let modes = [
            ResampleMode::default(),
            ResampleMode::PLAYBACK,
            ResampleMode::Sinc { half: 384, tabled: false },
            ResampleMode::Linear,
            ResampleMode::Point,
            ResampleMode::R8brain,
        ];
        for mode in modes {
            for rate in [48_000, 44_100] {
                let whole = MediaPool::with_resample(mode).load(&path, rate).unwrap();
                let part = MediaPool::with_resample(mode).load_spans(&path, rate, &[(2.0, 3.0)], false).unwrap();
                let converts = mode == ResampleMode::R8brain && rate != 48_000;
                assert_eq!(part.partial, !converts, "{mode:?} at {rate}");
                if part.partial {
                    assert!(part.frames() < whole.frames() * 3 / 4, "{mode:?} at {rate}");
                }
                let r = rate as usize;
                for (w, p) in whole.audio().unwrap().channels.iter().zip(&part.audio().unwrap().channels) {
                    let read = 2 * r..3 * r;
                    let same = w[read.clone()].iter().zip(&p[read]).all(|(a, b)| a.to_bits() == b.to_bits());
                    assert!(same, "{mode:?} at {rate}");
                    if part.partial {
                        assert!(p[..r].iter().all(|&s| s == 0.0), "nothing decoded before the span");
                    }
                }
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A looped item reading past the file's end reads its start again: the whole file loads.
    #[test]
    fn a_loop_past_the_end_loads_the_whole_file() {
        let dir = scratch("wrap");
        let path = dir.join("short.wav");
        write_wav(&path, 48_000, &[noise(2 * 48_000, 3)]);
        let pool = MediaPool::default();
        let media = pool.load_spans(&path, 48_000, &[(1.5, 2.5)], true).unwrap();
        assert!(!media.partial);
        assert_eq!(**media.audio().unwrap(), decode_file(&path).unwrap());
        let unlooped = MediaPool::default().load_spans(&path, 48_000, &[(1.5, 2.5)], false).unwrap();
        assert!(unlooped.partial);
        assert_eq!(unlooped.frames(), 2 * 48_000, "the span ends at the file's end");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Rendering a range from media loaded for it gives the samples rendering it from whole files
    /// does: straight, offset, looped and converted items, and items far from the range. A
    /// render reading outside what was loaded loads everything first.
    #[test]
    fn a_render_from_media_loaded_for_its_range_matches_one_from_whole_files() {
        use scythe_core::{Item, Project, Take, TimeRange};
        let dir = scratch("render");
        let a = dir.join("a.wav");
        let b = dir.join("b.wav");
        let c = dir.join("c.wav");
        write_wav(&a, 48_000, &[noise(20 * 48_000, 4), noise(20 * 48_000, 5)]);
        write_wav(&b, 44_100, &[noise(3 * 44_100, 6)]);
        write_wav(&c, 48_000, &[noise(4 * 48_000, 7)]);
        let mut p = Project::default();
        let t = p.add_track("t");
        let mut offset = Item::new(1.0, 15.0, Take::from_file(a.clone()));
        offset.takes[0].source_offset = 2.5;
        let mut looped = Item::new(4.0, 9.0, Take::from_file(b));
        looped.looped = true;
        let far = Item::new(40.0, 4.0, Take::from_file(c));
        let straight = Item::new(6.5, 3.0, Take::from_file(a));
        p.track_mut(t).unwrap().items = vec![offset, looped, far, straight].into();
        let render = |pool: &MediaPool, range: TimeRange| {
            let mut out = Vec::new();
            crate::bounce::render_blocks(&p, pool, range, 48_000, |l, r| out.extend(l.iter().chain(r)), |_| {})
                .unwrap();
            out.into_iter().map(f32::to_bits).collect::<Vec<_>>()
        };
        let whole = MediaPool::with_resample(ResampleMode::default());
        assert!(whole.load_for_render(&p, 48_000, None).is_empty());
        for range in [TimeRange::new(7.0, 9.5), TimeRange::new(0.0, 3.0), TimeRange::new(12.0, 14.0)] {
            let part = MediaPool::with_resample(ResampleMode::default());
            assert!(part.load_for_render(&p, 48_000, Some(&[range])).is_empty());
            assert!(part.ready(&dir.join("c.wav")).is_none(), "an item far from the range is not loaded");
            assert_eq!(render(&part, range), render(&whole, range), "{range:?}");
        }
        let elsewhere = MediaPool::with_resample(ResampleMode::default());
        elsewhere.load_for_render(&p, 48_000, Some(&[TimeRange::new(0.0, 1.0)]));
        let range = TimeRange::new(10.0, 12.0);
        assert!(!elsewhere.covers(range.start, range.end));
        assert_eq!(render(&elsewhere, range), render(&whole, range));
        assert!(elsewhere.covers(range.start, range.end));
        let again = MediaPool::with_resample(ResampleMode::default());
        for range in [TimeRange::new(0.0, 3.0), TimeRange::new(12.0, 14.0), TimeRange::new(0.0, 3.0)] {
            assert!(again.load_for_render(&p, 48_000, Some(&[range])).is_empty());
            assert_eq!(render(&again, range), render(&whole, range), "loaded for another range first: {range:?}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A waveform computed on the media threads wakes the window to draw it.
    #[test]
    fn a_waveform_computed_in_the_background_wakes_the_window() {
        let dir = scratch("peaks-wake");
        let path = dir.join("take.wav");
        write_wav(&path, 48_000, &[noise(48_000, 9)]);
        let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pool = MediaPool::default().with_background_peaks();
        let count = woken.clone();
        pool.set_peaks_waker(Arc::new(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let media = pool.load(&path, 48_000).unwrap();
        let started = std::time::Instant::now();
        while woken.load(std::sync::atomic::Ordering::SeqCst) == 0 && started.elapsed().as_secs() < 10 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(woken.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(media.peaks_ready().is_some());
        assert!(pool.peaks_of(&media).is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A span reaching far past the file's end (a short file looped over a long item) holds
    /// no more than the file.
    #[test]
    fn a_span_past_the_end_allocates_only_the_file() {
        let dir = scratch("overlong");
        let path = dir.join("short.wav");
        write_wav(&path, 8_000, &[noise(8_000, 8)]);
        let parts = scythe_decode::decode_spans(&path, &[(0.0, 3600.0)], 1024).unwrap();
        assert!(parts.to_end);
        assert_eq!(parts.audio.channels[0].len(), 8_000);
        assert!(parts.audio.channels[0].capacity() < 16_000, "{}", parts.audio.channels[0].capacity());
        assert_eq!(parts.audio.channels[0], decode_file(&path).unwrap().channels[0]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A long file streams from where it lies at the engine's rate, and from its disk cache
    /// entry at another (decoded once, then never read whole again); either way every frame
    /// and the waveform come out as decoding gives them, and a short file stays in memory.
    #[test]
    fn long_files_stream_from_the_file_or_the_cache() {
        let dir = scratch("stream");
        let path = dir.join("long.wav");
        write_wav(&path, 16_000, &[noise(200_000, 3), noise(200_000, 5)]);
        let short = dir.join("short.wav");
        write_wav(&short, 16_000, &[noise(1_000, 7)]);
        let cache = || Some(crate::media_cache::DiskCache::new(dir.join("cache"), 1 << 30));
        for rate in [16_000, 8_000] {
            let memory = MediaPool::default().load(&path, rate).unwrap();
            for _ in 0..2 {
                let pool = MediaPool::default().with_disk_cache(cache());
                pool.set_stream_min_bytes(64 << 10);
                let media = pool.load(&path, rate).unwrap();
                let s = media.stream().expect("streams");
                assert_eq!(s.resident(), 0, "nothing is read until it plays");
                assert_eq!((media.frames(), media.sample_rate(), media.source_rate), (memory.frames(), rate, 16_000));
                assert_eq!(*media.whole().unwrap(), **memory.audio().unwrap());
                assert_eq!(media.peaks(), memory.peaks());
                let page = s.ensure(1).unwrap();
                let page = page.as_deref().unwrap();
                let whole = memory.audio().unwrap();
                assert_eq!(page.channels[1][..], whole.channels[1][crate::stream::PAGE..2 * crate::stream::PAGE + 1]);
                assert!(pool.load(&short, rate).unwrap().audio().is_some());
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
