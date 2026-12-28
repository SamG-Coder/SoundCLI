//! Answers about a finished audition, read from its stored tables. Results
//! stay small: a caller asks for the song, then a section, then a second, and
//! only sees rows for a range it names.
use super::{
    balance::{self, GROUPS},
    clock::timecode,
    dsp::{self, db, join, median, percentile, power, r, runs},
    engine::Analysis,
    issues::{Class, Domain, Issue, KINDS, Kind},
    levels,
    spectrum::REGIONS,
    store::Table,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, ops::Range, sync::Arc};

pub fn table(a: &Analysis, stage: &str, name: &str) -> Option<Arc<Table>> {
    a.stage(stage)?.table(name).ok()
}
/// Rows under a time range. A range shorter than one row reads that row.
pub fn rows(t: &Table, start: f64, end: f64) -> Range<usize> {
    let v = t.range(start, end);
    if v.is_empty() && t.rows() > 0 && start >= t.time(0) && start <= t.time(t.rows() - 1) + t.step.max(0.05) {
        let i = t.row_at(start);
        return i..i + 1;
    }
    v
}
fn cut<'t>(t: &'t Table, column: &str, start: f64, end: f64) -> &'t [f32] {
    t.find(column).map_or(&[], |v| &v[rows(t, start, end)])
}
/// Average of decibel rows as power.
pub fn energy(v: &[f32]) -> f64 {
    let (mut sum, mut n) = (0., 0usize);
    for x in v.iter().filter(|x| x.is_finite()) {
        sum += power(*x as f64);
        n += 1;
    }
    if n == 0 { f64::NAN } else { db(sum / n as f64) }
}
fn highest(v: &[f32]) -> f64 {
    v.iter().copied().filter(|x| x.is_finite()).fold(f64::NAN, |m, x| m.max(x as f64))
}
/// Level lost when the range is played in mono, dB.
pub fn mono_loss(t: &Table, start: f64, end: f64) -> f64 {
    let (l, q, c) = (cut(t, "rmsL", start, end), cut(t, "rmsR", start, end), cut(t, "correlation", start, end));
    let (mut a, mut b, mut x) = (0., 0., 0.);
    for i in 0..l.len() {
        let (p, s) = (power(l[i] as f64), power(q[i] as f64));
        a += p;
        b += s;
        x += if c[i].is_finite() { c[i] as f64 * (p * s).sqrt() } else { 0. };
    }
    if a + b <= 0. { f64::NAN } else { -levels::fold(a, b, x) }
}
pub fn loudness(t: &Table, start: f64, end: f64) -> f64 {
    let k = cut(t, "kPower", start, end);
    if k.is_empty() { f64::NAN } else { levels::lufs(k.iter().map(|v| *v as f64).sum::<f64>() / k.len() as f64) }
}
/// Level of every band against the whole mix, dB.
pub fn shares(a: &Analysis, start: f64, end: f64) -> Vec<f64> {
    let Some(t) = table(a, "sound", "regions") else { return Vec::new() };
    let level: Vec<f64> = REGIONS.iter().map(|b| energy(cut(&t, b.0, start, end))).collect();
    let all: f64 = level.iter().filter(|v| v.is_finite()).map(|v| power(*v)).sum();
    level.iter().map(|v| v - db(all)).collect()
}
pub fn end(a: &Analysis) -> f64 {
    a.clock.end()
}

/// One stretch of the production in a few numbers.
pub fn span(a: &Analysis, start: f64, end: f64) -> Value {
    let mut out = Map::new();
    if let (Some(l), Some(w)) = (table(a, "sound", "levels"), table(a, "sound", "loudness")) {
        let usual = shares(a, 0., self::end(a));
        let here = shares(a, start, end);
        let shift: Vec<(usize, f64)> = (1..REGIONS.len()).map(|i| (i, here[i] - usual[i])).filter(|s| s.1.abs() >= 2. && here[s.0] > -45.).collect();
        let tone = table(a, "sound", "tone");
        let image = table(a, "sound", "image");
        let onsets = table(a, "sound", "onsets");
        let beats = table(a, "sound", "beats");
        out.insert(
            "sound".into(),
            json!({
                "loudnessLufs": r(loudness(&l, start, end), 1), "truePeakDbtp": r(highest(cut(&l, "truePeak", start, end)), 1),
                "crestDb": r(median(cut(&w, "crest", start, end)), 1), "monoLossDb": r(mono_loss(&l, start, end), 1),
                "sideShare": image.map(|t| r(median(cut(&t, "sideShare", start, end)), 2)),
                "centroidHz": tone.map(|t| r(median(cut(&t, "centroid", start, end)), 0)),
                "bandsAgainstSongDb": shift.iter().map(|(i, v)| (REGIONS[*i].0.to_string(), r(*v, 1))).collect::<Map<_, _>>(),
                "attacksPerSecond": onsets.map(|t| r(t.range(start, end).len() as f64 / (end - start).max(0.05), 1)),
                "bpm": beats.map(|t| r(median(&t.get("bpm")[t.range(start, end)]), 1)),
            }),
        );
    }
    if a.stage("stems").is_some() {
        out.insert("parts".into(), json!(parts(a, start, end, 6)));
        if let Some(lead) = lead(a, start, end) {
            out.insert("lead".into(), lead);
        }
    }
    Value::Object(out)
}
/// Loudest parts of a range with how clearly each is heard.
pub fn parts(a: &Analysis, start: f64, end: f64, count: usize) -> Vec<Value> {
    let (Some(level), Some(share), Some(clear), Some(mask)) =
        (table(a, "stems", "partLevel"), table(a, "stems", "partShare"), table(a, "stems", "partClarity"), table(a, "stems", "partMasker"))
    else {
        return Vec::new();
    };
    let names: Vec<&str> = level.columns.iter().map(|c| c.name.as_str()).collect();
    let mut list: Vec<(f64, Value)> = names
        .iter()
        .map(|n| {
            let part = dsp::mean(cut(&share, n, start, end));
            let who = votes(cut(&mask, n, start, end), names.len());
            (
                part,
                json!({"name": n, "loudnessShare": r(part, 2), "levelDbfs": r(energy(cut(&level, n, start, end)), 1), "heardClearly": r(median(cut(&clear, n, start, end)), 2),
                    "mostlyCoveredBy": who.map(|i| names[i])}),
            )
        })
        .filter(|p| p.0 > 0.015)
        .collect();
    list.sort_by(|x, y| y.0.total_cmp(&x.0));
    list.into_iter().take(count).map(|p| p.1).collect()
}
fn votes(v: &[f32], n: usize) -> Option<usize> {
    let mut count = vec![0usize; n];
    v.iter().filter(|x| x.is_finite()).for_each(|x| count[(*x as usize).min(n - 1)] += 1);
    (0..n).max_by_key(|i| count[*i]).filter(|i| count[*i] > 0 && count[*i] * 4 > v.len())
}
/// Rows in which the lead is singing, at the step of the stem tables.
pub fn singing(a: &Analysis) -> Option<(String, Vec<bool>)> {
    let name = a.stage("stems")?.data["lead"].as_str()?.to_string();
    let level = table(a, "stems", "partLevel")?;
    let v = level.get(&name);
    let limit = percentile(v, 0.9) - 18.;
    Some((name.clone(), v.iter().map(|x| *x as f64 > limit).collect()))
}
/// Share of the lead that stands clear of the other parts while it sings.
pub fn heard(a: &Analysis, start: f64, end: f64) -> Option<f64> {
    lead(a, start, end)?["heardClearly"].as_f64()
}
fn lead(a: &Analysis, start: f64, end: f64) -> Option<Value> {
    let (name, on) = singing(a)?;
    let clear = table(a, "stems", "partClarity")?;
    let cover = table(a, "stems", "leadCover")?;
    let at = rows(&clear, start, end);
    let heard: Vec<f32> = at.clone().filter(|i| on[*i]).map(|i| clear.get(&name)[i]).collect();
    if heard.len() < 3 {
        return Some(json!({"part": name, "sings": false}));
    }
    let mut who: Vec<(f64, &str)> = cover
        .columns
        .iter()
        .filter(|c| c.name != name)
        .map(|c| (dsp::mean(&at.clone().filter(|i| on[*i]).map(|i| c.values[i]).collect::<Vec<_>>()), c.name.as_str()))
        .filter(|w| w.0 > 0.03)
        .collect();
    who.sort_by(|x, y| y.0.total_cmp(&x.0));
    Some(
        json!({"part": name, "sings": true, "singingSeconds": r(heard.len() as f64 * clear.step, 1), "heardClearly": r(median(&heard), 2), "lowest": r(percentile(&heard, 0.05), 2),
        "coveredBy": who.iter().take(3).map(|w| json!({"part": w.1, "share": r(w.0, 2)})).collect::<Vec<_>>()}),
    )
}

/// The short form used in lists.
pub fn brief(i: &Issue) -> Value {
    let mut v = json!({
        "id": i.id, "when": when(i.start_seconds, i.end_seconds), "start": i.start_seconds, "end": i.end_seconds, "category": i.category, "class": i.class, "severity": i.severity,
        "score": i.score, "confidence": i.confidence, "summary": i.summary,
    });
    if !i.affected_tracks.is_empty() {
        v["tracks"] = json!(i.affected_tracks);
    }
    if !i.occurrences.is_empty() {
        v["places"] = json!(i.occurrences.len());
    }
    v
}
pub fn when(start: f64, end: f64) -> String {
    let f = |t: f64| timecode(t).trim_end_matches(|c: char| c.is_ascii_digit()).trim_end_matches('.').to_string() + &format!("{:.2}", t.max(0.) % 1.)[1..];
    if end - start < 0.02 { f(start) } else { format!("{} to {}", f(start), f(end)) }
}
fn counts(list: &[Issue]) -> Value {
    let class = |c: Class| list.iter().filter(|i| i.class == c).count();
    let open: Vec<&Issue> = list.iter().filter(|i| !matches!(i.class, Class::IntentionalEffect | Class::InsufficientEvidence)).collect();
    let mut severity = Map::new();
    for i in &open {
        let k = json!(i.severity).as_str().unwrap_or("").to_string();
        severity.insert(k.clone(), json!(severity.get(&k).and_then(Value::as_u64).unwrap_or(0) + 1));
    }
    json!({
        "total": list.len(), "confirmedErrors": class(Class::ConfirmedError), "measuredAnomalies": class(Class::MeasuredAnomaly), "artisticIssues": class(Class::ArtisticIssue),
        "intentionalEffects": class(Class::IntentionalEffect), "insufficientEvidence": class(Class::InsufficientEvidence), "openBySeverity": severity,
    })
}

/// The whole production on one screen.
/// The findings to look at first, with no kind more than twice while others wait.
pub fn first(a: &Analysis, count: usize) -> Vec<&Issue> {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let (mut now, later): (Vec<&Issue>, Vec<&Issue>) = a.issues.iter().filter(|i| i.class != Class::IntentionalEffect).partition(|i| {
        let n = seen.entry(&i.category).or_default();
        *n += 1;
        *n <= 2
    });
    now.extend(later);
    now.truncate(count);
    now
}
pub fn overview(a: &Analysis) -> Value {
    let s = a.data("sound");
    let (l, sp) = (&s["levels"], &s["spectrum"]);
    let end = end(a);
    let named = a.sections();
    let mut out = json!({
        "audition": a.id, "file": a.head["file"]["name"], "seconds": r(end, 3), "origin": a.head["origin"],
        "stages": a.stages.iter().map(|(k, s)| (k.clone(), json!(if s.reused { "reused" } else { "measured" }))).collect::<Map<_, _>>(),
        "issues": counts(&a.issues),
        "first": first(a, 10).into_iter().map(brief).collect::<Vec<_>>(),
        "sections": named.iter().map(|x| json!({"name": x.name, "start": r(x.start, 2), "end": r(x.end, 2)})).collect::<Vec<_>>(),
        "folder": super::engine::slash(&a.dir),
        "limits": limits(a),
    });
    if !s.is_null() {
        out["sound"] = json!({
            "integratedLufs": l["integratedLufs"], "loudnessRangeLu": l["loudnessRangeLu"], "truePeakDbtp": l["truePeakDbtp"], "truePeakAt": l["truePeakAtSeconds"], "maxShortTerm": l["maxShortTerm"],
            "medianCrestDb": l["crestDb"]["median"], "limitedShare": l["limitedShare"], "worstMonoLossDb": s["stereo"]["worstMonoDeltaDb"].as_f64().map(|v| r(-v, 1)), "sideShare": s["stereo"]["medianSideShare"],
            "tiltDbPerOctave": sp["tiltDbPerOctave"], "key": s["harmony"]["key"], "keyMargin": s["harmony"]["margin"], "tuningA4": s["harmony"]["tuningA4"], "bpm": s["rhythm"]["bpm"], "beatConfidence": s["rhythm"]["beatConfidence"],
        });
    }
    if let Some(b) = a.stage("stems") {
        let d = &b.data["balance"];
        out["stems"] = json!({
            "parts": b.data["names"].as_array().map_or(0, Vec::len), "explained": d["explained"], "lead": b.data["lead"],
            "leadHeard": lead(a, 0., end), "closestRivals": d["rivals"].as_array().map(|v| v.iter().take(4).cloned().collect::<Vec<_>>()),
            "placement": {"confirmed": b.data["placement"].as_array().into_iter().flatten().filter(|p| p["state"] == "confirmed").count(),
                "following": b.data["placement"].as_array().into_iter().flatten().filter(|p| !p["arrivesAfter"].is_null()).map(|p| json!({"name": p["name"], "after": p["arrivesAfter"]})).collect::<Vec<_>>(),
                "shifted": b.data["placement"].as_array().into_iter().flatten().filter(|p| p["shiftUsedMs"].as_f64().unwrap_or(0.) != 0.).map(|p| json!({"name": p["name"], "ms": p["shiftUsedMs"]})).collect::<Vec<_>>()},
            "gainAfterKicks": {"dipDb": b.data["gainAfterKicks"]["dipDb"], "recoveryMs": b.data["gainAfterKicks"]["recoveryMs"]},
        });
    }
    out
}
/// What this audition cannot say, so silence is not read as approval.
pub fn limits(a: &Analysis) -> Vec<String> {
    let mut out = vec!["Nothing was listened to. Every statement comes from measurement".to_string(), "Words, emotion and taste are not measured".into()];
    if a.stage("stems").is_none() {
        out.push("Without stems, a frequency range cannot be assigned to one instrument".into());
    } else if let Some(e) = a.data("stems")["balance"]["explained"].as_f64().filter(|e| *e < 0.9) {
        out.push(format!("The placed stems rebuild {:.0}% of the mix. The rest comes from processing after the mix, so stem levels are estimates", e * 100.));
    }
    if a.data("voice")["isolated"] == false {
        out.push("The voice was measured inside the full mix, so its pitch and consonants are uncertain".into());
    }
    out
}

/// One row for every section.
pub fn sections(a: &Analysis) -> Vec<Value> {
    let place = |name: String, start: f64, end: f64| {
        let mut v = json!({"name": name, "start": r(start, 3), "end": r(end, 3)});
        for (k, x) in span(a, start, end).as_object().into_iter().flatten() {
            v[k] = x.clone();
        }
        let ids: Vec<&str> = a
            .issues
            .iter()
            .filter(|i| i.class != Class::IntentionalEffect && i.start_seconds < end && i.end_seconds >= start && i.end_seconds - i.start_seconds < 0.6 * self::end(a))
            .take(6)
            .map(|i| i.id.as_str())
            .collect();
        v["issues"] = json!(ids);
        v
    };
    a.sections().into_iter().map(|s| place(s.name, s.start, s.end)).collect()
}

/// Second-by-second readings of everything that was measured.
pub fn seconds(a: &Analysis) -> Table {
    let n = end(a).ceil().max(1.) as usize;
    let mut out = Table::new("seconds", 0., 1.);
    let mut add = |name: &str, unit: &str, f: &dyn Fn(f64, f64) -> f64| {
        let v: Vec<f32> = (0..n).map(|i| f(i as f64, i as f64 + 1.) as f32).collect();
        if v.iter().any(|x| x.is_finite()) {
            out.push(name, unit, v);
        }
    };
    if let (Some(l), Some(w)) = (table(a, "sound", "levels"), table(a, "sound", "loudness")) {
        add("loudness", "LUFS", &|s, e| loudness(&l, s, e));
        add("shortTerm", "LUFS", &|s, e| median(cut(&w, "shortTerm", s, e)));
        add("truePeak", "dBTP", &|s, e| highest(cut(&l, "truePeak", s, e)));
        add("crest", "dB", &|s, e| median(cut(&w, "crest", s, e)));
        add("monoLoss", "dB", &|s, e| mono_loss(&l, s, e));
        if let Some(t) = table(a, "sound", "image") {
            add("sideShare", "share", &|s, e| median(cut(&t, "sideShare", s, e)));
            add("balance", "dB right", &|s, e| median(cut(&t, "balance", s, e)));
        }
        if let Some(t) = table(a, "sound", "tone") {
            add("centroid", "Hz", &|s, e| median(cut(&t, "centroid", s, e)));
            add("sibilance", "dBFS", &|s, e| percentile(cut(&t, "sibilance", s, e), 0.95));
        }
        if let Some(t) = table(a, "sound", "regions") {
            for b in REGIONS {
                add(b.0, "dBFS", &|s, e| energy(cut(&t, b.0, s, e)));
            }
        }
        if let Some(t) = table(a, "sound", "onsets") {
            add("attacks", "per second", &|s, e| t.range(s, e).len() as f64);
        }
        if let Some(t) = table(a, "sound", "beats") {
            add("bpm", "BPM", &|s, e| median(&t.get("bpm")[t.range(s, e)]));
        }
    }
    if let (Some((name, on)), Some(clear), Some(share)) = (singing(a), table(a, "stems", "partClarity"), table(a, "stems", "partShare")) {
        add("leadHeard", "share", &|s, e| {
            let v: Vec<f32> = rows(&clear, s, e).filter(|i| on[*i]).map(|i| clear.get(&name)[i]).collect();
            if v.len() < 3 { f64::NAN } else { median(&v) }
        });
        for c in &share.columns {
            add(&format!("share {}", c.name), "share", &|s, e| dsp::mean(cut(&share, &c.name, s, e)));
        }
    }
    let open: Vec<&Issue> = a.issues.iter().filter(|i| i.class != Class::IntentionalEffect && i.end_seconds - i.start_seconds < 0.6 * n as f64).collect();
    add("issues", "count", &|s, e| open.iter().filter(|i| i.overlaps(s, e)).count() as f64);
    out
}

/// Everything known about a short range.
pub fn range(a: &Analysis, start: f64, stop: f64, detail: bool) -> Result<Value> {
    let last = end(a);
    ensure!(stop > start && start < last, "The range lies outside the file, which ends at {last:.2} s");
    let stop = stop.min(last);
    let mut out = json!({
        "audition": a.id, "when": when(start, stop), "from": a.clock.locate(start), "to": a.clock.locate(stop),
        "section": a.sections().iter().filter(|s| s.start < stop && s.end > start).map(|s| s.name.clone()).collect::<Vec<_>>(),
        "summary": span(a, start, stop),
    });
    if let Some(t) = table(a, "sound", "beats") {
        out["beats"] = json!(t.range(start, stop).map(|i| r(t.time(i), 3)).collect::<Vec<_>>());
    }
    if let Some(t) = table(a, "sound", "onsets") {
        let s = t.get("strength");
        out["attacks"] = json!(
            t.range(start, stop)
                .filter(|i| s[*i] > 0.15)
                .take(60)
                .map(|i| json!({"at": r(t.time(i), 3), "strength": r(s[i] as f64, 2), "peakDbfs": r(t.get("peak")[i] as f64, 1)}))
                .collect::<Vec<_>>()
        );
    }
    let mut sung = Vec::new();
    for v in a.data("voice")["voices"].as_array().into_iter().flatten() {
        let inside = |k: &str| -> Vec<Value> {
            v[k].as_array().into_iter().flatten().filter(|n| n["start"].as_f64().unwrap_or(0.) < stop && n["end"].as_f64().unwrap_or(0.) > start).cloned().collect()
        };
        let (notes, events, phrases) = (inside("notes"), inside("events"), inside("phrases"));
        if !phrases.is_empty() {
            sung.push(json!({"voice": v["name"], "phrases": phrases, "notes": notes, "events": events}));
        }
    }
    out["voices"] = json!(sung);
    let here = |i: &Issue| {
        let mut v = brief(i);
        // A finding with many places may have its strongest one elsewhere.
        let own: Vec<_> = i.occurrences.iter().filter(|o| o[0] < stop && o[1] >= start).take(12).collect();
        if !own.is_empty() {
            v["placesHere"] = json!(own);
        }
        v
    };
    out["issues"] = json!(a.issues.iter().filter(|i| i.overlaps(start, stop)).take(30).map(here).collect::<Vec<_>>());
    // Rows for short ranges, distributions for longer ones.
    if detail {
        let mut all = Map::new();
        for (stage, s) in &a.stages {
            for name in s.tables() {
                if name.starts_with("tile") {
                    continue;
                }
                let Ok(t) = s.table(&name) else { continue };
                if t.range(start, stop).is_empty() {
                    continue;
                }
                all.insert(format!("{stage}/{name}"), t.describe(start, stop));
            }
        }
        out["tables"] = Value::Object(all);
    } else if stop - start <= 20. {
        let t = seconds(a);
        let keep = ["loudness", "truePeak", "monoLoss", "centroid", "leadHeard", "issues"];
        out["seconds"] = json!(
            (start.floor() as usize..(stop.ceil() as usize).min(t.rows()))
                .map(|i| {
                    let mut v = json!({"second": i});
                    for k in keep {
                        if let Some(c) = t.find(k) {
                            v[k] = r(c[i] as f64, 2);
                        }
                    }
                    v
                })
                .collect::<Vec<_>>()
        );
    }
    Ok(out)
}

#[derive(Default)]
pub struct Filter<'a> {
    pub category: Option<&'a str>,
    pub domain: Option<&'a str>,
    pub class: Option<&'a str>,
    pub severity: Option<&'a str>,
    pub track: Option<&'a str>,
    pub range: Option<(f64, f64)>,
    pub limit: usize,
    pub full: bool,
}
pub fn issues(a: &Analysis, f: &Filter) -> Result<Value> {
    let is = |v: Value, want: Option<&str>| want.is_none_or(|w| v.as_str() == Some(w));
    let least = f.severity.map(|s| serde_json::from_value::<super::issues::Severity>(json!(s))).transpose().context("Choose low, medium, high or critical")?;
    let known: std::collections::BTreeSet<&str> = a.issues.iter().map(|i| i.category.as_str()).collect();
    let kind = f
        .category
        .map(|c| {
            KINDS
                .iter()
                .find(|k| k.0 == c)
                .with_context(|| format!("There is no kind of finding called {c}. Known kinds: {}", KINDS.iter().map(|k| k.0).collect::<Vec<_>>().join(", ")))
        })
        .transpose()?;
    let list: Vec<&Issue> = a
        .issues
        .iter()
        .filter(|i| {
            f.category.is_none_or(|c| i.category == c)
                && is(json!(i.domain), f.domain)
                && is(json!(i.class), f.class)
                && least.is_none_or(|s| i.severity >= s)
                && f.track.is_none_or(|t| i.affected_tracks.iter().any(|x| x == t))
                && f.range.is_none_or(|(s, e)| i.overlaps(s, e))
                && (f.class.is_some() || i.class != Class::IntentionalEffect || f.category.is_some())
        })
        .collect();
    Ok(json!({
        "audition": a.id, "matching": list.len(), "all": counts(&a.issues), "categories": known,
        "issues": list.iter().take(f.limit).map(|i| if f.full { json!(i) } else { brief(i) }).collect::<Vec<_>>(),
        "order": "score × confidence × kind of statement, highest first",
        "looksFor": kind.map(|k| k.2),
        "note": kind.filter(|k| !known.contains(k.0)).map(|k| if looked_for(a, k) { "Looked for and not found in this file" } else { "Not measured in this audition, so nothing can be said" }),
    }))
}
/// True when this audition measured what a kind of finding needs.
pub fn looked_for(a: &Analysis, k: &Kind) -> bool {
    let has = |s: &str| a.stage(s).is_some();
    match k.1 {
        Domain::Sound => has("sound"),
        Domain::Balance => has("stems"),
        // A voice inside a finished mix is followed, not judged.
        Domain::Voice => a.data("voice")["isolated"] == true,
    }
}

/// Readings that can be ranked over time.
pub struct Metric {
    pub name: &'static str,
    pub unit: &'static str,
    /// True when a high reading deserves attention first.
    pub high: bool,
    pub part: bool,
    pub about: &'static str,
}
const fn m(name: &'static str, unit: &'static str, high: bool, part: bool, about: &'static str) -> Metric {
    Metric { name, unit, high, part, about }
}
pub const METRICS: [Metric; 25] = [
    m("mono-loss", "dB", true, false, "Level lost in mono"),
    m("loudness", "LUFS", true, false, "Average K-weighted loudness"),
    m("true-peak", "dBTP", true, false, "Highest peak between samples"),
    m("crest", "dB", false, false, "Peak above average. Low means dense or limited"),
    m("width", "share", true, false, "Share of the side signal"),
    m("imbalance", "dB", true, false, "Level difference between the channels"),
    m("sub", "dB", true, false, "20 to 60 Hz against the whole mix"),
    m("bass", "dB", true, false, "60 to 120 Hz against the whole mix"),
    m("mud", "dB", true, false, "120 to 500 Hz against the whole mix"),
    m("boxy", "dB", true, false, "500 Hz to 2 kHz against the whole mix"),
    m("harsh", "dB", true, false, "2 to 4 kHz against the whole mix"),
    m("bright", "dB", true, false, "Above 4 kHz against the whole mix"),
    m("sibilance", "dBFS", true, false, "Strongest 5 to 9 kHz moments"),
    m("busy", "per second", true, false, "Attacks per second"),
    m("timing", "ms", true, false, "Distance of the beats from a smooth tempo"),
    m("lead-heard", "share", false, false, "Share of the lead's word range that stands clear"),
    m("lead-covered-by", "share", true, true, "Share of the lead that one part covers"),
    m("part-level", "dBFS", true, true, "Level of one part in the mix"),
    m("part-share", "share", true, true, "Share of total loudness held by one part"),
    m("part-heard", "share", false, true, "Share of one part that stands clear"),
    m("part-harsh", "dB", true, true, "2 to 8 kHz of one part against its whole level"),
    m("part-low", "dB", true, true, "60 to 250 Hz of one part against its whole level"),
    m("crowd", "parts", true, false, "Parts of similar strength in one band"),
    m("pitch-error", "cents", true, false, "Distance of held notes from the scale"),
    m("issues", "count", true, false, "Findings"),
];
fn read(a: &Analysis, name: &str, part: Option<&str>, s: f64, e: f64) -> Result<f64> {
    let get = |stage: &str, t: &str| a.need(stage)?.table(t);
    let of = |stage: &str, t: &str, c: &str, f: &dyn Fn(&[f32]) -> f64| -> Result<f64> {
        let t = get(stage, t)?;
        Ok(f(cut(&t, c, s, e)))
    };
    let band = |list: &[usize]| -> Result<f64> {
        let v = shares(a, s, e);
        ensure!(!v.is_empty(), "This analysis has no spectrum");
        Ok(db(list.iter().map(|i| power(v[*i])).sum()))
    };
    let named = || part.context("This metric needs a part");
    let inside = |groups: Range<usize>| -> Result<f64> {
        let p = named()?;
        let t = get("stems", "partBands")?;
        let level = |g: usize| power(energy(cut(&t, &format!("{p}.{}", GROUPS[g].0), s, e)));
        let all: f64 = (0..GROUPS.len()).map(level).filter(|v| v.is_finite()).sum();
        Ok(if db(all) < -60. { f64::NAN } else { db(groups.map(level).sum::<f64>()) - db(all) })
    };
    Ok(match name {
        "mono-loss" => {
            let t = get("sound", "levels")?;
            if loudness(&t, s, e) < -50. { f64::NAN } else { mono_loss(&t, s, e) }
        }
        "loudness" => loudness(&*get("sound", "levels")?, s, e),
        "true-peak" => of("sound", "levels", "truePeak", &highest)?,
        "crest" => of("sound", "loudness", "crest", &median)?,
        "width" => of("sound", "image", "sideShare", &median)?,
        "imbalance" => of("sound", "image", "balance", &|v| median(v).abs())?,
        "sub" => band(&[1])?,
        "bass" => band(&[2])?,
        "mud" => band(&[3, 4])?,
        "boxy" => band(&[5])?,
        "harsh" => band(&[6])?,
        "bright" => band(&[7, 8, 9])?,
        "sibilance" => of("sound", "tone", "sibilance", &|v| percentile(v, 0.98))?,
        "busy" => get("sound", "onsets")?.range(s, e).len() as f64 / (e - s).max(0.05),
        "timing" => {
            let t = get("sound", "beats")?;
            median(&t.get("deviation")[t.range(s, e)].iter().map(|v| v.abs()).collect::<Vec<_>>())
        }
        "lead-heard" | "lead-covered-by" => {
            let (lead, on) = singing(a).context("No part is marked as the lead")?;
            let t = get("stems", if name == "lead-heard" { "partClarity" } else { "leadCover" })?;
            let columns: Vec<&[f32]> = if name == "lead-heard" { vec![t.get(&lead)] } else { which(a, named()?)?.iter().map(|n| t.get(n)).collect() };
            let v: Vec<f32> = rows(&t, s, e).filter(|i| on[*i]).map(|i| columns.iter().map(|c| c[i]).filter(|x| x.is_finite()).sum()).collect();
            if v.len() < 4 {
                f64::NAN
            } else if name == "lead-heard" {
                median(&v)
            } else {
                dsp::mean(&v)
            }
        }
        "part-level" => of("stems", "partLevel", named()?, &energy)?,
        "part-share" => of("stems", "partShare", named()?, &dsp::mean)?,
        "part-heard" => of("stems", "partClarity", named()?, &median)?,
        "part-harsh" => inside(6..8)?,
        "part-low" => inside(1..3)?,
        "crowd" => {
            let t = get("stems", "crowd")?;
            t.columns.iter().map(|c| dsp::mean(cut(&t, &c.name, s, e))).fold(f64::NAN, f64::max)
        }
        "pitch-error" => {
            let v = &a.need("voice")?.data["voices"][0]["notes"];
            let v: Vec<f64> = v
                .as_array()
                .into_iter()
                .flatten()
                .filter(|n| {
                    n["start"].as_f64().unwrap_or(0.) < e
                        && n["end"].as_f64().unwrap_or(0.) > s
                        && n["end"].as_f64().unwrap_or(0.) - n["start"].as_f64().unwrap_or(0.) > 0.15
                })
                .filter_map(|n| n["cents"].as_f64())
                .collect();
            if v.is_empty() { f64::NAN } else { v.iter().map(|x| x.abs()).sum::<f64>() / v.len() as f64 }
        }
        "issues" => a.issues.iter().filter(|i| i.class != Class::IntentionalEffect && i.end_seconds - i.start_seconds < 0.6 * end(a) && i.overlaps(s, e)).count() as f64,
        other => {
            // Any stored column can be ranked by its own name.
            let (t, c) = other
                .split_once('.')
                .with_context(|| format!("Unknown metric. Choose {} or table.column", METRICS.iter().map(|m| m.name).collect::<Vec<_>>().join(", ")))?;
            let found = a.stages.values().find_map(|s| s.has(t).then(|| s.table(t))).with_context(|| format!("No table called {t}"))??;
            ensure!(found.find(c).is_some(), "Table {t} has {}", found.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", "));
            dsp::mean(cut(&found, c, s, e))
        }
    })
}
/// Parts by name, by role, or by a word in either.
pub fn which(a: &Analysis, name: &str) -> Result<Vec<String>> {
    let d = &a.need("stems")?.data;
    let list: Vec<(String, String)> = d["names"]
        .as_array()
        .into_iter()
        .flatten()
        .zip(d["roles"].as_array().into_iter().flatten())
        .map(|(n, r)| (n.as_str().unwrap_or("").into(), r.as_str().unwrap_or("").into()))
        .collect();
    let hits = |f: &dyn Fn(&(String, String)) -> bool| list.iter().filter(|p| f(p)).map(|p| p.0.clone()).collect::<Vec<_>>();
    let word = name.to_lowercase();
    // "Vocal" and "voice" mean the lead unless a part carries that name.
    let lead = |p: &(String, String)| matches!(word.as_str(), "vocal" | "voice" | "singer" | "lead") && Some(p.0.as_str()) == d["lead"].as_str();
    for v in [hits(&|p| p.0 == name), hits(&lead), hits(&|p| p.1 == word), hits(&|p| p.0.to_lowercase().contains(&word) || p.1.contains(&word))] {
        if !v.is_empty() {
            return Ok(v);
        }
    }
    bail!("No part called {name}. Parts: {}", list.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join(", "))
}

pub struct Rank<'a> {
    pub metric: &'a str,
    pub part: Option<&'a str>,
    pub unit: &'a str,
    pub seconds: f64,
    pub count: usize,
    pub order: Option<&'a str>,
    pub range: (f64, f64),
}
pub fn rank(a: &Analysis, q: &Rank) -> Result<Value> {
    let known = METRICS.iter().find(|m| m.name == q.metric);
    let part = match (known, q.part) {
        (Some(m), Some(p)) if m.part && m.name != "lead-covered-by" => Some(which(a, p)?.remove(0)),
        (Some(m), None) if m.part => bail!("{} needs a part", m.name),
        (_, p) => p.map(str::to_owned),
    };
    let (from, to) = (q.range.0.max(0.), q.range.1.min(end(a)));
    ensure!(to > from, "The range is empty");
    let every = |step: f64| -> Vec<(String, f64, f64)> {
        (0..((to - from) / step).ceil() as usize).map(|i| (String::new(), from + i as f64 * step, (from + (i + 1) as f64 * step).min(to))).collect()
    };
    let units: Vec<(String, f64, f64)> = match q.unit {
        "section" => a.sections().into_iter().map(|s| (s.name, s.start, s.end)).collect(),
        "phrase" => a.data("voice")["voices"][0]["phrases"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(i, p)| (format!("Phrase {}", i + 1), p["start"].as_f64().unwrap_or(0.), p["end"].as_f64().unwrap_or(0.)))
            .collect(),
        "second" => every(1.),
        "window" => every(q.seconds.clamp(0.05, 60.)),
        _ => bail!("Choose section, phrase, second or window"),
    };
    ensure!(!units.is_empty(), "This analysis has no {}s", q.unit);
    let high = match q.order {
        Some("highest") => true,
        Some("lowest") => false,
        Some(_) => bail!("Order is highest or lowest"),
        None => known.is_none_or(|m| m.high),
    };
    let mut list = Vec::new();
    for (name, s, e) in units.into_iter().filter(|u| u.2 > from && u.1 < to) {
        let v = read(a, q.metric, part.as_deref(), s, e)?;
        if v.is_finite() {
            list.push((v, name, s, e));
        }
    }
    let total = list.len();
    list.sort_by(|x, y| if high { y.0.total_cmp(&x.0) } else { x.0.total_cmp(&y.0) });
    // Neighbouring windows describe one event, so only its strongest counts.
    let apart = match q.unit {
        "second" => 1.5,
        "window" => 1.5 * q.seconds,
        _ => 0.,
    };
    let mut kept: Vec<(f64, String, f64, f64)> = Vec::new();
    for x in list {
        if kept.len() == q.count {
            break;
        }
        if kept.iter().all(|k| (k.2 - x.2).abs() >= apart) {
            kept.push(x);
        }
    }
    Ok(json!({
        "audition": a.id, "metric": q.metric, "about": known.map(|m| m.about), "unit": known.map(|m| m.unit), "order": if high { "highest" } else { "lowest" }, "part": part,
        "compared": total, "wholeFile": r(read(a, q.metric, part.as_deref(), 0., end(a)).unwrap_or(f64::NAN), 3),
        "results": kept.iter().map(|(v, n, s, e)| {
            let mut x = json!({"value": r(*v, 3), "when": when(*s, *e), "start": r(*s, 3), "end": r(*e, 3)});
            if !n.is_empty() {
                x["name"] = json!(n);
            }
            x
        }).collect::<Vec<_>>(),
    }))
}

/// Who covers whom inside a range: average share of the row's part that the
/// column's part hides.
pub fn matrix(a: &Analysis, start: f64, end: f64) -> Option<(Vec<String>, Vec<Vec<f64>>)> {
    let (clear, mask) = (table(a, "stems", "partClarity")?, table(a, "stems", "partMasker")?);
    let names: Vec<String> = clear.columns.iter().map(|c| c.name.clone()).collect();
    let n = names.len();
    let at = rows(&clear, start, end);
    let grid = (0..n)
        .map(|i| {
            let mut sum = vec![0.; n];
            let mut count = 0usize;
            for k in at.clone() {
                let (c, m) = (clear.columns[i].values[k], mask.columns[i].values[k]);
                if c.is_finite() {
                    count += 1;
                    if m.is_finite() {
                        sum[(m as usize).min(n - 1)] += (1. - c as f64).max(0.);
                    }
                }
            }
            sum.iter().map(|s| if count * 20 < at.len() || count == 0 { f64::NAN } else { s / count as f64 }).collect()
        })
        .collect();
    Some((names, grid))
}
/// Places where some parts hide another.
pub fn covered(a: &Analysis, part: &str, by: &str, from: f64, to: f64) -> Result<Value> {
    let hidden = which(a, part)?.remove(0);
    let covering: Vec<String> = which(a, by)?.into_iter().filter(|n| *n != hidden).collect();
    ensure!(!covering.is_empty(), "A part cannot cover itself");
    let s = a.need("stems")?;
    let (clear, mask, level) = (s.table("partClarity")?, s.table("partMasker")?, s.table("partLevel")?);
    let lead = s.data["lead"].as_str() == Some(&hidden);
    let cover = s.table("leadCover")?;
    let index: Vec<usize> = covering.iter().filter_map(|n| clear.columns.iter().position(|c| c.name == *n)).collect();
    let (c, m, l) = (clear.get(&hidden), mask.get(&hidden), level.get(&hidden));
    let limit = percentile(l, 0.9) - 18.;
    // For the lead the hidden share of every part is known. For other parts the
    // strongest cover counts.
    let size: Vec<f32> = (0..clear.rows())
        .map(|i| {
            if (l[i] as f64) < limit || !c[i].is_finite() {
                f32::NAN
            } else if lead {
                index.iter().map(|k| cover.columns[*k].values[i]).filter(|v| v.is_finite()).sum()
            } else if m[i].is_finite() && index.contains(&(m[i] as usize)) {
                1. - c[i]
            } else {
                0.
            }
        })
        .collect();
    let calm = dsp::smooth(&size.iter().map(|v| if v.is_finite() { *v } else { 0. }).collect::<Vec<_>>(), 2);
    let mut found: Vec<(f64, usize, usize)> = join(runs(calm.iter().map(|v| *v > 0.25)), 4, 4)
        .into_iter()
        .map(|(x, y)| (dsp::mean(&calm[x..y]) * ((y - x) as f64).sqrt(), x, y))
        .filter(|f| clear.time(f.2) > from && clear.time(f.1) < to)
        .collect();
    found.sort_by(|x, y| y.0.total_cmp(&x.0));
    let rows = rows(&clear, from, to);
    let on: Vec<f32> = size[rows].iter().copied().filter(|v| v.is_finite()).collect();
    Ok(json!({
        "part": hidden, "by": covering, "averageShareCovered": r(dsp::mean(&on), 3), "secondsMeasured": r(on.len() as f64 * clear.step, 1),
        "secondsAboveQuarter": r(on.iter().filter(|v| **v > 0.25).count() as f64 * clear.step, 1),
        "places": found.iter().take(20).map(|(_, x, y)| {
            let (s, e) = (clear.time(*x), clear.time(*y));
            let mut each: Vec<(f64, &String)> = covering.iter().map(|n| (if lead { dsp::mean(&cover.get(n)[*x..*y]) } else { 0. }, n)).collect();
            each.sort_by(|p, q| q.0.total_cmp(&p.0));
            json!({"when": when(s, e), "start": r(s, 2), "end": r(e, 2), "shareCovered": r(dsp::mean(&calm[*x..*y]), 2), "mostly": lead.then(|| each[0].1),
                "stillHeard": r(median(&c[*x..*y]), 2)})
        }).collect::<Vec<_>>(),
        "meaning": "Share of the part's loudness, weighted for words when it is a voice, that sits below the masked threshold set by the named parts",
    }))
}
pub fn stems(a: &Analysis, part: Option<&str>, by: Option<&str>, from: f64, to: f64) -> Result<Value> {
    let s = a.need("stems")?;
    if let Some(b) = by {
        let lead = s.data["lead"].as_str().unwrap_or("").to_string();
        return covered(a, part.unwrap_or(&lead), b, from, to);
    }
    let of = |d: Domain| a.issues.iter().filter(|i| i.domain == d && i.class != Class::IntentionalEffect && i.overlaps(from, to)).collect::<Vec<_>>();
    if let Some(p) = part {
        let names = which(a, p)?;
        let mut out = Vec::new();
        for n in &names {
            let info = s.data["balance"]["parts"].as_array().into_iter().flatten().find(|x| x["name"] == n.as_str()).cloned().unwrap_or_default();
            let place = s.data["placement"].as_array().into_iter().flatten().find(|x| x["name"] == n.as_str()).cloned().unwrap_or_default();
            let sections: Vec<Value> = a
                .sections()
                .iter()
                .filter(|x| x.start < to && x.end > from)
                .map(|x| {
                    let get = |t: &str| table(a, "stems", t);
                    json!({"name": x.name, "levelDbfs": get("partLevel").map(|t| r(energy(cut(&t, n, x.start, x.end)), 1)), "loudnessShare": get("partShare").map(|t| r(dsp::mean(cut(&t, n, x.start, x.end)), 2)),
                        "heardClearly": get("partClarity").map(|t| r(median(cut(&t, n, x.start, x.end)), 2))})
                })
                .collect();
            let rivals: Vec<Value> = s.data["pairs"].as_array().into_iter().flatten().filter(|p| p["a"] == n.as_str() || p["b"] == n.as_str()).take(5).cloned().collect();
            out.push(json!({"name": n, "overall": info, "placement": place, "sections": sections, "rivals": rivals,
                "issues": of(Domain::Balance).iter().chain(&of(Domain::Voice)).filter(|i| i.affected_tracks.contains(n)).take(12).map(|i| brief(i)).collect::<Vec<_>>()}));
        }
        return Ok(json!({"audition": a.id, "parts": out}));
    }
    let grid = matrix(a, from, to).map(|(names, g)| {
        let mut list: Vec<(f64, usize, usize)> =
            (0..names.len()).flat_map(|i| (0..names.len()).map(move |j| (i, j))).filter(|(i, j)| i != j && g[*i][*j].is_finite()).map(|(i, j)| (g[i][j], i, j)).collect();
        list.sort_by(|x, y| y.0.total_cmp(&x.0));
        list.iter().take(12).map(|(v, i, j)| json!({"covered": names[*i], "by": names[*j], "share": r(*v, 2)})).collect::<Vec<_>>()
    });
    Ok(json!({
        "audition": a.id, "explained": s.data["balance"]["explained"], "explainedByBand": s.data["balance"]["explainedByBand"], "parts": s.data["balance"]["parts"], "placement": s.data["placement"],
        "rivals": s.data["balance"]["rivals"], "whoCoversWhom": grid, "interplay": s.data["interplay"], "space": s.data["space"], "issues": of(Domain::Balance).iter().take(20).map(|i| brief(i)).collect::<Vec<_>>(),
        "note": s.data["balance"]["note"],
    }))
}
fn by_domain(a: &Analysis, domains: &[Domain], n: usize) -> Vec<Value> {
    a.issues.iter().filter(|i| domains.contains(&i.domain)).take(n).map(brief).collect()
}
pub fn audio(a: &Analysis, topic: Option<&str>) -> Result<Value> {
    let s = &a.need("sound")?.data;
    let all = ["levels", "spectrum", "stereo", "defects", "rhythm", "harmony", "pumping"];
    let mut out = json!({"audition": a.id, "samples": s["samples"], "rate": s["rate"], "channels": s["channels"]});
    match topic {
        Some("playback") => out["playback"] = a.need("playback")?.data.clone(),
        Some("space") => out["space"] = a.need("stems")?.data["space"].clone(),
        Some(t) => {
            ensure!(all.contains(&t), "Choose {}, space or playback", all.join(", "));
            out[t] = s[t].clone();
        }
        None => {
            for t in all {
                out[t] = s[t].clone();
            }
            out["playback"] = a.data("playback").clone();
            out["issues"] = json!(by_domain(a, &[Domain::Sound], 25));
        }
    }
    Ok(out)
}
pub fn voice(a: &Analysis, name: Option<&str>) -> Result<Value> {
    let d = &a.need("voice")?.data;
    let list = d["voices"].as_array().cloned().unwrap_or_default();
    if let Some(n) = name {
        let v = list
            .iter()
            .find(|v| v["name"] == n)
            .with_context(|| format!("No voice called {n}. Voices: {}", list.iter().filter_map(|v| v["name"].as_str()).collect::<Vec<_>>().join(", ")))?;
        return Ok(
            json!({"audition": a.id, "voice": v, "issues": a.issues.iter().filter(|i| i.affected_tracks.iter().any(|t| t == n)).take(20).map(brief).collect::<Vec<_>>()}),
        );
    }
    Ok(json!({
        "audition": a.id, "lead": d["lead"], "isolated": d["isolated"], "tuningA4": d["tuningA4"],
        "voices": list.iter().map(|v| json!({"name": v["name"], "summary": v["summary"], "articulation": v["articulation"], "phrases": v["phrases"].as_array().map_or(0, Vec::len)})).collect::<Vec<_>>(),
        "traces": d["traces"].as_array().into_iter().flatten().map(|t| json!({"name": t["name"], "summary": t["summary"]})).collect::<Vec<_>>(),
        "strongestDisagreements": d["layers"].as_array().into_iter().flatten().filter(|l| l["apart"].as_f64().unwrap_or(0.) > 0.5).take(12).collect::<Vec<_>>(),
        "apartMeans": "1 is where a shift, a wrong interval or a different beginning or ending starts to be noticeable",
        "issues": by_domain(a, &[Domain::Voice], 25),
    }))
}
/// True for a role the word stages treat as a voice.
pub fn is_voice(a: &Analysis, name: &str) -> bool {
    let d = a.data("stems");
    d["names"].as_array().into_iter().flatten().zip(d["roles"].as_array().into_iter().flatten()).any(|(n, r)| n == name && balance::is_voice(r.as_str().unwrap_or("")))
}
