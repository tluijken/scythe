//! ReaVocode, a channel vocoder, from the parameters it stores. What REAPER 7.73 renders
//! showed (`examples/stock_ref.rs`):
//!
//! - the detector (modulator) arrives on inputs 1/2, the carrier on 3/4; with Stereo each is
//!   the mean of its pair, without it only the left channel; Invert swaps the two roles;
//! - band k of K (4 + 28 × the raw band count, truncated; REAPER shows it rounded) is centred at
//!   `150 + 1680 x` Hz below `x = k / K = 1/4` and at `600 × 27.4461^(x - 1/4)` Hz above, in Hz
//!   at any sample rate, and is two cascaded Chamberlin state-variable band-passes with
//!   `F = 2π f / rate` and damping 0.4, the same filters for the detector and the carrier;
//! - each band's envelope is the rectified detector band through a one-pole smoother of
//!   `100 + 160 x` frames (whatever the rate) and a per-band gain that falls with `F` (fitted:
//!   4/9 at 0); it scales that band of the carrier, and the bands are summed;
//! - the sum is the same on both outputs; Dry adds the detector's pair and ModDry the
//!   carrier's (after Invert), per channel. Nothing is delayed.
//!
//! Filters whose `F` passes 1.64 (high bands at low sample rates) are unstable, in REAPER too.

use super::params::{Params, Spec, Unit, spec};
use crate::clap_host::ParamInfo;
use crate::fx::{Effect, ProcessContext};

const SPECS: &[Spec] = &[
    spec(0, "Wet", Unit::Gain, 2.0),
    spec(1, "Dry", Unit::Gain, 2.0),
    spec(2, "Band count", Unit::Count(4.0, 28.0), 5.0),
    spec(3, "Invert", Unit::Switch, 1.0),
    spec(4, "Stereo", Unit::Switch, 1.0),
    spec(5, "ModDry", Unit::Gain, 2.0),
];

/// A fresh ReaVocode's parameters as REAPER 7.73 stores them: eight bands, stereo.
pub const DEFAULTS: [f32; 6] = [1.0, 0.0, f32::from_bits(0x3e12_4925), 0.0, 1.0, 0.0];

const MAX_BANDS: usize = 144;
const DAMPING: f64 = 0.4;

/// One Chamberlin state-variable filter, its band-pass output.
#[derive(Clone, Copy, Default)]
struct Svf {
    lp: f64,
    bp: f64,
}

impl Svf {
    fn run(&mut self, x: f64, f: f64) -> f64 {
        self.lp += f * self.bp;
        let hp = x - self.lp - DAMPING * self.bp;
        self.bp += f * hp;
        self.bp
    }
}

#[derive(Clone, Copy, Default)]
struct Band {
    f: f64,
    keep: f64,
    gain: f64,
    detector: [Svf; 2],
    carrier: [Svf; 2],
    env: f64,
}

impl Band {
    fn new(k: usize, count: usize, sample_rate: f64) -> Self {
        let x = k as f64 / count as f64;
        let hz = if x < 0.25 { 150.0 + 1680.0 * x } else { 600.0 * 27.4461f64.powf(x - 0.25) };
        let f = std::f64::consts::TAU * hz / sample_rate;
        Self { f, keep: 1.0 - 1.0 / (100.0 + 160.0 * x), gain: band_gain(f), ..Self::default() }
    }
}

/// How much a band's envelope is scaled by, fitted to REAPER's renders (to 1e-6) for `F` up
/// to 1.23.
fn band_gain(f: f64) -> f64 {
    1.0 / (2.25 + f * (1.193_629_66 + f * (0.253_439_38 + f * (0.029_838_05 + f * 0.002_994_65))))
}

pub struct Vocoder {
    params: Params,
    sample_rate: f64,
    bands: Box<[Band; MAX_BANDS]>,
    active: usize,
}

impl Vocoder {
    /// The parameter count as a word, then the parameters as f32 in parameter order.
    pub fn from_reavocode(chunk: &[u8], sample_rate: u32) -> Option<Self> {
        let count = u32::from_le_bytes(chunk.get(..4)?.try_into().ok()?);
        let values: Vec<f32> =
            chunk.get(4..4 + 4 * count as usize)?.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        let mut fx = Self {
            params: Params::new(values, SPECS, &DEFAULTS),
            sample_rate: sample_rate as f64,
            bands: Box::new([Band::default(); MAX_BANDS]),
            active: 0,
        };
        fx.tune();
        Some(fx)
    }

    /// REAPER shows the count rounded but runs it truncated.
    fn band_count(&self) -> usize {
        (4.0 + (self.params.get(2) as f64 * 28.0).floor()).clamp(4.0, MAX_BANDS as f64) as usize
    }

    /// Lays the bands out again when the count changed, starting them silent.
    fn tune(&mut self) {
        let count = self.band_count();
        if count == self.active {
            return;
        }
        for (k, band) in self.bands.iter_mut().take(count).enumerate() {
            *band = Band::new(k, count, self.sample_rate);
        }
        self.active = count;
    }

    fn on(&self, index: usize) -> bool {
        self.params.get(index) >= 0.5
    }
}

impl Effect for Vocoder {
    fn params(&mut self) -> Vec<ParamInfo> {
        self.params.infos()
    }

    fn param(&mut self, id: u32) -> Option<(f64, String)> {
        self.params.display(id)
    }

    fn set_param(&mut self, id: u32, value: f64) {
        self.params.set(id, value);
        self.tune();
    }

    fn set_normalized(&mut self, index: usize, v: f64) -> bool {
        let set = self.params.set_normalized(index, v);
        self.tune();
        set
    }

    fn save_state(&mut self) -> Option<Vec<u8>> {
        let mut chunk = (self.params.values.len() as u32).to_le_bytes().to_vec();
        chunk.extend(self.params.values.iter().flat_map(|v| v.to_le_bytes()));
        Some(chunk)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32], ctx: &ProcessContext) {
        let wet = self.params.get(0) as f64;
        let dry = self.params.get(1) as f64;
        let carrier_dry = self.params.get(5) as f64;
        let (invert, stereo) = (self.on(3), self.on(4));
        let bands = &mut self.bands[..self.active];
        for (i, (l, r)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
            let (ml, mr) = (*l as f64, *r as f64);
            let (cl, cr) = ctx.aux.map_or((0.0, 0.0), |(a, b)| (a[i] as f64, b[i] as f64));
            let ((dl, dr), (sl, sr)) = if invert { ((cl, cr), (ml, mr)) } else { ((ml, mr), (cl, cr)) };
            let (detect, carry) = if stereo { (0.5 * (dl + dr), 0.5 * (sl + sr)) } else { (dl, sl) };
            let mut sum = 0.0;
            for b in bands.iter_mut() {
                let f = b.f;
                let [d0, d1] = &mut b.detector;
                let d = d1.run(d0.run(detect, f), f);
                b.env = b.keep * b.env + (1.0 - b.keep) * d.abs();
                let [c0, c1] = &mut b.carrier;
                sum += b.env * b.gain * c1.run(c0.run(carry, f), f);
            }
            *l = (wet * sum + dry * dl + carrier_dry * sl) as f32;
            *r = (wet * sum + dry * dr + carrier_dry * sr) as f32;
        }
    }

    fn reset(&mut self) {
        self.active = 0;
        self.tune();
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;
    use crate::stock::testing::context;

    fn chunk(values: &[f32]) -> Vec<u8> {
        let mut c = (values.len() as u32).to_le_bytes().to_vec();
        c.extend(values.iter().flat_map(|v| v.to_le_bytes()));
        c
    }

    fn sine(hz: f64, amp: f64, frames: std::ops::Range<usize>, len: usize) -> Vec<f32> {
        (0..len)
            .map(|i| if frames.contains(&i) { (amp * (TAU * hz * i as f64 / 48000.0).sin()) as f32 } else { 0.0 })
            .collect()
    }

    /// Runs the vocoder in blocks of 512 on detector pair `main` and carrier pair `aux`.
    fn run(params: &[f32], main: [Vec<f32>; 2], aux: [Vec<f32>; 2]) -> [Vec<f32>; 2] {
        let mut fx = Vocoder::from_reavocode(&chunk(params), 48000).unwrap();
        let [mut l, mut r] = main;
        for at in (0..l.len()).step_by(512) {
            let end = (at + 512).min(l.len());
            let mut cx = context();
            cx.aux = Some((&aux[0][at..end], &aux[1][at..end]));
            fx.process(&mut l[at..end], &mut r[at..end], &cx);
        }
        [l, r]
    }

    fn check(out: &[Vec<f32>; 2], expect: &[(usize, f32, f32)]) {
        for &(i, l, r) in expect {
            let tol = 2e-5 * l.abs().max(r.abs()).max(1.0);
            assert!(
                (out[0][i] - l).abs() < tol && (out[1][i] - r).abs() < tol,
                "frame {i}: {} {} vs {l} {r}",
                out[0][i],
                out[1][i]
            );
        }
    }

    #[test]
    fn state_round_trips_with_reapers_defaults() {
        let state = chunk(&DEFAULTS);
        let mut fx = Vocoder::from_reavocode(&state, 48000).unwrap();
        assert_eq!(fx.save_state().unwrap(), state);
        assert_eq!(fx.param(2).unwrap().1, "8");
        assert_eq!(
            fx.params().iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["Wet", "Dry", "Band count", "Invert", "Stereo", "ModDry"]
        );
        fx.set_param(2, 32.0);
        assert_eq!((fx.active, fx.params.get(2)), (32, 1.0));
        assert_eq!(fx.save_state().unwrap(), chunk(&[1.0, 0.0, 1.0, 0.0, 1.0, 0.0]));
    }

    /// REAPER shows the band count rounded half to even (raw 0.125 as 8 bands, 0.375 as 14)
    /// but runs it truncated in double precision: f32 0.32142857 (9/28) runs 12 bands.
    #[test]
    fn band_counts_follow_reaper() {
        for (raw, shown, bands) in [
            (0.0, "4", 4),
            (0.125, "8", 7),
            (0.375, "14", 14),
            (0.321_428_57, "13", 12),
            (1.0, "32", 32),
            (5.0, "144", 144),
        ] {
            let mut fx = Vocoder::from_reavocode(&chunk(&[1.0, 0.0, raw, 0.0, 1.0, 0.0]), 48000).unwrap();
            assert_eq!((fx.param(2).unwrap().1.as_str(), fx.active), (shown, bands), "{raw}");
        }
    }

    /// A 1373 Hz detector burst over a steady carrier of the same pitch in four bands, as
    /// REAPER 7.73 renders it.
    #[test]
    fn a_band_follows_its_detector_like_reaper() {
        let len = 96000;
        let burst = sine(1373.32, 0.5, 24000..48000, len);
        let carrier = sine(1373.32, 0.5, 0..len, len);
        let out = run(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0], [burst.clone(), burst], [carrier.clone(), carrier]);
        check(
            &out,
            &[
                (20000, 0.0, 0.0),
                (24100, -0.290_912_15, -0.290_912_15),
                (30000, 1.676_501_2, 1.676_501_2),
                (48500, -0.196_005_7, -0.196_005_7),
            ],
        );
        assert!(out[0][70000].abs() < 1e-30);
    }

    /// Twelve bands, inverted, with dry and ModDry, on different channels, as REAPER renders
    /// it: Dry follows the detector (here the carrier pins), ModDry the other pair.
    #[test]
    fn inverted_mix_follows_reaper() {
        let len = 72000;
        let saw: Vec<f32> =
            (0..len).map(|i| (0.3 * (2.0 * ((i as f64 / 48000.0 * 110.0) % 1.0) - 1.0)) as f32).collect();
        let out = run(
            &[0.5, 0.7, 0.321_428_57, 1.0, 1.0, 0.3],
            [sine(300.0, 0.4, 0..len, len), sine(2000.0, 0.3, 0..len, len)],
            [saw, sine(5000.0, 0.2, 0..len, len)],
        );
        check(
            &out,
            &[
                (1, -0.204_322_14, 0.108_524_49),
                (100, -0.201_496_87, 0.145_048_23),
                (1000, 0.056_176_633, 0.066_977_89),
                (5000, 0.122_615_57, -0.023_185_696),
                (20000, 0.131_390_44, 0.190_576_27),
                (30000, 0.110_352_75, 0.005_352_750_4),
                (48500, -0.053_552_628, 0.002_402_264_6),
                (70000, -0.030_534_258, -0.194_720_1),
            ],
        );
    }
}
