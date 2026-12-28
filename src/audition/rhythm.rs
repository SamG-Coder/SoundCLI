//! Attacks, tempo, beats and song form. Tempo is tracked as a path through
//! time, so a performance that breathes is followed instead of being forced
//! onto one figure.
use super::{
    dsp::{self, Bands, Biquad, Stft, db, erb_bands, median, percentile, r, smooth, vertex},
    media::Pcm,
    spectrum::length,
    store::Table,
};
use anyhow::Result;
use rayon::prelude::*;
use serde_json::{Value, json};

/// Rows per second of the onset curve.
pub const FAST: f64 = 200.;

#[derive(Clone, Debug)]
pub struct Onset {
    /// Where the rise begins, seconds.
    pub time: f64,
    /// Height against the strongest attacks in the recording, about 0 to 1.
    pub strength: f64,
    /// Rise from 10 to 90 percent of the local peak, ms.
    pub attack_ms: f64,
    /// Share of the rise in low, middle and high bands.
    pub bands: [f64; 3],
    pub peak: f64,
}
#[derive(Clone, Debug)]
pub struct Section {
    pub start: f64,
    pub end: f64,
    /// Sections with the same letter have similar loudness and colour.
    pub label: String,
    pub contrast: f64,
}
pub struct Rhythm {
    pub curve: Table,
    pub onsets: Vec<Onset>,
    /// One row per beat.
    pub beats: Table,
    pub confidence: f64,
    pub sections: Vec<Section>,
    pub summary: Value,
}

pub fn measure(pcm: &Pcm, start: f64, thirds: &Table) -> Result<Rhythm> {
    let curve = curve(pcm, start)?;
    let onsets = onsets(pcm, &curve)?;
    let (beats, confidence) = track(&curve);
    let table = beat_table(&curve, &beats, start);
    let sections = sections(thirds, table.times.as_deref().unwrap_or(&[]), pcm.seconds() + start);
    let bpm = table.get("bpm");
    let gaps: Vec<f64> = onsets.windows(2).map(|w| w[1].time - w[0].time).collect();
    let doubles = gaps.iter().zip(onsets.windows(2)).filter(|(g, w)| (0.012..0.06).contains(*g) && w[0].strength.min(w[1].strength) > 0.25).count();
    let grid = groove(&onsets, table.times.as_deref().unwrap_or(&[]));
    let summary = json!({
        "onsets": onsets.len(),
        "onsetsPerSecond": r(onsets.len() as f64 / pcm.seconds().max(0.01), 2),
        "medianAttackMs": r(median(&onsets.iter().map(|o| o.attack_ms as f32).collect::<Vec<_>>()), 1),
        "beats": table.rows(),
        "beatConfidence": r(confidence, 2),
        "bpm": {"median": r(median(bpm), 2), "p5": r(percentile(bpm, 0.05), 2), "p95": r(percentile(bpm, 0.95), 2)},
        "beatJitterMs": r(dsp::spread(table.get("deviation")), 1),
        "medianOffGridMs": r(grid, 1),
        "closeDoubleAttacks": doubles,
        "sections": sections.iter().map(|s| json!({"start": r(s.start, 2), "end": r(s.end, 2), "label": s.label, "contrast": r(s.contrast, 2)})).collect::<Vec<_>>(),
    });
    Ok(Rhythm { curve, onsets, beats: table, confidence, sections, summary })
}

/// Spectral rise in 40 ear-spaced bands every 5 ms. Each band is compared with
/// the loudest of its neighbours 10 ms earlier, so vibrato and slides do not
/// register as attacks.
pub fn curve(pcm: &Pcm, start: f64) -> Result<Table> {
    let rate = pcm.rate as f64;
    let f = Stft::new(length(pcm.rate, 0.02));
    let edges = erb_bands(40, 60., (16000f64).min(rate * 0.45));
    let third = |i: usize| match (edges[i].0 * edges[i].1).sqrt() {
        hz if hz < 200. => 0,
        hz if hz < 2500. => 1,
        _ => 2,
    };
    let bands = Bands::new(edges.clone(), f.n, pcm.rate);
    let count = (pcm.seconds() * FAST).ceil() as usize;
    let block = 2000;
    let parts = (0..count.div_ceil(block))
        .into_par_iter()
        .map(|b| -> Result<Vec<[f32; 4]>> {
            let mut w = f.work();
            let mut p = vec![[0f32; 3]; f.half()];
            let range = b * block..((b + 1) * block).min(count);
            let mut past: Vec<Vec<f32>> = Vec::new();
            let centre = |i: isize| ((i as f64 + 0.5) * rate / FAST).round() as isize - f.n as isize / 2;
            let from = centre(range.start as isize - 2);
            let x = pcm.read(from, (centre(range.end as isize) - from) as usize + f.n)?;
            // The low band rides on a filtered envelope, where a short window
            // would smear a bass drum over its neighbours.
            let mut out = Vec::with_capacity(range.len());
            for i in range.start as isize - 2..range.end as isize {
                let a = (centre(i) - from) as usize;
                f.run(&x[a..a + f.n], &mut w);
                f.powers(&w, &mut p);
                let level: Vec<f32> = (0..bands.len())
                    .map(|k| {
                        let e = bands.sum(k, |j| 0.5 * (p[j][0] + p[j][1]));
                        (1. + 3000. * e.sqrt()).ln() as f32
                    })
                    .collect();
                if past.len() == 2 {
                    let old = past.remove(0);
                    let mut rise = [0f32; 4];
                    for k in 0..level.len() {
                        let top = old[k.saturating_sub(1)..(k + 2).min(old.len())].iter().fold(0f32, |m, v| m.max(*v));
                        let d = (level[k] - top).max(0.);
                        rise[0] += d;
                        rise[1 + third(k)] += d;
                    }
                    out.push(rise);
                }
                past.push(level);
            }
            Ok(out)
        })
        .collect::<Result<Vec<_>>>()?;
    let rows: Vec<[f32; 4]> = parts.into_iter().flatten().collect();
    let total: Vec<f32> = rows.iter().map(|v| v[0]).collect();
    let scale = percentile(&total, 0.995).max(1e-3) as f32;
    let col = |k: usize| rows.iter().map(|v| v[k] / scale).collect::<Vec<_>>();
    Ok(Table::new("onsetCurve", start, 1. / FAST).with("rise", "", col(0)).with("low", "", col(1)).with("mid", "", col(2)).with("high", "", col(3)))
}

pub fn onsets(pcm: &Pcm, curve: &Table) -> Result<Vec<Onset>> {
    let rise = curve.get("rise");
    let reach = 30;
    let mut picks = Vec::new();
    for i in 1..rise.len().saturating_sub(1) {
        let v = rise[i];
        if v < 0.06 || rise[i.saturating_sub(5)..(i + 6).min(rise.len())].iter().any(|x| *x > v) {
            continue;
        }
        if picks.last().is_some_and(|p| i - p < 5) {
            continue;
        }
        let near = &rise[i.saturating_sub(reach)..(i + reach / 2).min(rise.len())];
        if v as f64 > median(near) * 1.6 + 0.05 {
            picks.push(i);
        }
    }
    let rate = pcm.rate as f64;
    let ms = rate / 1000.;
    picks
        .into_par_iter()
        .map(|i| -> Result<Onset> {
            let share = |n: &str| (curve.get(n)[i] / rise[i].max(1e-6)) as f64;
            // Time the rise on a 0.5 ms envelope around the detection.
            let centre = (i as f64 + 0.5) / FAST;
            let step = ms / 2.;
            let from = centre * rate - 40. * ms;
            let x = pcm.read(from as isize, (90. * ms) as usize)?;
            let env: Vec<f32> = (0..160)
                .map(|k| {
                    let a = (k as f64 * step) as usize;
                    let part = &x[a..(a + (4. * step) as usize).min(x.len())];
                    (part.iter().map(|v| v[0] * v[0] + v[1] * v[1]).sum::<f32>() / part.len() as f32).sqrt()
                })
                .collect();
            let env = smooth(&env, 1);
            // The top belongs to this attack, not to a later louder one.
            let top = (60..130).max_by(|a, b| env[*a].total_cmp(&env[*b])).unwrap();
            let steep = (55..top.max(57)).max_by(|a, b| (env[*a + 1] - env[a.saturating_sub(3)]).total_cmp(&(env[*b + 1] - env[b.saturating_sub(3)]))).unwrap_or(80);
            let low = env[steep.saturating_sub(24)..=steep].iter().fold(f32::MAX, |m, v| m.min(*v));
            let span = env[top] - low;
            let cross = |f: f32| {
                let mut k = top;
                while k > 0 && env[k] > low + f * span {
                    k -= 1;
                }
                k as f64 + ((low + f * span - env[k]) / (env[k + 1] - env[k]).max(1e-9)).clamp(0., 1.) as f64
            };
            let (a, b) = (cross(0.1), cross(0.9));
            let time = (from.trunc() + (a + 1.5) * step) / rate;
            Ok(Onset {
                // Fall back to the spectral time where the level barely moves.
                time: curve.start + if span > 0.15 * env[top] && (time - centre).abs() < 0.03 { time } else { centre },
                strength: rise[i] as f64,
                attack_ms: ((b - a) * 0.5).max(0.5),
                bands: [share("low"), share("mid"), share("high")],
                peak: db((env[top] as f64).powi(2) / 2.),
            })
        })
        .collect()
}

/// Beat rows by tempo path and dynamic programming, with a confidence from how
/// much more often attacks fall on beats than between them.
fn track(curve: &Table) -> (Vec<f64>, f64) {
    let rise = curve.get("rise");
    if rise.len() < (6. * FAST) as usize {
        return (Vec::new(), 0.);
    }
    let base = smooth(rise, 40);
    let x: Vec<f32> = rise.iter().zip(&base).map(|(v, b)| (v - b).max(0.)).collect();
    let deviation = dsp::deviation(&x).max(1e-6) as f32;
    let x: Vec<f32> = smooth(&x, 1).iter().map(|v| v / deviation).collect();
    // Tempogram: rhythmic self-similarity in ten-second windows.
    const TEMPI: usize = 120;
    let bpm = |k: usize| 55. * 2f64.powf(2. * k as f64 / TEMPI as f64);
    let hop = (0.5 * FAST) as usize;
    let half = (5. * FAST) as usize;
    let count = x.len().div_ceil(hop);
    let score: Vec<Vec<f32>> = (0..count)
        .into_par_iter()
        .map(|w| {
            let c = w * hop;
            let part = &x[c.saturating_sub(half)..(c + half).min(x.len())];
            let m = dsp::mean(part) as f32;
            let part: Vec<f32> = part.iter().map(|v| v - m).collect();
            let lags = (4.4 * FAST) as usize;
            let zero = part.iter().map(|v| v * v).sum::<f32>().max(1e-6);
            let acf: Vec<f32> = (0..lags.min(part.len() / 2)).map(|l| part.iter().zip(&part[l..]).map(|(a, b)| a * b).sum::<f32>() / zero).collect();
            let read = |lag: f64| {
                let i = lag as usize;
                if i + 1 >= acf.len() { 0. } else { acf[i] + (lag.fract() as f32) * (acf[i + 1] - acf[i]) }
            };
            (0..TEMPI)
                .map(|k| {
                    let lag = 60. * FAST / bpm(k);
                    // The tempo people tap most often is near 120.
                    let prior = (-0.5 * ((bpm(k) / 120.).log2() / 0.6).powi(2)).exp() as f32;
                    let s = read(lag) + 0.6 * read(2. * lag) + 0.4 * read(3. * lag) + 0.4 * read(4. * lag) + 0.3 * read(lag / 2.);
                    s.max(0.) * (0.35 + 0.65 * prior)
                })
                .collect()
        })
        .collect();
    let mut cost = score[0].clone();
    let mut from: Vec<Vec<u8>> = vec![vec![0; TEMPI]];
    for s in &score[1..] {
        let mut next = vec![0f32; TEMPI];
        let mut back = vec![0u8; TEMPI];
        for k in 0..TEMPI {
            let (j, v) = (0..TEMPI).map(|j| (j, cost[j] - 0.06 * (j as f32 - k as f32).abs())).max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
            next[k] = v + s[k];
            back[k] = j as u8;
        }
        cost = next;
        from.push(back);
    }
    let mut k = (0..TEMPI).max_by(|a, b| cost[*a].total_cmp(&cost[*b])).unwrap();
    let mut path = vec![0f32; count];
    for w in (0..count).rev() {
        path[w] = bpm(k) as f32;
        k = from[w][k] as usize;
    }
    let path = smooth(&path, 4);
    let period = |i: usize| 60. * FAST / path[(i / hop).min(count - 1)] as f64;
    let n = x.len();
    let mut total = vec![0f64; n];
    let mut prev = vec![usize::MAX; n];
    for i in 0..n {
        let p = period(i);
        let (a, b) = ((0.6 * p) as usize, (1.6 * p) as usize);
        let mut best = (0., usize::MAX);
        for j in i.saturating_sub(b)..i.saturating_sub(a) {
            let v = total[j] - 90. * ((i - j) as f64 / p).ln().powi(2);
            if best.1 == usize::MAX || v > best.0 {
                best = (v, j);
            }
        }
        total[i] = x[i] as f64 + best.0.max(0.);
        prev[i] = if best.0 > 0. { best.1 } else { usize::MAX };
    }
    let tail = n.saturating_sub((1.5 * period(n - 1)) as usize);
    let mut i = (tail..n).max_by(|a, b| total[*a].total_cmp(&total[*b])).unwrap_or(0);
    let mut beats = Vec::new();
    loop {
        beats.push(i);
        if prev[i] == usize::MAX {
            break;
        }
        i = prev[i];
    }
    beats.reverse();
    // Drop beats guessed through silence at either end.
    let strong = |i: usize| x[i.saturating_sub(6)..(i + 7).min(n)].iter().fold(0f32, |m, v| m.max(*v));
    let typical = median(&beats.iter().map(|b| strong(*b)).collect::<Vec<_>>()) as f32;
    let heard = |b: &usize| strong(*b) > 0.25 * typical;
    let a = beats.iter().position(heard).unwrap_or(0);
    let b = beats.iter().rposition(heard).map_or(0, |i| i + 1);
    let beats = beats[a.min(b)..b].to_vec();
    if beats.len() < 4 {
        return (Vec::new(), 0.);
    }
    let on: f64 = beats.iter().map(|b| strong(*b) as f64).sum::<f64>() / beats.len() as f64;
    let between: f64 = beats.windows(2).map(|w| strong(w[0] + (w[1] - w[0]) * 3 / 8) as f64).sum::<f64>() / (beats.len() - 1) as f64;
    let confidence = ((on - between) / (on + between).max(1e-9) * 1.6).clamp(0., 1.);
    let times = beats
        .iter()
        .map(|&i| {
            let near = |k: isize| x.get((i as isize + k).max(0) as usize).copied().unwrap_or(0.);
            let d = if near(0) >= near(-1) && near(0) >= near(1) { vertex(near(-1), near(0), near(1)).0 } else { 0. };
            curve.start + (i as f64 + 0.5 + d) / FAST
        })
        .collect();
    (times, confidence)
}
fn beat_table(curve: &Table, beats: &[f64], start: f64) -> Table {
    let n = beats.len();
    let mut bpm = vec![f32::NAN; n];
    let mut off = vec![f32::NAN; n];
    let mut strength = vec![f32::NAN; n];
    for i in 0..n {
        let (a, b) = (i.saturating_sub(4), (i + 5).min(n));
        let points: Vec<_> = (a..b).map(|j| (j as f64, beats[j])).collect();
        if let Some((slope, at, _)) = dsp::line(&points) {
            bpm[i] = (60. / slope) as f32;
            off[i] = ((beats[i] - (at + slope * i as f64)) * 1000.) as f32;
        }
        let k = ((beats[i] - start) * FAST) as usize;
        strength[i] = curve.get("rise")[k.saturating_sub(4)..(k + 5).min(curve.rows())].iter().fold(0f32, |m, v| m.max(*v));
    }
    Table::events("beats", beats.to_vec()).with("bpm", "BPM", bpm).with("deviation", "ms", off).with("strength", "", strength)
}
/// Median distance from attacks to the nearest quarter of a beat, ms.
fn groove(onsets: &[Onset], beats: &[f64]) -> f64 {
    let v: Vec<f32> = onsets
        .iter()
        .filter_map(|o| {
            let i = beats.partition_point(|b| *b <= o.time);
            let (a, b) = (*beats.get(i.checked_sub(1)?)?, *beats.get(i)?);
            let p = (o.time - a) / (b - a) * 4.;
            Some(((p - p.round()).abs() * (b - a) / 4. * 1000.) as f32)
        })
        .collect();
    median(&v)
}

/// Boundaries where loudness and tone colour before and after differ most,
/// moved to the nearest beat.
pub fn sections(thirds: &Table, beats: &[f64], end: f64) -> Vec<Section> {
    let every = 10;
    let count = thirds.rows() / every;
    let whole = |a: f64, b: f64, label: &str| vec![Section { start: a, end: b, label: label.into(), contrast: 0. }];
    if count < 48 {
        return whole(thirds.start, end, "A");
    }
    let mut x: Vec<Vec<f32>> = (0..count)
        .map(|i| {
            thirds.columns[2..29]
                .iter()
                .map(|c| {
                    let v = &c.values[i * every..(i + 1) * every];
                    (db(v.iter().map(|d| dsp::power(*d as f64)).sum::<f64>() / every as f64)).max(-80.) as f32
                })
                .collect()
        })
        .collect();
    let dims = x[0].len();
    // Loud passages count more than colour, so keep absolute levels but limit
    // how far one band can pull.
    for d in 0..dims {
        let col: Vec<f32> = x.iter().map(|v| v[d]).collect();
        let (m, s) = (median(&col) as f32, dsp::spread(&col).max(2.) as f32);
        x.iter_mut().for_each(|v| v[d] = ((v[d] - m) / s).clamp(-3., 3.));
    }
    let distance = |a: &[f32], b: &[f32]| (a.iter().zip(b).map(|(p, q)| (p - q) * (p - q)).sum::<f32>() / dims as f32).sqrt() as f64;
    let mean = |a: usize, b: usize| -> Vec<f32> {
        let mut m = vec![0f32; dims];
        for v in &x[a..b] {
            m.iter_mut().zip(v).for_each(|(p, q)| *p += q / (b - a) as f32);
        }
        m
    };
    let reach = 12;
    let novelty: Vec<f32> = (0..count)
        .map(|i| {
            if i < 6 || i + 6 > count {
                return 0.;
            }
            let k = reach.min(i).min(count - i);
            distance(&mean(i - k, i), &mean(i, i + k)) as f32 * (k as f32 / reach as f32).sqrt()
        })
        .collect();
    let limit = (median(&novelty) + 1.2 * dsp::spread(&novelty)).max(0.45) as f32;
    let mut cuts: Vec<(usize, f64)> = Vec::new();
    for i in 6..count - 6 {
        let near = &novelty[i.saturating_sub(12)..(i + 13).min(count)];
        if novelty[i] >= limit && near.iter().all(|v| *v <= novelty[i]) && cuts.last().is_none_or(|c| i - c.0 >= 12) {
            cuts.push((i, novelty[i] as f64));
        }
    }
    let time = |i: usize| {
        let t = thirds.start + i as f64 * every as f64 * thirds.step;
        let k = beats.partition_point(|b| *b < t);
        [k.checked_sub(1).map(|j| beats[j]), beats.get(k).copied()]
            .into_iter()
            .flatten()
            .min_by(|a, b| (a - t).abs().total_cmp(&(b - t).abs()))
            .filter(|b| (b - t).abs() < 0.6)
            .unwrap_or(t)
    };
    let mut edges = vec![(0, thirds.start, 0.)];
    edges.extend(cuts.iter().map(|c| (c.0, time(c.0), c.1)));
    let mut centres: Vec<(Vec<f32>, char)> = Vec::new();
    let mut out = Vec::new();
    for (j, &(a, t, contrast)) in edges.iter().enumerate() {
        let (b, next) = edges.get(j + 1).map_or((count, end), |e| (e.0, e.1));
        let m = mean(a, b.max(a + 1));
        let close = centres.iter().map(|c| (distance(&c.0, &m), c.1)).min_by(|p, q| p.0.total_cmp(&q.0));
        let label = match close {
            Some((d, l)) if d < 0.55 => l,
            _ => {
                let l = (b'A' + (centres.len() as u8).min(25)) as char;
                centres.push((m, l));
                l
            }
        };
        out.push(Section { start: t, end: next, label: label.to_string(), contrast });
    }
    out
}

/// Envelope of one filtered band every 5 ms, for timing low instruments that
/// overlap in a spectrogram.
pub fn band_envelope(x: &[f32], rate: f64, lo: f64, hi: f64) -> Vec<f32> {
    let mut f = [Biquad::high_pass(rate, lo, 0.707), Biquad::low_pass(rate, hi, 0.707)];
    let hop = rate / FAST;
    let y: Vec<f32> = x
        .iter()
        .map(|v| {
            let h = f[0].step(*v as f64);
            f[1].step(h) as f32
        })
        .collect();
    (0..(x.len() as f64 / hop).ceil() as usize)
        .map(|i| {
            let a = (i as f64 * hop) as usize;
            let b = (((i + 1) as f64 * hop) as usize).min(y.len()).max(a + 1);
            (y[a..b].iter().map(|v| v * v).sum::<f32>() / (b - a) as f32).sqrt()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::{fixture::*, settings, spectrum};
    fn thirds(p: &Pcm) -> Table {
        spectrum::measure(p, 0., &settings::Audio::default()).unwrap().thirds
    }

    #[test]
    fn a_changing_tempo_is_followed() {
        // 122 to 134 BPM over 40 s with off-beat hats and a held pad.
        let mut times = vec![0.7];
        while *times.last().unwrap() < 39. {
            let t = *times.last().unwrap();
            times.push(t + 60. / (122. + 12. * t / 40.));
        }
        let mut x = sine(220., 41., 0.08);
        for (i, t) in times.iter().enumerate() {
            add(&mut x, &strike(60., 0.09, 0.7, i as u32 + 3), (t * 48000.) as usize);
            let next = times.get(i + 1).copied().unwrap_or(t + 0.45);
            add(&mut x, &strike(6000., 0.015, 0.25, i as u32 + 900), (0.5 * (t + next) * 48000.) as usize);
        }
        let p = both(&x);
        let m = measure(&p, 0., &thirds(&p)).unwrap();
        let beats = m.beats.times.clone().unwrap();
        let hit = times.iter().filter(|t| beats.iter().any(|b| (b - **t).abs() < 0.025)).count();
        assert!(hit as f64 >= 0.95 * times.len() as f64, "{hit} of {}", times.len());
        assert!(beats.len() <= times.len() + 3, "{}", beats.len());
        let bpm = |t: f64| m.beats.get("bpm")[m.beats.row_at(t)] as f64;
        assert!((bpm(5.) - 123.5).abs() < 1.5 && (bpm(35.) - 132.5).abs() < 1.5, "{} {}", bpm(5.), bpm(35.));
        assert!(m.confidence > 0.4, "{}", m.confidence);
    }

    #[test]
    fn attacks_are_timed_within_a_few_milliseconds() {
        let mut x = noise(8., 0.001, 5);
        let at: Vec<f64> = (0..20).map(|i| 0.5 + 0.37 * i as f64).collect();
        for (i, t) in at.iter().enumerate() {
            add(&mut x, &strike([80., 400., 2500.][i % 3], 0.05, 0.4, i as u32 + 1), (t * 48000.).round() as usize);
        }
        let p = both(&x);
        let c = curve(&p, 0.).unwrap();
        let o = onsets(&p, &c).unwrap();
        for t in &at {
            let d = o.iter().map(|o| (o.time - t).abs()).fold(1., f64::min);
            assert!(d < 0.004, "{t}: {d}");
        }
        assert!(o.len() <= 24, "{}", o.len());
        // Steady tones and silence have no attacks after they begin.
        let p = both(&sine(300., 5., 0.3));
        let c = curve(&p, 0.).unwrap();
        assert!(onsets(&p, &c).unwrap().iter().all(|o| o.time < 0.1 || o.time > 4.9));
    }

    #[test]
    fn form_follows_a_change_of_arrangement() {
        let mut x = noise(60., 0.01, 1);
        add(&mut x, &sine(70., 20., 0.3), 20 * 48000);
        add(&mut x, &noise(20., 0.15, 44), 20 * 48000);
        let p = both(&x);
        let s = sections(&thirds(&p), &[], 60.);
        assert_eq!(s.len(), 3, "{s:?}");
        assert!((s[1].start - 20.).abs() <= 0.5 && (s[1].end - 40.).abs() <= 0.5);
        assert!(s[0].label == s[2].label && s[0].label != s[1].label);
    }
}
