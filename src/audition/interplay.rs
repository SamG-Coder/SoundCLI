//! Moments where parts get in each other's way: bass drum against bass, two
//! percussion parts landing apart, a backing voice taking over, reverberation
//! covering the next phrase, and layers piling up in one band.
use super::{
    balance::{Balance, GROUPS, is_voice},
    clock::Placed,
    dsp::{self, db, join, median, r, runs},
    rhythm::{self, FAST},
    settings,
    store::Table,
    voice::Phrase,
};
use anyhow::Result;
use rayon::prelude::*;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Span {
    pub start: f64,
    pub end: f64,
    /// Names of the parts involved, the one to act on first.
    pub parts: Vec<String>,
    /// Decibels unless stated otherwise.
    pub size: f64,
}
#[derive(Clone, Debug)]
pub struct Flam {
    pub a: String,
    pub b: String,
    pub pairs: usize,
    /// Typical distance from an attack in `a` to its partner in `b`, ms.
    pub median: f64,
    pub spread: f64,
    /// Share of partnered attacks far enough apart to be heard as two, and what
    /// would be left of it after moving one part by the median.
    pub share: f64,
    pub rest: f64,
    /// Clear examples, the clearest first: time of the attack in `a` and the
    /// distance of its partner, ms.
    pub worst: Vec<(f64, f64)>,
}
pub struct Interplay {
    /// One row per bass drum hit.
    pub kicks: Table,
    pub kick_name: Option<String>,
    pub covered_kicks: Vec<Span>,
    pub flams: Vec<Flam>,
    pub second_leads: Vec<Span>,
    pub washed: Vec<Span>,
    pub pileups: Vec<(String, Span)>,
    pub unled: Vec<Span>,
    pub summary: Value,
}

pub fn measure(parts: &[Arc<Placed>], b: &Balance, phrases: &[Phrase], start: f64, frames: usize, rate: u32, s: &settings::Balance) -> Result<Interplay> {
    let named = |f: &dyn Fn(&str) -> bool| (0..parts.len()).filter(|i| !b.wet[*i] && f(&b.roles[*i])).collect::<Vec<_>>();
    let (kicks, kick_name, covered_kicks) = kick_bass(parts, b, start, frames, rate, s)?;
    let beaters = named(&|r| r.contains("percussion") || r.contains("drum") || r.contains("kick"));
    let flams = flams(parts, &beaters, start, frames, rate, s)?;
    let mut second_leads = Vec::new();
    let mut washed = Vec::new();
    if let Some(lead) = b.lead {
        // Compare voices where words live, 250 Hz to 4 kHz.
        let voice = |i: usize| -> Vec<f64> { (0..b.level.rows()).map(|t| band_power(b, i, 3..7, t)).collect() };
        let own = voice(lead);
        let loud = dsp::percentile(&own.iter().map(|v| db(*v) as f32).collect::<Vec<_>>(), 0.9);
        let sings = |p: f64| db(p) > loud - 20.;
        for i in (0..parts.len()).filter(|i| *i != lead && !b.wet[*i] && is_voice(&b.roles[*i])) {
            let other = voice(i);
            let gap: Vec<f32> = own.iter().zip(&other).map(|(a, c)| if sings(*a) && sings(*c) { (db(*c) - db(*a)) as f32 } else { f32::NAN }).collect();
            let calm = smooth_known(&gap, 4);
            for (x, y) in join(runs(calm.iter().map(|v| *v as f64 > -s.double_lead_db)), 4, 10) {
                second_leads.push(Span {
                    start: b.level.time(x),
                    end: b.level.time(y),
                    parts: vec![b.names[i].clone(), b.names[lead].clone()],
                    size: median(&calm[x..y]),
                });
            }
        }
        let wet: Vec<usize> = (0..parts.len()).filter(|i| b.wet[*i]).collect();
        if !wet.is_empty() {
            for p in &phrases[1.min(phrases.len())..] {
                let at = b.level.row_at(p.start);
                if at < 4 || at + 6 > b.level.rows() {
                    continue;
                }
                let sum = |i: usize, a: usize, z: usize| (a..z).map(|t| band_power(b, i, 4..7, t)).sum::<f64>() / (z - a) as f64;
                // Reverberation already in the air just before the words begin.
                let before: Vec<f64> = wet.iter().map(|i| sum(*i, at - 3, at - 1)).collect();
                let air: f64 = before.iter().sum();
                // The first words at their own strength. A soft beginning alone
                // would make every phrase look covered.
                let mut first: Vec<f64> = (at..(at + 10).min(b.level.rows())).map(|t| band_power(b, lead, 4..7, t)).collect();
                first.sort_by(|x, y| y.total_cmp(x));
                first.truncate(5);
                let words = first.iter().sum::<f64>() / first.len() as f64;
                let margin = db(air) - db(words);
                if margin > -s.reverb_db && db(air) > -60. {
                    let top = (0..wet.len()).max_by(|x, y| before[*x].total_cmp(&before[*y])).unwrap();
                    washed.push(Span { start: p.start - 0.1, end: p.start + 0.25, parts: vec![b.names[wet[top]].clone(), b.names[lead].clone()], size: margin });
                }
            }
        }
    }
    let mut pileups = Vec::new();
    for (g, group) in GROUPS.iter().enumerate().take(5).skip(1) {
        let v = b.crowd.get(group.0);
        for (x, y) in join(runs(dsp::smooth(v, 10).iter().map(|c| *c >= 3.6)), 10, 30) {
            let mut who: Vec<(f64, String)> = (0..parts.len()).map(|i| ((x..y).map(|t| band_power(b, i, g..g + 1, t)).sum::<f64>(), b.names[i].clone())).collect();
            who.sort_by(|a, b| b.0.total_cmp(&a.0));
            pileups.push((
                group.0.to_string(),
                Span { start: b.level.time(x), end: b.level.time(y), parts: who.into_iter().take(4).map(|w| w.1).collect(), size: dsp::mean(&v[x..y]) },
            ));
        }
    }
    // Long stretches in which nothing stands forward.
    let top: Vec<f32> = (0..b.share.rows()).map(|t| b.share.columns.iter().map(|c| c.values[t]).fold(0f32, f32::max)).collect();
    let fair = 1.4 / parts.len().max(1) as f32;
    let calm = dsp::smooth(&top, 20);
    let unled = join(runs(calm.iter().map(|v| *v < fair)), 10, 60)
        .into_iter()
        .map(|(x, y)| Span { start: b.share.time(x), end: b.share.time(y), parts: Vec::new(), size: dsp::mean(&calm[x..y]) })
        .collect::<Vec<_>>();
    let span = |s: &Span| json!({"start": r(s.start, 2), "end": r(s.end, 2), "parts": s.parts, "db": r(s.size, 1)});
    let margins = kicks.get("margin");
    let near = kicks.get("bassAttack");
    let together = near.iter().filter(|v| v.abs() as f64 <= s.collision_ms).count();
    let summary = json!({
        "kick": kick_name.as_ref().map(|k| json!({
            "part": k, "hits": kicks.rows(),
            "medianMarginDb": r(median(margins), 1),
            "coveredHits": margins.iter().filter(|m| **m < 0.).count(),
            "attackWithBass": r(together as f64 / kicks.rows().max(1) as f64, 2),
            "meaning": "Margin is the hit's low band against all bass parts over its first 80 ms",
        })),
        "percussionTiming": flams.iter().map(|f| json!({"parts": [f.a, f.b], "partneredAttacks": f.pairs, "medianMs": r(f.median, 1), "spreadMs": r(f.spread, 1), "heardAsTwo": r(f.share, 2), "heardAsTwoAfterMoving": r(f.rest, 2),
            "worst": f.worst.iter().map(|w| json!({"at": r(w.0, 2), "ms": r(w.1, 0)})).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "backingAsSecondLead": second_leads.iter().map(span).collect::<Vec<_>>(),
        "reverbOverWords": washed.iter().map(span).collect::<Vec<_>>(),
        "pileups": pileups.iter().map(|(g, s)| json!({"band": g, "start": r(s.start, 2), "end": r(s.end, 2), "parts": s.parts, "averageCount": r(s.size, 1)})).collect::<Vec<_>>(),
        "noPartForward": unled.iter().map(|s| json!({"start": r(s.start, 2), "end": r(s.end, 2), "largestShare": r(s.size, 2)})).collect::<Vec<_>>(),
    });
    Ok(Interplay { kicks, kick_name, covered_kicks, flams, second_leads, washed, pileups, unled, summary })
}
fn band_power(b: &Balance, part: usize, groups: std::ops::Range<usize>, row: usize) -> f64 {
    groups.map(|g| dsp::power(b.bands.columns[part * GROUPS.len() + g].values[row] as f64)).sum()
}
/// Average over known neighbours. Unknown rows stay unknown.
fn smooth_known(v: &[f32], reach: usize) -> Vec<f32> {
    (0..v.len())
        .map(|i| {
            if v[i].is_nan() {
                return f32::NAN;
            }
            let near: Vec<f32> = v[i.saturating_sub(reach)..(i + reach + 1).min(v.len())].iter().copied().filter(|x| x.is_finite()).collect();
            dsp::mean(&near) as f32
        })
        .collect()
}

/// Attacks in the lowest octaves with their height in dB.
pub fn low_hits(env: &[f32]) -> Vec<(usize, f64)> {
    let level: Vec<f32> = env.iter().map(|v| db((*v as f64).powi(2)) as f32).collect();
    let loud = dsp::percentile(&level, 0.95);
    let mut out: Vec<(usize, f64)> = Vec::new();
    for i in 12..level.len().saturating_sub(10) {
        let rise = level[i + 3] - level[i - 5..=i].iter().fold(f32::MAX, |m, v| m.min(*v));
        let top = level[i..i + 10].iter().fold(-200f32, |m, v| m.max(*v));
        if rise >= 6. && top as f64 > loud - 14. && out.last().is_none_or(|l| i >= l.0 + 24) {
            // Step to where the rise begins.
            let mut k = i;
            while k + 1 < level.len() && k < i + 6 && level[k + 1] - level[k] < 1. {
                k += 1;
            }
            out.push((k, top as f64));
        }
    }
    out
}
fn kick_bass(parts: &[Arc<Placed>], b: &Balance, start: f64, frames: usize, rate: u32, s: &settings::Balance) -> Result<(Table, Option<String>, Vec<Span>)> {
    let find = |f: &dyn Fn(&str) -> bool| (0..parts.len()).filter(|i| !b.wet[*i] && f(&b.roles[*i])).collect::<Vec<_>>();
    let kick = find(&|r| r.contains("kick")).into_iter().chain(find(&|r| r.contains("drum"))).next();
    let bass = find(&|r| r.contains("bass"));
    let empty = Table::events("kicks", Vec::new());
    let Some(kick) = kick.filter(|_| !bass.is_empty()) else { return Ok((empty, None, Vec::new())) };
    // The part's gain in the low bands of the release.
    let gain = |i: usize| {
        let v: Vec<f64> = b.gains[i][..2].iter().copied().filter(|g| g.is_finite()).collect();
        if v.is_empty() { 1. } else { dsp::gain(v.iter().sum::<f64>() / v.len() as f64) }
    };
    let envelope = |i: usize| -> Result<Vec<f32>> {
        let g = gain(i) as f32;
        Ok(rhythm::band_envelope(&parts[i].mono(0, frames)?, rate as f64, 35., 130.).into_iter().map(|v| v * g).collect())
    };
    let low = std::iter::once(&kick).chain(&bass).copied().collect::<Vec<_>>().into_par_iter().map(envelope).collect::<Result<Vec<_>>>()?;
    let mut hits = low_hits(&low[0]);
    let height = |h: &(usize, f64)| low[0][h.0..(h.0 + 16).min(low[0].len())].iter().fold(0f32, |m, v| m.max(*v));
    // A hit that a fade holds far under its usual level is absent, not covered.
    let usual = dsp::percentile(&hits.iter().map(height).collect::<Vec<_>>(), 0.6);
    hits.retain(|h| height(h) as f64 > usual * 0.25);
    let attacks: Vec<f64> = low[1..].iter().flat_map(|e| low_hits(e)).map(|h| h.0 as f64 / FAST).collect();
    let row = |i: usize| -> (f64, f64, f64) {
        let t = i as f64 / FAST;
        let energy = |e: &Vec<f32>| e[i..(i + 16).min(e.len())].iter().map(|v| (*v as f64).powi(2)).sum::<f64>();
        let margin = db(energy(&low[0])) - db(low[1..].iter().map(energy).sum());
        let near = attacks.iter().map(|a| (a - t) * 1000.).min_by(|a, b| a.abs().total_cmp(&b.abs())).unwrap_or(f64::NAN);
        (start + t, margin, near)
    };
    let rows: Vec<_> = hits.iter().map(|h| row(h.0)).collect();
    let table = Table::events("kicks", rows.iter().map(|r| r.0).collect()).with("margin", "dB over bass", rows.iter().map(|r| r.1 as f32).collect()).with(
        "bassAttack",
        "ms after hit",
        rows.iter().map(|r| r.2 as f32).collect(),
    );
    // Runs of hits that the bass covers, not single notes.
    let covered = join(runs(rows.iter().map(|r| r.1 < -s.contest_db)), 1, 4)
        .into_iter()
        .map(|(x, y)| Span {
            start: rows[x].0,
            end: rows[y - 1].0 + 0.2,
            parts: std::iter::once(parts[kick].stem.name.clone()).chain(bass.iter().map(|i| parts[*i].stem.name.clone())).collect(),
            size: median(&rows[x..y].iter().map(|r| r.1 as f32).collect::<Vec<_>>()),
        })
        .collect();
    Ok((table, Some(parts[kick].stem.name.clone()), covered))
}

fn flams(parts: &[Arc<Placed>], beaters: &[usize], start: f64, frames: usize, rate: u32, s: &settings::Balance) -> Result<Vec<Flam>> {
    let attacks = beaters
        .par_iter()
        .map(|&i| -> Result<Vec<(f64, f64)>> {
            // Stems start before or after the mix, so cut them to it.
            let x = parts[i].read(0, frames)?.into_owned();
            let pcm = super::media::Pcm::from_frames(x, rate, 2);
            let curve = rhythm::curve(&pcm, start)?;
            Ok(rhythm::onsets(&pcm, &curve)?.into_iter().filter(|o| o.strength > 0.15).map(|o| (o.time, o.strength)).collect())
        })
        .collect::<Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for i in 0..beaters.len() {
        for j in i + 1..beaters.len() {
            let (a, b) = (&attacks[i], &attacks[j]);
            let nearest = |list: &[(f64, f64)], t: f64| {
                let k = list.partition_point(|o| o.0 < t);
                [k.checked_sub(1), Some(k)].into_iter().flatten().filter(|k| *k < list.len()).min_by(|x, y| (list[*x].0 - t).abs().total_cmp(&(list[*y].0 - t).abs()))
            };
            // Partners are the nearest attack to each other. Time, distance in
            // ms and the weaker strength of the two.
            let pairs: Vec<(f64, f64, f64)> = a
                .iter()
                .enumerate()
                .filter_map(|(n, &(t, own))| {
                    let k = nearest(b, t)?;
                    (nearest(a, b[k].0) == Some(n)).then_some((t, (b[k].0 - t) * 1000., own.min(b[k].1)))
                })
                .filter(|p| p.1.abs() <= 80.)
                .collect();
            if pairs.len() < 8 {
                continue;
            }
            let v: Vec<f32> = pairs.iter().map(|p| p.1 as f32).collect();
            let usual = median(&v);
            let wide = |g: f64| (s.flam_ms[0]..=s.flam_ms[1]).contains(&g.abs());
            let apart = |moved: f64| pairs.iter().filter(|p| wide(p.1 - moved)).count() as f64 / pairs.len() as f64;
            // Two notes that only happen to be near each other lie on either
            // side, so show the usual side.
            let mut worst: Vec<_> = pairs.iter().copied().filter(|p| wide(p.1) && (usual.abs() < 5. || p.1 * usual > 0.)).collect();
            // Strong attacks that are clearly apart make the best example.
            let clear = |p: &(f64, f64, f64)| p.2 * p.1.abs().min(2. * s.flam_ms[0]);
            worst.sort_by(|x, y| clear(y).total_cmp(&clear(x)));
            worst.truncate(8);
            out.push(Flam {
                a: parts[beaters[i]].stem.name.clone(),
                b: parts[beaters[j]].stem.name.clone(),
                pairs: pairs.len(),
                median: usual,
                spread: dsp::spread(&v),
                share: apart(0.),
                rest: apart(usual),
                worst: worst.into_iter().map(|w| (w.0, w.1)).collect(),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::{balance, clock::Stem, fixture::*, voice};
    fn part(name: &str, role: &str, wet: bool, x: Vec<f32>) -> Arc<Placed> {
        Arc::new(Placed { stem: serde_json::from_value::<Stem>(json!({"name":name,"role":role,"file":"x.wav","wet":wet})).unwrap(), offset: 0, pcm: both(&x) })
    }
    fn run(parts: &[Arc<Placed>]) -> Interplay {
        let n = parts[0].pcm.frames;
        let mut mix = vec![0f32; n];
        for p in parts {
            mix.iter_mut().zip(p.mono(0, n).unwrap()).for_each(|(a, b)| *a += b);
        }
        let mix = both(&mix);
        let s = settings::Balance::default();
        let b = balance::measure(&mix, parts, 0., &vec![0.; parts.len()], &s).unwrap();
        let phrases = b.lead.map_or(Vec::new(), |i| voice::measure(&parts[i].pcm, 0., 440., &Default::default()).unwrap().phrases);
        measure(parts, &b, &phrases, 0., n, RATE, &s).unwrap()
    }
    fn hits(at: &[f64], hz: f64, decay: f64, level: f64, seconds: f64) -> Vec<f32> {
        let mut x = vec![0f32; (seconds * RATE as f64) as usize];
        for (i, t) in at.iter().enumerate() {
            add(&mut x, &strike(hz, decay, level, i as u32 + 7), (t * RATE as f64) as usize);
        }
        x
    }

    #[test]
    fn a_bass_drum_under_heavy_bass_is_reported() {
        let at: Vec<f64> = (0..20).map(|i| 0.4 + i as f64 * 0.5).collect();
        let kick = hits(&at, 60., 0.08, 0.3, 11.);
        let quiet = run(&[part("kick", "kick", false, kick.clone()), part("bass", "bass", false, hits(&at, 90., 0.2, 0.05, 11.))]);
        assert_eq!(quiet.kicks.rows(), 20);
        assert!(quiet.covered_kicks.is_empty() && median(quiet.kicks.get("margin")) > 6., "{}", quiet.summary);
        assert!(median(quiet.kicks.get("bassAttack")).abs() < 8.);
        let heavy = run(&[part("kick", "kick", false, kick), part("bass", "bass", false, sine(80., 11., 0.6))]);
        assert_eq!(heavy.covered_kicks.len(), 1, "{}", heavy.summary);
    }

    #[test]
    fn late_percussion_reads_as_a_flam() {
        let at: Vec<f64> = (0..24).map(|i| 0.4 + i as f64 * 0.4).collect();
        let late: Vec<f64> = at.iter().map(|t| t + 0.028).collect();
        let box_hits = |t: &[f64]| hits(t, 190., 0.05, 0.4, 11.);
        let m = run(&[part("drums", "drums", false, hits(&at, 70., 0.06, 0.4, 11.)), part("congas", "percussion", false, box_hits(&late))]);
        assert!((m.flams[0].median - 28.).abs() < 3. && m.flams[0].share > 0.9, "{:?}", m.flams);
        // One move closes a steady distance.
        assert!(m.flams[0].rest < 0.1 && (m.flams[0].worst[0].1 - 28.).abs() < 3., "{:?}", m.flams);
        let m = run(&[part("drums", "drums", false, hits(&at, 70., 0.06, 0.4, 11.)), part("congas", "percussion", false, box_hits(&at))]);
        assert!(m.flams[0].share < 0.1, "{:?}", m.flams);
    }

    #[test]
    fn a_backing_voice_and_a_long_tail_can_take_over() {
        const V: [(f64, f64); 3] = [(600., 90.), (1400., 110.), (2700., 170.)];
        let sung = |t: f64| (0.5..2.).contains(&t) || (2.5..4.).contains(&t) || (5.5..7.5).contains(&t);
        let lead = voice(|t| if sung(t) { 200. } else { 0. }, 8., V, 0.3);
        let double = voice(|t| if (5.5..7.5).contains(&t) { 300. } else { 0. }, 8., V, 0.32);
        // A return that stays loud between the first two phrases.
        let mut wash = noise(8., 0.6, 3);
        wash.iter_mut().enumerate().for_each(|(i, v)| {
            if !(48000..121_000).contains(&i) {
                *v = 0.
            }
        });
        let m = run(&[part("lead", "lead-vocal", false, lead.clone()), part("double", "backing-vocal", false, double), part("hall", "reverb", true, wash.clone())]);
        assert_eq!(m.second_leads.len(), 1, "{}", m.summary);
        assert!((m.second_leads[0].start - 5.5).abs() < 0.2);
        assert_eq!(m.washed.len(), 1, "{}", m.summary);
        assert!((m.washed[0].start - 2.4).abs() < 0.1);
        // A phrase that swells from nothing above an ordinary tail is fine.
        let soft: Vec<f32> = lead.iter().enumerate().map(|(i, v)| v * ((i as f32 / RATE as f32 - 2.5) / 0.15).clamp(0., 1.)).collect();
        wash.iter_mut().for_each(|v| *v *= 0.12);
        let m = run(&[part("lead", "lead-vocal", false, soft), part("hall", "reverb", true, wash)]);
        assert!(m.washed.is_empty(), "{}", m.summary);
    }
}
