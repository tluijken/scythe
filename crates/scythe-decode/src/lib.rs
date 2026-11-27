//! Audio files decoded with Symphonia, Ogg Opus with opus-pure, the way REAPER reads them: what
//! Scythe's media items and ScyEQ-Pro's EQ Match references (in Scythe and in the plugin) are read
//! with.

use std::fmt;
use std::fs::File;
use std::path::Path;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_MP1, CODEC_ID_MP2, CODEC_ID_MP3, CODEC_ID_PCM_F64BE_PLANAR, CODEC_ID_PCM_S32LE,
};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

/// The file types offered when picking a reference file for EQ Match.
pub const REFERENCE_EXTENSIONS: &[&str] = &["wav", "flac", "mp3", "ogg", "opus", "aif", "aiff"];

/// Decoded audio, planar, one `Vec` per channel.
#[derive(Debug, Clone, PartialEq)]
pub struct Audio {
    pub sample_rate: u32,
    pub channels: Vec<Vec<f32>>,
}

#[derive(Debug)]
pub enum Error {
    Open(std::io::Error),
    Decode(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Open(e) => write!(f, "cannot open: {e}"),
            Error::Decode(message) => write!(f, "unsupported or corrupt media: {message}"),
        }
    }
}

impl std::error::Error for Error {}

/// Decodes `path` as a REAPER media item reads it, or with `sampler` as ReaSamplOmatic5000
/// loads a sample. Both play MP3 gapless, as REAPER 7.65 does: the Xing/Info header frame, the
/// encoder and decoder delay and the padding (from the LAME header) are left out.
pub fn decode(path: &Path, sampler: bool) -> Result<Audio, Error> {
    let mut stream = Stream::open(path)?;
    let mut channels = Vec::new();
    stream.read_from_start(&mut channels, None)?;
    stream.finish(channels, sampler)
}

/// What [`decode_spans`] read of a file.
#[derive(Debug, Clone, PartialEq)]
pub struct Spans {
    /// The file's samples within `read` as [`decode`] gives them, silence elsewhere, up to the
    /// end of the last span or of the file.
    pub audio: Audio,
    /// The frames holding the file's samples, in order.
    pub read: Vec<std::ops::Range<usize>>,
    /// Whether `audio` ends where the file does.
    pub to_end: bool,
}

/// Decodes the parts of `path` a media item reads: `spans` in seconds of the file, each widened
/// by `pad` frames. Uncompressed files seek to each span; anything else decodes from the start
/// up to the last span's end, which gives the same samples as decoding the whole file.
pub fn decode_spans(path: &Path, spans: &[(f64, f64)], pad: usize) -> Result<Spans, Error> {
    let mut stream = Stream::open(path)?;
    let Some(rate) = stream.rate.filter(|&r| r > 0) else {
        let audio = stream.finish_whole()?;
        let frames = audio.channels.first().map_or(0, Vec::len);
        return Ok(Spans { audio, read: std::iter::once(0..frames).collect(), to_end: true });
    };
    let mut frames: Vec<std::ops::Range<usize>> = spans
        .iter()
        .filter(|(a, b)| b > a)
        .map(|&(a, b)| {
            let from = ((a * rate as f64).floor().max(0.0) as usize).saturating_sub(pad);
            from..(b * rate as f64).ceil().max(0.0) as usize + pad
        })
        .collect();
    frames.sort_by_key(|r| r.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
    for r in frames {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    let Some(end) = merged.last().map(|r| r.end) else {
        return Ok(Spans { audio: Audio { sample_rate: rate, channels: Vec::new() }, read: Vec::new(), to_end: false });
    };
    let mut channels = Vec::new();
    if !stream.seekable() {
        let mut to_end = stream.read_from_start(&mut channels, Some(end))?;
        // The spans were placed at the rate the header gave; a stream at another reads on.
        if !to_end && stream.rate != Some(rate) {
            to_end = stream.read_from_start(&mut channels, None)?;
        }
        let audio = stream.finish(channels, false)?;
        let frames = audio.channels.first().map_or(0, Vec::len);
        return Ok(Spans { audio, read: std::iter::once(0..frames).collect(), to_end });
    }
    let mut read = Vec::new();
    let mut to_end = false;
    for span in merged {
        let Some(stop) = stream.read_span(&mut channels, span.clone(), end)? else {
            to_end = true;
            break;
        };
        read.push(span.start..stop);
        if stop < span.end {
            to_end = true;
            break;
        }
    }
    let len = read.last().map_or(0, |r| r.end);
    for c in &mut channels {
        c.resize(len, 0.0);
    }
    let audio = stream.finish(channels, false)?;
    Ok(Spans { audio, read, to_end })
}

/// An uncompressed file kept open to read any of its frames, exactly as [`decode`] gives them:
/// what media streamed from disk plays from.
pub struct Reader {
    stream: Stream,
    channels: usize,
    frames: usize,
}

impl Reader {
    /// `None` when the file cannot be read in parts (compressed, or no frame count or channel
    /// count in its header).
    pub fn open(path: &Path) -> Result<Option<Self>, Error> {
        let stream = Stream::open(path)?;
        if !stream.seekable() || stream.mpeg {
            return Ok(None);
        }
        let channels = stream
            .format
            .default_track(TrackType::Audio)
            .and_then(|t| t.codec_params.as_ref())
            .and_then(|p| p.audio())
            .and_then(|p| p.channels.as_ref())
            .map_or(0, |c| c.count());
        match (stream.frames, stream.rate) {
            (Some(frames), Some(rate)) if channels > 0 && rate > 0 => Ok(Some(Self { stream, channels, frames })),
            _ => Ok(None),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.stream.rate.unwrap_or(0)
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Reads frames `from..from + out[c].len()` into `out`, one buffer per channel; frames past
    /// the end of the file are left silent. Answers the frames read.
    pub fn read(&mut self, from: usize, out: &mut [Vec<f32>]) -> Result<usize, Error> {
        use symphonia::core::formats::{SeekMode, SeekTo};
        let len = out.first().map_or(0, Vec::len);
        out.iter_mut().for_each(|c| c.fill(0.0));
        if from >= self.frames || len == 0 {
            return Ok(0);
        }
        let to = SeekTo::Timestamp {
            ts: symphonia::core::units::Timestamp::new(from as i64),
            track_id: self.stream.track_id,
        };
        match self.stream.format.seek(SeekMode::Accurate, to) {
            Ok(_) => {}
            Err(SymphoniaError::SeekError(_)) => return Ok(0),
            Err(e) => return Err(Error::Decode(e.to_string())),
        }
        self.stream.decoder.reset();
        let end = from + len;
        let mut stop = from;
        while let Some(packet) = self.stream.next_packet()? {
            let at = packet.pts.get().max(0) as usize;
            if at >= end {
                break;
            }
            let Some(frames) = self.stream.decode_packet(&packet)? else { continue };
            let (a, b) = (at.max(from), (at + frames).min(end));
            if a >= b {
                continue;
            }
            for (dst, src) in out.iter_mut().zip(&self.stream.planes) {
                if b <= src.len() + at {
                    dst[a - from..b - from].copy_from_slice(&src[a - at..b - at]);
                }
            }
            stop = stop.max(b);
            if b == end {
                break;
            }
        }
        Ok(stop - from)
    }
}

/// An opened file's audio track and its decoder.
struct Stream {
    format: Box<dyn symphonia::core::formats::FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::audio::AudioDecoder>,
    track_id: u32,
    rate: Option<u32>,
    /// REAPER's MPEG decoder scales its output by 32767/32768.
    mpeg: bool,
    /// An uncompressed codec whose packets are stamped in frames, which seeks exactly.
    pcm: bool,
    /// The frames the container says the track holds.
    frames: Option<usize>,
    planes: Vec<Vec<f32>>,
}

impl Stream {
    fn open(path: &Path) -> Result<Self, Error> {
        let decode_err = Error::Decode;
        let open_err = Error::Open;
        let file = File::open(path).map_err(open_err)?;
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let probe = |source: Box<dyn MediaSource>| {
            let mss = MediaSourceStream::new(source, Default::default());
            symphonia::default::get_probe()
                .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
                .map_err(|e| decode_err(e.to_string()))
        };

        let mut format = probe(Box::new(file))?;
        let is_mp3 = format
            .default_track(TrackType::Audio)
            .and_then(|t| t.codec_params.as_ref())
            .and_then(|p| p.audio())
            .is_some_and(|p| p.codec == CODEC_ID_MP3);
        if is_mp3 {
            let mut bytes = std::fs::read(path).map_err(open_err)?;
            if lower_lsf_mid_side_gain(&mut bytes) {
                format = probe(Box::new(std::io::Cursor::new(bytes)))?;
            }
        }
        let track = format.default_track(TrackType::Audio).ok_or_else(|| decode_err("no audio track".into()))?;
        let track_id = track.id;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| decode_err("no audio codec parameters".into()))?;
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| decode_err(e.to_string()))?;
        let mpeg = [CODEC_ID_MP1, CODEC_ID_MP2, CODEC_ID_MP3].contains(&params.codec);
        let rate = params.sample_rate;
        let in_frames = rate.is_some_and(|r| {
            track.time_base.is_some_and(|tb| tb.numer.get() == 1 && tb.denom.get() == r) && track.num_frames.is_some()
        });
        let pcm = in_frames && (CODEC_ID_PCM_S32LE..=CODEC_ID_PCM_F64BE_PLANAR).contains(&params.codec);
        let frames = track.num_frames.map(|n| n as usize);
        Ok(Self { format, decoder, track_id, rate, mpeg, pcm, frames, planes: Vec::new() })
    }

    fn seekable(&self) -> bool {
        self.pcm
    }

    /// The next packet of the track, `None` at the end of the stream.
    fn next_packet(&mut self) -> Result<Option<symphonia::core::packet::Packet>, Error> {
        loop {
            match self.format.next_packet() {
                Ok(Some(p)) if p.track_id != self.track_id => continue,
                Ok(Some(p)) => return Ok(Some(p)),
                Ok(None) | Err(SymphoniaError::ResetRequired) => return Ok(None),
                Err(e) => return Err(Error::Decode(e.to_string())),
            }
        }
    }

    /// Decodes a packet into `planes`, answering its frames; `None` for a corrupt packet, which
    /// is skipped: the rest of the stream is usually fine.
    fn decode_packet(&mut self, packet: &symphonia::core::packet::Packet) -> Result<Option<usize>, Error> {
        match self.decoder.decode(packet) {
            Ok(buf) => {
                self.rate = Some(buf.spec().rate());
                buf.copy_to_vecs_planar::<f32>(&mut self.planes);
                Ok(Some(buf.frames()))
            }
            Err(SymphoniaError::DecodeError(_)) => Ok(None),
            Err(e) => Err(Error::Decode(e.to_string())),
        }
    }

    /// Appends the stream from where it stands to `channels`, until at least `until` frames are
    /// there when given. Answers whether the stream ended.
    fn read_from_start(&mut self, channels: &mut Vec<Vec<f32>>, until: Option<usize>) -> Result<bool, Error> {
        loop {
            if until.is_some_and(|u| channels.first().is_some_and(|c| c.len() >= u)) {
                return Ok(false);
            }
            let Some(packet) = self.next_packet()? else { return Ok(true) };
            let Some(frames) = self.decode_packet(&packet)? else { continue };
            if channels.len() < self.planes.len() {
                let have = channels.first().map_or(0, Vec::len);
                channels.resize_with(self.planes.len(), || vec![0.0; have]);
            }
            for (dst, src) in channels.iter_mut().zip(&self.planes) {
                dst.extend_from_slice(&src[..frames.min(src.len())]);
            }
        }
    }

    /// Seeks to `span` and places its frames at their position in `channels`, which start at
    /// `len` frames, or the file's length when shorter (a looped item's span can reach far past
    /// it), and grow as far as frames are read. Answers where the file's samples stopped (`span.end`, or earlier where the
    /// stream ended), `None` when the span starts past the end.
    fn read_span(
        &mut self,
        channels: &mut Vec<Vec<f32>>,
        span: std::ops::Range<usize>,
        len: usize,
    ) -> Result<Option<usize>, Error> {
        use symphonia::core::formats::{SeekMode, SeekTo};
        let to = SeekTo::Timestamp {
            ts: symphonia::core::units::Timestamp::new(span.start as i64),
            track_id: self.track_id,
        };
        match self.format.seek(SeekMode::Accurate, to) {
            Ok(_) => {}
            Err(SymphoniaError::SeekError(_)) => return Ok(None),
            Err(e) => return Err(Error::Decode(e.to_string())),
        }
        self.decoder.reset();
        let mut stop = span.start;
        while let Some(packet) = self.next_packet()? {
            let at = packet.pts.get().max(0) as usize;
            if at >= span.end {
                return Ok(Some(span.end));
            }
            let Some(frames) = self.decode_packet(&packet)? else { continue };
            if channels.len() < self.planes.len() {
                let size = channels.first().map_or(len.min(self.frames.unwrap_or(len)), Vec::len);
                channels.resize_with(self.planes.len(), || vec![0.0; size]);
            }
            let (from, to) = (at.max(span.start), (at + frames).min(span.end));
            for (dst, src) in channels.iter_mut().zip(&self.planes) {
                if from < to && to <= src.len() + at {
                    if dst.len() < to {
                        dst.resize(to, 0.0);
                    }
                    dst[from..to].copy_from_slice(&src[from - at..to - at]);
                }
            }
            stop = stop.max(to);
        }
        Ok(Some(stop))
    }

    fn finish_whole(mut self) -> Result<Audio, Error> {
        let mut channels = Vec::new();
        self.read_from_start(&mut channels, None)?;
        self.finish(channels, false)
    }

    fn finish(self, mut channels: Vec<Vec<f32>>, sampler: bool) -> Result<Audio, Error> {
        let sample_rate = self.rate.unwrap_or(0);
        if channels.is_empty() || sample_rate == 0 {
            return Err(Error::Decode("stream contains no audio".into()));
        }
        if self.mpeg {
            // The sampler keeps the decoder's 16-bit output; items get it unrounded and unclipped.
            for s in channels.iter_mut().flatten() {
                *s = if sampler {
                    (*s * 32767.0).round().clamp(-32768.0, 32767.0) / 32768.0
                } else {
                    *s * (32767.0 / 32768.0)
                };
            }
        }
        Ok(Audio { sample_rate, channels })
    }
}

/// Decodes an EQ Match reference file: what [`decode`] reads and Ogg Opus, which Symphonia does
/// not, as Scythe's media items read them. Only the first two channels, which is all a reference
/// is measured from.
pub fn decode_reference(path: &Path) -> Result<Audio, Error> {
    let mut audio = decode(path, false).or_else(|e| if is_ogg_opus(path) { decode_opus(path) } else { Err(e) })?;
    audio.channels.truncate(2);
    Ok(audio)
}

/// Whether `path` is an Ogg stream holding Opus.
pub fn is_ogg_opus(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 64];
    let n = File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    head[..n].starts_with(b"OggS") && head[..n].windows(8).any(|w| w == b"OpusHead")
}

/// An Ogg Opus file decoded at 48 kHz the way REAPER plays it: the header's pre-skip and the
/// last page's end trim are applied, its output gain too, and surround streams keep the Vorbis
/// channel order of the file.
pub fn decode_opus(path: &Path) -> Result<Audio, Error> {
    use opus_pure::{MAX_PACKET_SAMPLES, OggOpusReader, OpusMSDecoder, Trim};
    let decode_err = |e: opus_pure::Error| Error::Decode(e.to_string());
    let file = File::open(path).map_err(Error::Open)?;
    let mut reader = OggOpusReader::new(std::io::BufReader::new(file)).map_err(decode_err)?;
    let head = reader.head().clone();
    let nch = usize::from(head.channel_count);
    let mut trim = Trim::new(&head, 48_000, nch).map_err(decode_err)?;
    let mut buf = vec![0f32; MAX_PACKET_SAMPLES * nch];
    let mut channels = vec![Vec::new(); nch];
    let mut keep = |packet: &opus_pure::OggPacket, decoded: &[f32]| {
        for frame in trim.keep(packet, decoded).chunks_exact(nch) {
            for (dst, s) in channels.iter_mut().zip(frame) {
                dst.push(*s);
            }
        }
    };
    if head.mapping_family == 0 {
        let mut decoder = head.decoder(48_000).map_err(decode_err)?;
        while let Some(packet) = reader.read_packet().map_err(decode_err)? {
            let n = decoder.decode(&packet.data, MAX_PACKET_SAMPLES, &mut buf).map_err(decode_err)?;
            keep(&packet, &buf[..n * nch]);
        }
    } else {
        let mut decoder = OpusMSDecoder::new(48_000, nch, head.mapping_family).map_err(decode_err)?;
        for d in decoder.streams_mut() {
            d.gain_q8 = i32::from(head.output_gain_q8);
        }
        while let Some(packet) = reader.read_packet().map_err(decode_err)? {
            let n = decoder.decode(&packet.data, MAX_PACKET_SAMPLES, &mut buf).map_err(decode_err)?;
            keep(&packet, &buf[..n * nch]);
        }
    }
    drop(keep);
    if channels.first().is_none_or(Vec::is_empty) {
        return Err(Error::Decode("stream contains no audio".into()));
    }
    Ok(Audio { sample_rate: 48_000, channels })
}

/// REAPER's MP3 decoder plays mid/side granules of MPEG-2 and 2.5 (LSF) Layer III streams
/// 3 dB low: their 1/sqrt(2) mid/side factor is applied twice. MPEG-1 is decoded correctly.
/// Lowering the global gain of such granules by 2 steps (2^(-2/4)) makes a correct decoder
/// produce the same samples. Returns whether any frame changed.
fn lower_lsf_mid_side_gain(bytes: &mut [u8]) -> bool {
    const LSF_BITRATES: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    const LSF_RATES: [[u32; 3]; 2] = [[11025, 12000, 8000], [22050, 24000, 16000]];
    // (version, frame length) of a Layer III header at `at`, when it is one.
    let header = |bytes: &[u8], at: usize| -> Option<(u32, usize)> {
        let h = u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
        let (version, layer, bitrate, rate) = ((h >> 19) & 3, (h >> 17) & 3, (h >> 12) & 15, (h >> 10) & 3);
        if h >> 21 != 0x7ff || version == 1 || layer != 1 || bitrate == 0 || bitrate == 15 || rate == 3 {
            return None;
        }
        let padding = ((h >> 9) & 1) as usize;
        let len = if version == 3 {
            const BITRATES: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
            const RATES: [u32; 3] = [44100, 48000, 32000];
            144_000 * BITRATES[bitrate as usize] / RATES[rate as usize]
        } else {
            72_000 * LSF_BITRATES[bitrate as usize] / LSF_RATES[(version / 2) as usize][rate as usize]
        };
        Some((version, len as usize + padding))
    };
    let mut at = 0;
    if bytes.starts_with(b"ID3") && bytes.len() >= 10 {
        let size = bytes[6..10].iter().fold(0usize, |n, &b| (n << 7) | (b & 0x7f) as usize);
        at = 10 + size + if bytes[5] & 0x10 != 0 { 10 } else { 0 };
    }
    let mut changed = false;
    let mut synced = false;
    while at + 4 <= bytes.len() {
        let Some((version, len)) = header(bytes, at) else {
            synced = false;
            at += 1;
            continue;
        };
        // A sync word found by scanning counts only when the next frame follows it.
        if !synced && at + len + 4 <= bytes.len() && header(bytes, at + len).is_none() {
            at += 1;
            continue;
        }
        synced = true;
        let (mode, mode_ext) = ((bytes[at + 3] >> 6) & 3, (bytes[at + 3] >> 4) & 3);
        let side_info = at + 4 + if bytes[at + 1] & 1 == 0 { 2 } else { 0 };
        if version != 3 && mode == 1 && mode_ext & 2 != 0 && side_info + 13 <= bytes.len() {
            // LSF side info: main_data_begin (8), private bits (2), then per channel 63 bits
            // with the 8-bit global gain at bit 21.
            for bit in [side_info * 8 + 31, side_info * 8 + 94] {
                let (byte, shift) = (bit / 8, 8 - bit % 8);
                let word = u16::from_be_bytes([bytes[byte], bytes[byte + 1]]);
                let gain = (word >> shift) & 0xff;
                let lowered = gain.saturating_sub(2);
                if lowered != gain {
                    let word = (word & !(0xff << shift)) | (lowered << shift);
                    bytes[byte..byte + 2].copy_from_slice(&word.to_be_bytes());
                    changed = true;
                }
            }
        }
        at += len.max(1);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The picker offers Ogg Opus, which `decode_reference` reads, under its own extension too.
    #[test]
    fn the_reference_picker_offers_opus() {
        assert!(REFERENCE_EXTENSIONS.contains(&"opus"));
    }

    #[test]
    fn lowers_only_lsf_mid_side_granules() {
        let gain = |bytes: &[u8], bit: usize| {
            (u16::from_be_bytes([bytes[bit / 8], bytes[bit / 8 + 1]]) >> (8 - bit % 8)) & 0xff
        };
        let set = |bytes: &mut [u8], bit: usize, v: u16| {
            let word = u16::from_be_bytes([bytes[bit / 8], bytes[bit / 8 + 1]]) & !(0xff << (8 - bit % 8));
            bytes[bit / 8..bit / 8 + 2].copy_from_slice(&(word | (v << (8 - bit % 8))).to_be_bytes());
        };
        // MPEG-2 Layer III, 64 kbps, 22.05 kHz, joint stereo with mid/side: 208-byte frames.
        let frame = |mode_byte: u8| {
            let mut f = vec![0u8; 208];
            f[..4].copy_from_slice(&[0xff, 0xf3, 0x80, mode_byte]);
            set(&mut f, 32 + 31, 150);
            set(&mut f, 32 + 94, 1);
            f
        };
        let mut bytes = [frame(0x60), frame(0x40), frame(0x60)].concat();
        assert!(lower_lsf_mid_side_gain(&mut bytes));
        assert_eq!((gain(&bytes, 32 + 31), gain(&bytes, 32 + 94)), (148, 0));
        assert_eq!(gain(&bytes, (208 + 4) * 8 + 31), 150, "left/right frame");
        assert_eq!(gain(&bytes, (416 + 4) * 8 + 31), 148);

        let mut mpeg1 = frame(0x60);
        mpeg1[1] = 0xfb;
        let mut mpeg1 = [mpeg1.clone(), mpeg1].concat();
        assert!(!lower_lsf_mid_side_gain(&mut mpeg1));
    }
}
