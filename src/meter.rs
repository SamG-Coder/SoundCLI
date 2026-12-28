//! Quick readings for effects and mixing: loudness as in ITU-R BS.1770 and EBU
//! R 128, and the peak between samples. The audition measures in more detail.
use crate::dsp::{self, Frame, Interpolator};
use rayon::prelude::*;
use serde_json::{Value, json};

/// Mean square of K-weighted 100 ms blocks, summed over channels. A mono
/// source counts once.
fn blocks(x: &[Frame], rate: u32, channels: usize) -> Vec<f64> {
    let hop = (rate / 10) as usize;
    let mut f = [dsp::k_weighting(rate as f64); 2];
    x.chunks_exact(hop)
        .map(|b| {
            let mut sum = 0.;
            for v in b {
                for c in 0..channels.min(2) {
                    let [p, q] = &mut f[c];
                    let y = q.step(p.step(v[c] as f64));
                    sum += y * y;
                }
            }
            sum / hop as f64
        })
        .collect()
}
fn lufs(power: f64) -> f64 {
    -0.691 + dsp::db(power)
}
/// Loudness over `span` blocks of 100 ms, one value per block.
fn windows(b: &[f64], span: usize) -> Vec<f64> {
    b.windows(span).map(|w| w.iter().sum::<f64>() / span as f64).collect()
}
fn gated(w: &[f64]) -> f64 {
    let mean = |floor: f64| {
        let kept: Vec<f64> = w.iter().copied().filter(|p| lufs(*p) > floor).collect();
        if kept.is_empty() { 0. } else { kept.iter().sum::<f64>() / kept.len() as f64 }
    };
    let first = mean(-70.);
    if first <= 0. {
        return dsp::FLOOR;
    }
    lufs(mean(lufs(first) - 10.))
}
/// Integrated loudness in LUFS. Sounds shorter than 0.4 s are read as a whole.
pub fn loudness(x: &[Frame], rate: u32, channels: usize) -> f64 {
    if (x.len() as f64) < 0.4 * rate as f64 {
        let mut y = x.to_vec();
        y.resize((0.4 * rate as f64).ceil() as usize, [0.; 2]);
        let share = dsp::db(x.len().max(1) as f64 / y.len() as f64);
        let l = gated(&windows(&blocks(&y, rate, channels), 4));
        return if l <= dsp::FLOOR { l } else { l - share };
    }
    gated(&windows(&blocks(x, rate, channels), 4))
}
/// Loudness of three-second windows, one every 100 ms, and of 0.4 s windows.
pub fn course(x: &[Frame], rate: u32, channels: usize) -> (Vec<f64>, Vec<f64>) {
    let b = blocks(x, rate, channels);
    let read = |n| windows(&b, n).into_iter().map(lufs).collect::<Vec<_>>();
    (read(30), read(4))
}
/// Loudness range in LU as in EBU Tech 3342, from windows of three seconds.
pub fn range(windows: &[f64]) -> f64 {
    let loud: Vec<f64> = windows.iter().copied().filter(|l| *l > -70.).collect();
    if loud.is_empty() {
        return 0.;
    }
    let mean = lufs(loud.iter().map(|l| dsp::power(l + 0.691)).sum::<f64>() / loud.len() as f64);
    let mut kept: Vec<f64> = loud.into_iter().filter(|l| *l > mean - 20.).collect();
    kept.sort_by(f64::total_cmp);
    let at = |q: f64| kept[((kept.len() - 1) as f64 * q).round() as usize];
    at(0.95) - at(0.1)
}
/// The usual numbers of a finished sound.
pub fn summary(x: &[Frame], rate: u32, channels: usize) -> Value {
    let loudness = loudness(x, rate, channels);
    let mut o = json!({"seconds": dsp::r(x.len() as f64 / rate as f64, 3)});
    if loudness <= dsp::FLOOR {
        o["note"] = json!("The sound is silent");
        return o;
    }
    let (long, _) = course(x, rate, channels);
    let peak = true_peak(x);
    o["loudness"] = dsp::r(loudness, 1);
    o["truePeak"] = dsp::r(peak, 1);
    o["peakToLoudness"] = dsp::r(peak - loudness, 1);
    if !long.is_empty() {
        o["loudest3s"] = dsp::r(long.iter().copied().fold(dsp::FLOOR, f64::max), 1);
        o["range"] = dsp::r(range(&long), 1);
    }
    o
}
/// Peak between samples in dBTP.
pub fn true_peak(x: &[Frame]) -> f64 {
    let table = Interpolator::new();
    let top = (0..2)
        .into_par_iter()
        .map(|c| {
            let v: Vec<f32> = x.iter().map(|s| s[c]).collect();
            (0..v.len().div_ceil(1 << 16)).into_par_iter().map(|i| table.peak(&v, i << 16, ((i + 1) << 16).min(v.len()))).reduce(|| 0., f32::max)
        })
        .reduce(|| 0., f32::max);
    2. * dsp::db(top as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::tests::sine;
    #[test]
    fn calibration_tones_read_as_published() {
        // EBU Tech 3341: a stereo 1 kHz sine at -23 dBFS reads -23 LUFS.
        let x = sine(1000., 48000, 5., dsp::gain(-23.));
        assert!((loudness(&x, 48000, 2) + 23.).abs() < 0.05, "{}", loudness(&x, 48000, 2));
        assert!((loudness(&x, 48000, 1) + 26.01).abs() < 0.05);
        // Silence does not count, only the blocks that reach into it.
        let mut y = x.clone();
        y.extend(vec![[0.; 2]; 480000]);
        assert!((loudness(&y, 48000, 2) + 23.13).abs() < 0.02);
        assert_eq!(loudness(&vec![[0.; 2]; 48000], 48000, 2), dsp::FLOOR);
        assert!((loudness(&x[..9600], 48000, 2) + 23.).abs() < 0.2, "{}", loudness(&x[..9600], 48000, 2));
    }
    #[test]
    fn peaks_between_samples_are_seen() {
        let x: Vec<Frame> = (0..4800).map(|i| [(std::f64::consts::PI * (i as f64 / 2. + 0.25)).sin() as f32 * 0.5; 2]).collect();
        assert!((true_peak(&x) + 6.02).abs() < 0.05, "{}", true_peak(&x));
    }
}
