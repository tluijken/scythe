//! Zero-latency convolution: the first partition of the impulse response runs directly in the
//! time domain, the rest as non-uniformly partitioned overlap-save convolution. Partitions grow
//! along the response (128, then 1024, then 8192 samples), so a long response costs a few
//! multiply-adds per sample instead of one per 128 of its samples. A stage of block size `B`
//! after the first starts `2B` into the response: the input block it needs is complete a whole
//! block before its output plays, so its transforms and products are spread over that block in
//! 128-sample steps and no step does more than a fraction of the work.

use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

const P: usize = 128;

/// Block sizes of the stages and where in the response each starts.
const STAGES: [(usize, usize); 3] = [(P, P), (1024, 2048), (8192, 16384)];

/// Partitions of one block size and the transforms for them.
struct StageKernel {
    size: usize,
    /// Spectra of the partitions, one after another, `size + 1` bins each.
    parts: Vec<Complex32>,
    fft: Arc<dyn RealToComplex<f32>>,
    ifft: Arc<dyn ComplexToReal<f32>>,
}

impl StageKernel {
    fn bins(&self) -> usize {
        self.size + 1
    }

    fn partitions(&self) -> usize {
        self.parts.len() / self.bins()
    }
}

/// An impulse response transformed for [`Convolver`]; channels and instances playing the same
/// response share one.
pub struct Kernel {
    /// The first partition, last tap first.
    head: Vec<f32>,
    stages: Vec<StageKernel>,
}

impl Kernel {
    pub fn new(ir: &[f32]) -> Arc<Self> {
        let mut planner = RealFftPlanner::<f32>::new();
        let head = ir[..ir.len().min(P)].iter().rev().copied().collect();
        let mut stages = Vec::new();
        for (i, &(size, start)) in STAGES.iter().enumerate() {
            if ir.len() <= start {
                break;
            }
            // A stage too short to be worth its transforms is left to the one before.
            let end = match STAGES.get(i + 1) {
                Some(&(next, next_start)) if ir.len() >= next_start + 2 * next => next_start,
                _ => ir.len(),
            };
            let fft = planner.plan_fft_forward(2 * size);
            let ifft = planner.plan_fft_inverse(2 * size);
            let mut scratch = fft.make_scratch_vec();
            let mut buf = vec![0.0f32; 2 * size];
            let mut spec = fft.make_output_vec();
            let mut parts = Vec::new();
            for chunk in ir[start..end].chunks(size) {
                buf.fill(0.0);
                buf[..chunk.len()].copy_from_slice(chunk);
                fft.process_with_scratch(&mut buf, &mut spec, &mut scratch).expect("fft size");
                parts.extend_from_slice(&spec);
            }
            stages.push(StageKernel { size, parts, fft, ifft });
            if end == ir.len() {
                break;
            }
        }
        Arc::new(Self { head, stages })
    }
}

/// The running state of one [`StageKernel`].
struct Stage {
    /// The last two blocks of input, the newer one filling.
    input: Vec<f32>,
    /// Steps of `P` samples taken in the block filling.
    step: usize,
    /// Spectra of past input windows (frequency-domain delay line), a ring whose newest is at
    /// `newest`.
    history: Vec<Complex32>,
    newest: usize,
    acc: Vec<Complex32>,
    /// The output playing now and the one being computed for the next block.
    out: Vec<f32>,
    next: Vec<f32>,
    time: Vec<f32>,
    spec: Vec<Complex32>,
    scratch: Vec<Complex32>,
}

impl Stage {
    fn new(k: &StageKernel) -> Self {
        let scratch = k.fft.get_scratch_len().max(k.ifft.get_scratch_len());
        Self {
            input: vec![0.0; 2 * k.size],
            step: 0,
            history: vec![Complex32::default(); k.parts.len()],
            newest: 0,
            acc: vec![Complex32::default(); k.bins()],
            out: vec![0.0; k.size],
            next: vec![0.0; k.size],
            time: vec![0.0; 2 * k.size],
            spec: vec![Complex32::default(); k.bins()],
            scratch: vec![Complex32::default(); scratch],
        }
    }

    fn reset(&mut self) {
        self.input.fill(0.0);
        self.step = 0;
        self.history.fill(Complex32::default());
        self.newest = 0;
        self.acc.fill(Complex32::default());
        self.out.fill(0.0);
        self.next.fill(0.0);
    }

    /// Takes the `P` samples that just completed and does this step's share of the work; adds
    /// the stage's output for the next `P` samples to `tail`.
    fn advance(&mut self, k: &StageKernel, block: &[f32], tail: &mut [f32]) {
        let size = k.size;
        let steps = size / P;
        let bins = k.bins();
        let count = k.partitions();
        self.input[size + self.step * P..][..P].copy_from_slice(block);
        self.step += 1;
        // The first stage starts one block into the response, so its output is for the block
        // that follows at once; the others start two blocks in and finish a block ahead.
        let immediate = steps == 1;
        if self.step == steps {
            self.step = 0;
            if !immediate {
                std::mem::swap(&mut self.out, &mut self.next);
            }
            self.time.copy_from_slice(&self.input);
            k.fft.process_with_scratch(&mut self.time, &mut self.spec, &mut self.scratch).expect("fft size");
            self.newest = (self.newest + count - 1) % count;
            self.history[self.newest * bins..][..bins].copy_from_slice(&self.spec);
            self.input.copy_within(size.., 0);
            self.acc.fill(Complex32::default());
        }
        let (lo, hi) = (self.step * bins / steps, (self.step + 1) * bins / steps);
        let acc = &mut self.acc[lo..hi];
        let (older, newer) = self.history.split_at(self.newest * bins);
        let windows = newer.chunks_exact(bins).chain(older.chunks_exact(bins));
        for (h, x) in k.parts.chunks_exact(bins).zip(windows) {
            for ((a, h), x) in acc.iter_mut().zip(&h[lo..hi]).zip(&x[lo..hi]) {
                *a += h * x;
            }
        }
        if self.step == steps - 1 {
            self.acc[0].im = 0.0;
            self.acc[size].im = 0.0;
            k.ifft.process_with_scratch(&mut self.acc, &mut self.time, &mut self.scratch).expect("fft size");
            let scale = 1.0 / (2 * size) as f32;
            let dst = if immediate { &mut self.out } else { &mut self.next };
            for (o, t) in dst.iter_mut().zip(&self.time[size..]) {
                *o = t * scale;
            }
        }
        for (t, o) in tail.iter_mut().zip(&self.out[self.step * P..][..P]) {
            *t += o;
        }
    }
}

pub struct Convolver {
    kernel: Arc<Kernel>,
    stages: Vec<Stage>,
    /// The last 2P input samples, for the direct part.
    input: Vec<f32>,
    /// Output of the FFT stages for the current `P` samples.
    tail_out: Vec<f32>,
    pos: usize,
}

impl Convolver {
    pub fn new(ir: &[f32]) -> Self {
        Self::with_kernel(Kernel::new(ir))
    }

    pub fn with_kernel(kernel: Arc<Kernel>) -> Self {
        Self {
            stages: kernel.stages.iter().map(Stage::new).collect(),
            input: vec![0.0; 2 * P],
            tail_out: vec![0.0; P],
            pos: 0,
            kernel,
        }
    }

    pub fn reset(&mut self) {
        self.input.fill(0.0);
        self.tail_out.fill(0.0);
        self.stages.iter_mut().for_each(Stage::reset);
        self.pos = 0;
    }

    fn next_block(&mut self) {
        self.tail_out.fill(0.0);
        for (stage, k) in self.stages.iter_mut().zip(&self.kernel.stages) {
            stage.advance(k, &self.input[P..], &mut self.tail_out);
        }
        self.input.copy_within(P.., 0);
        self.pos = 0;
    }

    /// Replaces each sample of `buf` with the convolution's output.
    pub fn process(&mut self, buf: &mut [f32]) {
        let mut rest = buf;
        while !rest.is_empty() {
            if self.pos == P {
                self.next_block();
            }
            let n = (P - self.pos).min(rest.len());
            let (chunk, after) = rest.split_at_mut(n);
            let at = P + self.pos;
            self.input[at..at + n].copy_from_slice(chunk);
            let head = &self.kernel.head;
            for (j, (y, t)) in chunk.iter_mut().zip(&self.tail_out[self.pos..]).enumerate() {
                let newest = at + j;
                *y = t + dot(head, &self.input[newest + 1 - head.len()..=newest]);
            }
            self.pos += n;
            rest = after;
        }
    }

    pub fn process_sample(&mut self, x: f32) -> f32 {
        let mut s = [x];
        self.process(&mut s);
        s[0]
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    const LANES: usize = 8;
    let mut acc = [0.0f32; LANES];
    let ((ca, ra), (cb, rb)) = (a.as_chunks::<LANES>(), b.as_chunks::<LANES>());
    let tail: f32 = ra.iter().zip(rb).map(|(x, y)| x * y).sum();
    for (x, y) in ca.iter().zip(cb) {
        for ((a, x), y) in acc.iter_mut().zip(x).zip(y) {
            *a += x * y;
        }
    }
    acc.iter().sum::<f32>() + tail
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct(ir: &[f32], x: &[f32]) -> Vec<f32> {
        (0..x.len()).map(|n| (0..ir.len()).filter(|&k| k <= n).map(|k| ir[k] * x[n - k]).sum()).collect()
    }

    #[test]
    fn matches_direct_convolution() {
        let ir: Vec<f32> =
            (0..700).map(|i| ((i * 37 % 101) as f32 / 101.0 - 0.5) * (-(i as f32) / 300.0).exp()).collect();
        let x: Vec<f32> = (0..2000).map(|i| (i * 13 % 29) as f32 / 29.0 - 0.5).collect();
        let expect = direct(&ir, &x);
        let mut c = Convolver::new(&ir);
        let got: Vec<f32> = x.iter().map(|&s| c.process_sample(s)).collect();
        for (i, (a, b)) in got.iter().zip(&expect).enumerate() {
            assert!((a - b).abs() < 1e-4, "sample {i}: {a} vs {b}");
        }
    }

    #[test]
    fn long_response_matches_direct_convolution_in_every_stage() {
        let ir: Vec<f32> =
            (0..40000).map(|i| ((i * 7919 % 1013) as f32 / 1013.0 - 0.5) * (-(i as f32) / 15000.0).exp()).collect();
        let x: Vec<f32> = (0..70000).map(|i| ((i * 31 % 257) as f32 / 257.0 - 0.5) * 0.5).collect();
        let kernel = Kernel::new(&ir);
        assert_eq!(kernel.stages.iter().map(|s| s.size).collect::<Vec<_>>(), [128, 1024, 8192]);
        let mut c = Convolver::with_kernel(kernel);
        let mut got = x.clone();
        let mut at = 0;
        for n in [1, 7, 128, 500, 33, 4096].iter().cycle() {
            let end = (at + n).min(got.len());
            c.process(&mut got[at..end]);
            at = end;
            if at == got.len() {
                break;
            }
        }
        for n in (0..x.len()).step_by(97) {
            let expect: f32 = (0..ir.len().min(n + 1)).map(|k| ir[k] * x[n - k]).sum();
            assert!((got[n] - expect).abs() < 1e-3, "sample {n}: {} vs {expect}", got[n]);
        }
    }

    #[test]
    fn block_size_does_not_change_the_output() {
        let ir: Vec<f32> = (0..20000).map(|i| ((i * 13 % 37) as f32 / 37.0 - 0.5) / (1.0 + i as f32 / 100.0)).collect();
        let x: Vec<f32> = (0..30000).map(|i| (i * 17 % 41) as f32 / 41.0 - 0.5).collect();
        let mut a = Convolver::new(&ir);
        let one: Vec<f32> = x.iter().map(|&s| a.process_sample(s)).collect();
        let mut b = Convolver::new(&ir);
        let mut blocks = x.clone();
        blocks.chunks_mut(441).for_each(|c| b.process(c));
        assert_eq!(one, blocks);
    }

    #[test]
    fn delta_ir_is_a_pure_delay() {
        let mut ir = vec![0.0; 1000];
        ir[700] = 0.5;
        let mut c = Convolver::new(&ir);
        let out: Vec<f32> = (0..1000).map(|i| c.process_sample(if i == 0 { 1.0 } else { 0.0 })).collect();
        assert!((out[700] - 0.5).abs() < 1e-5);
        assert!(out.iter().enumerate().all(|(i, v)| i == 700 || v.abs() < 1e-5));
    }

    #[test]
    fn delays_reach_every_stage() {
        for at in [5, 300, 2047, 2048, 5000, 16383, 16384, 33000, 49999] {
            let mut ir = vec![0.0; 50000];
            ir[at] = 0.5;
            let mut c = Convolver::new(&ir);
            let mut out = vec![0.0; 52000];
            out[0] = 1.0;
            c.process(&mut out);
            assert!((out[at] - 0.5).abs() < 1e-5, "delay {at}: {}", out[at]);
            assert!(out.iter().enumerate().all(|(i, v)| i == at || v.abs() < 1e-5), "delay {at}");
        }
    }
}
