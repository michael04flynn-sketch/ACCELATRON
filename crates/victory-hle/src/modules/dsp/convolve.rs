//! The DSP's mono convolution of 1024-frame blocks, computed on the CPU
//! (from VIctory-NVIDIA).
//!
//! The title hands each impulse response over already in the coprocessor's
//! layout. As VIctory-NVIDIA read it from the responses the retail title
//! passes to `XDspActivate`: blocks of 2048 floats, block k the unscaled
//! 2048-point FFT of the response's samples (k-1)*1024 .. (k+1)*1024 (zeros
//! before 0), bins 0 to 1023 interleaved re/im in natural order, bin 0's
//! imaginary slot 0 (the Nyquist bin is not kept). A last block that starts
//! with the word 0xFFFFACE1 holds the hardware's schedule, not response data.
//!
//! With windows like that, an input block zero-padded to 2048 samples times
//! window k gives, in the second half of the inverse FFT, that block's part
//! of the output k blocks later (overlap-save over uniform partitions): each
//! output block is the second half of IFFT(sum over k of X[t-k] * H[k]) /
//! 2048. How the hardware scales its result is not known (`dsp::gain`).
//!
//! Cost per block of a stream that is not silent: two 2048-point FFTs and
//! 1024 complex multiply-adds per 1024 samples of response; a stream fed
//! silence costs nothing once its response has rung out. Measured with
//! `convolve_throughput` (release build, Ryzen 7 5700X3D): 0.050 ms a block
//! with a 0.5 s response, 0.071 ms with 2 s, 0.153 ms with 8 s, that is
//! 0.2-0.7 % of a core per stream at 47 blocks a second.

/// Points of the transform, and samples of a block.
const N: usize = 2048;
const B: usize = 1024;
const TRAILER: u32 = 0xFFFF_ACE1;

/// A complex radix-2 FFT of `N` points.
struct Fft {
    cos: Vec<f32>,
    sin: Vec<f32>,
    rev: Vec<u16>,
}

fn fft() -> &'static Fft {
    static FFT: std::sync::OnceLock<Fft> = std::sync::OnceLock::new();
    FFT.get_or_init(|| {
        let bits = N.trailing_zeros();
        let rev = (0..N).map(|i| (i.reverse_bits() >> (usize::BITS - bits)) as u16).collect();
        let (cos, sin) = (0..N / 2)
            .map(|k| {
                let a = -2.0 * std::f64::consts::PI * k as f64 / N as f64;
                (a.cos() as f32, a.sin() as f32)
            })
            .unzip();
        Fft { cos, sin, rev }
    })
}

impl Fft {
    /// In place, on `N` points; `inverse` flips the exponent's sign and does
    /// not scale.
    fn run(&self, re: &mut [f32], im: &mut [f32], inverse: bool) {
        assert!(re.len() == N && im.len() == N);
        for i in 0..N {
            let j = self.rev[i] as usize;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let sign = if inverse { -1.0 } else { 1.0 };
        let mut len = 2;
        while len <= N {
            let half = len / 2;
            let step = N / len;
            for start in (0..N).step_by(len) {
                for k in 0..half {
                    let (wr, wi) = (self.cos[k * step], sign * self.sin[k * step]);
                    let (a, b) = (start + k, start + k + half);
                    let (br, bi) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                    re[b] = re[a] - br;
                    im[b] = im[a] - bi;
                    re[a] += br;
                    im[a] += bi;
                }
            }
            len *= 2;
        }
    }
}

/// One mono convolution stream's state.
pub(super) struct Convolver {
    /// The response's windows: `parts` blocks of 1024 bins, split re/im.
    h_re: Vec<f32>,
    h_im: Vec<f32>,
    parts: usize,
    /// The last `parts` input spectra, a ring; `head` is the newest.
    x_re: Vec<f32>,
    x_im: Vec<f32>,
    head: usize,
    /// Input blocks in a row that were silent: once the ring holds only
    /// silence, the output is silence without any arithmetic.
    quiet: usize,
    /// The transform's work space and the last block's output, kept here:
    /// a command then takes no allocation and none of the 32 KiB of arrays
    /// from the stack of the title thread that submits it.
    re: Vec<f32>,
    im: Vec<f32>,
    out: Vec<f32>,
}

impl Convolver {
    /// `None` when the response is not in the layout described above.
    pub(super) fn new(ir: &[f32]) -> Option<Self> {
        if ir.is_empty() || !ir.len().is_multiple_of(N) {
            return None;
        }
        let mut blocks = ir.len() / N;
        if ir[(blocks - 1) * N].to_bits() == TRAILER {
            blocks -= 1;
        }
        // trailing windows of zeros add nothing
        while blocks > 0 && ir[(blocks - 1) * N..blocks * N].iter().all(|&v| v == 0.0) {
            blocks -= 1;
        }
        let parts = blocks.max(1);
        let mut h_re = vec![0f32; parts * B];
        let mut h_im = vec![0f32; parts * B];
        for k in 0..blocks {
            let block = &ir[k * N..(k + 1) * N];
            for bin in 0..B {
                let (r, i) = (block[2 * bin], block[2 * bin + 1]);
                // a value that is not finite is not response data; left out
                h_re[k * B + bin] = if r.is_finite() { r } else { 0.0 };
                h_im[k * B + bin] = if i.is_finite() { i } else { 0.0 };
            }
        }
        Some(Self {
            h_re,
            h_im,
            parts,
            x_re: vec![0f32; parts * B],
            x_im: vec![0f32; parts * B],
            head: 0,
            quiet: usize::MAX,
            re: vec![0f32; N],
            im: vec![0f32; N],
            out: vec![0f32; B],
        })
    }

    /// Blocks of 1024 samples the response is cut into.
    pub(super) fn parts(&self) -> usize {
        self.parts
    }

    /// One block: 1024 samples of `input` (`None`: silence) in; its output,
    /// times `gain`, is then [`Self::output`]. The input is read whole
    /// before any output is written, so the title may pass one buffer for
    /// both.
    pub(super) fn process(&mut self, input: Option<&[f32]>, gain: f32) {
        let (re, im) = (&mut self.re, &mut self.im);
        re.fill(0.0);
        im.fill(0.0);
        let mut silent = true;
        for (r, &v) in re.iter_mut().zip(input.unwrap_or_default()) {
            // (A sample that is not finite would ring through the whole
            // response: taken as silence.)
            if v != 0.0 && v.is_finite() {
                *r = v;
                silent = false;
            }
        }
        self.quiet = if silent { self.quiet.saturating_add(1) } else { 0 };
        self.head = (self.head + 1) % self.parts;
        let slot = self.head * B;
        if silent {
            self.x_re[slot..slot + B].fill(0.0);
            self.x_im[slot..slot + B].fill(0.0);
            if self.quiet >= self.parts {
                self.out.fill(0.0);
                return;
            }
        } else {
            fft().run(re, im, false);
            self.x_re[slot..slot + B].copy_from_slice(&re[..B]);
            self.x_im[slot..slot + B].copy_from_slice(&im[..B]);
        }
        // sum over k of X[t-k] * H[k], in the lower half
        re.fill(0.0);
        im.fill(0.0);
        let (yr, yi) = (&mut re[..B], &mut im[..B]);
        for k in 0..self.parts {
            let x = ((self.head + self.parts - k) % self.parts) * B;
            let h = k * B;
            let (xr, xi) = (&self.x_re[x..x + B], &self.x_im[x..x + B]);
            let (hr, hi) = (&self.h_re[h..h + B], &self.h_im[h..h + B]);
            for bin in 0..B {
                yr[bin] += xr[bin] * hr[bin] - xi[bin] * hi[bin];
                yi[bin] += xr[bin] * hi[bin] + xi[bin] * hr[bin];
            }
        }
        // the spectrum of a real signal: the upper half mirrors the lower
        // (the Nyquist bin stays 0)
        for bin in 1..B {
            re[N - bin] = re[bin];
            im[N - bin] = -im[bin];
        }
        im[0] = 0.0;
        fft().run(re, im, true);
        let scale = gain / N as f32;
        for (o, &v) in self.out.iter_mut().zip(&re[B..]) {
            *o = v * scale;
        }
    }

    /// The last block's output, 1024 samples.
    pub(super) fn output(&self) -> &[f32] {
        &self.out
    }
}

/// A response in the hardware layout, made from time-domain samples as the
/// title's responses were found to be laid out.
#[cfg(test)]
pub(super) fn layout(ir: &[f32]) -> Vec<f32> {
    // one window more than the response has blocks: its first half holds
    // the last block
    let blocks = ir.len().div_ceil(B) + 1;
    let mut out = vec![0f32; (blocks + 1) * N];
    let (mut re, mut im) = (vec![0f32; N], vec![0f32; N]);
    for k in 0..blocks {
        re.fill(0.0);
        im.fill(0.0);
        for (i, r) in re.iter_mut().enumerate() {
            if let Some(&v) = (k * B + i).checked_sub(B).and_then(|t| ir.get(t)) {
                *r = v;
            }
        }
        fft().run(&mut re, &mut im, false);
        for bin in 0..B {
            out[k * N + 2 * bin] = re[bin];
            out[k * N + 2 * bin + 1] = if bin == 0 { 0.0 } else { im[bin] };
        }
    }
    out[blocks * N] = f32::from_bits(TRAILER);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `input` convolved with `ir` sample by sample.
    fn direct(input: &[f32], ir: &[f32]) -> Vec<f32> {
        (0..input.len())
            .map(|n| (0..=n).filter(|&m| n - m < ir.len()).map(|m| input[m] * ir[n - m]).sum())
            .collect()
    }

    fn run(c: &mut Convolver, input: &[f32], gain: f32) -> Vec<f32> {
        let mut got = Vec::with_capacity(input.len());
        for block in input.chunks(B) {
            c.process(Some(block), gain);
            got.extend_from_slice(c.output());
        }
        got
    }

    #[test]
    fn the_fft_and_its_inverse_give_back_the_signal() {
        let signal: Vec<f32> = (0..N).map(|i| ((i * 31 % 97) as f32 - 48.0) / 50.0).collect();
        let (mut re, mut im) = (signal.clone(), vec![0f32; N]);
        fft().run(&mut re, &mut im, false);
        // bin 0 is the sum
        assert!((re[0] - signal.iter().sum::<f32>()).abs() < 1e-2);
        fft().run(&mut re, &mut im, true);
        for (i, (&got, &want)) in re.iter().zip(&signal).enumerate() {
            assert!((got / N as f32 - want).abs() < 1e-4, "sample {i}");
        }
    }

    #[test]
    fn matches_a_direct_convolution_across_blocks() {
        let ir: Vec<f32> = (0..2500)
            .map(|i| ((i * 37 % 101) as f32 - 50.0) / 400.0 * (-(i as f32) / 900.0).exp())
            .collect();
        let mut c = Convolver::new(&layout(&ir)).unwrap();
        // the response's 2,500 samples take four windows; the trailer is not one
        assert_eq!(c.parts(), 4);
        let input: Vec<f32> = (0..B * 5).map(|i| ((i * 13 % 29) as f32 - 14.0) / 20.0).collect();
        let got = run(&mut c, &input, 1.0);
        for (n, (&got, want)) in got.iter().zip(direct(&input, &ir)).enumerate() {
            assert!((got - want).abs() < 2e-3, "sample {n}: {got} vs {want}");
        }
    }

    #[test]
    fn the_tail_rings_on_through_silent_blocks_then_stops() {
        let ir: Vec<f32> = (0..1500).map(|i| 1.0 - i as f32 / 1500.0).collect();
        let mut c = Convolver::new(&layout(&ir)).unwrap();
        let mut input = vec![0f32; B * 4];
        input[B - 1] = 1.0;
        let got = run(&mut c, &input, 2.0);
        for (n, (&got, want)) in got.iter().zip(direct(&input, &ir)).enumerate() {
            assert!((got - 2.0 * want).abs() < 4e-3, "sample {n}: {got} vs {}", 2.0 * want);
        }
        // A block of no input (a null pointer) is silence too.
        for _ in 0..c.parts() {
            c.process(None, 1.0);
        }
        assert!(c.output().iter().all(|&v| v == 0.0));
    }

    #[test]
    fn samples_that_are_not_finite_are_taken_as_silence() {
        let mut c = Convolver::new(&layout(&[1.0, 0.5])).unwrap();
        let mut input = vec![0.25f32; B];
        input[7] = f32::NAN;
        input[9] = f32::INFINITY;
        c.process(Some(&input), 1.0);
        let out = c.output();
        assert!(out.iter().all(|v| v.is_finite()));
        // out[n] = in[n] + in[n - 1] / 2, the two bad samples read as 0
        for (n, want) in [(5, 0.375), (7, 0.125), (8, 0.25), (9, 0.125), (10, 0.25)] {
            assert!((out[n] - want).abs() < 1e-3, "sample {n}: {} vs {want}", out[n]);
        }
    }

    #[test]
    fn a_silent_ring_gives_silence() {
        let mut c = Convolver::new(&layout(&[1.0, 0.5])).unwrap();
        for _ in 0..4 {
            c.process(Some(&[0.0; B]), 1.0);
        }
        assert!(c.output().iter().all(|&v| v == 0.0));
    }

    /// CPU time per block for responses of 0.5 to 8 s at 48 kHz:
    /// `cargo test --release -p victory-hle convolve_throughput -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn convolve_throughput() {
        for seconds in [0.5f32, 2.0, 8.0] {
            let len = (seconds * 48_000.0) as usize;
            let ir: Vec<f32> = (0..len).map(|i| ((i * 37 % 101) as f32 - 50.0) / 5e3).collect();
            let mut c = Convolver::new(&layout(&ir)).unwrap();
            let input: Vec<f32> = (0..B).map(|i| ((i * 13 % 29) as f32 - 14.0) / 20.0).collect();
            let blocks = 500;
            let began = std::time::Instant::now();
            for _ in 0..blocks {
                c.process(Some(&input), 1.0);
            }
            let each = began.elapsed().as_secs_f64() / f64::from(blocks);
            // 46.875 blocks a second at 48 kHz
            println!(
                "{seconds} s response, {} parts: {:.3} ms a block, {:.2} % of a core a stream",
                c.parts(),
                each * 1e3,
                each * 46.875 * 100.0
            );
        }
    }

    #[test]
    fn responses_not_in_the_layout_are_refused() {
        assert!(Convolver::new(&[]).is_none());
        assert!(Convolver::new(&[0.5; N + 1]).is_none());
        // all zeros: one empty window
        let mut c = Convolver::new(&[0.0; 2 * N]).unwrap();
        c.process(Some(&[1.0; B]), 1.0);
        assert!(c.output().iter().all(|&v| v == 0.0));
    }
}
