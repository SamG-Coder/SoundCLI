//! Change length and pitch independently. Overlapping short spectra are laid
//! out at new times, and the phases around every spectral peak turn together,
//! which keeps tones solid. Attacks pass through unchanged.
use crate::{
    audio,
    dsp::{self, Frame},
};
use rayon::prelude::*;
use rustfft::{FftPlanner, num_complex::Complex32};

/// Where one step of the new sound comes from.
#[derive(Clone, Copy, Debug)]
pub struct Cue {
    /// Frame of the source.
    pub at: f64,
    /// Start again with the phases of the source, exactly as recorded.
    pub fresh: bool,
    /// Pitch change that follows. The resonances are moved against it, so a
    /// voice keeps its character. One leaves them.
    pub keep: f64,
    /// Distance between overtones in Hz, for finding the resonances.
    pub gap: f64,
}
/// Build `length` frames. `cue` is asked for every step, in order.
pub fn vocode(x: &[Frame], rate: u32, n: usize, length: usize, cue: &(dyn Fn(f64) -> Cue + Sync)) -> Vec<Frame> {
    let hop = n / 8;
    let mut planner = FftPlanner::new();
    let (fwd, inv) = (planner.plan_fft_forward(n), planner.plan_fft_inverse(n));
    let win: Vec<f32> = (0..n).map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * (i as f64 + 0.5) / n as f64).cos()) as f32).collect();
    let steps = length.div_ceil(hop) + 9;
    let cues: Vec<Cue> = (0..steps).map(|m| cue((m as f64 - 4.) * hop as f64)).collect();
    let half = n / 2 + 1;
    // Both spectra of every step can be made at the same time.
    type Pair = Vec<[Complex32; 2]>;
    let spectra = |at: f64| -> Pair {
        let start = at.round() as isize - (n / 2) as isize;
        let mut b: Vec<Complex32> = (0..n)
            .map(|i| {
                let p = start + i as isize;
                if p >= 0 && (p as usize) < x.len() { Complex32::new(x[p as usize][0] * win[i], x[p as usize][1] * win[i]) } else { Complex32::default() }
            })
            .collect();
        fwd.process(&mut b);
        (0..half)
            .map(|k| {
                let (p, q) = (b[k], b[(n - k) % n].conj());
                [(p + q) * 0.5, (p - q) * Complex32::new(0., -0.5)]
            })
            .collect()
    };
    let mut out = vec![[0f32; 2]; length];
    let mut last: Pair = vec![[Complex32::default(); 2]; half];
    for block in (0..steps).collect::<Vec<_>>().chunks(64) {
        let made: Vec<(Pair, Pair)> =
            block.par_iter().map(|m| (spectra(cues[*m].at), if cues[*m].fresh { Vec::new() } else { spectra(cues[*m].at.round() - hop as f64) })).collect();
        // Phases depend on the step before, so this part goes in order.
        let mut ready = Vec::with_capacity(block.len());
        for (now, back) in made {
            let mut y = now;
            if !back.is_empty() {
                let size: Vec<f32> = y.iter().map(|s| s[0].norm_sqr() + s[1].norm_sqr()).collect();
                let peaks: Vec<usize> = (0..half)
                    .filter(|k| (1..=2).all(|d| size[*k] > size.get(k.wrapping_sub(d)).copied().unwrap_or(-1.) && size[*k] >= size.get(k + d).copied().unwrap_or(-1.)))
                    .collect();
                let mut from = 0;
                for (i, p) in peaks.iter().enumerate() {
                    let to = peaks.get(i + 1).map_or(half, |q| (*p..*q).min_by(|a, b| size[*a].total_cmp(&size[*b])).unwrap_or(*q).max(p + 1));
                    let z = last[*p][0] * back[*p][0].conj() + last[*p][1] * back[*p][1].conj();
                    let r = z.norm();
                    if r > 1e-20 {
                        let turn = z / r;
                        for v in &mut y[from..to] {
                            v[0] *= turn;
                            v[1] *= turn;
                        }
                    }
                    from = to;
                }
            }
            last.copy_from_slice(&y);
            ready.push(y);
        }
        let parts: Vec<(isize, Vec<Frame>)> = block
            .par_iter()
            .zip(ready)
            .map(|(m, mut y)| {
                let c = cues[*m];
                if (c.keep - 1.).abs() > 1e-4 {
                    move_resonances(&mut y, c.keep, c.gap * n as f64 / rate as f64);
                }
                let mut b = vec![Complex32::default(); n];
                for k in 0..half {
                    // One complex transform returns both channels.
                    let i = Complex32::new(0., 1.);
                    b[k] = y[k][0] + i * y[k][1];
                    if k > 0 && k < n / 2 {
                        b[n - k] = y[k][0].conj() + i * y[k][1].conj();
                    }
                }
                inv.process(&mut b);
                // Squared windows eight deep add up to three.
                let g = 1. / (3. * n as f32);
                ((*m as isize - 4) * hop as isize - (n / 2) as isize, b.iter().zip(&win).map(|(v, w)| [v.re * w * g, v.im * w * g]).collect())
            })
            .collect();
        for (at, p) in parts {
            audio::add(&mut out, &p, at, 1.);
        }
    }
    out
}
/// Read the outline of the spectrum at `ratio` times each frequency.
fn move_resonances(y: &mut [[Complex32; 2]], ratio: f64, gap: f64) {
    let half = y.len();
    let size: Vec<f32> = y.iter().map(|s| (s[0].norm_sqr() + s[1].norm_sqr() + 1e-14).ln()).collect();
    // The outline touches the overtones: highest value nearby, then smoothed.
    let reach = ((gap * 0.55).round() as usize).clamp(2, half / 8);
    let mut top = vec![0f32; half];
    let mut q = std::collections::VecDeque::new();
    for i in 0..half + reach {
        if i < half {
            while q.back().is_some_and(|k: &usize| size[*k] <= size[i]) {
                q.pop_back();
            }
            q.push_back(i);
        }
        if i >= reach {
            let c = i - reach;
            while q.front().is_some_and(|k| *k + reach < c) {
                q.pop_front();
            }
            top[c] = q.front().map_or(size[c], |k| size[*k]);
        }
    }
    let line = dsp::smooth(&dsp::smooth(&top, reach.div_ceil(2)), reach.div_ceil(2));
    for (k, s) in y.iter_mut().enumerate() {
        let p = k as f64 * ratio;
        let i = p as usize;
        let want = if i + 1 < half { line[i] + (line[i + 1] - line[i]) * p.fract() as f32 } else { line[half - 1] };
        let g = ((want - line[k]) * 0.5).clamp(-2.3, 2.3).exp();
        s[0] *= g;
        s[1] *= g;
    }
}

/// Moments where something new starts, in frames.
pub fn attacks(x: &[Frame], rate: u32) -> Vec<usize> {
    let hop = (rate / 200) as usize;
    let stft = dsp::Stft::new(((rate as f64 * 0.021) as usize).next_power_of_two());
    let count = x.len() / hop;
    let bands = dsp::Bands::new(dsp::erb_bands(24, 60., (rate as f64 * 0.46).min(16000.)), stft.n, rate);
    let level: Vec<Vec<f32>> = (0..count)
        .into_par_iter()
        .map(|i| {
            let mut part = vec![[0f32; 2]; stft.n];
            let a = (i * hop) as isize - (stft.n / 2) as isize;
            for (k, p) in part.iter_mut().enumerate() {
                if let Some(s) = usize::try_from(a + k as isize).ok().and_then(|q| x.get(q)) {
                    *p = *s;
                }
            }
            let mut w = stft.work();
            stft.run(&part, &mut w);
            let mut p = vec![[0f32; 3]; stft.half() + 1];
            stft.powers(&w, &mut p);
            (0..bands.len()).map(|b| dsp::db(bands.sum(b, |k| p[k][0] + p[k][1])).max(-85.) as f32).collect()
        })
        .collect();
    let rise: Vec<f32> =
        (0..count).map(|i| if i < 3 { 0. } else { level[i].iter().zip(&level[i - 3]).map(|(a, b)| (a - b).clamp(0., 24.)).sum::<f32>() / bands.len() as f32 }).collect();
    let usual = dsp::percentile(&rise, 0.7) as f32;
    let mut out: Vec<usize> = Vec::new();
    for i in 1..count.saturating_sub(1) {
        let here = rise[i.saturating_sub(6)..(i + 7).min(count)].iter().fold(0f32, |m, v| m.max(*v));
        if rise[i] >= here && rise[i] > 2.2 + 2. * usual && out.last().is_none_or(|l| i * hop > l + 8 * hop) {
            out.push(i.saturating_sub(1) * hop);
        }
    }
    out
}

/// Make a sound `factor` times as long at the same pitch.
pub fn stretch(x: &[Frame], rate: u32, factor: f64) -> Vec<Frame> {
    warp(x, rate, &[(0., 0.), (x.len() as f64, x.len() as f64 * factor)])
}
/// Move the given source frames to new places and fill the time between.
pub fn warp(x: &[Frame], rate: u32, marks: &[(f64, f64)]) -> Vec<Frame> {
    let length = marks.last().map_or(0., |m| m.1).round() as usize;
    if marks.windows(2).all(|w| ((w[1].1 - w[0].1) - (w[1].0 - w[0].0)).abs() < 0.5) && marks.first().is_some_and(|m| m.0 == m.1) {
        let mut y = x.to_vec();
        y.resize(length, [0.; 2]);
        return y;
    }
    let ideal = |t: f64| line(marks, t);
    // Around each attack the sound runs at its own speed. The time before and
    // after makes up for it.
    let (a, b) = (0.02 * rate as f64, 0.018 * rate as f64);
    let mut map: Vec<(f64, f64)> = vec![marks[0]];
    let mut fresh = Vec::new();
    let hits = attacks(x, rate);
    for (i, h) in hits.iter().enumerate() {
        let (h, o) = (*h as f64, ideal(*h as f64));
        let last = map[map.len() - 1];
        let next = hits.get(i + 1).map_or((x.len() as f64, length as f64), |n| (*n as f64 - a, ideal(*n as f64) - a));
        if h - a > last.0 + a && o - a > last.1 + 0.4 * a && h + b < next.0 && o + b < next.1 {
            map.push((h - a, o - a));
            map.push((h + b, o + b));
            fresh.push(o - a);
        }
    }
    map.push(marks[marks.len() - 1]);
    let back: Vec<(f64, f64)> = map.iter().map(|m| (m.1, m.0)).collect();
    let n = size(rate, 0.075);
    let hop = (n / 8) as f64;
    let cue = |t: f64| {
        let i = fresh.partition_point(|f| *f < t - hop + 1e-6);
        Cue { at: line(&back, t), fresh: fresh.get(i).is_some_and(|f| *f <= t + 1e-6), keep: 1., gap: 0. }
    };
    vocode(x, rate, n, length, &cue)
}
fn size(rate: u32, seconds: f64) -> usize {
    let n = rate as f64 * seconds;
    let up = (n as usize).next_power_of_two();
    if n < up as f64 * 0.7 { up / 2 } else { up }
}
/// Straight lines through points, continued at both ends.
fn line(p: &[(f64, f64)], t: f64) -> f64 {
    if p.len() < 2 {
        return t;
    }
    let i = p.partition_point(|q| q.0 <= t).clamp(1, p.len() - 1);
    let (a, b) = (p[i - 1], p[i]);
    a.1 + (t - a.0) * (b.1 - a.1) / (b.0 - a.0).max(1e-9)
}

/// What is known about a sound whose pitch changes.
pub enum Source<'a> {
    Music,
    /// A single voice, with its pitch in Hz at the same steps as the ratio.
    Voice(&'a [f32]),
}
/// Change the pitch by a ratio that may differ every `step` frames. The length
/// stays. Where the ratio is one for a while the source passes unchanged.
pub fn repitch(x: &[Frame], rate: u32, ratio: &[f32], step: usize, keep: bool, source: Source) -> Vec<Frame> {
    let n = x.len();
    if n == 0 || ratio.is_empty() || ratio.iter().all(|r| (r - 1.).abs() < 1e-6) {
        return x.to_vec();
    }
    let at = |i: f64| -> f64 {
        let p = (i / step as f64).clamp(0., (ratio.len() - 1) as f64);
        let k = p as usize;
        let b = ratio[(k + 1).min(ratio.len() - 1)] as f64;
        ratio[k] as f64 + (b - ratio[k] as f64) * p.fract()
    };
    // Position in the stretched sound for every frame of the result.
    let mut place = Vec::with_capacity(n / 64 + 2);
    let mut u = 0f64;
    for k in 0..=n.div_ceil(64) {
        place.push((k as f64 * 64., u));
        u += 64. * at(k as f64 * 64. + 32.);
    }
    let back: Vec<(f64, f64)> = place.iter().map(|p| (p.1, p.0)).collect();
    let (voice, tones) = match source {
        Source::Music => (false, &[][..]),
        Source::Voice(t) => (true, t),
    };
    let size = size(rate, if voice { 0.043 } else { 0.075 });
    let gap = |i: f64| tones.get((i / step as f64).max(0.) as usize).copied().filter(|h| h.is_finite()).unwrap_or(160.) as f64;
    let hop = (size / 8) as f64;
    let quiet = |t: f64| (-3..=3).all(|k| (at(t + k as f64 * hop) - 1.).abs() < 1e-5);
    let hits: Vec<f64> = if voice { Vec::new() } else { attacks(x, rate).iter().map(|h| line(&place, *h as f64 - 0.02 * rate as f64)).collect() };
    let cue = |t: f64| {
        let src = line(&back, t);
        let i = hits.partition_point(|h| *h < t - hop + 1e-6);
        Cue { at: src, fresh: quiet(src) || hits.get(i).is_some_and(|h| *h <= t + 1e-6), keep: if keep { at(src) } else { 1. }, gap: gap(src) }
    };
    let long = vocode(x, rate, size, u.ceil() as usize + 64, &cue);
    let most = ratio.iter().fold(1f32, |m, r| m.max(*r)) as f64;
    audio::read_at(&long, n, most, &|i| line(&place, i))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{power, tests::sine};
    /// Frequency from the phase of two halves, exact to a fraction of a cent.
    fn tone(x: &[Frame], rate: f64, near: f64) -> f64 {
        let y = &x[x.len() / 5..x.len() * 4 / 5];
        let half = y.len() / 2;
        let turn = |part: &[Frame], from: usize| {
            let (mut a, mut b) = (0f64, 0f64);
            for (i, v) in part.iter().enumerate() {
                let p = std::f64::consts::TAU * near * (from + i) as f64 / rate;
                let w = (std::f64::consts::PI * i as f64 / part.len() as f64).sin().powi(2);
                a += w * v[0] as f64 * p.cos();
                b -= w * v[0] as f64 * p.sin();
            }
            b.atan2(a)
        };
        let mut d = turn(&y[half..2 * half], half) - turn(&y[..half], 0);
        d -= (d / std::f64::consts::TAU).round() * std::f64::consts::TAU;
        near + d / std::f64::consts::TAU * rate / half as f64
    }
    #[test]
    fn longer_and_shorter_keep_pitch_and_level() {
        let x = sine(440., 48000, 2., 0.3);
        for f in [0.6, 0.8, 1.25, 2.] {
            let y = stretch(&x, 48000, f);
            assert_eq!(y.len(), (96000. * f) as usize);
            let hz = tone(&y, 48000., 440.);
            assert!((hz - 440.).abs() < 0.2, "{f}: {hz}");
            let d = dsp::db(power(&y[y.len() / 4..y.len() * 3 / 4])) - dsp::db(power(&x));
            assert!(d.abs() < 0.3, "{f}: {d} dB");
        }
    }
    #[test]
    fn attacks_stay_sharp_and_land_in_time() {
        let mut x = vec![[0f32; 2]; 96000];
        for k in 0..4 {
            for i in 0..4000 {
                let v = ((i as f32) * 0.3).sin() * (-(i as f32) / 500.).exp() * 0.8;
                x[6000 + k * 24000 + i] = [v, v];
            }
        }
        assert_eq!(attacks(&x, 48000).len(), 4);
        let y = stretch(&x, 48000, 1.5);
        for k in 0..4 {
            let want = (6000 + k * 24000) * 3 / 2;
            let peak = (want - 3000..want + 3000).max_by(|a, b| y[*a][0].abs().total_cmp(&y[*b][0].abs())).unwrap();
            assert!(peak.abs_diff(want) < 260, "{k}: {peak} {want}");
            assert!(y[peak][0].abs() > 0.6, "{k}: {}", y[peak][0]);
            let before = dsp::db(power(&y[want - 1500..want - 400]));
            assert!(before < -34., "{k}: {before} dB before the attack");
        }
    }
    #[test]
    fn pitch_moves_and_length_stays() {
        let x = sine(330., 48000, 2., 0.3);
        for semis in [-7., -1., 0.5, 4., 12.] {
            let r = 2f64.powf(semis / 12.);
            let y = repitch(&x, 48000, &[r as f32; 2], 96000, false, Source::Music);
            assert_eq!(y.len(), x.len());
            let hz = tone(&y, 48000., 330. * r);
            assert!((1200. * (hz / (330. * r)).log2()).abs() < 1., "{semis}: {hz}");
        }
        // Parts without a change pass untouched.
        let ratio: Vec<f32> = (0..200).map(|i| if i < 100 { 1. } else { 1.06 }).collect();
        let y = repitch(&x, 48000, &ratio, 480, true, Source::Voice(&[330.; 200]));
        let e: f64 = (3000..40000).map(|i| ((x[i][0] - y[i][0]) as f64).powi(2)).sum::<f64>() / 37000.;
        assert!(dsp::db(e) < -70., "{}", dsp::db(e));
    }
}
