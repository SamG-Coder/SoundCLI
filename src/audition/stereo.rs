//! Faults between and within the two channels that a level meter cannot show:
//! one side arriving late, copies that comb the spectrum, an image that
//! wanders, and low end that disappears on one loudspeaker.
use super::{
    dsp::{self, Stft, correlate, db, median, r, smooth, vertex},
    levels::Sums,
    media::Pcm,
    spectrum::{REGIONS, length},
    store::Table,
};
use anyhow::Result;
use rayon::prelude::*;
use rustfft::{FftPlanner, num_complex::Complex32};
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Delay {
    pub start: f64,
    pub end: f64,
    /// Positive when the right channel is late.
    pub ms: f64,
    pub strength: f64,
}
#[derive(Clone, Debug)]
pub struct Comb {
    pub ms: f64,
    /// Level of the copy against the direct sound, 0 to 1.
    pub copy: f64,
    /// Share of the programme in which the same delay is present.
    pub share: f64,
    pub first_notch: f64,
}
pub struct Stereo {
    /// Half-second rows of width, balance and delay between channels.
    pub image: Table,
    pub delays: Vec<Delay>,
    pub combs: Vec<Comb>,
    pub summary: Value,
}

pub fn measure(pcm: &Pcm, start: f64, levels: &Table, regions: &Table) -> Result<Stereo> {
    let rate = pcm.rate as f64;
    let step = (rate / 2.) as usize;
    let count = pcm.frames.div_ceil(step);
    let power = |name: &str| Sums::new(levels.get(name).iter().map(|v| dsp::power(*v as f64)));
    let (l, rr) = (power("rmsL"), power("rmsR"));
    let cross = {
        let (a, b, c) = (levels.get("rmsL"), levels.get("rmsR"), levels.get("correlation"));
        Sums::new((0..a.len()).map(|i| {
            let e = (dsp::power(a[i] as f64) * dsp::power(b[i] as f64)).sqrt();
            if c[i].is_finite() { c[i] as f64 * e } else { 0. }
        }))
    };
    let lag = (0.04 * rate) as usize;
    let delays: Vec<(f32, f32)> = if pcm.channels == 1 {
        vec![(0., 0.); count]
    } else {
        (0..count)
            .into_par_iter()
            .map(|i| -> Result<_> {
                let x = pcm.read((i * step) as isize, step)?;
                // The slope of the wave has a flatter spectrum than the wave, so
                // bass and hum in both channels do not outweigh the arrival.
                let side = |c: usize| x.windows(2).map(|v| v[1][c] - 0.97 * v[0][c]).collect::<Vec<f32>>();
                let (a, b) = (side(0), side(1));
                let e = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32;
                if e(&a).min(e(&b)) < 1e-9 {
                    return Ok((f32::NAN, f32::NAN));
                }
                let c = correlate(&a, &b, lag, true);
                let mut top = (0..c.len()).max_by(|i, j| c[*i].abs().total_cmp(&c[*j].abs())).unwrap();
                // The period of a steady note looks like a delay. No delay
                // explains that note just as well.
                if c[lag].abs() > 0.85 * c[top].abs() {
                    top = lag;
                }
                // Height if every sounding frequency agreed on one delay.
                let all = |v: &[f32]| correlate(v, v, 0, true)[0] as f64;
                let whole = (all(&a) * all(&b)).sqrt().max(1e-6);
                let near = |i: isize| c.get((top as isize + i) as usize).copied().unwrap_or(0.).abs();
                let (dx, height) = vertex(near(-1), near(0), near(1));
                Ok((((top as f64 + dx - lag as f64) / rate * 1000.) as f32, (height / whole).min(1.) as f32))
            })
            .collect::<Result<_>>()?
    };
    let rows = count;
    let at = |i: usize| (i * 50, (i + 1) * 50);
    let read = |f: &dyn Fn(f64, f64, f64) -> f64| -> Vec<f32> {
        (0..rows)
            .map(|i| {
                let (a, b) = at(i);
                let (l, r, c) = (l.mean(a, b), rr.mean(a, b), cross.mean(a, b));
                if l + r < 1e-9 { f32::NAN } else { f(l, r, c) as f32 }
            })
            .collect()
    };
    let image = Table::new("image", start, 0.5)
        .with("correlation", "", read(&|l, r, c| if l * r > 0. { c / (l * r).sqrt() } else { f64::NAN }))
        .with("sideShare", "", read(&|l, r, c| ((l + r - 2. * c) / (2. * (l + r))).clamp(0., 1.)))
        .with("balance", "dB right", read(&|l, r, _| db(r) - db(l)))
        .with("monoDelta", "dB", read(&|l, r, c| super::levels::fold(l, r, c)))
        .with("channelLag", "ms right late", delays.iter().map(|d| d.0).collect())
        .with("lagStrength", "", delays.iter().map(|d| d.1).collect());
    // A delay between channels stays the same from one half second to the next.
    let steady = |i: usize| [i.wrapping_sub(1), i + 1].iter().any(|j| delays.get(*j).is_some_and(|d| d.1 > 0.35 && (d.0 - delays[i].0).abs() < 0.05));
    let flagged = dsp::runs((0..count).map(|i| delays[i].0.abs() > 0.1 && delays[i].1 > 0.35 && steady(i)));
    let delays: Vec<Delay> = dsp::join(flagged, 1, 2)
        .into_iter()
        .map(|(a, b)| {
            let part = |f: fn(&(f32, f32)) -> f32| delays[a..b].iter().map(f).collect::<Vec<_>>();
            Delay { start: image.time(a), end: image.time(b), ms: median(&part(|d| d.0)), strength: median(&part(|d| d.1)) }
        })
        .collect();
    let combs = combs(pcm)?;
    // Slow travel of the centre-band balance shows how settled the image is.
    let centre: Vec<f32> = {
        let sum = |name: &str| regions.get(&format!("{name}.balance")).to_vec();
        let (a, b) = (sum("mids"), sum("upperMids"));
        a.iter().zip(&b).map(|(x, y)| 0.5 * (x + y)).filter(|v| v.is_finite()).collect()
    };
    let wander = dsp::deviation(&smooth(&centre, 10));
    let low = REGIONS[1..3].iter().map(|b| median(regions.get(&format!("{}.monoDelta", b.0)))).fold(0., f64::min);
    let v = |n: &str| median(image.get(n));
    let summary = json!({
        "mono": pcm.channels == 1,
        "medianCorrelation": r(v("correlation"), 3),
        "lowestCorrelation": r(dsp::percentile(image.get("correlation"), 0.), 3),
        "medianSideShare": r(v("sideShare"), 3),
        "medianBalanceDb": r(v("balance"), 2),
        "medianMonoDeltaDb": r(v("monoDelta"), 2),
        "worstMonoDeltaDb": r(dsp::percentile(image.get("monoDelta"), 0.), 2),
        "lowEndMonoDeltaDb": r(low, 2),
        "imageWanderDb": r(wander, 2),
        "channelDelays": delays.iter().map(|d| json!({"start": r(d.start, 2), "end": r(d.end, 2), "ms": r(d.ms, 2), "strength": r(d.strength, 2)})).collect::<Vec<_>>(),
        "combs": combs.iter().map(|c| json!({"delayMs": r(c.ms, 2), "copyLevel": r(c.copy, 2), "share": r(c.share, 2), "firstNotchHz": r(c.first_notch, 0)})).collect::<Vec<_>>(),
        "definition": "Mono delta is the level change when both channels are averaged. 0 dB is identical, -3 dB is uncorrelated",
    });
    Ok(Stereo { image, delays, combs, summary })
}

/// A fixed delay added to its source ripples the spectrum with a constant
/// spacing. Averaging log spectra removes most of the music and keeps that
/// ripple, which the cepstrum turns into one peak at the delay. A sung or
/// played note ripples too, so the same delay must also be present in most half
/// seconds, whichever notes they hold.
fn combs(pcm: &Pcm) -> Result<Vec<Comb>> {
    const SEGMENTS: usize = 24;
    let rate = pcm.rate as f64;
    let f = Stft::new(length(pcm.rate, 0.08));
    let hop = f.n / 4;
    let span = (0.5 * rate) as usize;
    let count = pcm.frames / span;
    if count < 4 {
        return Ok(Vec::new());
    }
    let step = rate / f.n as f64;
    let band = ((300. / step) as usize, ((15000f64).min(rate * 0.42) / step) as usize);
    let m = band.1 - band.0;
    let hann = |i: usize, n: usize| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos();
    // Height and phase of a ripple against absolute frequency in part of a
    // spectrum. An echo starts every ripple at zero hertz, so its phase is 0,
    // or pi when the copy is inverted.
    let ripple = |v: &[f32], a: usize, b: usize, ms: f64| {
        let w = std::f64::consts::TAU * ms * step / 1000.;
        let (re, im) = (a..b).fold((0f64, 0f64), |(re, im), i| {
            let (s, c) = (w * (band.0 + i) as f64).sin_cos();
            let x = v[i] as f64 * hann(i - a, b - a);
            (re + x * c, im + x * s)
        });
        ((re * re + im * im).sqrt() * 4. / (b - a) as f64, im.atan2(re))
    };
    // One flattened log spectrum per half second, or none where it is silent.
    let logs: Vec<Option<Vec<f32>>> = (0..count)
        .into_par_iter()
        .map(|w| -> Result<_> {
            let x = pcm.read((w * span) as isize, span + f.n)?;
            let mut work = f.work();
            let mut p = vec![[0f32; 3]; f.half()];
            let mut log = vec![0f64; m];
            let mut used = 0.;
            for a in (0..span).step_by(hop) {
                f.run(&x[a..a + f.n], &mut work);
                f.powers(&work, &mut p);
                if p.iter().map(|v| v[0] + v[1]).sum::<f32>() < 1e-7 {
                    continue;
                }
                used += 1.;
                for (l, v) in log.iter_mut().zip(&p[band.0..]) {
                    // Mono fold-down shows combing between channels as well.
                    let mid = (v[0] + v[1] + 2. * v[2]) as f64 / 4.;
                    *l += (mid + 1e-13).ln();
                }
            }
            if used < 6. {
                return Ok(None);
            }
            let v: Vec<f32> = log.iter().map(|x| (*x / used) as f32).collect();
            let trend = smooth(&v, m / 24);
            Ok(Some(v.iter().zip(&trend).map(|(x, t)| x - t).collect()))
        })
        .collect::<Result<_>>()?;
    let size = (4 * m).next_power_of_two();
    // Quefrency step in milliseconds for this padding.
    let q = 1000. / (step * size as f64);
    // The window sums to m/2 and a cosine splits between two bins.
    let scale = 4. / m as f64;
    let windows: Vec<&[Option<Vec<f32>>]> = logs.chunks(SEGMENTS).filter(|c| c.iter().flatten().count() * 2 > SEGMENTS.min(count)).collect();
    let found: Vec<Vec<(f64, f64)>> = windows
        .par_iter()
        .map(|part| {
            let heard: Vec<&Vec<f32>> = part.iter().flatten().collect();
            let mut z = vec![Complex32::default(); size];
            for v in &heard {
                for (z, x) in z.iter_mut().zip(v.iter()) {
                    z.re += x / heard.len() as f32;
                }
            }
            let mean: Vec<f32> = z[..m].iter().map(|x| x.re).collect();
            for (i, z) in z[..m].iter_mut().enumerate() {
                z.re *= hann(i, m) as f32;
            }
            FftPlanner::new().plan_fft_forward(size).process(&mut z);
            let c: Vec<f32> = z[..size / 2].iter().map(|x| (x.norm() as f64 * scale) as f32).collect();
            let (a, b) = ((0.4 / q) as usize, ((15. / q) as usize).min(c.len() - 2));
            let floor = median(&c[a..b]).max(1e-6);
            let mut peaks: Vec<(f64, f64)> = (a.max(1)..b)
                .filter(|&i| c[i] > c[i - 1] && c[i] >= c[i + 1] && c[i] as f64 > 5. * floor && c[i] > 0.1)
                .map(|i| {
                    let (dx, h) = vertex(c[i - 1], c[i], c[i + 1]);
                    ((i as f64 + dx) * q, h)
                })
                .collect();
            peaks.sort_by(|a, b| b.1.total_cmp(&a.1));
            peaks.truncate(5);
            peaks.retain(|&(ms, height)| {
                // Resonances bend part of the spectrum. An echo ripples all of
                // it evenly and in step.
                let turn = |x: f64| x.sin().abs().max(if x.cos().abs() < 0.5 { 1. } else { 0. });
                let halves = [ripple(&mean, 0, m / 2, ms), ripple(&mean, m / 2, m, ms)];
                if halves.iter().any(|h| h.0 < 0.5 * height || turn(h.1) > 0.8) || (halves[0].1.cos() > 0.) != (halves[1].1.cos() > 0.) {
                    return false;
                }
                let present = heard.iter().filter(|v| ripple(v, 0, m, ms).0 > 0.5 * height).count();
                present as f64 >= 0.8 * heard.len() as f64
            });
            peaks
        })
        .collect();
    let mut all: Vec<(f64, f64, usize)> = found.iter().enumerate().flat_map(|(w, v)| v.iter().map(move |p| (p.0, p.1, w))).collect();
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = Vec::new();
    let mut a = 0;
    while a < all.len() {
        let mut b = a;
        while b < all.len() && all[b].0 - all[a].0 < 0.06 {
            b += 1;
        }
        let mut w: Vec<usize> = all[a..b].iter().map(|v| v.2).collect();
        w.sort_unstable();
        w.dedup();
        let part = |f: fn(&(f64, f64, usize)) -> f64| median(&all[a..b].iter().map(|v| f(v) as f32).collect::<Vec<_>>());
        let ms = part(|v| v.0);
        // log|1 + a e^-jw|^2 has a first harmonic of 2a.
        let copy = (part(|v| v.1) / 2.).min(1.);
        out.push(Comb { ms, copy, share: w.len() as f64 / windows.len() as f64, first_notch: 500. / ms });
        a = b;
    }
    out.sort_by(|a, b| (b.copy * b.share).total_cmp(&(a.copy * a.share)));
    // Multiples of the strongest delay describe the same copy.
    let mut kept: Vec<Comb> = Vec::new();
    for c in out {
        if !kept.iter().any(|k| ((c.ms / k.ms) - (c.ms / k.ms).round()).abs() < 0.02 && c.ms >= k.ms * 0.98) {
            kept.push(c);
        }
    }
    kept.truncate(4);
    Ok(kept)
}

/// Mean power of what differs between left and right in a passage, on request
/// only below a frequency.
pub fn side(pcm: &Pcm, from: f64, to: f64, below: Option<f64>) -> Result<f64> {
    let rate = pcm.rate as usize;
    let (a, b) = ((from.max(0.) * rate as f64) as usize, ((to.max(0.) * rate as f64) as usize).min(pcm.frames));
    // Half a minute, spread over the passage, says enough about a long one.
    let blocks = (b.saturating_sub(a)).div_ceil(rate).max(1);
    let (mut sum, mut n) = (0., 0usize);
    for k in (0..blocks).step_by(blocks.div_ceil(30)) {
        let at = a + k * rate;
        let mut x: Vec<[f32; 2]> = pcm.read(at as isize, rate.min(b.saturating_sub(at)))?.iter().map(|s| [(s[0] - s[1]) / 2.; 2]).collect();
        if let Some(hz) = below {
            crate::filter::Slope::new(false, rate as f64, hz, 24.).run(&mut x);
        }
        sum += x.iter().map(|s| (s[0] * s[0]) as f64).sum::<f64>();
        n += x.len();
    }
    Ok(sum / n.max(1) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::{fixture::*, levels, settings, spectrum};
    fn run(p: &Pcm) -> Stereo {
        let s = settings::Audio::default();
        let l = levels::measure(p, 0., &s).unwrap();
        let q = spectrum::measure(p, 0., &s).unwrap();
        measure(p, 0., &l.fine, &q.regions).unwrap()
    }

    #[test]
    fn a_late_right_channel_is_timed() {
        let x = noise(8., 0.3, 11);
        let mut late = vec![0.; 576];
        late.extend(&x[..x.len() - 576]);
        let s = run(&stereo(&x, &late));
        assert_eq!(s.delays.len(), 1, "{:?}", s.delays);
        assert!((s.delays[0].ms - 12.).abs() < 0.03 && s.delays[0].start < 0.6);
        assert!(run(&both(&x)).delays.is_empty());
        // Music with a steep spectrum, and hum that is equal in both channels.
        let y: Vec<f32> = voice(|t| 180. + 20. * (t * 2.).sin(), 8., [(500., 80.), (1500., 100.), (2500., 150.)], 0.3);
        let hum = sine(50., 8., 0.03);
        let shifted: Vec<f32> = (0..y.len()).map(|i| y[i.saturating_sub(43)]).collect();
        let sum = |v: &[f32]| v.iter().zip(&hum).map(|(a, b)| a + b + 0.02).collect::<Vec<f32>>();
        let s = run(&stereo(&sum(&y), &sum(&shifted)));
        assert!(s.delays.len() == 1 && (s.delays[0].ms - 0.896).abs() < 0.03, "{:?}", s.delays);
        assert!(run(&both(&sum(&y))).delays.is_empty());
        // Independent channels have no common arrival.
        assert!(run(&stereo(&x, &noise(8., 0.3, 99))).delays.is_empty());
    }

    #[test]
    fn a_comb_is_found_and_a_tune_is_not() {
        let mut x = noise(24., 0.2, 21);
        assert!(run(&both(&x)).combs.is_empty());
        let copy: Vec<f32> = x.iter().map(|v| v * 0.6).collect();
        add(&mut x, &copy, 120);
        let s = run(&both(&x));
        assert_eq!(s.combs.len(), 1, "{:?}", s.combs);
        let c = &s.combs[0];
        assert!((c.ms - 2.5).abs() < 0.02 && (c.copy - 0.6).abs() < 0.12, "{c:?}");
        assert!((c.first_notch - 200.).abs() < 3.);
        // Voiced sound has a pitch period in the same range but it moves.
        let tune = [220., 247., 262., 294., 330., 294., 262., 247.];
        let y = voice(|t| tune[(t / 0.75) as usize % 8] * (1. + 0.01 * (t * 35.).sin()), 24., [(600., 90.), (1200., 110.), (2600., 170.)], 0.5);
        assert!(run(&both(&y)).combs.is_empty(), "{:?}", run(&both(&y)).combs);
    }

    #[test]
    fn width_and_balance_have_fixed_points() {
        let x = noise(4., 0.2, 1);
        let y = noise(4., 0.2, 2);
        let s = run(&stereo(&x, &y));
        assert!((median(s.image.get("sideShare")) - 0.5).abs() < 0.02);
        assert!((median(s.image.get("monoDelta")) + 3.).abs() < 0.1);
        let half: Vec<f32> = x.iter().map(|v| v * 0.5).collect();
        let s = run(&stereo(&x, &half));
        assert!((median(s.image.get("balance")) + 6.02).abs() < 0.05);
    }
}
