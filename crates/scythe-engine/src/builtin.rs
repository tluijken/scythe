//! Built-in effects offered in the plugin browser. They are stored exactly like REAPER stores
//! its own effects (ReaEQ, ReaGate, …), so projects open in both programs.

use base64::Engine as _;
use scythe_core::FxSlot;
use scythe_core::rpp::{Chunk, Node};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    Eq,
    Gate,
    Compressor,
    Delay,
    Reverb,
    Limiter,
    Multiband,
    Verbate,
    Synth,
    MidiControl,
    FftEq,
    HardwareInsert,
    DrumSynth,
    Sampler,
    VoiceMultiplier,
    Vocoder,
    PitchShifter,
    Tuner,
    SurroundPanner,
    ClassicSurroundPanner,
    NetworkStream,
    Ninjam,
    Shoutcast,
    /// Scythe's own dynamic EQ; REAPER keeps it as an unknown CLAP plugin.
    ScytheEq,
}

/// Default states as REAPER writes them for a freshly added instance.
const GATE_DEFAULT: &str = "776t3g3wrd6c0QczppvEOwrXozwAAAAAAAAAAAAAgD8AAAAAAAAAAAAAAACc0QczAACAP5zRBzMAAIA/AAAAAAAAAAAAAAAALBYLPwAAAAAAAAAAAAAAAAAAAAA=";
const COMP_DEFAULT: &str = "776t3g3wrd4AAIA/ED74PKabxDsK16M8AAAAAAAAAAAAAIA/AAAAAAAAAAAAAAAAnNEHMwAAgD8AAAAAzcxMPQAAAAAAAAAAAAAAAAAAgD4AAAAAAAAAAAAAAAA=";
const DELAY_DEFAULT: &str =
    "AAAAAAAAAAABAAAALAAAAAIAAAAAAAAAQwIAPwAAgD8AAAAAAACAPwAAAAAAAAA8nNEHMwAAgD8AAAAAAACAPwAAgD8AAIA/AAAAPw==";
/// A fresh ReaControlMIDI's state, without the bank file path REAPER fills in.
const CONTROL_MIDI_DEFAULT: &str = "/////wAAAAAAAAAAAAAAAAkAAAAMAAAAAQAAAP8/AAAAIAAAACAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABgAAAE1ham9yAA0AAAAxMDIwMzQwNTA2MDcAAQAAAAAAAAAAAAAAAAoAAAANAAAAAQAAAAAAAAAAAAAAAAAAAA==";
const FIR_DEFAULT: &str = "nBIAAAAAtMIAAMBBABAAAAAAgD8AAAAAAgAAAAIAAADXOb9DAAAAAKUrSEUAAAAAAAAAAAAAAACtVQM8AACAP7OiBDgAAAA+AAAAAAAAAAACAAACAACAPw==";
const INSERT_DEFAULT: &str = "7u7dDRgAAAACAAAAAwAAAAIAAAADAAAA/////wAAEAAAAAAAAAAAAAAAAAAAAPA/AAAAAAAA8D8=";
const LIMIT_DEFAULT: &str = "AwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAACAAAAAAAAAAAAAD+fduMQw8Y/";
/// What REAPER 7.73 writes for a stock plugin added with `TrackFX_AddByName` to a stereo track:
/// the slot title, the first line of the state block (its pin maps differ per plugin) and the
/// plugin's chunk.
struct Fresh {
    display: &'static str,
    header: &'static str,
    chunk: &'static str,
}

/// The program line REAPER writes for these plugins.
const FRESH_PROGRAM: &str = "AAAQAAAA";

const DRUM_SYNTH_FRESH: Fresh = Fresh {
    display: "VSTi: ReaSynDr (Cockos) (4 out)",
    header: "ZHNlcu9e7f4AAAAABAAAAAEAAAAAAAAAAgAAAAAAAAAEAAAAAAAAAAgAAAAAAAAADAAAAAAAAAAAABAA",
    chunk: "776t3g3wrd4AAAAA",
};
/// No sample: the path before the settings is empty.
const SAMPLER_FRESH: Fresh = Fresh {
    display: "VSTi: ReaSamplOmatic5000 (Cockos)",
    header: "bW9zcu5e7f4AAAAAAgAAAAEAAAAAAAAAAgAAAAAAAAANAQAAAQAAAAAAEAA=",
    chunk: concat!(
        "AAAAAAAAAPA/AAAAAAAA4D8AAAAAAADwPwAAAAAAAAAAAAAAAAAA8D+amZmZmZmxP83MzMzMzOs/AAAAAAAAAAAcx3Ecx3HcP/yp8dJNYkA//Knx0k1iQD8A",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADwPwAAAAAAAOA/AQAAAAAAAAAAAAAAAAAAAAAA8D9AAAAAVVVVVVVVxT//////CAQCgUAggD8AAAAAAADw",
        "PwAAAAAAAPA/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADOpCEhGmWQPwAAAAAAAPA//Knx0k1iMD8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    ),
};
const SURROUND_PAN_FRESH: Fresh = Fresh {
    display: "VST: ReaSurroundPan (Cockos)",
    header: "MnJzcu5e7f4CAAAAAQAAAAAAAAACAAAAAAAAAAIAAAABAAAAAAAAAAIAAAAAAAAATwEAAAEAAAAAABAA",
    chunk: concat!(
        "BAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQAAAAIAAAAAAAAAAADwPwAAAAAAAPA/AgAAAAIAAAAAAAAAAADwPwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAJAAAAY2hhbm5lbCAx8PDw/wAAAAAAAPA/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "AAAAAAAAAAAACAAAAAkAAABjaGFubmVsIDIgIP//AAAAAAAA8D8AAAAAAADwvwAAAAAAAPA/AAAAAAAAAAAAAAAAAADwPwAAAAAKAAAAbGVmdCBmcm9udAAA",
        "AAAAAPA/AAAAAAAA8D8AAAAAAADwPwAAAAAAAAAAAAAAAAAA8D8AAAAACwAAAHJpZ2h0IGZyb250AAAAAAAACMA=",
    ),
};
const SURROUND_FRESH: Fresh = Fresh {
    display: "VST: ReaSurround (Cockos)",
    header: "ZHJzcu5e7f4CAAAAAQAAAAAAAAACAAAAAAAAAAIAAAABAAAAAAAAAAIAAAAAAAAAXwEAAAEAAAAAABAA",
    chunk: concat!(
        "BAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAABgAAAAcAAAAAAAEAAAAAAAAA8D+4HoXrUbjePwAAAAAAAPA/AAAAAAAA8D8AAAAAAADwPwIAAAACAAAAAAAAAAAA",
        "8D8AAAAAAAAAAAAAAAAAANC/AAAAAAAA0D8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAJAAAAY2hhbm5lbCAxAAAAAAAA8D8AAAAAAAAA",
        "AAAAAAAAANA/AAAAAAAA0D8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAJAAAAY2hhbm5lbCAyAAAAAAAA8D8AAAAAAADwvwAAAAAAAAAA",
        "AAAAAAAAAAAAAAAAAADwPwAAAAAEAAAAbGVmdAAAAAAAAPA/AAAAAAAA8D8AAAAAAAAAAAAAAAAAAAAAAAAAAAAA8D8AAAAABQAAAHJpZ2h0",
    ),
};
/// REAPER's fresh ReaStream with its enabled switch off, so a new one opens no UDP listener on a
/// live rig until it is switched on.
const STREAM_FRESH: Fresh = Fresh {
    display: "VST: ReaStream (Cockos) (8ch)",
    header: concat!(
        "cnRzcu5e7f4IAAAAAQAAAAAAAAACAAAAAAAAAAQAAAAAAAAACAAAAAAAAAAQAAAAAAAAACAAAAAAAAAAQAAAAAAAAACAAAAAAAAAAAgAAAABAAAAAAAAAAIA",
        "AAAAAAAABAAAAAAAAAAIAAAAAAAAABAAAAAAAAAAIAAAAAAAAABAAAAAAAAAAIAAAAAAAAAArAAAAAEAAAAAABAA",
    ),
    chunk: concat!(
        "AAAAAAIAAAAAAAAAZGVmYXVsdAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
    ),
};
const NINJAM_FRESH: Fresh = Fresh {
    display: "VST: ReaNINJAM (Cockos)",
    header: "am5lcu9e7f4CAAAAAQAAAAAAAAACAAAAAAAAAAIAAAABAAAAAAAAAAIAAAAAAAAACAAAAAAAAAAAABAA",
    chunk: "776t3g3wrd4=",
};
/// ReaCast's chunk comes from `reacast::Settings`: REAPER leaves its unused string bytes as
/// whatever memory held.
const CAST_FRESH: Fresh = Fresh {
    display: "VST: ReaCast (Cockos)",
    header: "Y2Flcu5e7f4CAAAAAQAAAAAAAAACAAAAAAAAAAAAAAAcBgAAAQAAAAAAEAA=",
    chunk: "",
};
const TUNE_FRESH: Fresh = Fresh {
    display: "VST: ReaTune (Cockos)",
    header: "bnRlcu5e7f4EAAAAAQAAAAAAAAACAAAAAAAAAAQAAAAAAAAACAAAAAAAAAACAAAAAQAAAAAAAAACAAAAAAAAAGgAAAABAAAAAAAQAA==",
    chunk: concat!(
        "AAAAAAAAAAAeAAAAuAEAAAAAAAD/DwAA+gAAADIAAAAyAAAAAAAAAAAAAAAAAAAAAACAQgAAQEEAAAAAAAAgQgEAAAABAAAAAAALAAEAAAAAAAAAAAAAAAAA",
        "AAAAAAAAAAAAAAAAAAA=",
    ),
};
const PITCH_FRESH: Fresh = Fresh {
    display: "VST: ReaPitch (Cockos)",
    header: "Y3Blcu5e7f4CAAAAAQAAAAAAAAACAAAAAAAAAAIAAAABAAAAAAAAAAIAAAAAAAAATAAAAAEAAAAAABAA",
    chunk: "AAAAAP////8BAAAALAAAAAIAAAAAAAAAAACAPwAAAAAAAAAAAACAPwAAAD8AAAA/AAAAPwAAAD8AAAA/AAAAPwAAAD8AAIA/AAAAPw==",
};
const VOICE_FRESH: Fresh = Fresh {
    display: "VST: ReaVoice (Cockos)",
    header: "Y3Zlcu5e7f4CAAAAAQAAAAAAAAACAAAAAAAAAAIAAAABAAAAAAAAAAIAAAAAAAAAMAAAAAEAAAAAABAA",
    chunk: "AAAAAP////8JAAAAAACAPwAAAAAXt9E4AAAAAArXozsAAAAAzczMPAAAAADI4/E+",
};
/// Four inputs: the detector on 1/2, the carrier on 3/4.
const VOCODER_FRESH: Fresh = Fresh {
    display: "VST: ReaVocode (Cockos)",
    header: "ZHZlcu5e7f4EAAAAAQAAAAAAAAACAAAAAAAAAAQAAAAAAAAACAAAAAAAAAACAAAAAQAAAAAAAAACAAAAAAAAABwAAAABAAAAAAAQAA==",
    chunk: "BgAAAAAAgD8AAAAAJUkSPgAAAAAAAIA/AAAAAA==",
};

const XCOMP_DEFAULT: &str = "OAAAAAQAAAAAAAAAAABpQAAAAAAAAPA/AAAAAAAA8D8AAAAAAAAAQAAAAAAAAAAADwAAAJYAAAAFAAAAEQAAAAAAAAAAQI9AAAAAAAAA8D8AAAAAAADwPwAAAAAAAABAAAAAAAAAAAAPAAAAlgAAAAUAAAARAAAAAAAAAACIs0AAAAAAAADwPwAAAAAAAPA/AAAAAAAAAEAAAAAAAAAAAA8AAACWAAAABQAAABEAAAAAAAAAAHDXQAAAAAAAAPA/AAAAAAAA8D8AAAAAAAAAQAAAAAAAAAAADwAAAJYAAAAFAAAAEQAAAAEAAAABAAAAAAAAAAAA8D8AAAAAAAAAAAAAAAAAAAAAAgAAAA==";

impl Builtin {
    /// In the plugin browser's order: Scythe's own first, so the long list of stock effects
    /// does not push it out of view.
    pub const ALL: [Builtin; 24] = [
        Self::ScytheEq,
        Self::Eq,
        Self::Gate,
        Self::Compressor,
        Self::Delay,
        Self::Reverb,
        Self::Limiter,
        Self::Multiband,
        Self::Verbate,
        Self::PitchShifter,
        Self::Tuner,
        Self::Vocoder,
        Self::Synth,
        Self::DrumSynth,
        Self::Sampler,
        Self::VoiceMultiplier,
        Self::MidiControl,
        Self::FftEq,
        Self::SurroundPanner,
        Self::ClassicSurroundPanner,
        Self::HardwareInsert,
        Self::NetworkStream,
        Self::Ninjam,
        Self::Shoutcast,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Eq => "Equalizer",
            Self::Gate => "Gate",
            Self::Compressor => "Compressor",
            Self::Delay => "Delay",
            Self::Reverb => "Convolution reverb",
            Self::Limiter => "Limiter",
            Self::Multiband => "Multiband compressor",
            Self::Verbate => "Algorithmic reverb",
            Self::Synth => "Synth",
            Self::MidiControl => "MIDI control",
            Self::FftEq => "FFT EQ",
            Self::HardwareInsert => "Hardware insert",
            Self::DrumSynth => "Drum synth",
            Self::Sampler => "Sampler",
            Self::VoiceMultiplier => "Voice multiplier",
            Self::Vocoder => "Vocoder",
            Self::PitchShifter => "Pitch shifter",
            Self::Tuner => "Tuner",
            Self::SurroundPanner => "Surround panner",
            Self::ClassicSurroundPanner => "Classic surround panner",
            Self::NetworkStream => "Network audio stream",
            Self::Ninjam => "NINJAM client",
            Self::Shoutcast => "SHOUTcast stream",
            Self::ScytheEq => "ScyEQ-Pro",
        }
    }

    /// Whether it plays MIDI notes, for listing it with the instruments.
    pub fn is_instrument(self) -> bool {
        matches!(self, Self::Synth | Self::DrumSynth | Self::Sampler | Self::VoiceMultiplier)
    }

    fn fresh(self) -> Option<&'static Fresh> {
        Some(match self {
            Self::DrumSynth => &DRUM_SYNTH_FRESH,
            Self::Sampler => &SAMPLER_FRESH,
            Self::VoiceMultiplier => &VOICE_FRESH,
            Self::Vocoder => &VOCODER_FRESH,
            Self::PitchShifter => &PITCH_FRESH,
            Self::Tuner => &TUNE_FRESH,
            Self::SurroundPanner => &SURROUND_PAN_FRESH,
            Self::ClassicSurroundPanner => &SURROUND_FRESH,
            Self::NetworkStream => &STREAM_FRESH,
            Self::Ninjam => &NINJAM_FRESH,
            Self::Shoutcast => &CAST_FRESH,
            _ => return None,
        })
    }

    /// The stock plugin REAPER knows the equivalent effect as; `None` for Scythe's own.
    pub fn stock(self) -> Option<&'static crate::stock::StockPlugin> {
        let name = match self {
            Self::Eq => "ReaEQ",
            Self::Gate => "ReaGate",
            Self::Compressor => "ReaComp",
            Self::Delay => "ReaDelay",
            Self::Reverb => "ReaVerb",
            Self::Limiter => "ReaLimit",
            Self::Multiband => "ReaXcomp",
            Self::Verbate => "ReaVerbate",
            Self::Synth => "ReaSynth",
            Self::MidiControl => "ReaControlMIDI",
            Self::FftEq => "ReaFir (FFT EQ+Dynamics Processor)",
            Self::HardwareInsert => "ReaInsert",
            Self::DrumSynth => "ReaSynDr",
            Self::Sampler => "ReaSamplOmatic5000",
            Self::VoiceMultiplier => "ReaVoice",
            Self::Vocoder => "ReaVocode",
            Self::PitchShifter => "ReaPitch",
            Self::Tuner => "ReaTune",
            Self::SurroundPanner => "ReaSurroundPan",
            Self::ClassicSurroundPanner => "ReaSurround",
            Self::NetworkStream => "ReaStream",
            Self::Ninjam => "ReaNINJAM",
            Self::Shoutcast => "ReaCast",
            Self::ScytheEq => return None,
        };
        crate::stock::by_name(name)
    }

    pub fn default_state(self) -> Vec<u8> {
        let b64 = base64::engine::general_purpose::STANDARD;
        match self {
            Self::Eq => {
                eq_state(&[(0, 100.0, 1.0, 0.8), (8, 300.0, 1.0, 2.0), (8, 1000.0, 1.0, 2.0), (1, 5000.0, 1.0, 0.8)])
            }
            Self::Gate => b64.decode(GATE_DEFAULT).unwrap(),
            Self::Compressor => b64.decode(COMP_DEFAULT).unwrap(),
            Self::Delay => b64.decode(DELAY_DEFAULT).unwrap(),
            Self::Reverb => reverb_state(None, 0.25, 1.0),
            Self::Limiter => b64.decode(LIMIT_DEFAULT).unwrap(),
            Self::Multiband => b64.decode(XCOMP_DEFAULT).unwrap(),
            Self::Verbate => crate::stock::marked_chunk(&crate::stock::reaverbate::DEFAULTS),
            Self::Synth => crate::stock::marked_chunk(&crate::stock::reasynth::DEFAULTS),
            Self::MidiControl => b64.decode(CONTROL_MIDI_DEFAULT).unwrap(),
            Self::FftEq => b64.decode(FIR_DEFAULT).unwrap(),
            Self::HardwareInsert => b64.decode(INSERT_DEFAULT).unwrap(),
            Self::Shoutcast => {
                let mut chunk = Vec::new();
                crate::stock::reacast::Settings {
                    gain: 1.0,
                    host: String::new(),
                    password: String::new(),
                    description: String::new(),
                    genre: String::new(),
                    public: false,
                    url: String::new(),
                    title: String::new(),
                    sample_rate: 44100,
                    channels: 2,
                    bitrate: 128,
                    broadcast: false,
                }
                .write(&mut chunk);
                chunk
            }
            Self::DrumSynth
            | Self::Sampler
            | Self::VoiceMultiplier
            | Self::Vocoder
            | Self::PitchShifter
            | Self::Tuner
            | Self::SurroundPanner
            | Self::ClassicSurroundPanner
            | Self::NetworkStream
            | Self::Ninjam => b64.decode(self.fresh().unwrap().chunk).unwrap(),
            Self::ScytheEq => crate::scythe_eq::params::encode(
                &crate::scythe_eq::params::defaults(),
                &[],
                crate::scythe_eq::params::VERSION,
            ),
        }
    }

    /// A ready-to-use FX slot with the default state.
    pub fn slot(self) -> FxSlot {
        self.slot_with(&self.default_state())
    }

    /// An FX slot holding `state` in REAPER's VST chunk layout.
    pub fn slot_with(self, state: &[u8]) -> FxSlot {
        let Some(stock) = self.stock() else { return crate::scythe_eq::slot(Some(state)) };
        if let Some(fresh) = self.fresh() {
            let lines = [fresh.header.to_owned(), FRESH_PROGRAM.to_owned()];
            let lines = crate::vst2::ReaperVstState::reencode(&lines, state).expect("a valid REAPER header");
            return stock_slot_titled(stock, fresh.display, lines);
        }
        if matches!(self, Self::Gate | Self::Compressor) {
            stock_slot_with(stock, sidechain_vst_lines(stock.vst_id, state))
        } else {
            stock_slot(stock, state)
        }
    }
}

/// An FX slot of `stock` holding `state` in REAPER's VST chunk layout.
pub fn stock_slot(stock: &crate::stock::StockPlugin, state: &[u8]) -> FxSlot {
    stock_slot_with(stock, vst_lines(stock.vst_id, state))
}

/// A stock slot's own state, as the plugin reads it.
pub fn stock_state(slot: &FxSlot) -> Option<Vec<u8>> {
    let lines: Vec<String> = slot
        .plugin()?
        .children
        .iter()
        .filter_map(|n| match n {
            Node::Line(l) => Some(l.trim().to_owned()),
            Node::Chunk(_) => None,
        })
        .collect();
    crate::vst2::ReaperVstState::decode(&lines).map(|s| s.chunk)
}

fn stock_slot_with(stock: &crate::stock::StockPlugin, lines: Vec<String>) -> FxSlot {
    stock_slot_titled(stock, &stock.display(), lines)
}

fn stock_slot_titled(stock: &crate::stock::StockPlugin, display: &str, lines: Vec<String>) -> FxSlot {
    let display = display.to_owned();
    let id = format!("{}<{}>", stock.vst_id, stock.guid);
    let mut chunk = Chunk::new("VST", &[&display, stock.file, "0", "", &id, ""]);
    for line in lines {
        chunk.line([line]);
    }
    FxSlot {
        name: display,
        enabled: true,
        raw: vec![
            Node::Line("BYPASS 0 0 0".into()),
            Node::Chunk(chunk),
            Node::Line(format!("FXID {}", scythe_core::model::new_guid())),
            Node::Line("WAK 0 0".into()),
        ],
    }
}

/// The state block REAPER writes for ReaGate and ReaComp: four input pins (the last two the
/// sidechain, magic 0xfeed5eef), and the first flag word 0, which marks the data as the plugin's
/// parameters. REAPER ignores these states when written like other plugins'.
pub fn sidechain_vst_lines(unique_id: u32, chunk: &[u8]) -> Vec<String> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut h = Vec::new();
    h.extend(unique_id.to_le_bytes());
    h.extend(0xfeed_5eef_u32.to_le_bytes());
    h.extend(4u32.to_le_bytes());
    for mask in [1u64, 2, 4, 8] {
        h.extend(mask.to_le_bytes());
    }
    h.extend(2u32.to_le_bytes());
    for mask in [1u64, 2] {
        h.extend(mask.to_le_bytes());
    }
    h.extend((chunk.len() as u32).to_le_bytes());
    h.extend(0u32.to_le_bytes());
    h.extend(0x0010_0000u32.to_le_bytes());
    let mut lines = vec![b64.encode(&h)];
    lines.extend(b64.encode(chunk).as_bytes().chunks(128).map(|c| String::from_utf8_lossy(c).into_owned()));
    lines.push(b64.encode(b"\0Program 1\0\x10\0\0\0"));
    lines
}

/// REAPER's VST state block: a header (id, magic, two stereo pin maps, chunk size), the plugin
/// chunk in base64 lines of 128 characters, and a program line.
pub fn vst_lines(unique_id: u32, chunk: &[u8]) -> Vec<String> {
    vst_lines_with(unique_id, chunk, 0x0010_0000)
}

/// Like `vst_lines`, with the header's last field given: REAPER writes 0x100000 for VST 2
/// and 0xffff for VST 3.
pub fn vst_lines_with(unique_id: u32, chunk: &[u8], trailer: u32) -> Vec<String> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut h = Vec::new();
    h.extend(unique_id.to_le_bytes());
    h.extend(0xfeed_5eee_u32.to_le_bytes());
    h.extend(2u32.to_le_bytes());
    h.extend(1u64.to_le_bytes());
    h.extend(2u64.to_le_bytes());
    h.extend(2u32.to_le_bytes());
    h.extend(1u64.to_le_bytes());
    h.extend(2u64.to_le_bytes());
    h.extend((chunk.len() as u32).to_le_bytes());
    h.extend(1u32.to_le_bytes());
    h.extend(trailer.to_le_bytes());
    let data = b64.encode(chunk);
    let mut lines = vec![b64.encode(&h)];
    lines.extend(data.as_bytes().chunks(128).map(|c| String::from_utf8_lossy(c).into_owned()));
    lines.push(b64.encode(b"\0Program 1\0\x10\0\0\0"));
    lines
}

/// ReaEQ state: version 33, the bands `(type, frequency, gain, bandwidth)`, then the trailer
/// with unity output gain.
pub fn eq_state(bands: &[(u32, f64, f64, f64)]) -> Vec<u8> {
    let bands: Vec<_> = bands.iter().map(|&(kind, freq, gain, bw)| (kind, true, freq, gain, bw)).collect();
    eq_chunk(&bands, 1.0)
}

/// ReaEQ state with bands `(type, enabled, frequency, gain, bandwidth)` and a linear output gain.
pub fn eq_chunk(bands: &[(u32, bool, f64, f64, f64)], output: f64) -> Vec<u8> {
    let mut d = Vec::new();
    d.extend(33u32.to_le_bytes());
    d.extend((bands.len() as u32).to_le_bytes());
    for &(kind, enabled, freq, gain, bw) in bands {
        d.extend(kind.to_le_bytes());
        d.extend((enabled as u32).to_le_bytes());
        d.extend(freq.to_le_bytes());
        d.extend(gain.to_le_bytes());
        d.extend(bw.to_le_bytes());
        d.push(1);
    }
    d.extend(1u32.to_le_bytes());
    d.extend(1u32.to_le_bytes());
    d.extend(output.to_le_bytes());
    for v in [0u32, 644, 1424, 2] {
        d.extend(v.to_le_bytes());
    }
    d
}

/// ReaVerb state with a file loader for `ir` (none: dry only).
pub fn reverb_state(ir: Option<&std::path::Path>, wet: f32, dry: f32) -> Vec<u8> {
    let mut d: Vec<u8> =
        [-9.0f32, wet, dry, 0.0, 1.0, 1.0, 0.5, 1.0, 1.0, 2.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    if let Some(ir) = ir {
        let path = format!("{}\0", ir.display());
        d.extend(b"FILELDR\0");
        d.extend(((4 + path.len()) as u32).to_le_bytes());
        d.extend(0x3cu32.to_le_bytes());
        d.extend(path.as_bytes());
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::FxRegistry;

    #[test]
    fn edits_are_saved_and_untouched_slots_stay_byte_identical() {
        let mut project = scythe_core::Project::default();
        let track = project.add_track("t");
        let t = project.track_mut(track).unwrap();
        t.fx.push(Builtin::Eq.slot());
        t.fx.push(Builtin::Delay.slot());
        let before = project.clone();
        let mut fx = FxRegistry::new(48000);
        let chain = fx.chain(Some(track), &project.tracks[0].fx);
        fx.store_states(&mut project);
        assert_eq!(project, before, "nothing edited, nothing rewritten");

        // Band 2 gain to +6 dB, delay time to 250 ms.
        chain[0].with(|e| e.set_param(4 + 2, 6.0));
        chain[1].with(|e| e.set_param(2, 250.0));
        fx.store_states(&mut project);
        let reloaded = scythe_core::rpp::project_from_rpp(&scythe_core::rpp::project_to_rpp(&project)).unwrap();
        let mut fresh = FxRegistry::new(48000);
        let chain = fresh.chain(Some(reloaded.tracks[0].id), &reloaded.tracks[0].fx);
        let gain = chain[0].with(|e| e.param(6)).flatten().unwrap().0;
        let time = chain[1].with(|e| e.param(2)).flatten().unwrap().0;
        assert!((gain - 6.0).abs() < 1e-9 && (time - 250.0).abs() < 1e-3, "{gain} {time}");
    }

    /// A gate saved with the plain header (as Scythe once wrote it) gets REAPER's sidechain
    /// header when an edit is stored.
    #[test]
    fn edited_gates_get_the_sidechain_header() {
        let mut project = scythe_core::Project::default();
        let track = project.add_track("t");
        let mut slot = Builtin::Gate.slot();
        if let Some(Node::Chunk(c)) = slot.raw.iter_mut().find(|n| matches!(n, Node::Chunk(_))) {
            c.children = vst_lines(1919248244, &Builtin::Gate.default_state()).into_iter().map(Node::Line).collect();
        }
        project.track_mut(track).unwrap().fx.push(slot);
        let mut fx = FxRegistry::new(48000);
        let chain = fx.chain(Some(track), &project.tracks[0].fx);
        chain[0].with(|e| e.set_param(0, -30.0));
        fx.store_states(&mut project);
        let Some(Node::Chunk(c)) = project.tracks[0].fx[0].raw.iter().find(|n| matches!(n, Node::Chunk(_))) else {
            panic!()
        };
        let lines: Vec<String> =
            c.children.iter().filter_map(|n| if let Node::Line(l) = n { Some(l.clone()) } else { None }).collect();
        let state = crate::vst2::ReaperVstState::decode(&lines).unwrap();
        assert_eq!((state.inputs.len(), state.words[0]), (4, 0));
    }

    fn lines(slot: &FxSlot) -> Vec<String> {
        let plugin = slot.plugin().unwrap();
        plugin.children.iter().filter_map(|n| if let Node::Line(l) = n { Some(l.clone()) } else { None }).collect()
    }

    /// A fresh slot holds what REAPER 7.73 writes when the plugin is added to a stereo track:
    /// its title, header (pin maps and flags) and chunk.
    #[test]
    fn fresh_stock_slots_match_reapers() {
        let b64 = base64::engine::general_purpose::STANDARD;
        for b in Builtin::ALL {
            let Some(fresh) = b.fresh() else { continue };
            let slot = b.slot();
            let reaper: Vec<String> = [fresh.header, fresh.chunk, FRESH_PROGRAM].map(str::to_owned).to_vec();
            let ours = crate::vst2::ReaperVstState::decode(&lines(&slot)).unwrap();
            let mut want = crate::vst2::ReaperVstState::decode(&reaper).unwrap();
            if b == Builtin::Shoutcast {
                assert_eq!(want.chunk, b"", "the stale bytes are not kept");
                want.chunk = ours.chunk.clone();
            }
            assert_eq!(ours, want, "{}", b.label());
            assert_eq!(slot.name, fresh.display);
            let plugin = slot.plugin().unwrap();
            assert_eq!(plugin.args().first().map(String::as_str), Some(fresh.display));
            assert_eq!(crate::stock::find(&slot.name).map(|p| p.name), b.stock().map(|p| p.name));
            let header = b64.decode(fresh.header).unwrap();
            let ours: Vec<u8> = lines(&slot).iter().flat_map(|l| b64.decode(l).unwrap()).take(header.len()).collect();
            assert_eq!(ours, header, "{}", b.label());
        }
    }

    /// REAPER leaves ReaCast's unused string bytes as they were in memory; the settings and the
    /// words after the strings are what it writes.
    #[test]
    fn a_fresh_shoutcast_stream_is_reapers_without_the_stale_bytes() {
        let state = Builtin::Shoutcast.default_state();
        assert_eq!(state.len(), crate::stock::reacast::STATE_LEN);
        assert_eq!(&state[..8], &1.0f64.to_le_bytes());
        assert!(state[8..1544].iter().all(|&b| b == 0));
        let tail = [0, 0, 0, 0, 0x44, 0xac, 0, 0, 2, 0, 0, 0, 0x80, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(&state[1544..], &tail);
    }

    /// The network plugins come in neither sending, listening nor connecting: ScyStream is
    /// switched off (REAPER's fresh ReaStream receives and is on), ScyNINJAM waits for a login,
    /// ScyCast does not broadcast.
    #[test]
    fn fresh_network_plugins_stay_quiet() {
        use crate::stock::{reacast, reaninjam, reastream};
        let stream = reastream::Settings::parse(&Builtin::NetworkStream.default_state()).unwrap();
        assert!(!stream.send && !stream.enabled);
        assert_eq!((stream.channels, stream.identifier.as_str()), (2, "default"));
        let live = reastream::Stream::on_port(&Builtin::NetworkStream.default_state(), 48000, true, 58_792).unwrap();
        assert!(!live.linked());
        assert!(!reacast::Settings::parse(&Builtin::Shoutcast.default_state()).unwrap().broadcast);
        let ninjam = reaninjam::Ninjam::new(&Builtin::Ninjam.default_state(), 48000, true);
        assert_eq!(ninjam.status(), crate::stock::ninjam::Status::Closed);
        assert!(ninjam.login().is_none());
    }

    #[test]
    fn instruments_are_the_ones_that_play_notes() {
        let mut fx = FxRegistry::new(48000);
        let slots: Vec<FxSlot> = Builtin::ALL.iter().map(|b| b.slot()).collect();
        let track = scythe_core::TrackId::new();
        let chain = fx.chain(Some(track), &slots);
        for (b, inst) in Builtin::ALL.iter().zip(&chain) {
            assert_eq!(inst.with(|e| e.is_instrument()), Some(b.is_instrument()), "{}", b.label());
        }
    }

    /// Every built-in survives a save and reload byte for byte, and an edit to a fresh stock
    /// slot keeps REAPER's header.
    #[test]
    fn builtins_round_trip() {
        let mut project = scythe_core::Project::default();
        let track = project.add_track("t");
        project.track_mut(track).unwrap().fx = Builtin::ALL.iter().map(|b| b.slot()).collect();
        let reloaded = scythe_core::rpp::project_from_rpp(&scythe_core::rpp::project_to_rpp(&project)).unwrap();
        assert_eq!(reloaded.tracks[0].fx, project.tracks[0].fx);

        let at = Builtin::ALL.iter().position(|b| *b == Builtin::PitchShifter).unwrap();
        let mut fx = FxRegistry::new(48000);
        let chain = fx.chain(Some(track), &project.tracks[0].fx);
        let (id, value) = chain[at].with(|e| e.params().into_iter().map(|p| (p.id, p.max)).next()).flatten().unwrap();
        chain[at].with(|e| e.set_param(id, value));
        fx.store_states(&mut project);
        let slot = &project.tracks[0].fx[at];
        let state = crate::vst2::ReaperVstState::decode(&lines(slot)).unwrap();
        let fresh = crate::vst2::ReaperVstState::decode(&lines(&Builtin::PitchShifter.slot())).unwrap();
        assert_ne!(state.chunk, fresh.chunk, "the edit is stored");
        assert_eq!((state.inputs, state.outputs, state.words), (fresh.inputs, fresh.outputs, fresh.words));
    }

    #[test]
    fn every_builtin_loads_natively() {
        let mut fx = FxRegistry::new(48000);
        let slots: Vec<FxSlot> = Builtin::ALL.iter().map(|b| b.slot()).collect();
        let track = scythe_core::TrackId::new();
        let chain = fx.chain(Some(track), &slots);
        for (i, slot) in slots.iter().enumerate() {
            let status = fx.status(Some(track), slot, i).unwrap();
            assert!(matches!(status, crate::fx::FxStatus::Native(_)), "{}: {status:?}", slot.name);
        }
        assert_eq!(chain.len(), Builtin::ALL.len());
    }
}
