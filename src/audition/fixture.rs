//! Known signals for tests. Each returns material whose correct reading can be
//! worked out by hand.
use super::{dsp::Frame, media::Pcm};
use std::f64::consts::TAU;

pub const RATE: u32 = 48000;
pub fn sine(hz: f64, seconds: f64, level: f64) -> Vec<f32> {
    (0..(seconds * RATE as f64) as usize).map(|i| (level * (TAU * hz * i as f64 / RATE as f64).sin()) as f32).collect()
}
pub fn noise(seconds: f64, level: f32, seed: u32) -> Vec<f32> {
    let mut s = seed;
    (0..(seconds * RATE as f64) as usize)
        .map(|_| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            ((s >> 8) as f32 / 8388608. - 1.) * level
        })
        .collect()
}
pub fn stereo(l: &[f32], r: &[f32]) -> Pcm {
    Pcm::from_frames(l.iter().zip(r).map(|(a, b)| [*a, *b]).collect(), RATE, 2)
}
pub fn both(x: &[f32]) -> Pcm {
    stereo(x, x)
}
pub fn add(a: &mut [f32], b: &[f32], at: usize) {
    for (x, y) in a.iter_mut().skip(at).zip(b) {
        *x += y;
    }
}
/// A decaying percussive strike: a pitched body with a short noise attack.
pub fn strike(hz: f64, decay: f64, level: f64, seed: u32) -> Vec<f32> {
    let n = noise(decay * 6., 1., seed);
    n.iter()
        .enumerate()
        .map(|(i, x)| {
            let t = i as f64 / RATE as f64;
            let body = (TAU * hz * t).sin() * (-t / decay).exp();
            let click = *x as f64 * (-t / 0.004).exp() * 0.5;
            (level * (body + click) * (t / 0.0008).min(1.)) as f32
        })
        .collect()
}
/// Glottal-like pulse train through three formants, for voice measurements.
pub fn voice(pitch: impl Fn(f64) -> f64, seconds: f64, formants: [(f64, f64); 3], level: f64) -> Vec<f32> {
    use super::dsp::Biquad;
    let rate = RATE as f64;
    let mut phase = 0.;
    let mut f = formants.map(|(hz, width)| {
        // Two-pole resonator with unity gain at its centre.
        let r = (-std::f64::consts::PI * width / rate).exp();
        let c = (TAU * hz / rate).cos();
        let g = (1. - r) * (1. - 2. * r * (2. * TAU * hz / rate).cos() + r * r).sqrt();
        Biquad::new([g, 0., 0.], [1., -2. * r * c, r * r])
    });
    let mut y: Vec<f64> = (0..(seconds * rate) as usize)
        .map(|i| {
            let hz = pitch(i as f64 / rate);
            if hz <= 0. {
                return 0.;
            }
            phase += hz / rate;
            // Glottal tilt of 12 dB per octave less 6 dB of lip radiation.
            let top = ((7000. / hz) as usize).max(1);
            let x: f64 = (1..=top).map(|k| (TAU * phase * k as f64).sin() / k as f64).sum();
            f.iter_mut().enumerate().map(|(k, b)| b.step(x) * [1., 0.9, 0.6][k]).sum()
        })
        .collect();
    let top = y.iter().fold(1e-9f64, |m, v| m.max(v.abs()));
    y.iter_mut().for_each(|v| *v *= level / top);
    y.into_iter().map(|v| v as f32).collect()
}
#[allow(dead_code)]
pub fn frames(x: &[f32]) -> Vec<Frame> {
    x.iter().map(|v| [*v; 2]).collect()
}
