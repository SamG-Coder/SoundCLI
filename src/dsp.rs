//! Deterministic signal mathematics shared by the whole program. A power is
//! the mean square of full-scale samples, so a full-scale square wave is 0 dB
//! and a full-scale sine is -3.01 dB. Nothing here reads files or keeps state
//! between calls, which keeps repeated analyses bit-identical.
use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use serde_json::{Value, json};
use std::{
    f64::consts::{PI, TAU},
    sync::Arc,
};

pub type Frame = [f32; 2];
/// Readings below this are reported as the floor instead of minus infinity.
pub const FLOOR: f64 = -120.;

pub fn db(power: f64) -> f64 {
    10. * power.max(1e-12).log10()
}
pub fn power(db: f64) -> f64 {
    if db <= FLOOR { 0. } else { 10f64.powf(db / 10.) }
}
pub fn gain(db: f64) -> f64 {
    10f64.powf(db / 20.)
}
/// Round for JSON. Non-finite measurements become null rather than a number.
pub fn r(v: f64, places: i32) -> Value {
    if !v.is_finite() {
        return Value::Null;
    }
    let k = 10f64.powi(places);
    let x = (v * k).round() / k;
    json!(if x == 0. { 0. } else { x })
}
pub fn ease(x: f64) -> f64 {
    let t = x.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

pub fn mean(v: &[f32]) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.iter().map(|x| *x as f64).sum::<f64>() / v.len() as f64
}
pub fn deviation(v: &[f32]) -> f64 {
    let m = mean(v);
    (v.iter().map(|x| (*x as f64 - m).powi(2)).sum::<f64>() / v.len().max(1) as f64).sqrt()
}
pub fn sorted(v: &[f32]) -> Vec<f32> {
    let mut s: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
    s.sort_unstable_by(f32::total_cmp);
    s
}
/// Linear interpolation between order statistics. The input must be sorted.
pub fn quantile(s: &[f32], q: f64) -> f64 {
    if s.is_empty() {
        return f64::NAN;
    }
    let p = q.clamp(0., 1.) * (s.len() - 1) as f64;
    let i = p as usize;
    let j = (i + 1).min(s.len() - 1);
    s[i] as f64 + p.fract() * (s[j] as f64 - s[i] as f64)
}
pub fn percentile(v: &[f32], q: f64) -> f64 {
    quantile(&sorted(v), q)
}
pub fn median(v: &[f32]) -> f64 {
    percentile(v, 0.5)
}
/// Median absolute deviation scaled to match a normal standard deviation.
pub fn spread(v: &[f32]) -> f64 {
    let m = median(v) as f32;
    1.4826 * median(&v.iter().map(|x| (x - m).abs()).collect::<Vec<_>>())
}
/// Least squares slope, intercept and coefficient of determination.
pub fn line(points: &[(f64, f64)]) -> Option<(f64, f64, f64)> {
    let n = points.len() as f64;
    if points.len() < 2 {
        return None;
    }
    let mx = points.iter().map(|p| p.0).sum::<f64>() / n;
    let my = points.iter().map(|p| p.1).sum::<f64>() / n;
    let (mut xx, mut xy, mut yy) = (0., 0., 0.);
    for &(x, y) in points {
        xx += (x - mx).powi(2);
        xy += (x - mx) * (y - my);
        yy += (y - my).powi(2);
    }
    if xx <= 0. {
        return None;
    }
    let k = xy / xx;
    let fit = if yy > 0. { xy * xy / (xx * yy) } else { 1. };
    Some((k, my - k * mx, fit))
}
pub fn correlation(a: &[f32], b: &[f32]) -> f64 {
    let n = a.len().min(b.len());
    if n < 2 {
        return f64::NAN;
    }
    let (ma, mb) = (mean(&a[..n]), mean(&b[..n]));
    let (mut aa, mut ab, mut bb) = (0., 0., 0.);
    for (x, y) in a[..n].iter().zip(&b[..n]) {
        let (x, y) = (*x as f64 - ma, *y as f64 - mb);
        aa += x * x;
        ab += x * y;
        bb += y * y;
    }
    if aa <= 0. || bb <= 0. {
        return f64::NAN;
    }
    ab / (aa * bb).sqrt()
}
/// Centred moving average. The window shrinks at both edges, so a level that
/// does not change stays level right to the first and last value.
pub fn smooth(v: &[f32], radius: usize) -> Vec<f32> {
    let mut sum = vec![0f64; v.len() + 1];
    for (i, x) in v.iter().enumerate() {
        sum[i + 1] = sum[i] + *x as f64;
    }
    (0..v.len())
        .map(|i| {
            let a = i.saturating_sub(radius);
            let b = (i + radius + 1).min(v.len());
            ((sum[b] - sum[a]) / (b - a) as f64) as f32
        })
        .collect()
}
/// Contiguous true ranges as half-open index pairs.
pub fn runs(flags: impl IntoIterator<Item = bool>) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    let mut n = 0;
    for (i, f) in flags.into_iter().enumerate() {
        match (f, start) {
            (true, None) => start = Some(i),
            (false, Some(a)) => {
                out.push((a, i));
                start = None;
            }
            _ => {}
        }
        n = i + 1;
    }
    if let Some(a) = start {
        out.push((a, n));
    }
    out
}
/// Join ranges separated by no more than `gap` and drop those under `least`.
pub fn join(ranges: Vec<(usize, usize)>, gap: usize, least: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if a <= last.1 + gap => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out.retain(|(a, b)| b - a >= least);
    out
}

fn bessel(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1., 1., 1.);
    while term > 1e-12 * sum {
        term *= (x / (2. * k)).powi(2);
        sum += term;
        k += 1.;
    }
    sum
}
pub fn kaiser(x: f64, beta: f64) -> f64 {
    if x.abs() >= 1. {
        return 0.;
    }
    bessel(beta * (1. - x * x).sqrt()) / bessel(beta)
}
fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 { 1. } else { (PI * x).sin() / (PI * x) }
}

pub struct Work {
    pub bins: Vec<Complex32>,
    scratch: Vec<Complex32>,
}
/// Hann-windowed transform of a stereo pair packed into one complex signal.
/// Both channels are recovered exactly, including material in opposite polarity
/// that a mono fold-down would lose.
pub struct Stft {
    pub n: usize,
    window: Vec<f32>,
    fft: Arc<dyn Fft<f32>>,
    norm: f32,
}
#[derive(Clone, Copy, Default)]
pub struct Bin {
    pub left: Complex32,
    pub right: Complex32,
}
impl Stft {
    pub fn new(n: usize) -> Self {
        let window: Vec<f32> = (0..n).map(|i| (0.5 - 0.5 * (TAU * i as f64 / n as f64).cos()) as f32).collect();
        let energy: f64 = window.iter().map(|w| (*w as f64).powi(2)).sum();
        Self { n, window, fft: FftPlanner::new().plan_fft_forward(n), norm: (1. / (n as f64 * energy)) as f32 }
    }
    pub fn work(&self) -> Work {
        Work { bins: vec![Complex32::default(); self.n], scratch: vec![Complex32::default(); self.fft.get_inplace_scratch_len()] }
    }
    pub fn half(&self) -> usize {
        self.n / 2 + 1
    }
    pub fn run(&self, input: &[Frame], w: &mut Work) {
        for ((z, s), k) in w.bins.iter_mut().zip(input).zip(&self.window) {
            *z = Complex32::new(s[0] * k, s[1] * k);
        }
        w.bins[input.len().min(self.n)..].fill(Complex32::default());
        self.fft.process_with_scratch(&mut w.bins, &mut w.scratch);
    }
    pub fn bin(&self, w: &Work, k: usize) -> Bin {
        let a = w.bins[k];
        let b = w.bins[(self.n - k) % self.n].conj();
        let d = a - b;
        Bin { left: (a + b) * 0.5, right: Complex32::new(d.im, -d.re) * 0.5 }
    }
    /// One-sided weight. Summing every bin returns the mean square of the block.
    pub fn weight(&self, k: usize) -> f32 {
        if k == 0 || 2 * k == self.n { self.norm } else { 2. * self.norm }
    }
    /// Left, right and real cross power per bin.
    pub fn powers(&self, w: &Work, out: &mut [[f32; 3]]) {
        for (k, p) in out.iter_mut().enumerate().take(self.half()) {
            let b = self.bin(w, k);
            let g = self.weight(k);
            *p = [b.left.norm_sqr() * g, b.right.norm_sqr() * g, (b.left.re * b.right.re + b.left.im * b.right.im) * g];
        }
    }
    pub fn hz(&self, k: usize, rate: u32) -> f64 {
        k as f64 * rate as f64 / self.n as f64
    }
}

/// Fractional mapping from transform bins to frequency bands. Bins straddling
/// an edge are shared, so narrow low bands do not jump by a whole bin.
pub struct Bands {
    pub edges: Vec<(f64, f64)>,
    weights: Vec<(usize, Vec<f32>)>,
}
impl Bands {
    pub fn new(edges: Vec<(f64, f64)>, n: usize, rate: u32) -> Self {
        let step = rate as f64 / n as f64;
        let last = n / 2;
        let weights = edges
            .iter()
            .map(|&(lo, hi)| {
                let a = ((lo / step - 0.5).floor().max(0.) as usize).min(last);
                let b = ((hi / step + 0.5).ceil().max(0.) as usize).min(last);
                let w = (a..=b)
                    .map(|k| {
                        let left = (k as f64 - 0.5) * step;
                        ((hi.min(left + step) - lo.max(left)) / step).clamp(0., 1.) as f32
                    })
                    .collect();
                (a, w)
            })
            .collect();
        Self { edges, weights }
    }
    pub fn len(&self) -> usize {
        self.edges.len()
    }
    pub fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }
    pub fn centre(&self, i: usize) -> f64 {
        let (a, b) = self.edges[i];
        if a <= 0. { b * 0.5 } else { (a * b).sqrt() }
    }
    pub fn sum(&self, i: usize, value: impl Fn(usize) -> f32) -> f64 {
        let (start, w) = &self.weights[i];
        w.iter().enumerate().map(|(j, g)| *g as f64 * value(start + j) as f64).sum()
    }
}
/// Base-two third octaves centred on 1 kHz, 20 Hz to 20 kHz nominal.
pub fn thirds() -> Vec<(f64, f64)> {
    (-17..=13)
        .map(|k| {
            let c = 1000. * 2f64.powf(k as f64 / 3.);
            (c * 2f64.powf(-1. / 6.), c * 2f64.powf(1. / 6.))
        })
        .collect()
}
pub const THIRD_NAMES: [&str; 31] = [
    "20", "25", "31.5", "40", "50", "63", "80", "100", "125", "160", "200", "250", "315", "400", "500", "630", "800", "1k", "1.25k", "1.6k", "2k", "2.5k", "3.15k", "4k",
    "5k", "6.3k", "8k", "10k", "12.5k", "16k", "20k",
];
pub fn erb_rate(hz: f64) -> f64 {
    21.4 * (1. + 0.00437 * hz).log10()
}
pub fn erb_hz(rate: f64) -> f64 {
    (10f64.powf(rate / 21.4) - 1.) / 0.00437
}
/// Critical band rate in Bark, Traunmüller's formula.
pub fn bark(hz: f64) -> f64 {
    26.81 * hz / (1960. + hz) - 0.53
}
/// Equal steps on the ERB-rate scale between two frequencies.
pub fn erb_bands(count: usize, lo: f64, hi: f64) -> Vec<(f64, f64)> {
    let (a, b) = (erb_rate(lo), erb_rate(hi));
    (0..count)
        .map(|i| {
            let at = |j: usize| erb_hz(a + (b - a) * j as f64 / count as f64);
            (at(i), at(i + 1))
        })
        .collect()
}

/// Transposed direct form II in double precision.
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}
impl Biquad {
    pub fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        Self { b: b.map(|v| v / a[0]), a: [a[1] / a[0], a[2] / a[0]], z: [0.; 2] }
    }
    pub fn step(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
    fn angle(rate: f64, hz: f64, q: f64) -> (f64, f64) {
        let w = TAU * (hz / rate).min(0.499);
        (w.cos(), w.sin() / (2. * q))
    }
    pub fn low_pass(rate: f64, hz: f64, q: f64) -> Self {
        let (c, a) = Self::angle(rate, hz, q);
        let k = 1. - c;
        Self::new([k / 2., k, k / 2.], [1. + a, -2. * c, 1. - a])
    }
    pub fn high_pass(rate: f64, hz: f64, q: f64) -> Self {
        let (c, a) = Self::angle(rate, hz, q);
        let k = 1. + c;
        Self::new([k / 2., -k, k / 2.], [1. + a, -2. * c, 1. - a])
    }
    pub fn peak(rate: f64, hz: f64, q: f64, gain_db: f64) -> Self {
        let (c, a) = Self::angle(rate, hz, q);
        let g = 10f64.powf(gain_db / 40.);
        Self::new([1. + a * g, -2. * c, 1. - a * g], [1. + a / g, -2. * c, 1. - a / g])
    }
    /// Magnitude response in dB at one frequency.
    pub fn response(&self, rate: f64, hz: f64) -> f64 {
        let w = TAU * hz / rate;
        let part = |k: [f64; 3]| {
            let re = k[0] + k[1] * w.cos() + k[2] * (2. * w).cos();
            let im = k[1] * w.sin() + k[2] * (2. * w).sin();
            re * re + im * im
        };
        db(part(self.b) / part([1., self.a[0], self.a[1]]))
    }
}
/// ITU-R BS.1770 pre-filter and RLB high pass at any sample rate, derived from
/// the analogue prototypes so 44.1 and 96 kHz sources read the same as 48 kHz.
pub fn k_weighting(rate: f64) -> [Biquad; 2] {
    let k = (PI * 1681.974450955533 / rate).tan();
    let q = 0.7071752369554196;
    let vh = 10f64.powf(3.999843853973347 / 20.);
    let vb = vh.powf(0.4996667741545416);
    let shelf = Biquad::new([vh + vb * k / q + k * k, 2. * (k * k - vh), vh - vb * k / q + k * k], [1. + k / q + k * k, 2. * (k * k - 1.), 1. - k / q + k * k]);
    let k = (PI * 38.13547087602444 / rate).tan();
    let q = 0.5003270373238773;
    let a0 = 1. + k / q + k * k;
    // BS.1770 leaves the numerator of this stage unnormalized.
    let high = Biquad::new([a0, -2. * a0, a0], [a0, 2. * (k * k - 1.), 1. - k / q + k * k]);
    [shelf, high]
}

/// Eight-times interpolation between samples with a 32-tap windowed sinc.
/// Worst-case under-read near 20 kHz is below 0.2 dB.
pub struct Interpolator {
    taps: Vec<[f32; 32]>,
}
impl Default for Interpolator {
    fn default() -> Self {
        Self::new()
    }
}
impl Interpolator {
    pub const BEFORE: usize = 15;
    pub const AFTER: usize = 16;
    pub fn new() -> Self {
        let taps = (1..8)
            .map(|p| {
                let d = p as f64 / 8.;
                let mut h: [f64; 32] = std::array::from_fn(|i| {
                    let t = i as f64 - Self::BEFORE as f64 - d;
                    sinc(t) * kaiser(t / 16., 7.5)
                });
                let sum: f64 = h.iter().sum();
                h.iter_mut().for_each(|v| *v /= sum);
                h.map(|v| v as f32)
            })
            .collect();
        Self { taps }
    }
    /// Greatest magnitude at or between samples a..b of one channel.
    pub fn peak(&self, x: &[f32], a: usize, b: usize) -> f32 {
        let mut top = 0f32;
        for i in a..b {
            top = top.max(x[i].abs());
            if i < Self::BEFORE || i + Self::AFTER >= x.len() {
                continue;
            }
            let w = &x[i - Self::BEFORE..=i + Self::AFTER];
            for h in &self.taps {
                let mut acc = [0f32; 8];
                for (p, q) in h.as_chunks::<8>().0.iter().zip(w.as_chunks::<8>().0) {
                    for k in 0..8 {
                        acc[k] += p[k] * q[k];
                    }
                }
                top = top.max(acc.iter().sum::<f32>().abs());
            }
        }
        top
    }
}

/// Zero-phase low pass followed by integer decimation.
pub fn decimate(x: &[f32], factor: usize) -> Vec<f32> {
    if factor <= 1 {
        return x.to_vec();
    }
    let half = 12 * factor;
    let cut = 0.92 / factor as f64;
    let mut h: Vec<f64> = (0..=2 * half)
        .map(|i| {
            let t = i as f64 - half as f64;
            sinc(t * cut) * kaiser(t / (half as f64 + 1.), 7.)
        })
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= sum);
    let h: Vec<f32> = h.into_iter().map(|v| v as f32).collect();
    (0..x.len().div_ceil(factor))
        .map(|i| {
            let c = i * factor;
            let mut y = 0f32;
            for (j, g) in h.iter().enumerate() {
                if let Some(v) = (c + j).checked_sub(half).and_then(|k| x.get(k)) {
                    y += g * v;
                }
            }
            y
        })
        .collect()
}

/// Correlation of two equal-length blocks for lags -max..=max. A positive lag
/// means `b` is late. The phase transform flattens the spectrum, which finds a
/// direct path under other instruments but no longer returns a coefficient.
pub fn correlate(a: &[f32], b: &[f32], max: usize, phase: bool) -> Vec<f32> {
    let len = a.len().max(b.len());
    let n = (len + max + 1).next_power_of_two();
    let mut z: Vec<Complex32> = (0..n).map(|i| Complex32::new(a.get(i).copied().unwrap_or(0.), b.get(i).copied().unwrap_or(0.))).collect();
    let mut plan = FftPlanner::new();
    plan.plan_fft_forward(n).process(&mut z);
    let mut cross = vec![Complex32::default(); n];
    for k in 0..n {
        let u = z[k];
        let v = z[(n - k) % n].conj();
        let d = u - v;
        let fa = (u + v) * 0.5;
        let fb = Complex32::new(d.im, -d.re) * 0.5;
        cross[k] = fa.conj() * fb;
    }
    if phase {
        // Regularize bins that hold only noise instead of promoting them.
        let average = cross.iter().map(|c| c.norm() as f64).sum::<f64>() / n as f64;
        let eps = (average * 0.02).max(1e-30) as f32;
        for c in &mut cross {
            *c /= c.norm() + eps;
        }
    }
    plan.plan_fft_inverse(n).process(&mut cross);
    let energy = |x: &[f32]| x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>();
    let scale = if phase { 1. / n as f64 } else { 1. / (n as f64 * (energy(a) * energy(b)).sqrt().max(1e-20)) };
    (0..=2 * max)
        .map(|i| {
            let k = (i + n - max) % n;
            (cross[k].re as f64 * scale) as f32
        })
        .collect()
}
/// Vertex of the parabola through three neighbours, as an offset and a height.
pub fn vertex(l: f32, c: f32, r: f32) -> (f64, f64) {
    let (l, c, r) = (l as f64, c as f64, r as f64);
    let d = l - 2. * c + r;
    if d.abs() < 1e-12 {
        return (0., c);
    }
    let x = (0.5 * (l - r) / d).clamp(-0.5, 0.5);
    (x, c - 0.25 * (l - r) * x)
}

pub fn note_name(midi: i32) -> String {
    const N: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", N[midi.rem_euclid(12) as usize], midi.div_euclid(12) - 1)
}
/// Nearest equal-tempered note and the distance from it in cents.
pub fn nearest_note(hz: f64, a4: f64) -> (i32, f64) {
    let m = 69. + 12. * (hz / a4).log2();
    (m.round() as i32, 100. * (m - m.round()))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sine(hz: f64, rate: f64, n: usize, level: f64, phase: f64) -> Vec<f32> {
        (0..n).map(|i| (level * (TAU * hz * i as f64 / rate + phase).sin()) as f32).collect()
    }

    #[test]
    fn transform_recovers_each_channel_and_total_power() {
        let l = sine(1000., 48000., 4096, 0.5, 0.);
        let r = sine(3000., 48000., 4096, 0.25, 0.3);
        let x: Vec<Frame> = l.iter().zip(&r).map(|(a, b)| [*a, *b]).collect();
        let f = Stft::new(4096);
        let mut w = f.work();
        f.run(&x, &mut w);
        let mut p = vec![[0.; 3]; f.half()];
        f.powers(&w, &mut p);
        let left: f64 = p.iter().map(|v| v[0] as f64).sum();
        let right: f64 = p.iter().map(|v| v[1] as f64).sum();
        assert!((db(left) + 9.03).abs() < 0.05, "{}", db(left));
        assert!((db(right) + 15.05).abs() < 0.05, "{}", db(right));
        let bands = Bands::new(vec![(900., 1100.), (2900., 3100.)], 4096, 48000);
        assert!(bands.sum(0, |k| p[k][0]) > 0.99 * left);
        assert!(bands.sum(0, |k| p[k][1]) < 1e-6);
        assert!(bands.sum(1, |k| p[k][1]) > 0.99 * right);
    }

    #[test]
    fn k_weighting_matches_the_published_response() {
        for rate in [44100., 48000., 96000.] {
            let f = k_weighting(rate);
            let at = |hz| f[0].response(rate, hz) + f[1].response(rate, hz);
            assert!((at(997.) - 0.691).abs() < 0.02, "{rate} {}", at(997.));
            assert!((at(10000.) - 4.0).abs() < 0.1, "{rate} {}", at(10000.));
            assert!(at(20.) < -12., "{rate} {}", at(20.));
        }
    }

    #[test]
    fn interpolation_reads_peaks_between_samples() {
        // A quarter-rate sine sampled at 45 degrees hides 3.01 dB.
        let x = sine(12000., 48000., 2000, 1., PI / 4.);
        let top = x.iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!((top - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.001);
        let peak = Interpolator::new().peak(&x, 200, 1800);
        assert!((peak - 1.).abs() < 0.01, "{peak}");
    }

    #[test]
    fn correlation_sign_and_phase_transform() {
        let mut seed = 7u32;
        let noise: Vec<f32> = (0..9000)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 8) as f32 / 8388608. - 1.
            })
            .collect();
        let a = noise[200..8200].to_vec();
        let late: Vec<f32> = noise[137..8137].to_vec();
        for phase in [false, true] {
            let c = correlate(&a, &late, 300, phase);
            let top = (0..c.len()).max_by(|i, j| c[*i].total_cmp(&c[*j])).unwrap();
            assert_eq!(top as i32 - 300, 63, "phase {phase}");
        }
        let c = correlate(&a, &a, 4, false);
        assert!((c[4] - 1.).abs() < 1e-4);
    }

    #[test]
    fn scales_and_ranges() {
        assert!((erb_hz(erb_rate(1234.)) - 1234.).abs() < 1e-6);
        assert_eq!(thirds().len(), THIRD_NAMES.len());
        assert_eq!(nearest_note(440., 440.).0, 69);
        assert_eq!(note_name(69), "A4");
        let r = runs([false, true, true, false, true, false, false, true]);
        assert_eq!(r, vec![(1, 3), (4, 5), (7, 8)]);
        assert_eq!(join(r, 1, 2), vec![(1, 5)]);
        let d = decimate(&sine(1000., 48000., 9600, 0.5, 0.), 3);
        assert_eq!(d.len(), 3200);
        let e: f64 = d[400..2800].iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / 2400.;
        assert!((db(e) + 9.03).abs() < 0.05);
    }
}
