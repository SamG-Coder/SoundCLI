//! Sample-accurate level, true peak, loudness and dynamics. Loudness follows
//! ITU-R BS.1770-4 gating and EBU Tech 3342 range. Rows are 10 ms; windowed
//! readings are centred on the time they are reported at.
use super::{
    dsp::{self, Interpolator, db, k_weighting, quantile, r, sorted},
    media::Pcm,
    settings,
    store::Table,
};
use anyhow::Result;
use rayon::prelude::*;
use serde_json::{Value, json};
use std::ops::Range;

/// Measure rows in parallel blocks and return them in order.
pub fn rows<T: Send>(count: usize, block: usize, f: impl Fn(Range<usize>) -> Result<Vec<T>> + Sync) -> Result<Vec<T>> {
    let parts = (0..count.div_ceil(block)).into_par_iter().map(|i| f(i * block..((i + 1) * block).min(count))).collect::<Result<Vec<_>>>()?;
    Ok(parts.into_iter().flatten().collect())
}
/// Samples in one 10 ms row, and the number of rows covering the recording.
pub fn grid(pcm: &Pcm) -> (usize, usize) {
    let hop = pcm.rate as usize / 100;
    (hop, pcm.frames.div_ceil(hop))
}

#[derive(Clone, Copy, Debug)]
pub struct Flat {
    pub sample: usize,
    pub channel: usize,
    pub length: usize,
    pub level: f32,
}
#[derive(Clone, Copy, Default)]
struct Row {
    peak: [f32; 2],
    over: f32,
    power: [f64; 2],
    cross: f64,
    dc: [f64; 2],
    k: f64,
    full: u32,
}
pub struct Levels {
    /// 10 ms rows.
    pub fine: Table,
    /// 100 ms rows of gated-loudness windows and their companions.
    pub loudness: Table,
    pub flats: Vec<Flat>,
    pub integrated: f64,
    pub range: f64,
    pub true_peak: f64,
    pub sample_peak: f64,
    pub ceiling_pileup: f64,
    pub limited_share: f64,
    pub summary: Value,
}
const TENTHS: usize = 600;

pub fn measure(pcm: &Pcm, start: f64, s: &settings::Audio) -> Result<Levels> {
    let (hop, count) = grid(pcm);
    let rate = pcm.rate as f64;
    let mono = pcm.channels == 1;
    let over = Interpolator::new();
    let block = 1000;
    let parts = (0..count.div_ceil(block))
        .into_par_iter()
        .map(|b| -> Result<_> {
            let range = b * block..((b + 1) * block).min(count);
            let first = range.start * hop;
            let last = (range.end * hop).min(pcm.frames);
            let n = last - first;
            // K-weighting forgets its past well inside half a second.
            let lead = (rate / 2.) as usize;
            let pad = 128;
            let x = pcm.read(first as isize - lead as isize, lead + n + pad)?;
            let mut k = vec![0f64; n];
            for c in 0..if mono { 1 } else { 2 } {
                let mut f = k_weighting(rate);
                for (i, v) in x[..lead + n].iter().enumerate() {
                    let shelved = f[0].step(v[c] as f64);
                    let y = f[1].step(shelved);
                    if i >= lead {
                        k[i - lead] += y * y;
                    }
                }
            }
            let side: [Vec<f32>; 2] = std::array::from_fn(|c| x[lead - Interpolator::BEFORE..].iter().map(|v| v[c]).collect());
            let body = &x[lead..lead + n];
            let mut out = Vec::with_capacity(range.len());
            let mut tally = vec![0u64; TENTHS + 1];
            for i in 0..range.len() {
                let (a, z) = (i * hop, ((i + 1) * hop).min(n));
                let mut row = Row::default();
                for v in &body[a..z] {
                    for c in 0..2 {
                        let m = v[c].abs();
                        row.peak[c] = row.peak[c].max(m);
                        row.power[c] += (v[c] as f64).powi(2);
                        row.dc[c] += v[c] as f64;
                        row.full += (m >= 0.99996) as u32;
                        if m > 0.001 {
                            let d = (-200. * m.log10()).max(0.) as usize;
                            tally[d.min(TENTHS)] += 1;
                        }
                    }
                    row.cross += v[0] as f64 * v[1] as f64;
                }
                let m = (z - a) as f64;
                row.power = row.power.map(|v| v / m);
                row.dc = row.dc.map(|v| v / m);
                row.cross /= m;
                row.k = k[a..z].iter().sum::<f64>() / m;
                for c in 0..if mono { 1 } else { 2 } {
                    let at = Interpolator::BEFORE;
                    row.over = row.over.max(over.peak(&side[c], a + at, z + at));
                }
                out.push(row);
            }
            let mut flats = Vec::new();
            for c in 0..if mono { 1 } else { 2 } {
                flat_tops(&x[lead - 1..], c, n, |sample, length, level| flats.push(Flat { sample: first + sample, channel: c, length, level }));
            }
            Ok((out, tally, flats))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut rows = Vec::with_capacity(count);
    let mut tally = vec![0u64; TENTHS + 1];
    let mut flats = Vec::new();
    for (r, t, f) in parts {
        rows.extend(r);
        tally.iter_mut().zip(t).for_each(|(a, b)| *a += b);
        flats.extend(f);
    }
    let col = |f: &dyn Fn(&Row) -> f64| rows.iter().map(|r| f(r) as f32).collect::<Vec<f32>>();
    let amp = |v: f32| db((v as f64).powi(2));
    let fine = Table::new("levels", start, 0.01)
        .with("peakL", "dBFS", col(&|r| amp(r.peak[0])))
        .with("peakR", "dBFS", col(&|r| amp(r.peak[1])))
        .with("truePeak", "dBTP", col(&|r| amp(r.over)))
        .with("rmsL", "dBFS", col(&|r| db(r.power[0])))
        .with("rmsR", "dBFS", col(&|r| db(r.power[1])))
        .with(
            "correlation",
            "",
            col(&|r| {
                let e = (r.power[0] * r.power[1]).sqrt();
                if e > 1e-10 { r.cross / e } else { f64::NAN }
            }),
        )
        .with("monoDelta", "dB", col(&|r| fold(r.power[0], r.power[1], r.cross)))
        .with("kPower", "mean square", col(&|r| r.k));

    let ks = Sums::new(rows.iter().map(|r| r.k));
    let ps = Sums::new(rows.iter().map(|r| 0.5 * (r.power[0] + r.power[1])));
    let gated = gate(&ks, count);
    let tens = count.div_ceil(10);
    let short: Vec<f32> = (0..tens).map(|i| lufs(ks.around(i * 10, 150)) as f32).collect();
    let integrated = gated.0;
    let range = loudness_range(&ks, count);
    let peak_in = |i: usize, reach: usize, f: &dyn Fn(&Row) -> f32| {
        let (a, b) = (i.saturating_sub(reach), (i + reach).min(count));
        rows[a..b].iter().map(f).fold(0f32, f32::max)
    };
    let loudness = Table::new("loudness", start, 0.1)
        .with("momentary", "LUFS", (0..tens).map(|i| lufs(ks.around(i * 10, 20)) as f32).collect())
        .with("shortTerm", "LUFS", short.clone())
        .with("rms", "dBFS", (0..tens).map(|i| db(ps.around(i * 10, 20)) as f32).collect())
        .with("truePeak", "dBTP", (0..tens).map(|i| amp(peak_in(i * 10 + 5, 5, &|r| r.over)) as f32).collect())
        .with(
            "crest",
            "dB",
            (0..tens)
                .map(|i| {
                    let p = db(ps.around(i * 10, 50));
                    if p < -90. {
                        return f32::NAN;
                    }
                    (amp(peak_in(i * 10, 50, &|r| r.peak[0].max(r.peak[1]))) - p) as f32
                })
                .collect(),
        )
        .with(
            "peakToShortTerm",
            "LU",
            (0..tens)
                .map(|i| {
                    let l = lufs(ks.around(i * 10, 150));
                    if l < -60. {
                        return f32::NAN;
                    }
                    (amp(peak_in(i * 10, 150, &|r| r.over)) - l) as f32
                })
                .collect(),
        );

    let sample_peak = rows.iter().fold(0f32, |m, r| m.max(r.peak[0]).max(r.peak[1]));
    let (at_peak, true_peak) = rows.iter().enumerate().fold((0, 0f32), |m, (i, r)| if r.over > m.1 { (i, r.over) } else { m });
    let ceiling = amp(sample_peak);
    let active: Vec<&Row> = rows.iter().filter(|r| db(0.5 * (r.power[0] + r.power[1])) > s.silence_dbfs).collect();
    let limited = active.iter().filter(|r| amp(r.peak[0].max(r.peak[1])) > ceiling - s.limiter_window_db).count() as f64 / active.len().max(1) as f64;
    let pileup = pileup(&tally, ceiling);
    let mean = |f: &dyn Fn(&Row) -> f64| rows.iter().map(f).sum::<f64>() / count.max(1) as f64;
    let dc = [mean(&|r| r.dc[0]), mean(&|r| r.dc[1])];
    let active_db: Vec<f32> = active.iter().map(|r| db(0.5 * (r.power[0] + r.power[1])) as f32).collect();
    let act = sorted(&active_db);
    let crest = sorted(loudness.get("crest"));
    let psr = sorted(loudness.get("peakToShortTerm"));
    let gated_short: Vec<f32> = sorted(&short).into_iter().filter(|v| *v > -70.).collect();
    let floor = noise_floor(&rows);
    let programme = db(active.iter().map(|r| 0.5 * (r.power[0] + r.power[1])).sum::<f64>() / active.len().max(1) as f64);
    let full: u64 = rows.iter().map(|r| r.full as u64).sum();
    let spread: Vec<Value> = {
        let mut bins = std::collections::BTreeMap::<i64, usize>::new();
        for v in &gated_short {
            *bins.entry(v.floor() as i64).or_default() += 1;
        }
        bins.into_iter().map(|(k, n)| json!({"lufs": k, "seconds": r(n as f64 * 0.1, 1)})).collect()
    };
    let highest = |name: &str| {
        let v = loudness.get(name);
        let i = (0..v.len()).max_by(|a, b| v[*a].total_cmp(&v[*b])).unwrap_or(0);
        json!({"value": r(v.get(i).copied().unwrap_or(f32::NAN) as f64, 2), "atSeconds": r(loudness.time(i), 1)})
    };
    let summary = json!({
        "samplePeakDbfs": r(ceiling, 2),
        "truePeakDbtp": r(amp(true_peak), 2),
        "truePeakAtSeconds": r(start + (at_peak as f64 + 0.5) * 0.01, 2),
        "intersampleGainDb": r(amp(true_peak) - ceiling, 2),
        "integratedLufs": r(integrated, 2),
        "gateLufs": r(gated.1, 2),
        "loudnessRangeLu": r(range, 2),
        "maxMomentary": highest("momentary"),
        "maxShortTerm": highest("shortTerm"),
        "peakToLoudnessLu": r(amp(true_peak) - integrated, 2),
        "programmeRmsDbfs": r(programme, 2),
        "dynamicRangeDb": r(quantile(&act, 0.95) - quantile(&act, 0.1), 2),
        "crestDb": {"lowest": r(quantile(&crest, 0.), 2), "p10": r(quantile(&crest, 0.1), 2), "median": r(quantile(&crest, 0.5), 2)},
        "peakToShortTermLu": {"p10": r(quantile(&psr, 0.1), 2), "median": r(quantile(&psr, 0.5), 2)},
        "fullScaleSamples": full,
        "flatTopRuns": flats.len(),
        "limitedShare": r(limited, 4),
        "ceilingPileup": r(pileup, 2),
        "dcOffset": {"left": r(dc[0], 6), "right": r(dc[1], 6), "worstDbfs": r(db(dc[0].abs().max(dc[1].abs()).powi(2)), 1)},
        "noiseFloor": floor,
        "signalToFloorDb": floor["dbfs"].as_f64().map(|f| r(programme - f, 1)),
        "loudnessDistribution": spread,
    });
    Ok(Levels { fine, loudness, flats, integrated, range, true_peak: amp(true_peak), sample_peak: ceiling, ceiling_pileup: pileup, limited_share: limited, summary })
}
/// Level change when both channels are averaged to mono, dB. Identical channels
/// give 0, unrelated channels -3 and opposite polarity cancels completely.
pub fn fold(l: f64, r: f64, cross: f64) -> f64 {
    if l + r < 1e-10 {
        return f64::NAN;
    }
    db(((l + r + 2. * cross) / (2. * (l + r))).max(1e-6))
}
pub fn lufs(power: f64) -> f64 {
    if power <= 1e-12 { -120. } else { -0.691 + db(power) }
}
/// Running sums for constant-time window averages.
pub struct Sums(Vec<f64>);
impl Sums {
    pub fn new(v: impl Iterator<Item = f64>) -> Self {
        let mut sum = 0.;
        Self(
            std::iter::once(0.)
                .chain(v.map(|x| {
                    sum += x;
                    sum
                }))
                .collect(),
        )
    }
    pub fn mean(&self, a: usize, b: usize) -> f64 {
        let b = b.min(self.0.len() - 1);
        if b <= a { 0. } else { (self.0[b] - self.0[a]) / (b - a) as f64 }
    }
    /// Average within `reach` rows either side, cut at the ends of the file.
    pub fn around(&self, i: usize, reach: usize) -> f64 {
        self.mean(i.saturating_sub(reach), i + reach)
    }
}
/// Integrated loudness and its relative gate.
fn gate(k: &Sums, count: usize) -> (f64, f64) {
    let blocks: Vec<f64> = (0..).map(|j| j * 10).take_while(|a| a + 40 <= count).map(|a| k.mean(a, a + 40)).collect();
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let first: Vec<f64> = blocks.into_iter().filter(|p| lufs(*p) > -70.).collect();
    if first.is_empty() {
        return (f64::NEG_INFINITY, -70.);
    }
    let limit = lufs(mean(&first)) - 10.;
    let second: Vec<f64> = first.into_iter().filter(|p| lufs(*p) > limit).collect();
    (lufs(mean(&second)), limit)
}
fn loudness_range(k: &Sums, count: usize) -> f64 {
    let blocks: Vec<f64> = (0..).map(|j| j * 10).take_while(|a| a + 300 <= count).map(|a| k.mean(a, a + 300)).filter(|p| lufs(*p) > -70.).collect();
    if blocks.len() < 2 {
        return 0.;
    }
    let limit = lufs(blocks.iter().sum::<f64>() / blocks.len() as f64) - 20.;
    let kept = sorted(&blocks.iter().map(|p| lufs(*p) as f32).filter(|l| *l as f64 > limit).collect::<Vec<_>>());
    quantile(&kept, 0.95) - quantile(&kept, 0.1)
}
/// How crowded the top half decibel is against the next half decibel. Natural
/// peaks thin out towards the ceiling, so values above one mean the waveform
/// has been held there by a clipper or a limiter.
fn pileup(tally: &[u64], ceiling: f64) -> f64 {
    let top = ((-ceiling * 10.).max(0.) as usize).min(TENTHS);
    let sum = |a: usize| tally[(top + a).min(TENTHS)..(top + a + 5).min(TENTHS)].iter().sum::<u64>() as f64;
    let next = sum(5);
    if next < 20. { f64::NAN } else { sum(0) / next }
}
/// Runs of identical samples at the top of a wave with a sharp corner at the
/// edge. The slowly turning top of a low note has no corner and is ignored.
fn flat_tops(x: &[[f32; 2]], c: usize, n: usize, mut found: impl FnMut(usize, usize, f32)) {
    // Element zero is the sample before the block.
    let mut i = 1;
    while i <= n {
        let v = x[i][c];
        let mut j = i;
        while j + 1 < x.len() && x[j + 1][c] == v {
            j += 1;
        }
        let run = j - i + 1;
        if run >= 3 && v.abs() >= 0.1 && j + 1 < x.len() && x[i - 1][c] != v {
            let before = (v - x[i - 1][c]) * v.signum();
            let after = (v - x[j + 1][c]) * v.signum();
            if before > 0. && after > 0. && before.max(after) > 4e-4 {
                found(i - 1, run, v);
            }
        }
        i = j + 1;
    }
}
/// The quietest half second that is not digital silence. Music without a pause
/// hides its floor, so the reading is then only an upper bound.
fn noise_floor(rows: &[Row]) -> Value {
    let p = Sums::new(rows.iter().map(|r| 0.5 * (r.power[0] + r.power[1])));
    let quiet = |r: &Row| db(0.5 * (r.power[0] + r.power[1])) < -100.;
    let silent = Sums::new(rows.iter().map(|r| quiet(r) as u8 as f64));
    let mut best = (f64::INFINITY, 0);
    for a in (0..rows.len().saturating_sub(50)).step_by(5) {
        if silent.mean(a, a + 50) > 0. {
            continue;
        }
        let v = p.mean(a, a + 50);
        if v < best.0 {
            best = (v, a);
        }
    }
    if !best.0.is_finite() {
        return json!({"dbfs": null, "note": "No half second without digital silence"});
    }
    let level = db(best.0);
    json!({
        "dbfs": r(level, 1), "atSeconds": r(best.1 as f64 * 0.01, 2),
        "confidence": if level < -55. { 0.8 } else if level < -40. { 0.4 } else { 0.15 },
        "note": if level < -55. { "Quietest half second" } else { "Upper bound. The programme never becomes quiet enough to isolate its noise" },
    })
}

#[derive(Clone, Debug)]
pub struct Jump {
    pub seconds: f64,
    pub change: f64,
    pub before: f64,
    pub after: f64,
}
/// Changes in average loudness between the second before and the second after.
/// A chord after a rest is no jump: the level has to stay for some seconds.
pub fn jumps(levels: &Levels, limit: f64) -> Vec<Jump> {
    let k = Sums::new(levels.fine.get("kPower").iter().map(|v| *v as f64));
    let n = levels.fine.rows();
    let steps: Vec<(f64, f64, f64)> = (0..n.div_ceil(5))
        .map(|j| {
            let i = j * 5;
            let (a, b) = (lufs(k.mean(i.saturating_sub(100), i)), lufs(k.mean(i, i + 100)));
            (b - a, a, b)
        })
        .collect();
    let mut out: Vec<Jump> = Vec::new();
    for (j, &(d, a, b)) in steps.iter().enumerate() {
        let i = j * 5;
        // Both sides need a full second of programme rather than silence.
        if i < 100 || i + 100 > n || d.abs() < limit || a.max(b) < -50. {
            continue;
        }
        let stays = lufs(k.mean(i, (i + 300).min(n))) - lufs(k.mean(i.saturating_sub(300), i));
        if stays * d.signum() < 0.5 * d.abs() {
            continue;
        }
        let near = &steps[j.saturating_sub(20)..(j + 21).min(steps.len())];
        if near.iter().all(|s| s.0.abs() <= d.abs()) && out.last().is_none_or(|l| (levels.fine.time(i) - l.seconds) > 1.) {
            out.push(Jump { seconds: levels.fine.time(i), change: d, before: a, after: b });
        }
    }
    out
}
/// A steady run down to silence at the end, or up from it at the start.
#[derive(Clone, Debug)]
pub struct Fade {
    pub start: f64,
    pub end: f64,
    pub into: bool,
    pub steadiness: f64,
}
pub fn fades(levels: &Levels, silence: f64) -> Vec<Fade> {
    let k = Sums::new(levels.fine.get("kPower").iter().map(|v| *v as f64));
    let n = levels.fine.rows();
    let curve: Vec<f64> = (0..n.div_ceil(5)).map(|j| lufs(k.around(j * 5, 10)).max(-90.)).collect();
    let mut out = Vec::new();
    for into in [true, false] {
        let v: Vec<f64> = if into { curve.clone() } else { curve.iter().rev().copied().collect() };
        let Some(sound) = v.iter().position(|x| *x > silence) else { continue };
        let normal = levels.integrated - 4.;
        let Some(full) = v[sound..].iter().position(|x| *x >= normal).map(|i| i + sound) else { continue };
        let length = (full - sound) as f64 * 0.05;
        if !(0.3..=30.).contains(&length) {
            continue;
        }
        let points: Vec<_> = (sound..=full).map(|i| (i as f64, v[i])).collect();
        let steady = dsp::line(&points).map_or(0., |l| if l.0 > 0. { l.2 } else { 0. });
        let at = |i: usize| levels.fine.start + if into { i as f64 * 0.05 } else { (v.len() - i) as f64 * 0.05 };
        let (a, b) = (at(sound).min(at(full)), at(sound).max(at(full)));
        out.push(Fade { start: a, end: b.min(levels.fine.time(n)), into, steadiness: steady });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::fixture::*;
    fn run(p: &Pcm) -> Levels {
        measure(p, 0., &settings::Audio::default()).unwrap()
    }

    #[test]
    fn loudness_matches_the_standard_test_tones() {
        // EBU Tech 3341 case 1: a stereo 1 kHz sine at -23 dBFS reads -23 LUFS.
        let level = 10f64.powf(-23. / 20.);
        let l = run(&both(&sine(1000., 20., level)));
        assert!((l.integrated + 23.).abs() < 0.1, "{}", l.integrated);
        assert!((l.loudness.get("momentary")[100] as f64 + 23.).abs() < 0.1);
        assert!(l.range < 0.1);
        // One channel alone is 3 LU quieter.
        let x = sine(1000., 20., level);
        let one = run(&stereo(&x, &vec![0.; x.len()]));
        assert!((one.integrated + 26.).abs() < 0.1, "{}", one.integrated);
        // Case 3 style: quiet lead-in and tail are gated out of the result.
        let mut x = sine(1000., 10., 10f64.powf(-36. / 20.));
        x.extend(sine(1000., 60., level));
        x.extend(sine(1000., 10., 10f64.powf(-36. / 20.)));
        let g = run(&both(&x));
        assert!((g.integrated + 23.).abs() < 0.1, "{}", g.integrated);
    }

    #[test]
    fn loudness_range_follows_two_levels() {
        // EBU Tech 3342 case 1: 20 s at -20 and 20 s at -30 LUFS give 10 LU.
        let mut x = sine(1000., 20., 0.1);
        x.extend(sine(1000., 20., 10f64.powf(-30. / 20.)));
        let l = run(&both(&x));
        assert!((l.range - 10.).abs() < 1., "{}", l.range);
        assert_eq!(jumps(&l, 6.).len(), 1);
        let j = &jumps(&l, 6.)[0];
        assert!((j.seconds - 20.).abs() < 0.1 && (j.change + 10.).abs() < 0.3, "{j:?}");
    }

    #[test]
    fn clipping_is_found_and_low_notes_are_not_mistaken_for_it() {
        let clean = run(&both(&sine(41.2, 3., 0.9)));
        assert_eq!(clean.flats.len(), 0);
        let x: Vec<f32> = sine(220., 3., 1.6).iter().map(|v| v.clamp(-0.8, 0.8)).collect();
        let l = run(&both(&x));
        // Both half cycles on both channels.
        assert!((2600..=2680).contains(&l.flats.len()), "{}", l.flats.len());
        assert!(l.flats.iter().all(|f| f.length > 20 && (f.level.abs() - 0.8).abs() < 1e-6));
        assert!(l.ceiling_pileup > 3., "{}", l.ceiling_pileup);
        // Sixteen-bit storage leaves equal neighbours at the top of low notes.
        let deep: Vec<f32> = sine(35., 4., 0.7).iter().map(|v| (v * 32768.).round() / 32768.).collect();
        assert_eq!(run(&both(&deep)).flats.len(), 0);
    }

    #[test]
    fn true_peak_sees_between_samples() {
        let n = 48000;
        let x: Vec<f32> = (0..n).map(|i| (1.2 * (std::f64::consts::TAU * 12000. * i as f64 / 48000. + std::f64::consts::PI / 4.).sin()) as f32).collect();
        let l = run(&both(&x));
        assert!((l.sample_peak + 1.43).abs() < 0.05, "{}", l.sample_peak);
        // The abrupt start overshoots further, so read a row in the steady part.
        let steady = l.fine.get("truePeak")[50] as f64;
        assert!((steady - 1.58).abs() < 0.05, "{steady}");
        assert!(l.true_peak >= steady);
        assert_eq!(l.summary["fullScaleSamples"], 0);
    }

    #[test]
    fn dc_polarity_and_noise_floor() {
        let mut x = noise(2., 0.001, 3);
        x.extend(sine(300., 6., 0.3));
        let y: Vec<f32> = x.iter().map(|v| v + 0.01).collect();
        let l = run(&both(&y));
        assert!((l.summary["dcOffset"]["left"].as_f64().unwrap() - 0.01).abs() < 1e-4);
        let l = run(&both(&x));
        let floor = l.summary["noiseFloor"]["dbfs"].as_f64().unwrap();
        assert!((floor + 64.8).abs() < 1., "{floor}");
        let flipped: Vec<f32> = x.iter().map(|v| -v).collect();
        let l = run(&stereo(&x, &flipped));
        assert!(l.fine.get("monoDelta")[500] < -50.);
        assert!((l.fine.get("correlation")[500] + 1.).abs() < 1e-3);
    }

    #[test]
    fn a_fade_is_recognised_and_a_hard_stop_is_not() {
        let mut x = sine(440., 12., 0.3);
        let n = x.len();
        let tail = 3 * 48000;
        for i in 0..tail {
            x[n - tail + i] *= 10f32.powf(-60. * i as f32 / tail as f32 / 20.);
        }
        let l = run(&both(&x));
        let f = fades(&l, -60.);
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(!f[0].into && f[0].steadiness > 0.95 && (f[0].end - f[0].start) > 2., "{f:?}");
        assert!(fades(&run(&both(&sine(440., 8., 0.3))), -60.).is_empty());
    }

    #[test]
    fn long_and_short_blocks_agree() {
        // Block edges must not disturb any reading.
        let x = noise(31., 0.2, 9);
        let l = run(&both(&x));
        let mid = l.fine.get("kPower")[995..1005].to_vec();
        let shifted = run(&both(&x[48000..]));
        for (a, b) in mid.iter().zip(&shifted.fine.get("kPower")[895..905]) {
            assert!((a - b).abs() < 1e-9 + a * 1e-6);
        }
    }
}
