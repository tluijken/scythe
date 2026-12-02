use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, sync_channel};

use scythe_core::render_settings::{
    Animation, AudioCodec, CdImage, Format, LargeWav, MarkerExport, Normalize, NormalizeSource, RenderSettings, Video,
    WavOptions,
};
use scythe_core::{Project, TimeRange};

use crate::fx::FxRegistry;
use crate::loudness::LoudnessScan;
use crate::media::MediaPool;
use crate::pcmfile::{Container, Embed, Extras, PcmWriter, Sample};
use crate::render::{LiveInput, MeterRegistry, RenderGraph, RenderScratch, offline_threads};
pub use crate::wavcodec::Adpcm;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitDepth {
    /// 8-bit: unsigned in WAV and CAF, signed in AIFF.
    Uint8,
    Int16,
    Int24,
    Int32,
    Float32,
    Float64,
    /// 8-bit G.711 u-law.
    ULaw,
}

impl BitDepth {
    /// REAPER's WAV bit depths: 32 is float, 33 is 32-bit integer, 64 is double, 14 u-law;
    /// others up to 16 are 16-bit and the rest 24-bit.
    pub fn from_bits(bits: u16) -> Self {
        match bits {
            8 => Self::Uint8,
            14 => Self::ULaw,
            ..=16 => Self::Int16,
            32 => Self::Float32,
            33 => Self::Int32,
            64 => Self::Float64,
            _ => Self::Int24,
        }
    }

    fn sample(self) -> Sample {
        match self {
            Self::Uint8 => Sample::Int(8),
            Self::Int16 => Sample::Int(16),
            Self::Int24 => Sample::Int(24),
            Self::Int32 => Sample::Int(32),
            Self::Float32 => Sample::Float32,
            Self::Float64 => Sample::Float64,
            Self::ULaw => Sample::ULaw,
        }
    }
}

/// How a render is written. WAV, AIFF and CAF are written here ([`crate::pcmfile`]); the rest
/// goes through a command-line encoder (`lame`, `flac`, `oggenc`, `opusenc`, `wavpack`,
/// `ffmpeg` for video) that reads an intermediate WAV. CD images and DDP filesets are laid out
/// from a 16-bit WAV by [`crate::disc`], ADPCM WAVs are coded from a float WAV by
/// [`crate::wavcodec`], and GIF and LCF animations drawn by [`crate::animation`].
#[derive(Debug, Clone, PartialEq)]
pub enum Encoding {
    Wav(BitDepth, WavOptions),
    Aiff { depth: BitDepth, tempo: bool },
    Caf { depth: BitDepth, markers: MarkerExport, tempo: bool },
    Mp3 { kbps: u32 },
    Flac { depth: BitDepth, level: u32 },
    Vorbis { vbr: bool, quality: f32, kbps: u32 },
    Opus { kbps: f32, mode: u8, complexity: u8 },
    WavPack { depth: BitDepth, mode: u32 },
    CdImage(CdImage),
    Ddp,
    Adpcm(Adpcm, WavOptions),
    Video(Video),
    Gif(Animation),
    Lcf(Animation),
}

impl Encoding {
    /// WAV with REAPER's default options.
    pub fn wav(depth: BitDepth) -> Self {
        Self::Wav(depth, WavOptions::default())
    }

    /// The encoding for a project's render format; sinks without an encoder here become
    /// 24-bit WAV.
    pub fn from_format(format: &Format) -> Self {
        match *format {
            Format::Wav { bits: 4, options } => Self::Adpcm(Adpcm::Ima, options),
            Format::Wav { bits: 2, options } => Self::Adpcm(Adpcm::Cockos, options),
            Format::Wav { bits, options } => Self::Wav(BitDepth::from_bits(bits), options),
            Format::Aiff { bits, tempo } => {
                let depth = match bits {
                    8 => BitDepth::Uint8,
                    16 => BitDepth::Int16,
                    32 => BitDepth::Int32,
                    _ => BitDepth::Int24,
                };
                Self::Aiff { depth, tempo }
            }
            Format::Caf { bits, markers, tempo } => {
                let depth = match BitDepth::from_bits(bits) {
                    BitDepth::ULaw => BitDepth::Int16,
                    d => d,
                };
                Self::Caf { depth, markers, tempo }
            }
            Format::Gif(a) => Self::Gif(a),
            Format::Lcf(a) => Self::Lcf(a),
            Format::Mp3 { kbps } => Self::Mp3 { kbps },
            Format::Flac { bits, level } => Self::Flac { depth: BitDepth::from_bits(bits.clamp(16, 24)), level },
            Format::Vorbis { vbr, quality, kbps } => Self::Vorbis { vbr, quality, kbps },
            Format::Opus { kbps, mode, complexity } => Self::Opus { kbps, mode, complexity },
            Format::WavPack { bits, float, mode } => {
                let depth = match (float, bits) {
                    (true, _) => BitDepth::Float32,
                    (false, 32) => BitDepth::Int32,
                    (false, bits) => BitDepth::from_bits(bits.min(24)),
                };
                Self::WavPack { depth, mode }
            }
            Format::CdImage(cd) => Self::CdImage(cd),
            Format::Ddp => Self::Ddp,
            Format::Video(ref v) => Self::Video(v.clone()),
            Format::Other(_) => Self::wav(BitDepth::Int24),
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Wav(..) | Self::Adpcm(..) => "wav",
            Self::Aiff { .. } => "aif",
            Self::Caf { .. } => "caf",
            Self::Gif(_) => "gif",
            Self::Lcf(_) => "lcf",
            Self::Mp3 { .. } => "mp3",
            Self::Flac { .. } => "flac",
            Self::Vorbis { .. } => "ogg",
            Self::Opus { .. } => "opus",
            Self::WavPack { .. } => "wv",
            Self::CdImage(_) => "cue",
            Self::Ddp => "DAT",
            Self::Video(v) => v.container.extension(),
        }
    }

    /// The sample rate this encoding is always written at, whatever the project asks for.
    pub fn sample_rate(&self) -> Option<u32> {
        matches!(self, Self::CdImage(_) | Self::Ddp).then_some(crate::disc::RATE)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BounceError {
    #[error(transparent)]
    Wav(#[from] hound::Error),
    #[error("nothing to render: the range is empty")]
    EmptyRange,
    #[error("{0}")]
    Encoder(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Renders `range` of the project to a stereo WAV file, faster than real time. Media must
/// already be loaded into `pool`.
pub fn bounce_to_wav(
    project: &Project,
    pool: &MediaPool,
    range: TimeRange,
    sample_rate: u32,
    depth: BitDepth,
    path: &Path,
    progress: impl FnMut(f32),
) -> Result<(), BounceError> {
    bounce(project, pool, range, sample_rate, 2, Encoding::wav(depth), path, progress)
}

/// Renders `range` with `channels` (1 or 2) in `encoding`. A mono render is the average of
/// the master's two channels, as REAPER mixes it down.
#[allow(clippy::too_many_arguments)]
pub fn bounce(
    project: &Project,
    pool: &MediaPool,
    range: TimeRange,
    sample_rate: u32,
    channels: u16,
    encoding: Encoding,
    path: &Path,
    progress: impl FnMut(f32),
) -> Result<(), BounceError> {
    bounce_finished(project, pool, range, sample_rate, channels, encoding, path, Finish::default(), progress)
}

/// The container and chunks of a file, plain for intermediate files.
struct FileSpec {
    container: Container,
    extras: Extras,
}

impl FileSpec {
    fn plain() -> Self {
        Self { container: Container::Wav(LargeWav::Wav), extras: Extras::default() }
    }
}

/// What the project gives a render's file besides samples.
fn embed<'a>(
    project: &'a Project,
    metadata: &'a [(String, String)],
    range: TimeRange,
    rate: u32,
    markers: MarkerExport,
) -> Embed<'a> {
    let timeline = project.tempo.timeline();
    let (date, time) = crate::pcmfile::local_date_time();
    Embed {
        project: project.path.as_deref(),
        metadata,
        start_frame: (range.start * rate as f64).round().max(0.0) as u64,
        bpm: project.tempo.bpm_at(range.start),
        beats: timeline.qn_at(range.end) - timeline.qn_at(range.start),
        cues: crate::pcmfile::collect_cues(&project.markers, markers, range, rate),
        date,
        time,
    }
}

/// Like [`bounce`], normalising and dithering as `finish` says.
#[allow(clippy::too_many_arguments)]
pub fn bounce_finished(
    project: &Project,
    pool: &MediaPool,
    range: TimeRange,
    sample_rate: u32,
    channels: u16,
    encoding: Encoding,
    path: &Path,
    finish: Finish,
    progress: impl FnMut(f32),
) -> Result<(), BounceError> {
    let metadata = RenderSettings::from_project(project).metadata;
    // The project play rate speeds the whole render up, its length included.
    let rate = if project.playrate.is_normal() { 1.0 } else { project.playrate.rate };
    let played = project.at_playrate();
    let project = played.as_ref();
    let range = TimeRange { start: range.start / rate, end: range.end / rate };
    let file = match encoding {
        Encoding::Wav(depth, options) => Some((
            depth,
            FileSpec {
                container: Container::Wav(options.large),
                extras: crate::pcmfile::wav_extras(
                    &options,
                    &embed(project, &metadata, range, sample_rate, options.markers),
                ),
            },
        )),
        Encoding::Aiff { depth, tempo } => Some((
            depth,
            FileSpec {
                container: Container::Aiff,
                extras: crate::pcmfile::aiff_extras(
                    tempo,
                    &embed(project, &metadata, range, sample_rate, MarkerExport::default()),
                ),
            },
        )),
        Encoding::Caf { depth, markers, tempo } => Some((
            depth,
            FileSpec {
                container: Container::Caf,
                extras: crate::pcmfile::caf_extras(tempo, &embed(project, &metadata, range, sample_rate, markers)),
            },
        )),
        _ => None,
    };
    if let Some((depth, file)) = file {
        return render_wav(project, pool, range, sample_rate, channels, depth, path, &file, finish, progress);
    }
    let depth = match encoding {
        Encoding::Flac { depth, .. } | Encoding::WavPack { depth, .. } => depth,
        Encoding::CdImage(_) | Encoding::Ddp => BitDepth::Int16,
        Encoding::Video(ref v) => match v.audio {
            Some(AudioCodec::Pcm16) => BitDepth::Int16,
            Some(AudioCodec::Pcm24) => BitDepth::Int24,
            _ => BitDepth::Float32,
        },
        Encoding::Adpcm(..) => BitDepth::Float32,
        _ => BitDepth::Int24,
    };
    if matches!(encoding, Encoding::CdImage(_) | Encoding::Ddp) && channels != 2 {
        // REAPER creates the files, then its sink refuses anything but stereo and leaves them empty.
        let file = match encoding {
            Encoding::Ddp => path.with_file_name(path.file_name().unwrap_or_default().to_string_lossy().to_uppercase()),
            _ => path.to_owned(),
        };
        std::fs::File::create(&file)?;
        if matches!(encoding, Encoding::CdImage(_)) {
            std::fs::File::create(path.with_extension("bin"))?;
        }
        return Err(BounceError::Encoder(format!(
            "Unable to create output file {}, sample rate or channel count may not be compatible",
            file.display()
        )));
    }
    if encoding.sample_rate().is_some_and(|r| r != sample_rate) {
        return Err(BounceError::Encoder(format!(
            "{} renders are written at {} Hz",
            encoding.extension().to_uppercase(),
            crate::disc::RATE
        )));
    }
    let wav = path.with_extension("scythe-render.wav");
    let plain = FileSpec::plain();
    let encoded = match encoding {
        Encoding::CdImage(cd) => {
            render_wav(project, pool, range, sample_rate, 2, depth, &wav, &plain, finish, progress)
                .and_then(|()| Ok(crate::disc::write_cd_image(&project.markers, range, &wav, &cd, path)?))
        }
        Encoding::Ddp => render_wav(project, pool, range, sample_rate, 2, depth, &wav, &plain, finish, progress)
            .and_then(|()| Ok(crate::disc::write_ddp(&project.markers, &wav, path)?)),
        // A mono render keeps both channels here, to be mixed down in double precision.
        Encoding::Adpcm(mode, options) => {
            let extras =
                crate::pcmfile::wav_extras(&options, &embed(project, &metadata, range, sample_rate, options.markers));
            let container = Container::Wav(options.large);
            render_wav(project, pool, range, sample_rate, channels.max(2), depth, &wav, &plain, finish, progress)
                .and_then(|()| Ok(crate::wavcodec::write_adpcm(&wav, channels == 1, path, mode, container, extras)?))
        }
        Encoding::Video(ref v) => {
            let audio = match v.audio {
                Some(_) => {
                    render_wav(project, pool, range, sample_rate, channels, depth, &wav, &plain, finish, progress)
                        .map(|()| Some(wav.as_path()))
                }
                None => Ok(None),
            };
            let clips = crate::video::video_clips(project, range);
            audio.and_then(|audio| {
                crate::video::write_video(v, &clips, range.length(), audio, path).map_err(BounceError::Encoder)
            })
        }
        Encoding::Gif(a) | Encoding::Lcf(a) => {
            let clips = crate::video::video_clips(project, range);
            let lcf = matches!(encoding, Encoding::Lcf(_));
            crate::animation::write(&a, lcf, &clips, range.length(), path).map_err(BounceError::Encoder)
        }
        _ => render_wav(project, pool, range, sample_rate, channels, depth, &wav, &plain, finish, progress)
            .and_then(|()| encode(encoding, channels, &wav, path)),
    };
    let _ = std::fs::remove_file(&wav);
    encoded
}

fn encode(encoding: Encoding, channels: u16, wav: &Path, out: &Path) -> Result<(), BounceError> {
    let mut cmd = match encoding {
        Encoding::Wav(..)
        | Encoding::Aiff { .. }
        | Encoding::Caf { .. }
        | Encoding::CdImage(_)
        | Encoding::Ddp
        | Encoding::Adpcm(..)
        | Encoding::Video(_)
        | Encoding::Gif(_)
        | Encoding::Lcf(_) => {
            unreachable!("written without a command-line audio encoder")
        }
        Encoding::Mp3 { kbps } => {
            let mut c = crate::process::command("lame");
            c.args(["--quiet", "--cbr", "-b", &kbps.to_string()]).arg(wav).arg(out);
            c
        }
        Encoding::Flac { level, .. } => {
            let mut c = crate::process::command("flac");
            c.args(["--silent", "--force", &format!("-{}", level.min(8)), "-o"]).arg(out).arg(wav);
            c
        }
        Encoding::Vorbis { vbr, quality, kbps } => {
            let mut c = crate::process::command("oggenc");
            c.arg("--quiet");
            if vbr {
                c.args(["-q", &format!("{:.1}", quality * 10.0)]);
            } else {
                c.args(["--managed", "-b", &kbps.to_string()]);
            }
            c.arg("-o").arg(out).arg(wav);
            c
        }
        Encoding::Opus { kbps, mode, complexity } => {
            // REAPER's bitrate is per channel.
            let total = kbps * channels.max(1) as f32;
            let mode = ["--vbr", "--cvbr", "--hard-cbr"][mode.min(2) as usize];
            let mut c = crate::process::command("opusenc");
            c.args(["--quiet", mode, "--bitrate", &format!("{total}"), "--comp", &complexity.to_string()]);
            c.arg(wav).arg(out);
            c
        }
        Encoding::WavPack { mode, .. } => {
            let mut c = crate::process::command("wavpack");
            c.args(["-q", "-y"]);
            match mode {
                1 | 2 => {
                    c.arg("-f");
                }
                3 => {
                    c.arg("-h");
                }
                4 => {
                    c.arg("-hh");
                }
                _ => {}
            }
            c.arg(wav).arg("-o").arg(out);
            c
        }
    };
    let program = cmd.get_program().to_string_lossy().into_owned();
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(BounceError::Encoder(format!("{program} failed ({s})"))),
        Err(e) => Err(BounceError::Encoder(format!(
            "{} renders need the `{program}` encoder on PATH: {e}",
            encoding.extension().to_uppercase()
        ))),
    }
}

/// What happens to a render after the mix: normalisation, then dither when the samples are
/// stored as integers.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Finish {
    pub normalize: Option<Normalize>,
    pub dither: bool,
    pub noise_shape: bool,
    /// A render the user asked for (a project render or export): network effects stream while
    /// it runs, as REAPER's do. Analyses, glue, freeze and subproject renders stay off the
    /// network.
    pub network: bool,
}

impl Finish {
    pub fn from_settings(s: &RenderSettings) -> Self {
        Self { normalize: s.normalize, dither: s.dither, noise_shape: s.noise_shape, network: false }
    }
}

/// Renders the master mix of `range` block by block into `sink` without writing a file, at the
/// project's play rate as a render plays it, for measuring a mix.
pub fn render_blocks(
    project: &Project,
    pool: &MediaPool,
    range: TimeRange,
    sample_rate: u32,
    mut sink: impl FnMut(&[f32], &[f32]),
    progress: impl FnMut(f32),
) -> Result<(), BounceError> {
    let rate = if project.playrate.is_normal() { 1.0 } else { project.playrate.rate };
    let played = project.at_playrate();
    let range = TimeRange { start: range.start / rate, end: range.end / rate };
    let sink = |l: &[f32], r: &[f32], _: &[Vec<f32>]| {
        sink(l, r);
        Ok(())
    };
    render_mix(played.as_ref(), pool, range, sample_rate, false, sink, progress)
}

/// Renders the mix of `range` block by block into `sink`.
fn render_mix(
    project: &Project,
    pool: &MediaPool,
    range: TimeRange,
    sample_rate: u32,
    network: bool,
    mut sink: impl FnMut(&[f32], &[f32], &[Vec<f32>]) -> Result<(), BounceError>,
    mut progress: impl FnMut(f32),
) -> Result<(), BounceError> {
    if range.is_empty() {
        return Err(BounceError::EmptyRange);
    }
    // One registry for both builds, so a rebuild keeps the effects (and the network
    // connections a render's network effects open) rather than starting them again.
    let mut fx = FxRegistry::new(sample_rate);
    fx.project_dir = project.path.as_deref().and_then(Path::parent).map(Into::into);
    fx.render = network;
    let mut build = || RenderGraph::build(project, pool, &mut MeterRegistry::default(), &mut fx, sample_rate);
    let mut graph = build();
    let start = (range.start * sample_rate as f64).round() as i64;
    let total = (range.length() * sample_rate as f64).round() as i64;
    let sr = sample_rate as f64;
    let reads = ((start - graph.latency()) as f64 / sr, (start + total + graph.media_read_ahead()) as f64 / sr);
    if !pool.covers(reads.0, reads.1) {
        for e in pool.load_for_render(project, sample_rate, None) {
            eprintln!("warning: {e}");
        }
        graph = build();
    }
    let max = RenderScratch::MAX_BLOCK;
    let mut blocks = Vec::new();
    // Pre-roll through the plugin latency so lookahead effects have heard the first frames.
    let mut pre = graph.latency();
    while pre > 0 {
        let n = graph.block_len(start - pre, (pre as usize).min(max));
        blocks.push((start - pre, n));
        pre -= n as i64;
    }
    let mut done = 0i64;
    while done < total {
        let n = graph.block_len(start + done, ((total - done) as usize).min(max));
        blocks.push((start + done, n));
        done += n as i64;
    }
    let emit = |pos: i64, n: usize, l: &[f32], r: &[f32], extra: &[Vec<f32>]| {
        if pos < start {
            return Ok(());
        }
        sink(&l[..n], &r[..n], extra)?;
        progress((pos + n as i64 - start) as f32 / total as f32);
        Ok(())
    };
    match graph.all_ahead() {
        Some(ahead) => pipelined(&ahead, &blocks, project.tracks.len(), emit),
        None => serial(&graph, &blocks, project.tracks.len(), emit),
    }
}

fn serial(
    graph: &RenderGraph,
    blocks: &[(i64, usize)],
    tracks: usize,
    mut emit: impl FnMut(i64, usize, &[f32], &[f32], &[Vec<f32>]) -> Result<(), BounceError>,
) -> Result<(), BounceError> {
    let max = RenderScratch::MAX_BLOCK;
    let mut scratch = RenderScratch::new(tracks);
    let (mut l, mut r) = (vec![0.0f32; max], vec![0.0f32; max]);
    // Master channels 3 and up, for multichannel renders.
    let mut extra = vec![vec![0.0f32; max]; graph.master_channels - 2];
    for &(pos, n) in blocks {
        graph.render(pos, &mut l[..n], &mut r[..n], &mut scratch);
        graph.master_extra(n, &mut extra);
        emit(pos, n, &l, &r, &extra)?;
    }
    Ok(())
}

/// Renders `blocks` on three threads at once, each up to a few blocks ahead of the next: the
/// tracks, the master effects up to a split, and the master effects after it with whatever
/// `emit` does with the mix. Every effect still hears each block once and in order, so the mix
/// is the one `serial` renders. The split goes where it evens out the two master threads'
/// time once a few blocks have shown what each effect takes; it only ever moves to an earlier
/// effect, so no effect runs on both threads at once.
fn pipelined(
    graph: &RenderGraph,
    blocks: &[(i64, usize)],
    tracks: usize,
    mut emit: impl FnMut(i64, usize, &[f32], &[f32], &[Vec<f32>]) -> Result<(), BounceError>,
) -> Result<(), BounceError> {
    type Mix = (Vec<f32>, Vec<f32>, Vec<Vec<f32>>);
    let max = RenderScratch::MAX_BLOCK;
    let sink_channels = graph.ahead.as_ref().map_or(0, |p| p.channels);
    let steps = graph.master_chain.steps.len();
    let split = AtomicUsize::new(if graph.master_splits() { steps } else { usize::MAX });
    std::thread::scope(|scope| {
        let (sinks_tx, sinks_rx) = sync_channel::<Vec<Vec<f32>>>(PIPELINED_BLOCKS);
        let (sinks_back, sinks_free) = channel();
        let (mix_tx, mix_rx) = sync_channel::<(Mix, usize)>(PIPELINED_BLOCKS);
        let (mix_back, mix_free) = channel::<Mix>();
        for _ in 0..PIPELINED_BLOCKS {
            let _ = sinks_back.send(vec![vec![0.0f32; max]; sink_channels]);
            let _ = mix_back.send((vec![0.0; max], vec![0.0; max], vec![vec![0.0; max]; graph.master_channels - 2]));
        }
        let split = &split;
        scope.spawn(move || {
            let mut scratch = RenderScratch::new(tracks);
            let input = LiveInput::default();
            for &(pos, n) in blocks {
                let Ok(mut sinks) = sinks_free.recv() else { return };
                graph.render_ahead(pos, n, &mut scratch, &input, &mut sinks, offline_threads(), &|| false);
                if sinks_tx.send(sinks).is_err() {
                    return;
                }
            }
        });
        scope.spawn(move || {
            let mut scratch = RenderScratch::new(tracks);
            let input = LiveInput::default();
            for &(pos, n) in blocks {
                let (Ok(sinks), Ok((mut l, mut r, mut extra))) = (sinks_rx.recv(), mix_free.recv()) else { return };
                let upto = split.load(Ordering::Relaxed);
                graph.render_live_until(pos, &mut l[..n], &mut r[..n], &mut scratch, &input, &sinks, upto);
                let _ = sinks_back.send(sinks);
                graph.master_extra(n, &mut extra);
                if mix_tx.send(((l, r, extra), upto)).is_err() {
                    return;
                }
            }
        });
        let input = LiveInput::default();
        for (k, &(pos, n)) in blocks.iter().enumerate() {
            let Ok(((mut l, mut r, extra), upto)) = mix_rx.recv() else { break };
            if upto < steps {
                graph.render_master(pos, &mut l[..n], &mut r[..n], &input, upto..steps);
            }
            emit(pos, n, &l, &r, &extra)?;
            let _ = mix_back.send((l, r, extra));
            if k == CALIBRATION_BLOCKS && upto == steps {
                split.store(even_split(&graph.master_chain.step_cpu()), Ordering::Relaxed);
            }
        }
        Ok(())
    })
}

/// Blocks each thread of an offline render may be ahead of the next.
const PIPELINED_BLOCKS: usize = 3;

/// Blocks an offline render times the master effects over before splitting them.
const CALIBRATION_BLOCKS: usize = 8;

/// Where to split steps that took `cpu` so the two parts take about as long (at least one
/// step in each).
fn even_split(cpu: &[u64]) -> usize {
    let total: u64 = cpu.iter().sum();
    let mut before = 0;
    let mut best = (u64::MAX, cpu.len());
    for (s, &c) in cpu.iter().enumerate().take(cpu.len().saturating_sub(1)) {
        before += c;
        best = best.min((before.max(total - before), s + 1));
    }
    best.1
}

/// TPDF dither of one LSB, optionally with first-order noise shaping that pushes the error
/// towards high frequencies.
struct Dither {
    rng: u64,
    shape: bool,
    error: [f32; 64],
}

impl Dither {
    fn uniform(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 40) as f32 / (1u64 << 24) as f32
    }

    fn quantize(&mut self, s: f32, channel: usize, bits: u32) -> i32 {
        let scale = (1i64 << (bits - 1)) as f32;
        let v = s * scale - if self.shape { self.error[channel] } else { 0.0 };
        let noise = self.uniform() - self.uniform();
        let q = (v + noise + 0.5).floor().clamp(-scale, scale - 1.0);
        self.error[channel] = q - v;
        q as i32
    }
}

/// Writes rendered blocks with a gain, mixing down to mono when asked.
struct SampleWriter {
    writer: PcmWriter,
    depth: BitDepth,
    channels: u16,
    gain: f32,
    dither: Option<Dither>,
}

impl SampleWriter {
    fn create(
        path: &Path,
        sample_rate: u32,
        channels: u16,
        depth: BitDepth,
        finish: Finish,
        file: &FileSpec,
    ) -> Result<Self, BounceError> {
        let channels = channels.clamp(1, 64);
        let dither = (finish.dither && matches!(depth, BitDepth::Uint8 | BitDepth::Int16 | BitDepth::Int24))
            .then_some(Dither { rng: 0x9e37_79b9_7f4a_7c15, shape: finish.noise_shape, error: [0.0; 64] });
        let writer =
            PcmWriter::create(path, file.container, depth.sample(), channels, sample_rate, file.extras.clone())?;
        Ok(Self { writer, depth, channels, gain: 1.0, dither })
    }

    /// Writes a block: the master's first pair, and `extra` channels for renders with more.
    fn write(&mut self, l: &[f32], r: &[f32], extra: &[Vec<f32>]) -> Result<(), BounceError> {
        for i in 0..l.len() {
            let sample = |c: usize| match c {
                0 => l[i],
                1 => r[i],
                c => extra.get(c - 2).map_or(0.0, |b| b[i]),
            };
            let gain = self.gain as f64;
            // REAPER mixes down to mono in double precision.
            let mono = [0.5 * (l[i] as f64 + r[i] as f64) * gain];
            let mut frame = [0.0f64; 64];
            for (c, f) in frame.iter_mut().enumerate().take(self.channels as usize) {
                *f = sample(c) as f64 * gain;
            }
            let samples = if self.channels == 1 { &mono[..] } else { &frame[..self.channels as usize] };
            for (c, &s) in samples.iter().enumerate() {
                match (self.depth, &mut self.dither) {
                    (BitDepth::Float32 | BitDepth::Float64 | BitDepth::ULaw, _) => self.writer.float(s)?,
                    (BitDepth::Uint8, Some(d)) => self.writer.int(d.quantize(s as f32, c, 8))?,
                    (BitDepth::Uint8, None) => self.writer.int(quantize(s, 8))?,
                    (BitDepth::Int16, Some(d)) => self.writer.int(d.quantize(s as f32, c, 16))?,
                    (BitDepth::Int24, Some(d)) => self.writer.int(d.quantize(s as f32, c, 24))?,
                    (BitDepth::Int16, None) => self.writer.int(quantize(s, 16))?,
                    (BitDepth::Int24, None) => self.writer.int(quantize(s, 24))?,
                    (BitDepth::Int32, _) => self.writer.int(quantize(s, 32))?,
                }
            }
        }
        Ok(())
    }
}

/// Levels of a render, for normalising it.
struct Measure {
    peak: f32,
    true_peak: f32,
    sum_squares: f64,
    samples: u64,
    loudness: LoudnessScan,
    /// The last few samples per channel, for the oversampled true peak.
    history: [[f32; 8]; 2],
}

impl Measure {
    fn new(sample_rate: u32) -> Self {
        Self {
            peak: 0.0,
            true_peak: 0.0,
            sum_squares: 0.0,
            samples: 0,
            loudness: LoudnessScan::new(sample_rate),
            history: [[0.0; 8]; 2],
        }
    }

    fn push(&mut self, l: &[f32], r: &[f32]) {
        self.loudness.push(l, r);
        for (c, ch) in [l, r].into_iter().enumerate() {
            for &s in ch {
                self.peak = self.peak.max(s.abs());
                self.sum_squares += (s as f64) * (s as f64);
                self.samples += 1;
                let h = &mut self.history[c];
                h.rotate_left(1);
                h[7] = s;
                // Three points between h[3] and h[4], by a Hann-windowed sinc over 8 samples.
                for k in 1..4 {
                    let frac = k as f32 / 4.0;
                    let mut v = 0.0;
                    for (j, &x) in h.iter().enumerate() {
                        let d = j as f32 - 3.0 - frac;
                        let w = 0.5 + 0.5 * (std::f32::consts::PI * d / 4.0).cos();
                        let sinc =
                            if d == 0.0 { 1.0 } else { (std::f32::consts::PI * d).sin() / (std::f32::consts::PI * d) };
                        v += x * sinc * w;
                    }
                    self.true_peak = self.true_peak.max(v.abs());
                }
                self.true_peak = self.true_peak.max(s.abs());
            }
        }
    }

    /// The gain that brings the measure to the target.
    fn gain(&self, n: Normalize) -> f32 {
        let amp = |db: f64| 10f64.powf(db / 20.0);
        let level = match n.source {
            NormalizeSource::Peak => self.peak as f64,
            NormalizeSource::TruePeak => self.true_peak as f64,
            // Both channels summed, as loudness is; REAPER's RMS reads within about 1 % of it.
            NormalizeSource::Rms => (2.0 * self.sum_squares / self.samples.max(1) as f64).sqrt(),
            NormalizeSource::LufsIntegrated => amp(self.loudness.integrated()),
            NormalizeSource::LufsMomentaryMax => amp(self.loudness.max_momentary()),
            NormalizeSource::LufsShortTermMax => amp(self.loudness.max_short_term()),
        };
        if level > 0.0 && level.is_finite() { (n.target / level) as f32 } else { 1.0 }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_wav(
    project: &Project,
    pool: &MediaPool,
    range: TimeRange,
    sample_rate: u32,
    channels: u16,
    depth: BitDepth,
    path: &Path,
    file: &FileSpec,
    finish: Finish,
    progress: impl FnMut(f32),
) -> Result<(), BounceError> {
    let Some(normalize) = finish.normalize else {
        let mut out = SampleWriter::create(path, sample_rate, channels, depth, finish, file)?;
        render_mix(project, pool, range, sample_rate, finish.network, |l, r, extra| out.write(l, r, extra), progress)?;
        return Ok(out.writer.finalize()?);
    };
    // Normalising needs the whole render measured first; it is kept in a float file rather
    // than rendered twice, so effects that do not repeat themselves cannot miss the target.
    let raw = path.with_extension("scythe-unnormalized.wav");
    // The temporary file keeps every channel the output needs (a mono output is mixed later).
    let kept = channels.max(2);
    let mut measure = Measure::new(sample_rate);
    let first = (|| {
        let mut tmp =
            SampleWriter::create(&raw, sample_rate, kept, BitDepth::Float32, Finish::default(), &FileSpec::plain())?;
        render_mix(
            project,
            pool,
            range,
            sample_rate,
            finish.network,
            |l, r, extra| {
                measure.push(l, r);
                tmp.write(l, r, extra)
            },
            progress,
        )?;
        Ok::<(), BounceError>(tmp.writer.finalize()?)
    })();
    let second = first.and_then(|()| {
        let mut out = SampleWriter::create(path, sample_rate, channels, depth, finish, file)?;
        out.gain = measure.gain(normalize);
        let mut reader = hound::WavReader::open(&raw)?;
        let mut samples = reader.samples::<f32>();
        let mut chans: Vec<Vec<f32>> = (0..kept).map(|_| Vec::with_capacity(RenderScratch::MAX_BLOCK)).collect();
        'blocks: loop {
            chans.iter_mut().for_each(Vec::clear);
            while chans[0].len() < RenderScratch::MAX_BLOCK {
                for c in chans.iter_mut() {
                    let Some(s) = samples.next() else { break 'blocks };
                    c.push(s?);
                }
            }
            let (pair, extra) = chans.split_at(2);
            out.write(&pair[0], &pair[1], extra)?;
        }
        if !chans[0].is_empty() {
            let len = chans.iter().map(Vec::len).min().unwrap_or(0);
            chans.iter_mut().for_each(|c| c.truncate(len));
            let (pair, extra) = chans.split_at(2);
            out.write(&pair[0], &pair[1], extra)?;
        }
        Ok(out.writer.finalize()?)
    });
    let _ = std::fs::remove_file(&raw);
    second
}

/// Full scale is 2^(bits-1), rounding halves up, as REAPER writes integer samples.
pub(crate) fn quantize(s: f64, bits: u32) -> i32 {
    let scale = (1i64 << (bits - 1)) as f64;
    (s * scale + 0.5).floor().clamp(-scale, scale - 1.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::decode_file;
    use scythe_core::render_settings::CdTracks;
    use scythe_core::{Item, Take};

    /// A guitar rig on a track without items renders silence from the first frame, wherever
    /// the render starts.
    #[test]
    fn a_rig_fed_silence_renders_silence_from_the_start() {
        let dir = std::env::temp_dir().join(format!("scythe-bounce-rig-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("amp.nam");
        std::fs::write(&model, crate::nam::tests::SETTLING_MODEL).unwrap();
        let mut settings = crate::rig::RigSettings::default();
        settings.amp.model = Some(model.to_string_lossy().into_owned());
        let mut p = Project::default();
        let t = p.add_track("Guitar");
        p.track_mut(t).unwrap().fx.push(crate::rig::new_rig(&settings));
        let pool = MediaPool::default();
        for start in [0.0, 12.5] {
            let mut peak = 0.0f32;
            let sink = |l: &[f32], r: &[f32]| peak = l.iter().chain(r).fold(peak, |m, s| m.max(s.abs()));
            render_blocks(&p, &pool, TimeRange::new(start, start + 0.2), 48_000, sink, |_| {}).unwrap();
            assert!(peak < 10f32.powf(-90.0 / 20.0), "from {start} s: {} dBFS", 20.0 * peak.log10());
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Overlapping the master effects with the next blocks' tracks gives the same samples as
    /// rendering every block in turn.
    #[test]
    fn pipelined_renders_match_serial_ones_bit_for_bit() {
        use crate::builtin::Builtin;
        let dir = std::env::temp_dir().join(format!("scythe-bounce-pipelined-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("noise.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&src, spec).unwrap();
        let mut x = 0x2545_f491_4f6c_dd1du64;
        for i in 0..96_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let env = if (i / 6000) % 2 == 0 { 0.9 } else { 0.05 };
            w.write_sample(((x >> 40) as f32 / (1u64 << 23) as f32 - 1.0) * env).unwrap();
        }
        w.finalize().unwrap();
        let mut p = Project::default();
        let bus = p.add_track("bus");
        for (name, fx) in [("a", Builtin::Compressor), ("b", Builtin::Delay), ("c", Builtin::Eq)] {
            let t = p.add_track(name);
            let track = p.track_mut(t).unwrap();
            track.fx.push(fx.slot());
            track.items.push(Item::new(0.1, 1.8, Take::from_file(src.clone())));
            track.sends.push(scythe_core::Send::new(bus));
        }
        p.track_mut(bus).unwrap().fx.push(Builtin::Reverb.slot());
        p.master.fx.push(Builtin::Limiter.slot());
        p.master.fx.push(Builtin::Delay.slot());
        let pool = MediaPool::default();
        pool.load(&src, 48_000).unwrap();

        let range = TimeRange::new(0.0, 2.5);
        let mut piped = Vec::new();
        let sink = |l: &[f32], r: &[f32]| piped.extend(l.iter().zip(r).map(|(&a, &b)| (a, b)));
        render_blocks(&p, &pool, range, 48_000, sink, |_| {}).unwrap();

        let mut fx = FxRegistry::new(48_000);
        let graph = RenderGraph::build(&p, &pool, &mut MeterRegistry::default(), &mut fx, 48_000);
        assert!(graph.all_ahead().is_some());
        let mut scratch = RenderScratch::new(p.tracks.len());
        let (mut l, mut r) = (vec![0.0; RenderScratch::MAX_BLOCK], vec![0.0; RenderScratch::MAX_BLOCK]);
        let mut pos = -graph.latency();
        while pos < 0 {
            let n = (-pos as usize).min(l.len());
            graph.render(pos, &mut l[..n], &mut r[..n], &mut scratch);
            pos += n as i64;
        }
        let mut serial = Vec::new();
        while pos < 120_000 {
            let n = ((120_000 - pos) as usize).min(l.len());
            graph.render(pos, &mut l[..n], &mut r[..n], &mut scratch);
            serial.extend(l[..n].iter().zip(&r[..n]).map(|(&a, &b)| (a, b)));
            pos += n as i64;
        }
        assert_eq!(piped.len(), serial.len());
        assert!(serial.iter().any(|s| s.0 != 0.0));
        let first = piped
            .iter()
            .zip(&serial)
            .position(|(a, b)| a.0.to_bits() != b.0.to_bits() || a.1.to_bits() != b.1.to_bits());
        assert_eq!(first, None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bounce_renders_project_audio() {
        let dir = std::env::temp_dir().join(format!("scythe-bounce-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 8000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&src, spec).unwrap();
        for _ in 0..8000 {
            w.write_sample(0.5f32).unwrap();
        }
        w.finalize().unwrap();

        let mut p = Project::default();
        let t = p.add_track("t");
        p.track_mut(t).unwrap().pan = -1.0;
        let mut item = Item::new(0.5, 0.5, Take::from_file(src.clone()));
        item.fade_in = scythe_core::Fade::default();
        item.fade_out = scythe_core::Fade::default();
        p.track_mut(t).unwrap().items.push(item);

        let pool = MediaPool::default();
        pool.load(&src, 8000).unwrap();
        let out = dir.join("out.wav");
        let mut last = 0.0;
        bounce_to_wav(&p, &pool, TimeRange::new(0.0, 1.0), 8000, BitDepth::Float32, &out, |f| last = f).unwrap();
        assert_eq!(last, 1.0);

        let data = decode_file(&out).unwrap();
        assert_eq!(data.frames(), 8000);
        assert_eq!(data.channels[0][3999], 0.0);
        assert!((data.channels[0][4000] - 0.5).abs() < 1e-6);
        assert_eq!(data.channels[1][4000], 0.0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mono_renders_average_the_channels() {
        let dir = std::env::temp_dir().join(format!("scythe-mono-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&src, spec).unwrap();
        for _ in 0..800 {
            w.write_sample(0.5f32).unwrap();
            w.write_sample(0.125f32).unwrap();
        }
        w.finalize().unwrap();
        let mut p = Project::default();
        let t = p.add_track("t");
        let mut item = Item::new(0.0, 0.1, Take::from_file(src.clone()));
        item.fade_in = scythe_core::Fade::default();
        item.fade_out = scythe_core::Fade::default();
        p.track_mut(t).unwrap().items.push(item);
        let pool = MediaPool::default();
        pool.load(&src, 8000).unwrap();
        let out = dir.join("out.wav");
        let encoding = Encoding::wav(BitDepth::Float32);
        bounce(&p, &pool, TimeRange::new(0.0, 0.1), 8000, 1, encoding, &out, |_| {}).unwrap();
        let data = decode_file(&out).unwrap();
        assert_eq!(data.channels.len(), 1);
        assert!((data.channels[0][400] - 0.3125).abs() < 1e-6, "{}", data.channels[0][400]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn faster_takes_keep_their_pitch_when_asked() {
        let dir = std::env::temp_dir().join(format!("scythe-stretch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("sine.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 8000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&src, spec).unwrap();
        for i in 0..16000 {
            w.write_sample(0.5 * (std::f32::consts::TAU * 440.0 * i as f32 / 8000.0).sin()).unwrap();
        }
        w.finalize().unwrap();
        let pool = MediaPool::default();
        pool.load(&src, 8000).unwrap();

        let crossings = |preserve: bool| {
            let mut take = Take::from_file(src.clone());
            take.playrate = 2.0;
            take.preserve_pitch = preserve;
            let mut p = Project::default();
            let t = p.add_track("t");
            p.track_mut(t).unwrap().items.push(Item::new(0.0, 1.0, take));
            pool.prepare_project(&p);
            let out = dir.join("out.wav");
            bounce(&p, &pool, TimeRange::new(0.0, 1.0), 8000, 1, Encoding::wav(BitDepth::Float32), &out, |_| {})
                .unwrap();
            let x = &decode_file(&out).unwrap().channels[0];
            x[2000..6000].windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() * 2
        };
        let kept = crossings(true);
        let doubled = crossings(false);
        assert!((kept as i32 - 440).abs() <= 4, "{kept} Hz");
        assert!((doubled as i32 - 880).abs() <= 4, "{doubled} Hz");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn dither_adds_noise_of_an_lsb() {
        let path = std::env::temp_dir().join(format!("scythe-dither-{}.wav", std::process::id()));
        let finish = Finish { dither: true, ..Finish::default() };
        let mut w = SampleWriter::create(&path, 8000, 1, BitDepth::Int16, finish, &FileSpec::plain()).unwrap();
        let level = 1000.25 / 32767.0;
        w.write(&[level; 4000], &[level; 4000], &[]).unwrap();
        w.writer.finalize().unwrap();
        let samples: Vec<i32> =
            hound::WavReader::open(&path).unwrap().samples::<i16>().map(|s| s.unwrap() as i32).collect();
        std::fs::remove_file(&path).ok();
        assert!(samples.iter().all(|s| (999..=1002).contains(s)), "TPDF stays within a step either side");
        let mean = samples.iter().sum::<i32>() as f64 / samples.len() as f64;
        assert!((mean - 1000.25).abs() < 0.05, "the level survives on average: {mean}");
    }

    #[test]
    fn multichannel_master_renders_every_channel() {
        let dir = std::env::temp_dir().join(format!("scythe-bounce-mc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("quad.wav");
        let spec = hound::WavSpec {
            channels: 4,
            sample_rate: 8000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&src, spec).unwrap();
        for _ in 0..8000 {
            for c in 1..=4 {
                w.write_sample(c as f32 / 10.0).unwrap();
            }
        }
        w.finalize().unwrap();

        let mut p = Project::default();
        p.master.channels = 4;
        p.master.volume = 0.5;
        let t = p.add_track("t");
        p.track_mut(t).unwrap().channels = 4;
        let mut item = Item::new(0.0, 1.0, Take::from_file(src.clone()));
        (item.fade_in, item.fade_out) = (scythe_core::Fade::default(), scythe_core::Fade::default());
        p.track_mut(t).unwrap().items.push(item);
        let pool = MediaPool::default();
        pool.load(&src, 8000).unwrap();
        let out = dir.join("out.wav");
        let wav = Encoding::wav(BitDepth::Float32);
        bounce(&p, &pool, TimeRange::new(0.0, 1.0), 8000, 4, wav, &out, |_| {}).unwrap();
        let data = decode_file(&out).unwrap();
        assert_eq!(data.channels.len(), 4);
        let at = |c: usize| data.channels[c][4000];
        assert!(
            (0..4).all(|c| (at(c) - (c + 1) as f32 / 20.0).abs() < 1e-6),
            "{:?}",
            (0..4).map(at).collect::<Vec<_>>()
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn disc_renders_other_than_stereo_leave_empty_files() {
        let dir = std::env::temp_dir().join(format!("scythe-bounce-disc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = Project::default();
        let pool = MediaPool::default();
        let range = TimeRange::new(0.0, 1.0);
        let cd = Encoding::CdImage(CdImage { tracks: CdTracks::Markers, lead_in_ms: 0, hash_markers_only: false });
        for (encoding, out, files, channels) in [
            (cd.clone(), "out.cue", &["out.cue", "out.bin"][..], 1),
            (cd, "out.cue", &["out.cue", "out.bin"], 4),
            (Encoding::Ddp, "out.DAT", &["OUT.DAT"], 1),
        ] {
            let out = dir.join(out);
            let err = bounce(&p, &pool, range, crate::disc::RATE, channels, encoding, &out, |_| {}).unwrap_err();
            assert!(err.to_string().contains("sample rate or channel count may not be compatible"), "{err}");
            for f in files {
                assert_eq!(std::fs::metadata(dir.join(f)).unwrap().len(), 0, "{f}");
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn quantize_clips() {
        assert_eq!(quantize(2.0, 16), 32767);
        assert_eq!(quantize(-1.0, 16), -32768);
        assert_eq!(quantize(0.0, 24), 0);
        // REAPER's rounding, checked against its 16- and 24-bit renders.
        assert_eq!((quantize(0.5 / 32768.0, 16), quantize(-0.5 / 32768.0, 16)), (1, 0));
    }
}
