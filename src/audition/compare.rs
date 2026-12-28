//! Two versions of one production on a shared time axis: what became louder,
//! what changed its colour, what is new, and which findings came or went. Loudness is matched first, so louder never counts as
//! better.
use super::{
    charts::{self, Ctx, How, Lane},
    clock::{self, Placed, Stem},
    dsp::{self, Frame, Stft, db, gain, median, percentile, r},
    engine::{Analysis, slash},
    evidence,
    issues::{Class, Domain, Issue, Severity},
    media::{self, Pcm},
    paint::{self, Canvas, Color, DIM, SERIES, Sheet, diverging, sequential},
    query::{self, table},
    spectrum::{REGIONS, figures},
    store::Table,
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub const SCHEMA: &str = "soundcli/comparison/1";
/// Furthest start difference that is searched, seconds.
const REACH: f64 = 30.;
const N: usize = 4096;

/// How the candidate relates to the reference.
pub struct Fit {
    /// The candidate plays the same moment this much later, seconds.
    pub later: f64,
    pub agreement: f64,
    pub drift: f64,
    /// Gain that brings the reference to the candidate's level.
    pub gain: f64,
}
/// One row per second: level and colour change, and new or missing sound.
pub struct Change {
    pub rows: Table,
    /// Depth of what is left after subtracting the matched reference, dB.
    pub residual: f64,
    /// Difference of each region after the loudness match, dB.
    pub tone: Vec<f64>,
}

pub fn fit(reference: &Pcm, candidate: &Pcm) -> Result<Fit> {
    let stem: Stem = serde_json::from_value(json!({"name": "reference", "role": "mix", "file": "reference"}))?;
    let placed = Placed { stem, offset: 0, pcm: Pcm::from_frames(reference.read(0, reference.frames)?.into_owned(), reference.rate, reference.channels) };
    let found = clock::align(candidate, &placed, REACH)?.filter(|a| a.agreement > 0.3 && a.prominence > 6.);
    let a = found.context("The two files do not hold the same programme, or one starts more than half a minute later")?;
    let later = a.lag_ms / 1000.;
    let shift = (later * candidate.rate as f64).round() as isize;
    let (mut xy, mut yy) = (0f64, 1e-12f64);
    for at in (0..candidate.frames).step_by(1 << 18) {
        let n = (candidate.frames - at).min(1 << 18);
        let (c, q) = (candidate.read(at as isize, n)?, reference.read(at as isize - shift, n)?);
        for (c, q) in c.iter().zip(q.iter()) {
            for k in 0..2 {
                xy += c[k] as f64 * q[k] as f64;
                yy += (q[k] as f64).powi(2);
            }
        }
    }
    Ok(Fit { later, agreement: a.agreement, drift: a.drift_ms_per_minute, gain: xy / yy })
}
/// Measure the change second by second. Coherence between the two versions
/// tells a level change, which keeps the same wave, from new or missing sound.
pub fn change(reference: &Pcm, candidate: &Pcm, f: &Fit, loud: f64) -> Result<Change> {
    let rate = candidate.rate;
    let shift = (f.later * rate as f64).round() as isize;
    let seconds = candidate.frames.div_ceil(rate as usize);
    let stft = Stft::new(N);
    let bins: Vec<Option<usize>> = (0..stft.half()).map(|k| REGIONS.iter().position(|b| (b.1..b.2).contains(&stft.hz(k, rate)))).collect();
    struct Row {
        c: Vec<f64>,
        q: Vec<f64>,
        cross: Vec<[f64; 2]>,
        rest: f64,
        own: f64,
    }
    let rows = (0..seconds)
        .into_par_iter()
        .map(|s| -> Result<Row> {
            let from = (s * rate as usize) as isize;
            let n = rate as usize;
            // Follow a different clock from second to second.
            let away = (s as f64 + 0.5 - 0.5 * candidate.seconds()) / 60. * f.drift / 1000.;
            let shift = shift + if f.drift.abs() < 0.5 { 0 } else { (away * rate as f64).round() as isize };
            let (x, y) = (candidate.read(from - N as isize / 2, n + N)?, reference.read(from - shift - N as isize / 2, n + N)?);
            let mut row = Row { c: vec![0.; REGIONS.len()], q: vec![0.; REGIONS.len()], cross: vec![[0.; 2]; REGIONS.len()], rest: 0., own: 0. };
            let (mut wx, mut wy) = (stft.work(), stft.work());
            for at in (0..n).step_by(N / 2) {
                stft.run(&x[at..at + N], &mut wx);
                stft.run(&y[at..at + N], &mut wy);
                for (k, b) in bins.iter().enumerate() {
                    let Some(b) = b else { continue };
                    let (p, q) = (stft.bin(&wx, k), stft.bin(&wy, k));
                    for (u, v) in [(p.left, q.left), (p.right, q.right)] {
                        row.c[*b] += u.norm_sqr() as f64;
                        row.q[*b] += v.norm_sqr() as f64;
                        let z = u * v.conj();
                        row.cross[*b][0] += z.re as f64;
                        row.cross[*b][1] += z.im as f64;
                    }
                }
            }
            for i in N / 2..N / 2 + n {
                for k in 0..2 {
                    row.own += (x[i][k] as f64).powi(2);
                    row.rest += (x[i][k] as f64 - f.gain * y[i][k] as f64).powi(2);
                }
            }
            Ok(row)
        })
        .collect::<Result<Vec<_>>>()?;
    let quiet = 1e-7 * rate as f64;
    let mut t = Table::new("change", 0., 1.);
    t.push("residual", "dB", rows.iter().map(|r| if r.own < quiet { f32::NAN } else { db(r.rest / r.own) as f32 }).collect());
    for (b, g) in REGIONS.iter().enumerate().skip(1) {
        let floor = rows.iter().map(|r| r.c[b].max(r.q[b])).fold(0f64, f64::max) * 1e-5;
        t.push(format!("level {}", g.0), "dB", rows.iter().map(|r| if r.c[b].min(r.q[b]) < floor { f32::NAN } else { (db(r.c[b] / r.q[b]) - loud) as f32 }).collect());
        t.push(
            format!("new {}", g.0),
            "share",
            rows.iter()
                .map(|r| {
                    if r.c[b].max(r.q[b]) < floor {
                        f32::NAN
                    } else {
                        (1. - (r.cross[b][0].powi(2) + r.cross[b][1].powi(2)) / (r.c[b] * r.q[b]).max(1e-30)).clamp(0., 1.) as f32
                    }
                })
                .collect(),
        );
    }
    let sum = |f: &dyn Fn(&Row) -> f64| rows.iter().map(f).sum::<f64>();
    Ok(Change {
        residual: db(sum(&|r| r.rest) / sum(&|r| r.own).max(1e-12)),
        tone: (1..REGIONS.len()).map(|b| db(sum(&|r| r.c[b]) / sum(&|r| r.q[b]).max(1e-12)) - loud).collect(),
        rows: t,
    })
}

/// Pair findings that describe the same thing in both versions.
fn pair<'a>(reference: &'a [Issue], candidate: &'a [Issue], later: f64) -> (Vec<(&'a Issue, &'a Issue)>, Vec<&'a Issue>, Vec<&'a Issue>) {
    let open = |list: &'a [Issue]| -> Vec<&'a Issue> { list.iter().filter(|i| !matches!(i.class, Class::IntentionalEffect | Class::InsufficientEvidence)).collect() };
    let (mut old, new) = (open(reference), open(candidate));
    let (mut both, mut fresh) = (Vec::new(), Vec::new());
    for c in new {
        let long = c.end_seconds - c.start_seconds;
        let near = |o: &&Issue| -> Option<f64> {
            if o.category != c.category
                || (!o.affected_tracks.is_empty() && !c.affected_tracks.is_empty() && !o.affected_tracks.iter().any(|t| c.affected_tracks.contains(t)))
            {
                return None;
            }
            let part = |i: &Issue| i.measurement.get("part").cloned();
            if part(o) != part(c) {
                return None;
            }
            let apart = (o.peak_seconds + later - c.peak_seconds).abs();
            (long > 30. || !c.occurrences.is_empty() || apart < 1f64.max(0.5 * long)).then_some(apart)
        };
        let best = old.iter().enumerate().filter_map(|(k, o)| Some((near(o)?, k))).min_by(|a, b| a.0.total_cmp(&b.0));
        match best {
            Some((_, k)) => both.push((old.remove(k), c)),
            None => fresh.push(c),
        }
    }
    (both, old, fresh)
}

/// Parts made from the same file at the same place in both versions.
fn shared(a: &Analysis, b: &Analysis) -> Vec<String> {
    let of = |x: &Analysis| -> Vec<(String, Value, Value)> {
        let at = x.data("stems")["placement"].clone();
        x.layout
            .iter()
            .flat_map(|l| &l.stems)
            .map(|s| {
                let place = at.as_array().into_iter().flatten().find(|p| p["name"] == s.name).map_or(Value::Null, |p| p["offsetSamples"].clone());
                (s.name.clone(), x.head["sources"][&s.file].clone(), place)
            })
            .collect()
    };
    let other = of(b);
    of(a).into_iter().filter(|s| s.1.is_string() && other.contains(s)).map(|s| s.0).collect()
}
fn from_parts(i: &Issue, same: &[String]) -> bool {
    (i.domain == Domain::Voice || ["two-tunings", "percussion-flam"].contains(&i.category.as_str()))
        && !i.affected_tracks.is_empty()
        && i.affected_tracks.iter().all(|t| t.split(" + ").all(|p| same.iter().any(|s| s == p)))
}

pub fn folder(reference: &Analysis, candidate: &Analysis) -> PathBuf {
    let tail = |a: &Analysis| a.id.rsplit('-').next().unwrap_or("").to_string();
    let name = candidate.id.rsplit_once('-').map_or(candidate.id.as_str(), |n| n.0);
    Path::new(super::stage::ROOT).join("comparisons").join(format!("{name}-{}-against-{}", tail(candidate), tail(reference)))
}
struct Pair<'a> {
    a: &'a Analysis,
    b: &'a Analysis,
    fit: Fit,
    /// Loudness of the candidate minus the reference, LU.
    loud: f64,
}
impl Pair<'_> {
    /// Same readings of both versions for one stretch of the candidate.
    fn readings(&self, start: f64, end: f64) -> Vec<(&'static str, &'static str, f64, f64, Option<bool>)> {
        let (p, q) = ((start - self.fit.later).max(0.), end - self.fit.later);
        let read = |f: &dyn Fn(&Analysis, f64, f64) -> f64| (f(self.a, p, q), f(self.b, start, end));
        let cut = |a: &Analysis, stage: &str, t: &str, c: &str, s: f64, e: f64, how: fn(&[f32]) -> f64| {
            table(a, stage, t).map_or(f64::NAN, |t| t.find(c).map_or(f64::NAN, |v| how(&v[query::rows(&t, s, e)])))
        };
        let top = |v: &[f32]| percentile(v, 1.);
        let mut out = Vec::new();
        let mut add = |name, unit, f: &dyn Fn(&Analysis, f64, f64) -> f64, better: Option<bool>| {
            let (x, y) = read(f);
            if x.is_finite() && y.is_finite() {
                // `better` is true when a higher value is better.
                out.push((name, unit, x, y, better));
            }
        };
        // The whole file has a gated value of its own.
        let whole = start <= 0. && end >= query::end(self.b) - 1e-6;
        add(
            "loudness",
            "LUFS",
            &|a, s, e| {
                if whole {
                    a.data("sound")["levels"]["integratedLufs"].as_f64().unwrap_or(f64::NAN)
                } else {
                    table(a, "sound", "levels").map_or(f64::NAN, |t| query::loudness(&t, s, e))
                }
            },
            None,
        );
        add("true peak", "dBTP", &|a, s, e| cut(a, "sound", "levels", "truePeak", s, e, top), None);
        add("crest", "dB", &|a, s, e| cut(a, "sound", "loudness", "crest", s, e, median), None);
        add("loss in mono", "dB", &|a, s, e| table(a, "sound", "levels").map_or(f64::NAN, |t| query::mono_loss(&t, s, e)), Some(false));
        add("largest loss in mono over 0.1 s", "dB", &|a, s, e| table(a, "sound", "levels").map_or(f64::NAN, |t| sharp_loss(&t, s, e)), Some(false));
        add("stereo width", "share", &|a, s, e| cut(a, "sound", "image", "sideShare", s, e, median), None);
        add("brightness", "Hz", &|a, s, e| cut(a, "sound", "tone", "centroid", s, e, median), None);
        add(
            "lead heard clearly",
            "share",
            &|a, s, e| {
                let (Some((name, on)), Some(t)) = (query::singing(a), table(a, "stems", "partClarity")) else { return f64::NAN };
                let v: Vec<f32> = query::rows(&t, s, e).filter(|i| on[*i]).map(|i| t.get(&name)[i]).collect();
                if v.len() < 10 { f64::NAN } else { median(&v) }
            },
            Some(true),
        );
        out
    }
}
/// Compare two finished auditions and store the result.
pub fn run(a: &Analysis, b: &Analysis) -> Result<Value> {
    ensure!(a.id != b.id, "Choose two different versions");
    let load = |x: &Analysis| media::open(&x.path(), Some(48000)).map(|v| v.1);
    let (x, y) = rayon::join(|| load(a), || load(b));
    let (x, y) = (x?, y?);
    let level = |x: &Analysis| x.data("sound")["levels"]["integratedLufs"].as_f64().unwrap_or(f64::NAN);
    let loud = level(b) - level(a);
    let fit = fit(&x, &y)?;
    let change = change(&x, &y, &fit, loud)?;
    let p = Pair { a, b, fit, loud };
    let end = query::end(b);
    let dir = folder(a, b);
    std::fs::create_dir_all(&dir)?;
    change.rows.csv(&dir.join("change-per-second.csv"))?;
    let (both, mut gone, mut fresh) = pair(&a.issues, &b.issues, p.fit.later);
    // A reading taken from stems alone cannot change while the stems stay the
    // same files. It only crossed its limit.
    let same = shared(a, b);
    let mut edge = Vec::new();
    for list in [&mut gone, &mut fresh] {
        list.retain(|i| {
            let keep = !from_parts(i, &same);
            if !keep {
                edge.push(*i);
            }
            keep
        });
    }
    let row = |v: (&str, &str, f64, f64, Option<bool>)| {
        let places = if v.1 == "Hz" { 0 } else { 2 };
        let moved = v.3 - v.2;
        let mut o = json!({"reading": v.0, "unit": v.1, "before": r(v.2, places), "after": r(v.3, places), "change": r(moved, places)});
        if let Some(up) = v.4.filter(|_| moved.abs() > 0.05 * v.2.abs().max(0.02)) {
            o["verdict"] = json!(if (moved > 0.) == up { "better" } else { "worse" });
        }
        o
    };
    // What a listener could notice at all.
    let noticed = |v: &(&str, &str, f64, f64, Option<bool>)| {
        (v.3 - v.2).abs()
            >= match v.1 {
                "Hz" => 0.05 * v.2,
                "share" => 0.03,
                _ => 0.3,
            }
    };
    // How much a stretch changed: sound left over, plus colour.
    let moved = |s: f64, e: f64| -> (f64, f64) {
        let v = &change.rows.get("residual")[change.rows.range(s, e)];
        let colour: Vec<f32> = REGIONS.iter().skip(1).map(|b| median(&change.rows.get(&format!("level {}", b.0))[change.rows.range(s, e)]).abs() as f32).collect();
        (query::energy(v), dsp::mean(&colour))
    };
    let mut sections: Vec<Value> = b
        .sections()
        .iter()
        .filter(|s| s.end - s.start > 0.5)
        .map(|s| {
            let (rest, colour) = moved(s.start, s.end);
            json!({"name": s.name, "start": r(s.start, 2), "end": r(s.end, 2), "leftAfterMatchingDb": r(rest, 1), "averageToneChangeDb": r(colour, 2), "readings": p.readings(s.start, s.end).into_iter().filter(noticed).map(row).collect::<Vec<_>>()})
        })
        .collect();
    sections.sort_by(|x, y| y["leftAfterMatchingDb"].as_f64().unwrap_or(-200.).total_cmp(&x["leftAfterMatchingDb"].as_f64().unwrap_or(-200.)));
    let rest = change.rows.get("residual");
    let mut order: Vec<usize> =
        (0..rest.len()).filter(|i| rest[*i].is_finite() && query::loudness(&table(b, "sound", "levels").unwrap(), *i as f64, *i as f64 + 1.) > level(b) - 15.).collect();
    order.sort_by(|i, j| rest[*j].total_cmp(&rest[*i]));
    let short = |i: &Issue| query::brief(i);
    let mut out = json!({
        "schema": SCHEMA, "before": {"audition": a.id, "file": a.head["file"]["name"], "seconds": r(query::end(a), 3)}, "after": {"audition": b.id, "file": b.head["file"]["name"], "seconds": r(end, 3)},
        "alignment": {"laterMs": r(p.fit.later * 1000., 3), "agreement": r(p.fit.agreement, 2), "driftMsPerMinute": r(p.fit.drift, 3),
            "note": if p.fit.drift.abs() < 0.5 { "Both run at the same speed".to_string() } else { format!("The second version runs {:.3}% {}. Fine detail cannot be matched while the speeds differ", p.fit.drift.abs() / 600., if p.fit.drift > 0. { "slower" } else { "faster" }) }},
        "loudness": {"louderLu": r(p.loud, 2), "matched": "All tone and difference readings are taken after matching loudness"},
        "sound": {
            "leftAfterMatchingDb": r(change.residual, 1), "meaning": "What remains when the first version is subtracted from the second at equal loudness. Below about -30 dB the two hold the same mix",
            "toneChangeDb": REGIONS.iter().skip(1).zip(&change.tone).map(|(b, v)| (b.0.to_string(), r(*v, 2))).collect::<Map<_, _>>(),
            "newOrMissingShare": REGIONS.iter().skip(1).map(|b| (b.0.to_string(), r(median(change.rows.get(&format!("new {}", b.0))), 3))).collect::<Map<_, _>>(),
        },
        "overall": p.readings(0., end).into_iter().map(row).collect::<Vec<_>>(),
        "sectionsByChange": sections,
        "secondsWithMostChange": order.iter().take(8).map(|i| json!({"start": i, "end": i + 1, "leftAfterMatchingDb": r(rest[*i] as f64, 1)})).collect::<Vec<_>>(),
        "findings": {
            "resolved": gone.iter().map(|i| short(i)).collect::<Vec<_>>(), "introduced": fresh.iter().map(|i| short(i)).collect::<Vec<_>>(),
            "remaining": both.len(),
            "moved": both.iter().filter(|(o, c)| (o.score - c.score).abs() >= 0.05).take(12).map(|(o, c)| json!({"id": c.id, "was": o.id, "summary": c.summary, "score": [r(o.score, 2), r(c.score, 2)]})).collect::<Vec<_>>(),
            "atTheirLimit": edge.iter().map(|i| short(i)).collect::<Vec<_>>(),
            "note": "Resolved findings are listed in the first version only, introduced ones in the second only. One close to its limit can come or go without an audible difference. Those at their limit come from stems that are the same files in both versions",
        },
        "folder": slash(&dir),
    });
    let image = dir.join("comparison.png");
    sheet(&p, &change, &gone, &fresh)?.save(&image)?;
    out["picture"] = json!(slash(&image));
    crate::files::write(dir.join("comparison.json"), &out)?;
    Ok(out)
}

/// Moving average over the known values around each known value.
fn calm(v: &[f32], radius: usize) -> Vec<f32> {
    (0..v.len())
        .map(|i| {
            let near: Vec<f32> = v[i.saturating_sub(radius)..(i + radius + 1).min(v.len())].iter().copied().filter(|x| x.is_finite()).collect();
            if v[i].is_finite() { dsp::mean(&near) as f32 } else { f32::NAN }
        })
        .collect()
}
/// Largest level lost in mono over a tenth of a second, away from silence.
fn sharp_loss(t: &Table, start: f64, end: f64) -> f64 {
    let each = (0.1 / t.step).round().max(1.) as usize;
    let at = query::rows(t, start, end);
    at.step_by(each / 2 + 1)
        .map(|i| (t.time(i), t.time(i) + 0.1))
        .filter(|(a, b)| *b <= end + 1e-6 && query::loudness(t, *a, *b) > -45.)
        .map(|(a, b)| query::mono_loss(t, a, b))
        .filter(|v| v.is_finite())
        .fold(f64::NAN, f64::max)
}

fn sheet(p: &Pair, change: &Change, gone: &[&Issue], fresh: &[&Issue]) -> Result<Canvas> {
    const OLD: Color = SERIES[1];
    const NEW: Color = SERIES[0];
    let end = query::end(p.b);
    let bands: Vec<&(&str, f64, f64)> = REGIONS.iter().skip(1).collect();
    let mut heights = vec![130, bands.len() as i32 * 22, bands.len() as i32 * 22, 92, 92];
    let lead = query::singing(p.a).is_some() && query::singing(p.b).is_some();
    if lead {
        heights.push(92);
    }
    heights.push(60);
    let name = |a: &Analysis| a.head["file"]["name"].as_str().unwrap_or("").to_string();
    let mut s = Sheet::new(1920, &heights, "Comparison at equal loudness", &format!("{} before, {} after", name(p.a), name(p.b)), 0., end)?;
    s.marks(p.b.sections().into_iter().map(|v| (v.start, v.name)).collect());
    let n = (s.c.size().0 - paint::LEFT - paint::RIGHT) as usize;
    let both = |t: &str, c: &str, how: How| -> Option<[Vec<f32>; 2]> {
        Some([charts::columns(&*table(p.a, "sound", t)?, c, -p.fit.later, end - p.fit.later, n, how), charts::columns(&*table(p.b, "sound", t)?, c, 0., end, n, how)])
    };
    let names = [("before", OLD), ("after", NEW)];
    let two = |s: &mut Sheet, title: &str, note: &str, h: i32, v: [Vec<f32>; 2], lo: f64, hi: f64, digits: usize| {
        let q = s.lane(title, note, h, lo, hi);
        s.scale(&q, 4, |v| format!("{v:.digits$}"));
        s.curve(&q, &v[0], OLD, 2.);
        s.curve(&q, &v[1], NEW, 2.);
        s.legend(&q, &names);
    };
    if let Some(mut v) = both("loudness", "shortTerm", How::Mean) {
        v[0].iter_mut().for_each(|x| *x += p.loud as f32);
        let top = percentile(&v[1], 1.);
        two(
            &mut s,
            "Loudness",
            &if p.loud.abs() < 0.05 {
                "Short-term LUFS. Both versions are equally loud".to_string()
            } else {
                format!("Short-term LUFS. The first version is moved by {:+.1} LU to match", p.loud)
            },
            130,
            v,
            (top - 22.).floor(),
            (top + 2.).ceil(),
            0,
        );
    }
    let labels: Vec<String> = bands.iter().rev().map(|b| figures(b)).collect();
    let row = |kind: &str, i: usize| charts::columns(&change.rows, &format!("{kind} {}", bands[bands.len() - 1 - i].0), 0., end, n, How::Mean);
    charts::rows_lane(
        &mut s,
        "Change of tone",
        "Level of each band against the first version, at equal loudness",
        &labels,
        22,
        |i| row("level", i).iter().map(|v| v / 6.).collect(),
        diverging,
        -1.,
        ["6 dB less", "6 dB more"],
    );
    charts::rows_lane(
        &mut s,
        "New or missing sound",
        "Share of each band that is not the same wave in both versions",
        &labels,
        22,
        |i| row("new", i),
        sequential,
        0.,
        ["same", "all different"],
    );
    let loss = |a: &Analysis, by: f64| -> Vec<f32> {
        let Some(t) = table(a, "sound", "levels") else { return vec![f32::NAN; n] };
        (0..n)
            .map(|i| {
                let c = end * (i as f64 + 0.5) / n as f64 - by;
                if query::loudness(&t, c - 0.1, c + 0.1) > -50. { query::mono_loss(&t, c - 0.1, c + 0.1) as f32 } else { f32::NAN }
            })
            .collect()
    };
    two(&mut s, "Loss in mono", "dB lost on one speaker", 92, [loss(p.a, p.fit.later), loss(p.b, 0.)], 0., 6., 0);
    if let Some(v) = both("image", "sideShare", How::Median) {
        two(&mut s, "Stereo width", "Share of energy that differs between the channels", 92, v, 0., 0.6, 1);
    }
    if lead {
        let heard = |a: &Analysis, by: f64| -> Vec<f32> {
            let (Some((name, on)), Some(t)) = (query::singing(a), table(a, "stems", "partClarity")) else { return vec![f32::NAN; n] };
            let own = Table::new("lead", t.start, t.step).with(
                "v",
                "",
                calm(&t.get(&name).iter().zip(&on).map(|(v, k)| if *k { *v } else { f32::NAN }).collect::<Vec<_>>(), 10),
            );
            charts::columns(&own, "v", -by, end - by, n, How::Median)
        };
        two(
            &mut s,
            "Lead heard clearly",
            "Share of the voice that stands clear of the other parts, one-second average",
            92,
            [heard(p.a, p.fit.later), heard(p.b, 0.)],
            0.,
            1.,
            2,
        );
    }
    let q = s.lane("Findings", "Above: gone. Below: new", 60, 0., 2.);
    for (row, list, by) in [(1.5, gone, p.fit.later), (0.5, fresh, 0.)] {
        for i in list.iter().filter(|i| i.end_seconds - i.start_seconds < 0.6 * end && i.peak_seconds + by >= 0. && i.peak_seconds + by <= end) {
            let c = if row > 1. { paint::GOOD } else { charts::severity_color(i.severity) };
            s.c.dot(q.px(i.peak_seconds + by), q.py(row), c, if i.severity >= Severity::Medium { 10. } else { 7. });
        }
    }
    s.legend(&q, &[("gone", paint::GOOD), ("new, medium", paint::WARNING), ("new, low", DIM)]);
    Ok(s.finish())
}

/// The original, the corrected version and their difference for one moment.
pub fn excerpt(a: &Analysis, b: &Analysis, start: f64, end: f64) -> Result<Value> {
    ensure!(end > start && end - start <= 60., "Choose a range of up to one minute");
    let load = |x: &Analysis| media::open(&x.path(), Some(48000)).map(|v| v.1);
    let (x, y) = rayon::join(|| load(a), || load(b));
    let (x, y) = (x?, y?);
    let fit = fit(&x, &y)?;
    let rate = 48000f64;
    let n = ((end - start) * rate) as usize;
    let at = ((start - b.clock.audio_start) * rate).round() as isize;
    let new: Vec<Frame> = y.read(at, n)?.into_owned();
    let old: Vec<Frame> = x.read(at - (fit.later * rate).round() as isize, n)?.into_owned();
    let step = evidence::loudness(&new, 48000) - evidence::loudness(&old, 48000);
    let peak = old.iter().flatten().fold(0f32, |m, v| m.max(v.abs())) as f64;
    let same = gain(step).min(0.98 / peak.max(1e-9)) as f32;
    let matched: Vec<Frame> = old.iter().map(|v| v.map(|s| s * same)).collect();
    // The gain of this excerpt alone removes every plain level change.
    let (xy, yy) =
        new.iter().zip(&old).flat_map(|(p, q)| [(p[0], q[0]), (p[1], q[1])]).fold((0f64, 1e-12f64), |s, (p, q)| (s.0 + p as f64 * q as f64, s.1 + (q as f64).powi(2)));
    let g = (xy / yy) as f32;
    let apart: Vec<Frame> = new.iter().zip(&old).map(|(p, q)| [p[0] - g * q[0], p[1] - g * q[1]]).collect();
    let energy = |v: &[Frame]| v.iter().flatten().map(|s| (*s as f64).powi(2)).sum::<f64>();
    let mut ab = matched.clone();
    ab.extend(std::iter::repeat_n([0f32; 2], 24000));
    ab.extend_from_slice(&new);
    let dir = folder(a, b).join(format!("{start:.2}-{end:.2}"));
    let mut files = Vec::new();
    for (name, v, about) in [
        ("before.wav", &old, "The first version as it is"),
        ("after.wav", &new, "The second version as it is"),
        ("difference.wav", &apart, "What differs beyond level"),
        ("ab.wav", &ab, "Before, then after, at equal loudness"),
    ] {
        media::save_wav(&dir.join(name), v, 48000)?;
        files.push(json!({"name": name, "path": slash(&dir.join(name)), "about": about}));
    }
    // Half a second around the excerpt keeps the spectrograms free of edges.
    let more = 24000;
    let far = |p: &Pcm, at: isize| -> Result<Vec<Frame>> { Ok(p.read(at - more as isize, n + 2 * more)?.into_owned()) };
    let (wide, base) = (far(&y, at)?, far(&x, at - (fit.later * rate).round() as isize)?);
    let left = energy(&apart);
    let between: Vec<Frame> = wide.iter().zip(&base).map(|(p, q)| [p[0] - g * q[0], p[1] - g * q[1]]).collect();
    let own = [base, between].map(|v| Pcm::from_frames(v, 48000, 2));
    let mut ctx = Ctx::new(b, Some(&y));
    ctx.extra = vec![("Before".into(), &own[0], start - 0.5), ("Difference".into(), &own[1], start - 0.5)];
    let lanes =
        [Lane::Wave, Lane::Extra(0), Lane::Extra(1), Lane::Spectrogram(30., 16000.), Lane::ExtraSpectrogram(0, 30., 16000.), Lane::ExtraSpectrogram(1, 30., 16000.)];
    let image = dir.join("sheet.png");
    charts::sheet(
        &ctx,
        &lanes,
        &format!("Before and after, {}", query::when(start, end)),
        "The first waveform and spectrogram belong to the version after the change",
        start,
        end,
    )?
    .save(&image)?;
    let out = json!({
        "schema": SCHEMA, "before": a.id, "after": b.id, "start": start, "end": end, "louderLu": r(step, 2),
        "leftAfterMatchingDb": r(db(left / energy(&new).max(1e-12)), 1), "files": files, "picture": slash(&image), "audio": slash(&dir.join("ab.wav")), "folder": slash(&dir),
    });
    crate::files::write(dir.join("excerpt.json"), &out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn song(seconds: f64) -> Vec<Frame> {
        let n = crate::audition::fixture::noise(seconds, 1., 5);
        n.iter()
            .enumerate()
            .map(|(i, v)| {
                let t = i as f64 / 48000.;
                let a = (0.35 * (std::f64::consts::TAU * (110. + 40. * (t * 0.7).sin()) * t).sin()) as f32 * (0.3 + 0.7 * ((t * 2.).fract() < 0.4) as u8 as f32);
                [a + 0.05 * v, a - 0.05 * v]
            })
            .collect()
    }
    #[test]
    fn a_later_louder_copy_is_recognised_as_the_same_mix() {
        let x = song(24.);
        let late: Vec<Frame> = std::iter::repeat_n([0f32; 2], 12_345).chain(x.iter().map(|v| v.map(|s| s * 1.2589))).collect();
        let (a, b) = (Pcm::from_frames(x, 48000, 2), Pcm::from_frames(late, 48000, 2));
        let f = fit(&a, &b).unwrap();
        assert!((f.later - 12_345. / 48000.).abs() < 2e-5 && (f.gain - 1.2589).abs() < 0.001, "{} {}", f.later, f.gain);
        let c = change(&a, &b, &f, 2.).unwrap();
        assert!(c.residual < -60., "{}", c.residual);
        assert!(c.tone.iter().all(|v| v.abs() < 0.05), "{:?}", c.tone);
    }
    #[test]
    fn a_new_part_and_a_filter_are_told_apart() {
        let x = song(24.);
        // The second half gains an unrelated tone at 3 kHz.
        let y: Vec<Frame> = x
            .iter()
            .enumerate()
            .map(|(i, v)| {
                if i < 12 * 48000 {
                    *v
                } else {
                    let s = (0.05 * (std::f64::consts::TAU * 3000. * i as f64 / 48000.).sin()) as f32;
                    [v[0] + s, v[1] + s]
                }
            })
            .collect();
        let (a, b) = (Pcm::from_frames(x.clone(), 48000, 2), Pcm::from_frames(y, 48000, 2));
        let f = Fit { later: 0., agreement: 1., drift: 0., gain: 1. };
        let c = change(&a, &b, &f, 0.).unwrap();
        let new = c.rows.get("new upperMids");
        assert!(new[3] < 0.01 && new[18] > 0.8, "{} {}", new[3], new[18]);
        // The same tone stays the same wave when only its level moves.
        let z: Vec<Frame> = b.read(0, b.frames).unwrap().iter().map(|v| v.map(|s| s * 0.5)).collect();
        let c = change(&b, &Pcm::from_frames(z, 48000, 2), &Fit { gain: 0.5, ..f }, 0.).unwrap();
        assert!(c.rows.get("new upperMids")[18] < 0.01 && (c.rows.get("level upperMids")[18] + 6.02).abs() < 0.05);
    }
    #[test]
    fn findings_are_paired_by_kind_place_and_part() {
        let make = |c: &str, at: f64, who: &str| Issue::new(c, Domain::Balance, Class::ArtisticIssue, at, at + 0.4).tracks([who]);
        let old = [make("lead-covered", 10., "lead"), make("pile-up", 30., "pad"), make("kick-covered", 50., "drum")];
        let new = [make("lead-covered", 10.8, "lead"), make("pile-up", 60., "pad")];
        let (both, gone, fresh) = pair(&old, &new, 0.5);
        assert!(both.len() == 1 && gone.len() == 2 && fresh.len() == 1 && fresh[0].category == "pile-up");
        let same = ["lead".to_string(), "voice hall".to_string()];
        let voice = |who: &str| Issue::new("voice-change", Domain::Voice, Class::MeasuredAnomaly, 1., 2.).tracks([who]);
        assert!(from_parts(&voice("lead + voice hall"), &same) && !from_parts(&voice("mix"), &same) && !from_parts(&new[0], &same));
    }
}
