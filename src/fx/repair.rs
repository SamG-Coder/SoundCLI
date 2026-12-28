//! Repair: clicks, hum, noise, clipped peaks and popping consonants.
use super::{Effect, Job, no_tail, spectra::Spectra};
use crate::{
    dsp::{self, Frame},
    filter::{Follow, Shape, Slope, Svf},
    param::{Values, auto, data, num},
    problem,
};
use anyhow::{Result, ensure};
use rayon::prelude::*;
use rustfft::{FftPlanner, num_complex::Complex32};
use serde_json::{Value, json};

pub const LIST: &[Effect] = &[
    Effect {
        name: "declick",
        group: "repair",
        about: "Find clicks and crackle and redraw the wave through them",
        params: &[
            num("sensitivity", "", 0.1, 4., 1., "Higher finds fainter clicks and may touch sharp drums"),
            num("longest", "ms", 0.1, 12., 2.5, "Leave anything longer, because it is probably music"),
        ],
        tail: no_tail,
        run: declick,
    },
    Effect {
        name: "declip",
        group: "repair",
        about: "Redraw peaks that were cut off by a too high recording level. The result needs headroom, so turn it down afterwards or limit it",
        params: &[auto("level", "dB", -40., 0., "Level where the peaks are cut. Usually found from the sound")],
        tail: no_tail,
        run: declip,
    },
    Effect {
        name: "dehum",
        group: "repair",
        about: "Remove mains hum and its overtones. Follows each steady tone through the pauses and subtracts it, so notes on the same frequency stay",
        params: &[
            auto("freq", "Hz", 20., 500., "Base frequency. Usually found near 50 or 60 Hz"),
            num("overtones", "", 1., 60., 30., "How many to look for. Only those that sound are removed"),
            num("depth", "dB", 3., 80., 60., "How far to lower them"),
            num("follow", "s", 0.2, 60., 5., "Time over which the hum stays the same. Shorter follows hum that changes, longer keeps more of the sound"),
        ],
        tail: no_tail,
        run: dehum,
    },
    Effect {
        name: "denoise",
        group: "repair",
        about: "Lower steady noise such as hiss, fans and air conditioning, under and between the sound",
        params: &[
            num("amount", "dB", 1., 40., 12., "How far to lower the noise. Small amounts sound most natural"),
            data("noise", "A stretch that holds only noise, as [from, to]. Usually found from the quietest moments"),
            num("sensitivity", "", 0.3, 4., 1., "Higher treats more of the sound as noise"),
        ],
        tail: no_tail,
        run: denoise,
    },
    Effect {
        name: "deplosive",
        group: "repair",
        about: "Soften the bursts of air from P and B sounds close to a microphone",
        params: &[num("freq", "Hz", 40., 400., 130., "Bursts lie below this"), num("amount", "dB", 3., 40., 18., "Most reduction")],
        tail: no_tail,
        run: deplosive,
    },
];

/// Linear prediction from the autocorrelation (Levinson and Durbin). Entry
/// zero is one, so the filter returns what cannot be predicted.
fn predictor(x: &[f32], order: usize) -> Vec<f64> {
    let n = x.len();
    let w: Vec<f64> = x.iter().enumerate().map(|(i, v)| *v as f64 * (std::f64::consts::PI * (i as f64 + 0.5) / n as f64).sin()).collect();
    let mut r: Vec<f64> = (0..=order).map(|k| w[k.min(n)..].iter().zip(&w).map(|(a, b)| a * b).sum()).collect();
    r[0] = r[0] * (1. + 1e-9) + 1e-12;
    let mut a = vec![0f64; order + 1];
    a[0] = 1.;
    let mut e = r[0];
    for i in 1..=order {
        let k = -(0..i).map(|j| a[j] * r[i - j]).sum::<f64>() / e;
        let old = a.clone();
        for j in 1..=i {
            a[j] += k * old[i - j];
        }
        e *= 1. - k * k;
        if e <= 0. {
            break;
        }
    }
    a
}
/// Replace the marked samples so that the prediction error becomes smallest.
fn redraw(x: &mut [f32], bad: &[usize], a: &[f64]) -> bool {
    let p = a.len() - 1;
    let k = bad.len();
    let b: Vec<f64> = (0..=p).map(|l| (0..=p - l).map(|m| a[m] * a[m + l]).sum()).collect();
    let mut m = vec![0f64; k * k];
    let mut y = vec![0f64; k];
    let marked = |i: usize| bad.binary_search(&i).is_ok();
    for (r, u) in bad.iter().enumerate() {
        for (c, v) in bad.iter().enumerate() {
            m[r * k + c] = b.get(u.abs_diff(*v)).copied().unwrap_or(0.);
        }
        for i in u.saturating_sub(p)..(u + p + 1).min(x.len()) {
            if !marked(i) {
                y[r] -= b[u.abs_diff(i)] * x[i] as f64;
            }
        }
        m[r * k + r] += 1e-9 * b[0];
    }
    // Cholesky.
    for i in 0..k {
        for j in 0..=i {
            let s = m[i * k + j] - (0..j).map(|q| m[i * k + q] * m[j * k + q]).sum::<f64>();
            if i == j {
                if s <= 0. {
                    return false;
                }
                m[i * k + i] = s.sqrt();
            } else {
                m[i * k + j] = s / m[j * k + j];
            }
        }
    }
    for i in 0..k {
        y[i] = (y[i] - (0..i).map(|q| m[i * k + q] * y[q]).sum::<f64>()) / m[i * k + i];
    }
    for i in (0..k).rev() {
        y[i] = (y[i] - (i + 1..k).map(|q| m[q * k + i] * y[q]).sum::<f64>()) / m[i * k + i];
    }
    bad.iter().zip(y).for_each(|(i, v)| x[*i] = v as f32);
    true
}
/// Redraw runs of samples in one channel. Long runs are left.
fn mend(x: &mut [f32], runs: &[(usize, usize)], order: usize, again: bool) -> Vec<(usize, usize)> {
    let mut done = Vec::new();
    let around = order * 14;
    for &(a, b) in runs {
        let (from, to) = (a.saturating_sub(around), (b + around).min(x.len()));
        if to - from < order * 6 || b - a > 700 {
            continue;
        }
        let part = &mut x[from..to];
        // Bad samples must not shape the prediction, so they start as lines.
        let marks: Vec<usize> = runs.iter().filter(|r| r.0 < to && r.1 > from).flat_map(|r| r.0.max(from)..r.1.min(to)).map(|i| i - from).collect();
        let (l, r) = (part.get((a - from).wrapping_sub(1)).copied().unwrap_or(0.), part.get(b - from).copied().unwrap_or(0.));
        let mut first = part.to_vec();
        for (i, k) in (a - from..b - from).enumerate().filter(|_| !again) {
            first[k] = l + (r - l) * (i + 1) as f32 / (b - a + 1) as f32;
        }
        let filter = predictor(&first, order);
        if marks.len() <= 900 && redraw(part, &marks, &filter) {
            done.push((a, b));
        }
    }
    done
}
fn channels(x: &[Frame]) -> [Vec<f32>; 2] {
    [0, 1].map(|c| x.iter().map(|s| s[c]).collect())
}
fn declick(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    const ORDER: usize = 28;
    let limit = 4.2 / v.num("sensitivity") as f32;
    let longest = j.ms(v.num("longest")).max(3);
    let mut sides = channels(x);
    let found: Vec<Vec<(usize, usize)>> = sides
        .par_iter_mut()
        .map(|s| {
            let block = 4096;
            let mut flags = vec![false; s.len()];
            let parts: Vec<(usize, Vec<usize>)> = (0..s.len().div_ceil(block / 2))
                .into_par_iter()
                .map(|i| {
                    let from = (i * block / 2).saturating_sub(ORDER);
                    let part = &s[from..(i * block / 2 + block).min(s.len())];
                    if part.len() < ORDER * 8 || part.iter().all(|v| v.abs() < 1e-6) {
                        return (from, Vec::new());
                    }
                    let a = predictor(part, ORDER);
                    let mut e: Vec<f32> =
                        (0..part.len()).map(|k| if k < ORDER { 0. } else { (0..=ORDER).map(|m| a[m] * part[k - m] as f64).sum::<f64>().abs() as f32 }).collect();
                    // Regular pulses of a voice raise the bar, single clicks do not.
                    let bar = dsp::percentile(&e, 0.985) as f32 * limit;
                    e.truncate(part.len());
                    (from, (0..e.len()).filter(|k| e[*k] > bar.max(2e-5)).collect())
                })
                .collect();
            for (from, list) in parts {
                list.into_iter().for_each(|k| flags[from + k] = true);
            }
            let runs: Vec<(usize, usize)> =
                dsp::join(dsp::runs(flags), 12, 1).into_iter().map(|(a, b)| (a.saturating_sub(2), (b + 1).min(s.len()))).filter(|(a, b)| b - a <= longest).collect();
            mend(s, &runs, ORDER, false);
            mend(s, &runs, ORDER, true)
        })
        .collect();
    let mut times: Vec<f64> = found.iter().flatten().map(|r| r.0 as f64 / j.hz()).collect();
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 0.005);
    x.iter_mut().enumerate().for_each(|(i, o)| *o = [sides[0][i], sides[1][i]]);
    Ok(json!({"clicks": times.len(), "firstAtSeconds": times.iter().take(12).map(|t| dsp::r(*t, 3)).collect::<Vec<_>>()}))
}
fn declip(_: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let mut sides = channels(x);
    let done: Vec<usize> = sides
        .par_iter_mut()
        .map(|s| {
            let top = s.iter().fold(0f32, |m, v| m.max(v.abs()));
            let level = v.maybe("level").map_or(top * 0.997, |l| dsp::gain(l) as f32);
            // Several samples in a row at one height do not happen by chance.
            let runs: Vec<(usize, usize)> = dsp::runs(s.iter().map(|v| v.abs() >= level && level > 1e-4)).into_iter().filter(|r| r.1 - r.0 >= 3).collect();
            if runs.len() < 2 {
                return 0;
            }
            let old = s.clone();
            // Every pass knows the wave better than the one before.
            let mut done = Vec::new();
            for pass in 0..4 {
                done = mend(s, &runs, 32, pass > 0);
            }
            for &(a, b) in &done {
                for i in a..b {
                    // A redrawn peak can only be higher than the cut.
                    if s[i] * old[i].signum() < old[i].abs() {
                        s[i] = old[i];
                    }
                    s[i] = s[i].clamp(-3. * level, 3. * level);
                }
            }
            done.len()
        })
        .collect();
    x.iter_mut().enumerate().for_each(|(i, o)| *o = [sides[0][i], sides[1][i]]);
    let peak = crate::audio::peak(x);
    Ok(json!({"peaksRedrawn": done.iter().sum::<usize>(), "peakDb": dsp::r(2. * dsp::db(peak), 1)}))
}

/// Exact frequency of the strongest steady tone near `hz`.
fn steady_tone(x: &[f32], rate: f64, hz: f64, reach: f64) -> Option<(f64, f64)> {
    let n = (x.len() / 2).next_power_of_two().min(1 << 19);
    if n < 1 << 14 {
        return None;
    }
    let mut b: Vec<Complex32> =
        (0..n).map(|i| Complex32::new(x.get(i).copied().unwrap_or(0.) * (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos()) as f32, 0.)).collect();
    FftPlanner::new().plan_fft_forward(n).process(&mut b);
    let bin = rate / n as f64;
    let (a, z) = (((hz - reach) / bin) as usize, ((hz + reach) / bin) as usize + 1);
    let size = |k: usize| b[k].norm();
    let k = (a.max(1)..z).max_by(|p, q| size(*p).total_cmp(&size(*q)))?;
    let around: Vec<f32> = (((hz * 0.8) / bin) as usize..((hz * 1.25) / bin) as usize).map(size).collect();
    let (d, _) = dsp::vertex(size(k - 1).max(1e-12).ln(), size(k).max(1e-12).ln(), size(k + 1).max(1e-12).ln());
    Some(((k as f64 + d) * bin, 20. * (size(k) as f64 / dsp::median(&around).max(1e-12)).log10()))
}
/// A steady tone as one slowly turning number per block.
struct Line {
    path: Vec<Complex32>,
    /// Power of the tone.
    level: f64,
    /// How far it stands above what chance would give.
    clear: f64,
}
/// Follow a tone. `turn` is its expected phase in every block, `power` that of
/// everything in it, and `change` how much of its own power the tone may gain
/// or lose per block. This is a Kalman smoother: where other sounds cover the
/// tone, its path runs on from the last calm moment to the next.
fn follow_tone(x: &[f32], rate: f64, hz: f64, block: usize, change: f64, power: &[f32], turn: &[f64]) -> Line {
    let w = std::f64::consts::TAU * hz / rate;
    // Two turns of the base under a round window: its other multiples cancel.
    let window: Vec<f64> = (0..2 * block).map(|i| (std::f64::consts::PI * (i as f64 + 0.5) / (2 * block) as f64).sin().powi(2) * 2. / block as f64).collect();
    let raw: Vec<Complex32> = (0..turn.len())
        .map(|b| {
            let from = (b * block) as isize - (block / 2) as isize;
            let (mut re, mut im) = (0f64, 0f64);
            let (mut s, mut c) = (w * from as f64 + turn[b]).sin_cos();
            let (ds, dc) = w.sin_cos();
            for (i, g) in window.iter().enumerate() {
                let v = *x.get((from + i as isize) as usize).unwrap_or(&0.) as f64 * g;
                re += v * c;
                im -= v * s;
                (s, c) = (s * dc + c * ds, c * dc - s * ds);
            }
            Complex32::new(re as f32, im as f32)
        })
        .collect();
    let n = raw.len();
    let heard: Vec<usize> = (0..n).filter(|b| power[*b] > 0.).collect();
    if heard.is_empty() {
        return Line { path: vec![Complex32::default(); n], level: 0., clear: 0. };
    }
    let mut noise: Vec<f64> = power.iter().map(|p| 0.05 * *p as f64 + 1e-13).collect();
    let mut level = dsp::percentile(&heard.iter().map(|b| raw[*b].norm_sqr()).collect::<Vec<_>>(), 0.1);
    let mut path = vec![Complex32::default(); n];
    let mut doubt = vec![0f64; n];
    for _ in 0..3 {
        // Forwards, then backwards with what came later.
        let (mut at, mut p) = (Complex32::default(), 1e3f64);
        let mut ahead = vec![0f64; n];
        for b in 0..n {
            p += change * level;
            ahead[b] = p;
            if power[b] > 0. {
                let k = p / (p + noise[b]);
                at += (raw[b] - at) * k as f32;
                p *= 1. - k;
            }
            path[b] = at;
            doubt[b] = p;
        }
        for b in (0..n - 1).rev() {
            let g = doubt[b] / ahead[b + 1];
            path[b] = path[b] + (path[b + 1] - path[b]) * g as f32;
            doubt[b] += g * g * (doubt[b + 1] - ahead[b + 1]);
        }
        // What a block holds besides the tone tells how far to trust it.
        noise = dsp::smooth(&raw.iter().zip(&path).map(|(r, p)| (r - p).norm_sqr()).collect::<Vec<_>>(), 2).iter().map(|v| *v as f64 + 1e-13).collect();
        level = dsp::median(&heard.iter().map(|b| path[*b].norm_sqr()).collect::<Vec<_>>());
    }
    let clear = dsp::median(&heard.iter().map(|b| (path[*b].norm_sqr() as f64 / doubt[*b].max(1e-30)) as f32).collect::<Vec<_>>());
    Line { path, level, clear }
}
fn dehum(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let mono: Vec<f32> = x.iter().map(|s| 0.5 * (s[0] + s[1])).collect();
    // Pauses tell most about the hum, so they are made as loud as the rest and
    // more. The steps lie off the mains, or they would sound like it.
    let part = j.ms(37.);
    let near = dsp::smooth(&mono.chunks(part).map(|c| c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).collect::<Vec<_>>(), 2);
    let gain: Vec<f32> = near.iter().map(|p| if *p > 1e-10 { 1. / p } else { 0. }).collect();
    let even: Vec<f32> = mono
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let at = (i as f32 / part as f32 - 0.5).max(0.);
            let (a, b) = (gain[at as usize], gain[(at as usize + 1).min(gain.len() - 1)]);
            v * (a + (b - a) * at.fract())
        })
        .collect();
    // Overtones often stand out more than the base itself.
    let look =
        |hz: f64| [1., 2., 3., 5., 6.].iter().filter_map(|k| steady_tone(&even, j.hz(), hz * k, 0.6 * k).map(|(f, s)| (f / k, s))).max_by(|a, b| a.1.total_cmp(&b.1));
    let base = match v.maybe("freq") {
        Some(f) => look(f).filter(|l| l.1 > 12.).map_or(f, |l| l.0),
        None => match [look(50.), look(60.)].into_iter().flatten().max_by(|a, b| a.1.total_cmp(&b.1)) {
            Some((f, s)) if s > 22. => f,
            _ => return Ok(json!({"note": "No hum near 50 or 60 Hz stands out. Nothing was changed. Give freq to force it"})),
        },
    };
    // Over one turn of the base all overtones are independent of each other.
    let block = (j.hz() / base).round() as usize;
    let blocks = x.len().div_ceil(block);
    let power: Vec<f32> = mono.chunks(block).map(|c| c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).map(|p| if p > 1e-10 { p } else { 0. }).collect();
    // A third of its size over the time in which it should stay the same.
    let change = 0.1 / (v.num("follow") * base);
    let count = (v.num("overtones") as usize).min((j.hz() * 0.45 / base) as usize).max(1);
    // The strongest tone shows how the mains wander. All others turn with it.
    let still = vec![0f64; blocks];
    let first: Vec<Line> = (1..=count.min(8)).into_par_iter().map(|k| follow_tone(&mono, j.hz(), base * k as f64, block, 4. * change, &power, &still)).collect();
    let lead = (0..first.len()).max_by(|a, b| first[*a].clear.total_cmp(&first[*b].clear)).unwrap();
    let mut turn = vec![0f64; blocks];
    let mut last = first[lead].path[0].arg() as f64;
    for b in 1..blocks {
        let p = first[lead].path[b];
        if p.norm_sqr() < 1e-14 {
            turn[b] = turn[b - 1];
            continue;
        }
        let now = p.arg() as f64;
        turn[b] = turn[b - 1] + (now - last + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI;
        last = now;
    }
    let keep = dsp::gain(-v.num("depth"));
    let sides = channels(x);
    let same = x.iter().all(|s| s[0] == s[1]);
    let work: Vec<(usize, usize)> = (1..=count).flat_map(|k| (0..if same { 1 } else { 2 }).map(move |c| (k, c))).collect();
    let found: Vec<(usize, usize, Vec<f64>, Line)> = work
        .into_par_iter()
        .map(|(k, c)| {
            let turn: Vec<f64> = turn.iter().map(|t| t * k as f64 / (lead + 1) as f64).collect();
            let l = follow_tone(&sides[c], j.hz(), base * k as f64, block, change, &power, &turn);
            (k, c, turn, l)
        })
        .filter(|(.., l)| l.level > 1e-11 && l.clear > 12.)
        .collect();
    let mut tones: Vec<usize> = found.iter().map(|f| f.0).collect();
    tones.dedup();
    if tones.is_empty() {
        return Ok(json!({"note": format!("No steady tone at {base:.2} Hz or its overtones. Nothing was changed")}));
    }
    let level = found.iter().map(|f| 0.5 * f.3.level).sum::<f64>() / if same { 1. } else { 2. };
    x.par_chunks_mut(block).enumerate().filter(|(_, part)| part.iter().any(|s| *s != [0.; 2])).for_each(|(b, part)| {
        let half = block / 2;
        for (k, c, turn, l) in &found {
            let w = std::f64::consts::TAU * base * *k as f64 / j.hz();
            // From the middle of one block to the middle of the next.
            for (p, q, from, to, start) in [(b.saturating_sub(1), b, 0, half, 0.5), (b, (b + 1).min(blocks - 1), half, block, 0.)] {
                let step = 1. / block as f64;
                let angle = w * (b * block + from) as f64 + turn[p] + (turn[q] - turn[p]) * start;
                let (mut re, mut im) = (angle.cos(), angle.sin());
                let (ds, dc) = (w + (turn[q] - turn[p]) * step).sin_cos();
                let (z, d) = (l.path[p], l.path[q] - l.path[p]);
                for (n, s) in part.iter_mut().enumerate().take(to).skip(from) {
                    let f = start + (n - from) as f64 * step;
                    let hum = (((z.re as f64 + d.re as f64 * f) * re - (z.im as f64 + d.im as f64 * f) * im) * (1. - keep)) as f32;
                    if same {
                        *s = [s[0] - hum; 2];
                    } else {
                        s[*c] -= hum;
                    }
                    (re, im) = (re * dc - im * ds, re * ds + im * dc);
                }
            }
        }
    });
    Ok(json!({"humHz": dsp::r(base, 2), "tones": tones.len(), "removedDb": dsp::r(dsp::db(level), 1)}))
}

fn denoise(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let s = Spectra::new(j.hz(), 43.);
    if x.len() < s.n {
        return Ok(json!({"note": "Too short"}));
    }
    let (n, half, count) = (s.n, s.half, s.count(x.len()));
    let own = s.power(x, count);
    // The noise is what remains in the calmest moments of each frequency.
    let floor: Vec<f32> = match v.data("noise") {
        Value::Null => {
            let level: Vec<f32> = own.iter().map(|p| p.iter().sum::<f32>()).collect();
            let sound: Vec<usize> = (0..count).filter(|i| level[*i] > 1e-9).collect();
            if sound.len() <= 8 {
                return Ok(json!({"note": "Too short or silent to find the noise in it"}));
            }
            (0..half)
                .into_par_iter()
                .map(|k| {
                    let v: Vec<f32> = sound.iter().map(|i| own[*i][k]).collect();
                    // Averaged over 17 steps, the lowest tenth of a noise
                    // reads a little over 2 dB under its mean.
                    dsp::percentile(&dsp::smooth(&v, 8), 0.1) as f32 * 1.7
                })
                .collect()
        }
        r => {
            let (a, b) = (j.clock.place(&r[0])?, j.clock.place(&r[1])?);
            let rows = ((a * j.hz()) as usize + n) / s.hop..((b * j.hz()) as usize) / s.hop;
            ensure!(
                rows.len() >= 4 && rows.end < count,
                problem("bad-value", format!("denoise noise cannot be {r}"), "Use [from, to] with at least 0.2 s inside the sound")
            );
            (0..half).map(|k| rows.clone().map(|i| own[i][k]).sum::<f32>() / rows.len() as f32).collect()
        }
    };
    let floor = dsp::smooth(&floor, 2);
    let (least, sense) = (dsp::gain(-v.num("amount")) as f32, v.num("sensitivity") as f32);
    // Each gain leans on the frame before, which avoids musical twitter.
    let mut gains: Vec<Vec<f32>> = Vec::with_capacity(count);
    let mut clean = vec![0f32; half];
    for p in &own {
        let g: Vec<f32> = (0..half)
            .map(|k| {
                let noise = (floor[k] * sense).max(1e-20);
                let now = (p[k] / noise - 1.).max(0.);
                let prior = 0.94 * clean[k] / noise + 0.06 * now;
                // Between the best guess of the wave and of its loudness: a
                // full Wiener gain would eat into everything soft.
                (prior / (1. + prior)).powf(0.7).max(least)
            })
            .collect();
        for k in 0..half {
            clean[k] = g[k] * g[k] * p[k];
        }
        gains.push(dsp::smooth(&g, 1));
    }
    // A sound that rises quickly opens the gate one frame early.
    s.shape(x, |i| gains[i].iter().zip(&gains[(i + 1).min(count - 1)]).map(|(g, next)| g.max(0.7 * next)).collect());
    let noise: f64 = floor.iter().map(|f| *f as f64).sum::<f64>() * 2. / (n as f64).powi(2);
    Ok(json!({"noiseDb": dsp::r(dsp::db(noise), 1)}))
}
fn deplosive(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    const STEP: usize = 32;
    let hz = v.num("freq");
    let mut low = Slope::new(false, j.hz(), hz, 24.);
    let mut rest = Slope::new(true, j.hz(), hz * 1.6, 12.);
    let (mut a, mut b) = (Follow::new(j.hz(), 3., 30., 0.), Follow::new(j.hz(), 3., 60., 0.));
    let level: Vec<(f32, f32)> = x
        .chunks(STEP)
        .map(|part| {
            for s in part {
                let m = 0.5 * (s[0] + s[1]) as f64;
                a.step(low.step(0, m).powi(2));
                b.step(rest.step(0, m).powi(2));
            }
            (dsp::db(a.v) as f32, dsp::db(b.v) as f32)
        })
        .collect();
    let voice: Vec<f32> = level.iter().map(|l| l.1).filter(|l| *l > -60.).collect();
    if voice.is_empty() {
        return Ok(Value::Null);
    }
    let usual = dsp::percentile(&voice, 0.7);
    let mut hand = Follow::new(j.hz() / STEP as f64, 2., 60., 0.);
    let mut f = Svf::new(Shape::LowShelf, j.hz(), hz * 1.3, 0.8, 0.);
    let mut used = Vec::new();
    let ahead = j.ms(12.) / STEP;
    for (i, part) in x.chunks_mut(STEP).enumerate() {
        let (l, r) = level[(i + ahead).min(level.len() - 1)];
        // A burst has far more bass than voice, and more than the voice ever has.
        let over = (l as f64 - usual + 1.).min(l as f64 - r as f64 + 4.).max(0.);
        let g = -hand.step((1.5 * over).min(v.num("amount")));
        f.set(Shape::LowShelf, j.hz(), hz * 1.3, 0.8, g);
        f.run(part);
        used.push(g < -3.);
    }
    Ok(json!({"softened": dsp::join(dsp::runs(used), j.ms(80.) / STEP, 1).len()}))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{RATE, level, noise, play};
    use super::*;
    use crate::audio::{power, tests::sine};
    fn chord(seconds: f64) -> Vec<Frame> {
        let (a, b, c) = (sine(220., RATE, seconds, 0.12), sine(574., RATE, seconds, 0.08), sine(1318.5, RATE, seconds, 0.05));
        a.iter().zip(&b).zip(&c).map(|((a, b), c)| [a[0] + b[0] + c[0]; 2]).collect()
    }
    fn apart(a: &[Frame], b: &[Frame]) -> f64 {
        dsp::db(power(&a.iter().zip(b).map(|(a, b)| [a[0] - b[0], a[1] - b[1]]).collect::<Vec<_>>()))
    }
    #[test]
    fn clicks_are_redrawn_and_music_is_left() {
        let x = chord(2.);
        let mut y = x.clone();
        for k in 1..10 {
            for d in 0..5 {
                y[k * 9000 + d][0] += [0.5, -0.4, 0.3, -0.2, 0.1][d];
            }
        }
        let (z, n) = play("declick", &y);
        assert_eq!(n[0]["clicks"], 9, "{n:?}");
        assert!(apart(&x, &z) < apart(&x, &y) - 32., "{} {}", apart(&x, &y), apart(&x, &z));
        let (z, n) = play("declick", &x);
        assert!(n[0]["clicks"] == 0 && z == x);
    }
    #[test]
    fn cut_peaks_return() {
        let x = chord(1.);
        let y: Vec<Frame> = x.iter().map(|s| s.map(|v| v.clamp(-0.17, 0.17))).collect();
        let (z, n) = play("declip", &y);
        assert!(n[0]["peaksRedrawn"].as_u64().unwrap() > 100, "{n:?}");
        assert!(apart(&x, &z) < apart(&x, &y) - 15., "{} {}", apart(&x, &y), apart(&x, &z));
    }
    #[test]
    fn hum_goes_and_the_rest_stays() {
        let mut x = chord(8.);
        // A pause, and a deep note right beside the mains.
        x[3 * 48000..4 * 48000].fill([0.; 2]);
        x[5 * 48000..].iter_mut().zip(sine(49., RATE, 3., 0.2)).for_each(|(a, b)| *a = [a[0] + b[0]; 2]);
        let mut p = 0f64;
        let y: Vec<Frame> = x
            .iter()
            .enumerate()
            .map(|(i, a)| {
                // The mains wander a little.
                p += (50.02 + 0.03 * (i as f64 / 48000. / 3.).sin()) / RATE as f64;
                [a[0] + (1..12).map(|k| (std::f64::consts::TAU * k as f64 * p + k as f64).sin() * 0.02 / k as f64).sum::<f64>() as f32; 2]
            })
            .collect();
        let (z, n) = play("dehum", &y);
        assert!((n[0]["humHz"].as_f64().unwrap() - 50.03).abs() < 0.03, "{n:?}");
        let left = |a: usize, b: usize| apart(&x[a * 48000..b * 48000], &z[a * 48000..b * 48000]) - apart(&x, &y);
        // Hardest is the end, where the note covers the hum without a pause.
        assert!(left(0, 5) < -30. && left(5, 8) < -9., "{} {} {n:?}", left(0, 5), left(5, 8));
        // A clean sound is left alone, even when told where to look.
        let (z, _) = play("dehum freq=50", &x);
        assert!(apart(&x, &z) < level(&x) - 45., "{}", apart(&x, &z));
        assert!(play("dehum", &chord(2.)).1[0]["note"].is_string());
    }
    #[test]
    fn noise_sinks_and_the_tone_stays() {
        let hiss = noise(4., 0.004);
        let tone = chord(4.);
        let y: Vec<Frame> = (0..hiss.len()).map(|i| if (48000..144000).contains(&i) { [hiss[i][0] + tone[i][0], hiss[i][1] + tone[i][1]] } else { hiss[i] }).collect();
        let (z, n) = play("denoise amount=20", &y);
        let gone = level(&z[4000..44000]) - level(&y[4000..44000]);
        assert!(gone < -16., "{gone} {n:?}");
        assert!((n[0]["noiseDb"].as_f64().unwrap() - level(&hiss)).abs() < 2.5, "{n:?} {}", level(&hiss));
        let d = level(&z[60000..130000]) - level(&tone[60000..130000]);
        assert!(d.abs() < 0.3, "{d}");
        let (z, _) = play("denoise amount=20 noise=[0.1,0.9]", &y);
        assert!(level(&z[4000..44000]) - level(&y[4000..44000]) < -16.);
    }
    #[test]
    fn popping_consonants_are_softened() {
        let mut x: Vec<Frame> = sine(300., RATE, 3., 0.1);
        for i in 0..4000 {
            x[60000 + i][0] += (i as f32 * 0.008).sin() * 0.5 * (-(i as f32) / 1500.).exp();
            x[60000 + i][1] = x[60000 + i][0];
        }
        let (y, n) = play("deplosive", &x);
        assert_eq!(n[0]["softened"], 1, "{n:?}");
        assert!(level(&y[59000..63000]) < level(&x[59000..63000]) - 5.);
        assert!((level(&y[..50000]) - level(&x[..50000])).abs() < 0.2);
    }
}
