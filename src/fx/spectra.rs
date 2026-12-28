//! Sound as overlapping spectra, for effects that treat every frequency by
//! itself.
use crate::{audio, dsp::Frame};
use rayon::prelude::*;
use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use std::sync::Arc;

pub struct Spectra {
    /// Samples in one window.
    pub n: usize,
    pub hop: usize,
    /// Bins from zero to half the sample rate.
    pub half: usize,
    window: Vec<f32>,
    forward: Arc<dyn Fft<f32>>,
    back: Arc<dyn Fft<f32>>,
}
impl Spectra {
    /// Windows of about `ms` milliseconds.
    pub fn new(rate: f64, ms: f64) -> Self {
        let n = ((rate * ms / 1000.) as usize).next_power_of_two();
        let mut p = FftPlanner::new();
        let window = (0..n).map(|i| (std::f64::consts::PI * (i as f64 + 0.5) / n as f64).sin() as f32).collect();
        Self { n, hop: n / 4, half: n / 2 + 1, window, forward: p.plan_fft_forward(n), back: p.plan_fft_inverse(n) }
    }
    /// Windows that touch a sound of this length.
    pub fn count(&self, frames: usize) -> usize {
        frames.div_ceil(self.hop) + 3
    }
    fn start(&self, i: usize) -> isize {
        (i * self.hop) as isize - (self.n - self.hop) as isize
    }
    /// One window, with left as the real and right as the imaginary part.
    fn at(&self, x: &[Frame], i: usize) -> Vec<Complex32> {
        let start = self.start(i);
        let mut b: Vec<Complex32> = (0..self.n)
            .map(|k| {
                let p = start + k as isize;
                if p >= 0 && (p as usize) < x.len() { Complex32::new(x[p as usize][0] * self.window[k], x[p as usize][1] * self.window[k]) } else { Complex32::default() }
            })
            .collect();
        self.forward.process(&mut b);
        b
    }
    /// Power of both channels in every bin of `count` windows.
    pub fn power(&self, x: &[Frame], count: usize) -> Vec<Vec<f32>> {
        (0..count)
            .into_par_iter()
            .map(|i| {
                let b = self.at(x, i);
                (0..self.half).map(|k| 0.5 * (b[k].norm_sqr() + b[(self.n - k) % self.n].norm_sqr())).collect()
            })
            .collect()
    }
    /// Power of both channels together, and how much of it they share, in every
    /// bin of `count` windows. Equal channels share all, opposite ones minus all.
    pub fn image(&self, x: &[Frame], count: usize) -> Vec<Vec<[f32; 2]>> {
        (0..count)
            .into_par_iter()
            .map(|i| {
                let b = self.at(x, i);
                (0..self.half)
                    .map(|k| {
                        let (p, q) = (b[k], b[(self.n - k) % self.n].conj());
                        let (l, r) = (p + q, Complex32::new(0., -1.) * (p - q));
                        [0.25 * (l.norm_sqr() + r.norm_sqr()), 0.5 * (l * r.conj()).re]
                    })
                    .collect()
            })
            .collect()
    }
    /// Give every bin of every window its own gain and put the sound back
    /// together.
    pub fn shape(&self, x: &mut [Frame], gain: impl Fn(usize) -> Vec<f32> + Sync) {
        let parts: Vec<Vec<Frame>> = (0..self.count(x.len()))
            .into_par_iter()
            .map(|i| {
                let mut b = self.at(x, i);
                for (k, g) in gain(i).into_iter().enumerate() {
                    b[k] *= g;
                    if k > 0 && k < self.n / 2 {
                        b[self.n - k] *= g;
                    }
                }
                self.back.process(&mut b);
                let scale = 0.5 / self.n as f32;
                b.iter().zip(&self.window).map(|(v, w)| [v.re * w * scale, v.im * w * scale]).collect()
            })
            .collect();
        x.fill([0.; 2]);
        for (i, p) in parts.iter().enumerate() {
            audio::add(x, p, self.start(i), 1.);
        }
    }
}
