//! What each recorded part contributes to the finished mix, and which parts
//! compete for the same hearing at the same moment.
//!
//! Raw stems do not say how loud a part ended up. Gains are therefore solved
//! against the mix itself: in two-second windows and nine bands, the
//! non-negative blend of stems that best rebuilds each channel. The share of
//! the mix that blend explains is reported beside every conclusion.
//!
//! Competition is judged on an ear-spaced scale. Each part excites its own
//! band and spreads into its neighbours, mostly upwards. A band of one part
//! counts as heard from 15 dB under the rest (not at all) to 15 dB over it
//! (fully), the rule of the speech intelligibility index. The overlap of two
//! parts leaves out where they sit in the stereo image, which is listed beside
//! it as `apart`.
use super::{
    clock::Placed,
    dsp::{self, Bands, Stft, db, erb_bands, median, power, r},
    media::Pcm,
    settings,
    spectrum::length,
    store::Table,
};
use anyhow::{Result, ensure};
use rayon::prelude::*;
use rustfft::num_complex::Complex32;
use serde_json::{Value, json};
use std::sync::Arc;

/// Bands in which gains are solved.
pub const GROUPS: [(&str, f64, f64); 9] = [
    ("subBass", 20., 60.),
    ("bass", 60., 120.),
    ("upperBass", 120., 250.),
    ("lowMids", 250., 500.),
    ("mids", 500., 1000.),
    ("highMids", 1000., 2000.),
    ("upperMids", 2000., 4000.),
    ("presence", 4000., 8000.),
    ("air", 8000., 16000.),
];
const EARS: usize = 40;
const WINDOW: f64 = 2.;
/// One-third-octave importance for average speech, ANSI S3.5-1997 table 3,
/// 160 Hz to 8 kHz.
const SPEECH: [f64; 18] =
    [0.0083, 0.0095, 0.0150, 0.0289, 0.0440, 0.0578, 0.0653, 0.0711, 0.0818, 0.0844, 0.0882, 0.0898, 0.0868, 0.0844, 0.0771, 0.0527, 0.0364, 0.0185];

#[derive(Clone, Debug)]
pub struct Pair {
    pub a: usize,
    pub b: usize,
    /// Shared loudness while both sound, 0 to 1.
    pub overlap: f64,
    pub seconds: f64,
    /// Start of the second in which they overlap most.
    pub worst: f64,
    pub worst_overlap: f64,
    /// Band in which they overlap most, Hz.
    pub hz: f64,
    /// Distance in the stereo image. 1 means one on each side.
    pub apart: f64,
}
pub struct Balance {
    pub names: Vec<String>,
    pub roles: Vec<String>,
    pub wet: Vec<bool>,
    pub lead: Option<usize>,
    /// 50 ms rows, one column per part.
    pub level: Table,
    pub share: Table,
    pub clarity: Table,
    /// Index of the part that covers each part most.
    pub masker: Table,
    /// How much of the lead each other part covers, as a share of its range.
    pub cover: Table,
    /// Parts within 6 dB of the loudest, per band.
    pub crowd: Table,
    /// Level of every part in every gain band.
    pub bands: Table,
    /// Two-second rows: share of the mix rebuilt from the stems.
    pub fit: Table,
    /// Two-second rows: sum of the low parts against their separate powers, dB.
    pub low_sum: Table,
    pub pairs: Vec<Pair>,
    /// Median gain in dB, `[part][group]`.
    pub gains: Vec<Vec<f64>>,
    pub explained: f64,
    pub summary: Value,
}

struct Solved {
    /// `[channel][group][part]`
    gain: Vec<Vec<Vec<f32>>>,
    fit: Vec<f32>,
    low: [f32; 2],
    energy: Vec<f32>,
    left: Vec<f32>,
}

pub fn measure(mix: &Pcm, parts: &[Arc<Placed>], start: f64, lags: &[f64], s: &settings::Balance) -> Result<Balance> {
    ensure!(!parts.is_empty(), "No stems belong to this mix");
    let n = parts.len();
    let solved = solve(mix, parts, lags)?;
    let gains = settle(&solved, n);
    let rate = mix.rate;
    let hop = rate as usize / 20;
    let rows = mix.frames.div_ceil(hop);
    let ears = erb_bands(EARS, 30., (16000f64).min(rate as f64 * 0.45));
    let centre: Vec<f64> = ears.iter().map(|e| (e.0 * e.1).sqrt()).collect();
    let group: Vec<usize> = centre.iter().map(|hz| GROUPS.iter().position(|g| *hz < g.2).unwrap_or(GROUPS.len() - 1)).collect();
    let short = Stft::new(length(rate, 0.03));
    let long = Stft::new(length(rate, 0.12));
    let (short_ears, long_ears) = (Bands::new(ears.clone(), short.n, rate), Bands::new(ears.clone(), long.n, rate));
    let (short_groups, long_groups) = {
        let g: Vec<_> = GROUPS.iter().map(|g| (g.1, g.2)).collect();
        (Bands::new(g.clone(), short.n, rate), Bands::new(g, long.n, rate))
    };
    let voice: Vec<bool> = parts.iter().map(|p| is_voice(&p.stem.role)).collect();
    let speech = importance(&ears);
    struct Row {
        /// `[part][ear]` power in the mix.
        ear: Vec<[f32; EARS]>,
        group: Vec<[f32; GROUPS.len()]>,
        /// `[part][channel]` power in the mix.
        sides: Vec<[f64; 2]>,
    }
    let window = (WINDOW * 20.) as usize;
    let table: Vec<Row> = super::levels::rows(rows, 40, |range| {
        let mut w = short.work();
        let mut lw = long.work();
        let mut p = vec![[0f32; 3]; short.half()];
        let mut lp = vec![[0f32; 3]; long.half()];
        let from = (range.start * hop) as i64 - long.n as i64;
        let len = range.len() * hop + 2 * long.n;
        let audio = parts.iter().map(|q| q.read(from, len)).collect::<Result<Vec<_>>>()?;
        Ok(range
            .map(|row| {
                let mut out = Row { ear: vec![[0.; EARS]; n], group: vec![[0.; GROUPS.len()]; n], sides: vec![[0.; 2]; n] };
                let g = &gains[(row / window).min(gains.len() - 1)];
                for (i, x) in audio.iter().enumerate() {
                    let centre = (row * hop + hop / 2) as i64 - from;
                    let a = (centre - long.n as i64 / 2) as usize;
                    let block = &x[a..a + long.n];
                    if block.iter().all(|v| v[0].abs().max(v[1].abs()) < 1e-6) {
                        continue;
                    }
                    long.run(block, &mut lw);
                    long.powers(&lw, &mut lp);
                    let mut sum = vec![[0f32; 2]; short.half()];
                    for half in [-1i64, 1] {
                        let a = (centre + half * hop as i64 / 4 - short.n as i64 / 2) as usize;
                        short.run(&x[a..a + short.n], &mut w);
                        short.powers(&w, &mut p);
                        for (s, v) in sum.iter_mut().zip(&p) {
                            s[0] += 0.5 * v[0];
                            s[1] += 0.5 * v[1];
                        }
                    }
                    let read = |lb: &Bands, sb: &Bands, b: usize, k: usize| {
                        let hz = lb.centre(b);
                        let blend = dsp::ease((hz - 250.) / 150.);
                        let deep = if blend < 1. { lb.sum(b, |j| lp[j][k]) } else { 0. };
                        let fast = if blend > 0. { sb.sum(b, |j| sum[j][k]) } else { 0. };
                        deep * (1. - blend) + fast * blend
                    };
                    for b in 0..EARS {
                        let e: [f64; 2] = std::array::from_fn(|k| (g[k][group[b]][i] as f64).powi(2) * read(&long_ears, &short_ears, b, k));
                        out.ear[i][b] = (0.5 * (e[0] + e[1])) as f32;
                        (0..2).for_each(|k| out.sides[i][k] += e[k]);
                    }
                    for b in 0..GROUPS.len() {
                        let e: f64 = (0..2).map(|k| (g[k][b][i] as f64).powi(2) * read(&long_groups, &short_groups, b, k)).sum();
                        out.group[i][b] = (0.5 * e) as f32;
                    }
                }
                out
            })
            .collect())
    })?;
    let total = |v: &[f32]| v.iter().map(|x| *x as f64).sum::<f64>();
    let level: Vec<Vec<f32>> = (0..n).map(|i| table.iter().map(|t| db(total(&t.group[i])) as f32).collect()).collect();
    let active: Vec<Vec<bool>> = level
        .iter()
        .map(|v| {
            let loud = dsp::percentile(v, 0.95);
            v.iter().map(|x| *x as f64 > (loud - 25.).max(-62.)).collect()
        })
        .collect();
    let lead = parts.iter().position(|p| p.stem.role == "lead-vocal").or_else(|| parts.iter().position(|p| is_voice(&p.stem.role) && !p.stem.wet));
    struct Read {
        share: Vec<f32>,
        clarity: Vec<f32>,
        masker: Vec<f32>,
        cover: Vec<f32>,
        crowd: Vec<f32>,
        overlap: Vec<f32>,
        band: Vec<u8>,
    }
    let judge: Vec<Read> = table
        .par_iter()
        .enumerate()
        .map(|(t, row)| {
            let heard: Vec<[f64; EARS]> = row.ear.iter().map(spread).collect();
            let loud: Vec<[f64; EARS]> = heard.iter().map(|e| e.map(specific)).collect();
            let sums: Vec<f64> = loud.iter().map(|v| v.iter().sum()).collect();
            let all: f64 = sums.iter().sum::<f64>().max(1e-9);
            let every: [f64; EARS] = std::array::from_fn(|b| heard.iter().map(|e| e[b]).sum());
            let mut out = Read {
                share: sums.iter().map(|v| (v / all) as f32).collect(),
                clarity: vec![f32::NAN; n],
                masker: vec![f32::NAN; n],
                cover: vec![f32::NAN; n],
                crowd: Vec::new(),
                overlap: vec![0.; n * n],
                band: vec![0; n * n],
            };
            for i in 0..n {
                if !active[i][t] {
                    continue;
                }
                let mut covers = vec![0f64; n];
                let (mut clear, mut weight) = (0., 0.);
                for b in 0..EARS {
                    // Voices need the bands that carry words. Instruments need
                    // the bands they themselves fill.
                    let w = if voice[i] { speech[b] } else { loud[i][b] };
                    let rest = every[b] - heard[i][b] + 1e-12;
                    let audible = ((db(heard[i][b] / rest) + 15.) / 30.).clamp(0., 1.);
                    clear += w * audible;
                    weight += w;
                    for (j, c) in covers.iter_mut().enumerate() {
                        if j != i {
                            *c += w * (1. - audible) * heard[j][b] / rest;
                        }
                    }
                }
                out.clarity[i] = (clear / weight.max(1e-12)) as f32;
                covers.iter_mut().for_each(|c| *c /= weight.max(1e-12));
                let (top, height) = covers.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap();
                if *height > 0.02 {
                    out.masker[i] = top as f32;
                }
                if Some(i) == lead {
                    out.cover = covers.iter().map(|c| *c as f32).collect();
                }
                for j in i + 1..n {
                    if !active[j][t] {
                        continue;
                    }
                    let mut best = (0., 0);
                    let mut both = 0.;
                    for b in 0..EARS {
                        let m = loud[i][b].min(loud[j][b]);
                        both += m;
                        if m > best.0 {
                            best = (m, b);
                        }
                    }
                    out.overlap[i * n + j] = (2. * both / (sums[i] + sums[j]).max(1e-9)) as f32;
                    out.band[i * n + j] = best.1 as u8;
                }
            }
            out.crowd = (0..GROUPS.len())
                .map(|b| {
                    let v: Vec<f32> = row.group.iter().map(|g| db(g[b] as f64) as f32).collect();
                    let top = v.iter().fold(-200f32, |m, x| m.max(*x));
                    if top < -60. { 0. } else { v.iter().filter(|x| **x > top - 6.).count() as f32 }
                })
                .collect();
            out
        })
        .collect();
    let per_part = |name: &str, unit: &str, f: &dyn Fn(&Read, usize) -> f32| {
        let mut t = Table::new(name, start, 0.05);
        for (i, p) in parts.iter().enumerate() {
            t.push(p.stem.name.clone(), unit, judge.iter().map(|j| f(j, i)).collect());
        }
        t
    };
    let mut level_table = Table::new("partLevel", start, 0.05);
    for (i, p) in parts.iter().enumerate() {
        level_table.push(p.stem.name.clone(), "dBFS", level[i].clone());
    }
    let mut band_table = Table::new("partBands", start, 0.05);
    for (i, p) in parts.iter().enumerate() {
        for (b, g) in GROUPS.iter().enumerate() {
            band_table.push(format!("{}.{}", p.stem.name, g.0), "dBFS", table.iter().map(|t| db(t.group[i][b] as f64) as f32).collect());
        }
    }
    let mut crowd = Table::new("crowding", start, 0.05);
    for (b, g) in GROUPS.iter().enumerate() {
        crowd.push(g.0, "parts within 6 dB", judge.iter().map(|j| j.crowd[b]).collect());
    }
    let mut fit = Table::new("stemFit", start, WINDOW);
    for (b, g) in GROUPS.iter().enumerate() {
        fit.push(g.0, "share explained", solved.iter().map(|s| s.fit[b]).collect());
    }
    let low_sum = Table::new("lowSum", start, WINDOW).with("subBass", "dB against separate powers", solved.iter().map(|s| s.low[0]).collect()).with(
        "bass",
        "dB against separate powers",
        solved.iter().map(|s| s.low[1]).collect(),
    );
    // -1 is all left, 1 all right.
    let place: Vec<f64> = (0..n)
        .map(|i| {
            let [a, b] = table.iter().fold([0.; 2], |s, t| [s[0] + t.sides[i][0], s[1] + t.sides[i][1]]);
            (b - a) / (a + b).max(1e-15)
        })
        .collect();
    let mut pairs = Vec::new();
    let from = |i: usize| &parts[i].stem.from;
    for i in 0..n {
        for j in i + 1..n {
            // A part always shares its range with its own effect.
            if from(i).contains(&parts[j].stem.name) || from(j).contains(&parts[i].stem.name) || (!from(i).is_empty() && from(i) == from(j)) {
                continue;
            }
            let v: Vec<f32> = judge.iter().map(|x| x.overlap[i * n + j]).collect();
            let used: Vec<usize> = (0..v.len()).filter(|t| v[*t] > 0.).collect();
            if used.len() < 10 {
                continue;
            }
            let second = dsp::smooth(&v, 10);
            let worst = (0..v.len()).max_by(|a, b| second[*a].total_cmp(&second[*b])).unwrap();
            let mut votes = [0usize; EARS];
            used.iter().for_each(|t| votes[judge[*t].band[i * n + j] as usize] += 1);
            pairs.push(Pair {
                a: i,
                b: j,
                overlap: used.iter().map(|t| v[*t] as f64).sum::<f64>() / used.len() as f64,
                seconds: used.len() as f64 * 0.05,
                worst: start + (worst as f64 * 0.05 - 0.5).max(0.),
                worst_overlap: second[worst] as f64,
                hz: centre[(0..EARS).max_by_key(|b| votes[*b]).unwrap()],
                apart: (place[i] - place[j]).abs() / 2.,
            });
        }
    }
    pairs.sort_by(|a, b| (b.overlap * b.seconds).total_cmp(&(a.overlap * a.seconds)));
    let explained = {
        let kept: f64 = solved.iter().map(|s| s.left.iter().map(|x| *x as f64).sum::<f64>()).sum();
        let all: f64 = solved.iter().map(|s| s.energy.iter().map(|x| *x as f64).sum::<f64>()).sum();
        1. - kept / all.max(1e-20)
    };
    let gain_db: Vec<Vec<f64>> = (0..n)
        .map(|i| {
            (0..GROUPS.len())
                .map(|b| {
                    let v: Vec<f32> = solved
                        .iter()
                        .map(|s| (0.5 * (s.gain[0][b][i].powi(2) + s.gain[1][b][i].powi(2))).sqrt())
                        .filter(|g| g.is_finite() && *g > 0.)
                        .map(|g| 20. * g.log10())
                        .collect();
                    dsp::median(&v)
                })
                .collect()
        })
        .collect();
    let clarity = per_part("clarity", "share heard", &|j, i| j.clarity[i]);
    let share = per_part("loudnessShare", "share", &|j, i| j.share[i]);
    let masker = per_part("masker", "part index", &|j, i| j.masker[i]);
    let cover = per_part("leadCover", "share of the lead covered", &|j, i| j.cover[i]);
    let names: Vec<String> = parts.iter().map(|p| p.stem.name.clone()).collect();
    let count = |v: &[f32], f: &dyn Fn(f32) -> bool| v.iter().filter(|x| f(**x)).count() as f64 * 0.05;
    let summary = json!({
        "explained": r(explained, 3),
        "explainedByBand": GROUPS.iter().map(|g| json!({"band": g.0, "median": r(dsp::median(fit.get(g.0)), 3)})).collect::<Vec<_>>(),
        "parts": parts.iter().enumerate().map(|(i, p)| {
            let c = clarity.get(&names[i]);
            let m = masker.get(&names[i]);
            let mut votes = vec![0usize; n];
            m.iter().filter(|v| v.is_finite()).for_each(|v| votes[*v as usize] += 1);
            let top = (0..n).max_by_key(|j| votes[*j]).filter(|j| votes[*j] > 0);
            let on: Vec<f32> = level[i].iter().zip(&active[i]).filter(|x| *x.1).map(|x| *x.0).collect();
            let part: Vec<f32> = share.get(&names[i]).iter().zip(&active[i]).filter(|x| *x.1).map(|x| *x.0).collect();
            json!({
                "name": names[i], "role": p.stem.role, "wet": p.stem.wet,
                "activeSeconds": r(on.len() as f64 * 0.05, 1),
                "levelDbfs": r(dsp::median(&on), 1), "loudnessShare": r(dsp::median(&part), 3),
                "clarity": r(dsp::median(c), 2), "clarityLowest10": r(dsp::percentile(c, 0.1), 2),
                "coveredSeconds": r(count(c, &|x| x < s_lead(&p.stem.role, s)), 1),
                "mostlyCoveredBy": top.map(|j| names[j].clone()),
                "gainDb": GROUPS.iter().zip(&gain_db[i]).map(|(g, v)| (g.0.to_string(), r(*v, 1))).collect::<serde_json::Map<_, _>>(),
            })
        }).collect::<Vec<_>>(),
        "rivals": pairs.iter().take(12).map(|p| json!({"parts": [names[p.a], names[p.b]], "overlap": r(p.overlap, 2), "togetherSeconds": r(p.seconds, 1), "aroundHz": r(p.hz, 0), "worstAt": r(p.worst, 1), "worstOverlap": r(p.worst_overlap, 2), "apart": r(p.apart, 2)})).collect::<Vec<_>>(),
        "note": "Levels are each part's own power in the mix after the solved gains",
    });
    Ok(Balance {
        roles: parts.iter().map(|p| p.stem.role.clone()).collect(),
        wet: parts.iter().map(|p| p.stem.wet).collect(),
        names,
        lead,
        level: level_table,
        share,
        clarity,
        masker,
        cover,
        crowd,
        bands: band_table,
        fit,
        low_sum,
        pairs,
        gains: gain_db,
        explained,
        summary,
    })
}
fn s_lead(role: &str, s: &settings::Balance) -> f32 {
    if is_voice(role) { s.lead_audibility as f32 } else { 0.2 }
}
/// One part's hold on a frequency range during an event.
#[derive(Clone, Debug)]
pub struct Holder {
    pub name: String,
    /// Share of the energy that all parts bring there.
    pub share: f64,
    /// The same share over the whole file.
    pub usual: f64,
    /// Against the part's own median in that range while it plays, dB.
    pub change: f64,
}
/// Which parts fill a range, strongest first. `bands` is the stored table with
/// one column per part and band.
pub fn holders(bands: &Table, lo: f64, hi: f64, start: f64, end: f64) -> Vec<Holder> {
    // Bands that lie mostly inside the range, or the one that contains it.
    let within = |g: &(&str, f64, f64)| ((g.2.min(hi) / g.1.max(lo)).log2() / (g.2 / g.1).log2().min((hi / lo).log2())).max(0.);
    let used: Vec<&str> = GROUPS.iter().filter(|g| within(g) > 0.4).map(|g| g.0).collect();
    let mut names: Vec<&str> = bands.columns.iter().filter_map(|c| c.name.rsplit_once('.').map(|n| n.0)).collect();
    names.dedup();
    let rows = bands.range(start, end.max(start + 0.05));
    let mut list: Vec<(Holder, f64, f64)> = names
        .into_iter()
        .map(|n| {
            let columns: Vec<&[f32]> = used.iter().filter_map(|g| bands.find(&format!("{n}.{g}"))).collect();
            let at = |i: usize| columns.iter().map(|c| power(c[i] as f64)).sum::<f64>();
            let all: Vec<f32> = (0..bands.rows()).map(|i| db(at(i)) as f32).collect();
            let loud = dsp::percentile(&all, 0.95) as f32;
            let usual = median(&all.iter().copied().filter(|v| *v > loud - 25.).collect::<Vec<_>>());
            let own = rows.clone().map(at).sum::<f64>() / rows.len().max(1) as f64;
            let whole = (0..bands.rows()).map(at).sum::<f64>();
            (Holder { name: n.into(), share: 0., usual: 0., change: db(own) - usual }, own, whole)
        })
        .collect();
    let (here, whole) = list.iter().fold((1e-15, 1e-15), |s, v| (s.0 + v.1, s.1 + v.2));
    list.iter_mut().for_each(|v| (v.0.share, v.0.usual) = (v.1 / here, v.2 / whole));
    list.sort_by(|a, b| b.1.total_cmp(&a.1));
    list.into_iter().map(|v| v.0).collect()
}
pub fn is_voice(role: &str) -> bool {
    role.contains("vocal") || role.contains("voice")
}
fn importance(ears: &[(f64, f64)]) -> [f64; EARS] {
    let mut out = [0f64; EARS];
    for (i, w) in SPEECH.iter().enumerate() {
        let c = 160. * 2f64.powf(i as f64 / 3.);
        let (lo, hi) = (c * 2f64.powf(-1. / 6.), c * 2f64.powf(1. / 6.));
        for (b, e) in ears.iter().enumerate() {
            let shared = (e.1.min(hi) / e.0.max(lo)).log2().max(0.);
            out[b] += w * shared * 3.;
        }
    }
    let sum: f64 = out.iter().sum();
    out.map(|v| v / sum)
}
/// Excitation with 25 dB per band below a component and 11 dB above it, the
/// approximate shape of hearing at music listening levels.
fn spread(e: &[f32; EARS]) -> [f64; EARS] {
    const UP: f64 = 0.0794;
    const DOWN: f64 = 0.00316;
    let mut out: [f64; EARS] = std::array::from_fn(|i| e[i] as f64);
    let mut carry = 0.;
    for (o, v) in out.iter_mut().zip(e) {
        *o += carry;
        carry = (carry + *v as f64) * UP;
    }
    carry = 0.;
    for (o, v) in out.iter_mut().zip(e).rev() {
        *o += carry;
        carry = (carry + *v as f64) * DOWN;
    }
    out
}
/// Specific loudness with the compressive exponent of hearing. Below -90 dBFS
/// nothing is audible at normal playback levels.
fn specific(e: f64) -> f64 {
    const QUIET: f64 = 1e-9;
    ((e + QUIET).powf(0.23) - QUIET.powf(0.23)).max(0.)
}

fn solve(mix: &Pcm, parts: &[Arc<Placed>], lags: &[f64]) -> Result<Vec<Solved>> {
    let n = parts.len();
    let rate = mix.rate;
    let f = Stft::new(length(rate, 0.12));
    let hop = f.n / 2;
    let window = (WINDOW * rate as f64) as usize;
    let step = rate as f64 / f.n as f64;
    let group: Vec<Option<usize>> = (0..f.half()).map(|k| GROUPS.iter().position(|g| (g.1..g.2).contains(&(k as f64 * step)))).collect();
    // Take out the measured arrival of each stem so high bands stay in phase.
    let turn: Vec<Vec<Complex32>> = lags
        .iter()
        .map(|lag| {
            (0..f.half())
                .map(|k| {
                    let a = -std::f64::consts::TAU * k as f64 * lag / f.n as f64;
                    Complex32::new(a.cos() as f32, a.sin() as f32)
                })
                .collect()
        })
        .collect();
    let windows = mix.frames.div_ceil(window);
    let normals = (0..windows)
        .into_par_iter()
        .map(|w| -> Result<Normal> {
            let from = (w * window) as i64 - (f.n / 2) as i64;
            let len = window + f.n;
            let target = mix.read(from as isize, len)?;
            let audio = parts.iter().map(|p| p.read(from, len)).collect::<Result<Vec<_>>>()?;
            let g = GROUPS.len();
            let zero = Complex32::default();
            // Hermitian products per channel and group.
            let mut out = Normal { n, a: vec![zero; 2 * g * n * n], b: vec![zero; 2 * g * n], e: vec![0f32; 2 * g], floor: 1e-9 * f.n as f64 };
            let mut works: Vec<_> = (0..=n).map(|_| f.work()).collect();
            let live: Vec<bool> = audio.iter().map(|x| x.iter().any(|v| v[0].abs().max(v[1].abs()) > 1e-5)).collect();
            let mut bins = vec![[zero; 2]; n];
            for at in (0..=window - hop).step_by(hop) {
                f.run(&target[at..at + f.n], &mut works[n]);
                for i in 0..n {
                    if live[i] {
                        f.run(&audio[i][at..at + f.n], &mut works[i]);
                    }
                }
                for k in 0..f.half() {
                    let Some(q) = group[k] else { continue };
                    let m = f.bin(&works[n], k);
                    let m = [m.left, m.right];
                    for i in 0..n {
                        bins[i] = if live[i] {
                            let v = f.bin(&works[i], k);
                            [v.left * turn[i][k], v.right * turn[i][k]]
                        } else {
                            [zero; 2]
                        };
                    }
                    for c in 0..2 {
                        let o = c * g + q;
                        out.e[o] += m[c].norm_sqr();
                        for i in 0..n {
                            if !live[i] {
                                continue;
                            }
                            let s = bins[i][c].conj();
                            out.b[o * n + i] += s * m[c];
                            for j in i..n {
                                out.a[(o * n + i) * n + j] += s * bins[j][c];
                            }
                        }
                    }
                }
            }
            Ok(out)
        })
        .collect::<Result<Vec<_>>>()?;
    // First one gain per part for all bands together. A band in which a part is
    // almost silent cannot show its gain, so there this one is kept.
    let whole: Vec<Vec<f64>> = normals.par_iter().flat_map_iter(|w| (0..2).map(|c| w.whole(c))).collect();
    let usual: Vec<f64> = (0..2 * n)
        .map(|k| {
            let (c, i) = (k / n, k % n);
            let v: Vec<f32> = whole.iter().skip(c).step_by(2).map(|x| x[i] as f32).filter(|x| *x > 0.).collect();
            let m = dsp::median(&v);
            if m.is_finite() { m } else { 1. }
        })
        .collect();
    Ok(normals
        .par_iter()
        .enumerate()
        .map(|(w, m)| {
            let hint = |c: usize| -> Vec<f64> { (0..n).map(|i| whole[2 * w + c][i].max(0.2 * usual[c * n + i])).collect() };
            m.finish(&[hint(0), hint(1)])
        })
        .collect())
}
/// Products of all parts and the mix over one window.
struct Normal {
    n: usize,
    a: Vec<Complex32>,
    b: Vec<Complex32>,
    e: Vec<f32>,
    floor: f64,
}
impl Normal {
    fn product(&self, o: usize, i: usize, j: usize) -> f64 {
        let n = self.n;
        let v = if i <= j { self.a[(o * n + i) * n + j] } else { self.a[(o * n + j) * n + i] };
        v.re as f64
    }
    /// Least squares with gains that cannot be negative. `hold` pulls every
    /// part towards `hint` with that share of the band's energy.
    fn gains(&self, bands: &[(usize, f64)], hint: Option<&[f64]>, hold: f64) -> (Vec<f64>, Complex32) {
        let n = self.n;
        let own: Vec<f64> = (0..n).map(|i| bands.iter().map(|(o, w)| w * self.product(*o, i, i)).sum()).collect();
        let energy: f64 = bands.iter().map(|(o, w)| w * self.e[*o] as f64).sum();
        // Parts too quiet to matter cannot be measured either.
        let heard: Vec<bool> = (0..n).map(|i| bands.iter().any(|(o, _)| self.product(*o, i, i) > self.floor)).collect();
        let cross: Vec<Vec<f64>> =
            (0..n).map(|i| (0..n).map(|j| if heard[i] && heard[j] { bands.iter().map(|(o, w)| w * self.product(*o, i, j)).sum() } else { 0. }).collect()).collect();
        let pull: Vec<Complex32> = (0..n).map(|i| bands.iter().fold(Complex32::default(), |s, (o, w)| s + self.b[o * n + i] * *w as f32)).collect();
        let prior: Vec<(f64, f64)> = (0..n).map(|i| hint.map_or((0., 0.), |h| (hold * energy / h[i].max(0.02).powi(2), h[i]))).collect();
        let mut x = vec![0f64; n];
        let mut phase = Complex32::new(1., 0.);
        for _ in 0..3 {
            for _ in 0..150 {
                let mut change = 0f64;
                for i in (0..n).filter(|i| heard[*i]) {
                    let rest = (pull[i] * phase).re as f64 - (0..n).filter(|j| *j != i).map(|j| cross[i][j] * x[j]).sum::<f64>();
                    let v = ((rest + prior[i].0 * prior[i].1) / (own[i] * 1.0005 + prior[i].0)).clamp(0., 32.);
                    change = change.max((v - x[i]).abs());
                    x[i] = v;
                }
                if change < 1e-5 {
                    break;
                }
            }
            // Mastering filters turn every part by the same angle.
            let sum = (0..n).fold(Complex32::default(), |s, i| s + pull[i] * x[i] as f32);
            if sum.norm() > 0. {
                phase = sum.conj() / sum.norm();
            }
        }
        for i in 0..n {
            if !heard[i] {
                x[i] = f64::NAN;
            }
        }
        (x, phase)
    }
    /// One gain per part, with every band counted alike.
    fn whole(&self, c: usize) -> Vec<f64> {
        let g = GROUPS.len();
        let bands: Vec<(usize, f64)> = (0..g).map(|q| c * g + q).filter(|o| self.e[*o] as f64 > self.floor).map(|o| (o, 1. / self.e[o] as f64)).collect();
        if bands.is_empty() { vec![0.; self.n] } else { self.gains(&bands, None, 0.).0.into_iter().map(|v| if v.is_finite() { v } else { 0. }).collect() }
    }
    fn finish(&self, hints: &[Vec<f64>; 2]) -> Solved {
        let (n, g) = (self.n, GROUPS.len());
        let mut out = Solved { gain: vec![vec![vec![f32::NAN; n]; g]; 2], fit: vec![f32::NAN; g], low: [f32::NAN; 2], energy: vec![0.; g], left: vec![0.; g] };
        for q in 0..g {
            let (mut rest, mut all, mut together, mut apart) = (0f64, 0f64, 0f64, 0f64);
            for c in 0..2 {
                let o = c * g + q;
                let m = self.e[o] as f64;
                all += m;
                let (x, phase) = self.gains(&[(o, 1.)], Some(&hints[c]), 0.003);
                let v = |i: usize| if x[i].is_finite() { x[i] } else { 0. };
                let dot: f64 = (0..n).map(|i| v(i) * (self.b[o * n + i] * phase).re as f64).sum();
                let own: f64 = (0..n).map(|i| (0..n).map(|j| v(i) * v(j) * self.product(o, i, j)).sum::<f64>()).sum();
                rest += (m - 2. * dot + own).clamp(0., m);
                together += own;
                apart += (0..n).map(|i| v(i) * v(i) * self.product(o, i, i)).sum::<f64>();
                for i in 0..n {
                    out.gain[c][q][i] = x[i] as f32;
                }
            }
            if all > 1e3 * self.floor {
                out.fit[q] = (1. - rest / all) as f32;
            }
            out.left[q] = rest as f32;
            out.energy[q] = all as f32;
            if q < 2 && apart > 1e3 * self.floor {
                out.low[q] = db(together / apart) as f32;
            }
        }
        out
    }
}
/// Fill windows where a part was silent and remove single-window jumps, which
/// come from too little signal to measure rather than from the mix.
fn settle(solved: &[Solved], n: usize) -> Vec<Vec<Vec<Vec<f32>>>> {
    let mut out: Vec<Vec<Vec<Vec<f32>>>> = solved.iter().map(|s| s.gain.clone()).collect();
    for c in 0..2 {
        for q in 0..GROUPS.len() {
            for i in 0..n {
                let v: Vec<f32> = solved.iter().map(|s| s.gain[c][q][i]).collect();
                let known: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
                let typical = dsp::median(&known) as f32;
                for w in 0..v.len() {
                    let near: Vec<f32> = v[w.saturating_sub(1)..(w + 2).min(v.len())].iter().copied().filter(|x| x.is_finite()).collect();
                    let g = if near.is_empty() { typical } else { dsp::median(&near) as f32 };
                    out[w][c][q][i] = if g.is_finite() { g } else { 0. };
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::{clock::Stem, dsp::Biquad, fixture::*};
    pub fn part(name: &str, role: &str, x: Vec<f32>) -> Arc<Placed> {
        Arc::new(Placed { stem: serde_json::from_value::<Stem>(json!({"name":name,"role":role,"file":"x.wav"})).unwrap(), offset: 0, pcm: both(&x) })
    }
    fn run(mix: &[f32], parts: &[Arc<Placed>]) -> Balance {
        measure(&both(mix), parts, 0., &vec![0.; parts.len()], &settings::Balance::default()).unwrap()
    }
    fn sing(seconds: f64) -> Vec<f32> {
        voice(|t| 180. + 25. * (t * 1.7).sin(), seconds, [(600., 90.), (1400., 110.), (2700., 170.)], 0.3)
    }

    #[test]
    fn gains_are_recovered_through_a_mastering_filter() {
        let a = sing(12.);
        let b = noise(12., 0.2, 9);
        let c: Vec<f32> = sine(55., 12., 0.3);
        let mut eq = [Biquad::peak(48000., 3000., 0.8, 4.), Biquad::high_pass(48000., 25., 0.7)];
        let mix: Vec<f32> = (0..a.len())
            .map(|i| {
                let x = 0.8 * a[i] + 0.1 * b[i] + 0.5 * c[i];
                let y = eq[0].step(x as f64);
                eq[1].step(y) as f32
            })
            .collect();
        let m = run(&mix, &[part("lead", "lead-vocal", a), part("hiss", "pad", b), part("bass", "bass", c)]);
        assert!(m.explained > 0.98, "{}", m.explained);
        let mids = 4;
        assert!((m.gains[0][mids] - db(0.64)).abs() < 0.7, "{:?}", m.gains[0]);
        assert!((m.gains[1][mids] + 20.).abs() < 0.8, "{:?}", m.gains[1]);
        assert!((m.gains[2][0] + 6.).abs() < 0.8, "{:?}", m.gains[2]);
    }

    #[test]
    fn the_covering_part_is_named_and_a_solo_voice_is_clear() {
        let v = sing(8.);
        // Loud mid-range noise only in the second half.
        let mut f = [Biquad::high_pass(48000., 400., 0.7), Biquad::low_pass(48000., 5000., 0.7)];
        let mut wall: Vec<f32> = noise(8., 0.8, 3)
            .iter()
            .map(|x| {
                let y = f[0].step(*x as f64);
                f[1].step(y) as f32
            })
            .collect();
        wall[..4 * 48000].fill(0.);
        let bass = sine(50., 8., 0.3);
        let mix: Vec<f32> = (0..v.len()).map(|i| v[i] + wall[i] + bass[i]).collect();
        let m = run(&mix, &[part("voice", "lead-vocal", v), part("wall", "synth", wall), part("bass", "bass", bass)]);
        let c = m.clarity.get("voice");
        let mean = |a: f64, b: f64| dsp::mean(&c[(a * 20.) as usize..(b * 20.) as usize]);
        assert!(mean(1., 3.) > 0.85, "{}", mean(1., 3.));
        assert!(mean(5., 7.) < 0.35, "{}", mean(5., 7.));
        assert_eq!(m.masker.get("voice")[120], 1.);
        // Deep bass does not cover words.
        assert!(dsp::mean(&m.cover.get("bass")[100..140]) < 0.05);
    }

    #[test]
    fn opposed_bass_layers_are_reported_as_cancelling() {
        let a = sine(50., 6., 0.3);
        let b: Vec<f32> = a.iter().map(|v| -0.7 * v).collect();
        let c = noise(6., 0.02, 1);
        let mix: Vec<f32> = (0..a.len()).map(|i| a[i] + c[i]).collect();
        let m = run(&mix, &[part("one", "bass", a.clone()), part("bed", "pad", c.clone())]);
        assert!(m.low_sum.get("subBass")[1].abs() < 0.5);
        let same: Vec<f32> = a.iter().map(|v| v * 0.7).collect();
        let mix: Vec<f32> = (0..a.len()).map(|i| 1.7 * a[i] + c[i]).collect();
        let m = run(&mix, &[part("one", "bass", a.clone()), part("two", "bass", same), part("bed", "pad", c.clone())]);
        assert!(m.low_sum.get("subBass")[1] > -0.2, "{:?}", m.low_sum.get("subBass"));
        let mix: Vec<f32> = (0..a.len()).map(|i| a[i] + b[i] + c[i]).collect();
        let m = run(&mix, &[part("one", "bass", a), part("two", "bass", b), part("bed", "pad", c)]);
        // Perfectly opposed layers cannot be told apart by gain, so only the
        // rebuilt total is certain.
        assert!(m.explained > 0.9, "{}", m.explained);
    }

    #[test]
    fn spreading_and_importance_are_sane() {
        let mut e = [0f32; EARS];
        e[10] = 1.;
        let s = spread(&e);
        assert!((db(s[11]) + 11.).abs() < 0.1 && (db(s[9]) + 25.).abs() < 0.1);
        let w = importance(&erb_bands(EARS, 30., 16000.));
        assert!((w.iter().sum::<f64>() - 1.).abs() < 1e-9);
        assert!(w[0] == 0. && w.iter().cloned().fold(0., f64::max) < 0.1);
    }
}
