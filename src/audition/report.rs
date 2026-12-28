//! The audition package: one report for people, the same facts for programs,
//! every review sheet and evidence for the findings that matter most. It goes
//! to a new folder and replaces nothing.
use super::{
    charts, compare,
    engine::{Analysis, slash},
    evidence::{self, Kit},
    issues::{Class, Domain, Issue, KINDS, capital},
    query::{self, when},
    store,
};
use crate::progress::say;
use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

pub const SCHEMA: &str = "soundcli/audition-report/1";

pub struct Want<'a> {
    /// Findings that get their own evidence folder.
    pub evidence: usize,
    pub against: Option<&'a Analysis>,
    /// Remarks of whoever looked at the results, kept apart from readings.
    pub notes: Option<String>,
}

/// Take a half-written folder away again when a step fails.
struct Fresh {
    dir: PathBuf,
    keep: bool,
}
impl Drop for Fresh {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}
fn folder(root: &Path, name: &str) -> Result<Fresh> {
    crate::files::folder(root)?;
    let stem = Path::new(name).file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("Recording");
    for n in 1..1000 {
        let dir = root.join(if n == 1 { format!("{stem} - Audition") } else { format!("{stem} - Audition {n}") });
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(Fresh { dir, keep: false }),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("Creating {}", dir.display())),
        }
    }
    anyhow::bail!("There are a thousand auditions of {name} already")
}
/// Findings in order of attention, with no kind crowding out the others.
fn chosen(a: &Analysis, count: usize) -> Vec<&Issue> {
    let all = charts::open(a);
    let mut out: Vec<&Issue> = Vec::new();
    for most in [1, 2, 4, usize::MAX] {
        for i in &all {
            if out.len() < count && !out.iter().any(|o| o.id == i.id) && out.iter().filter(|o| o.category == i.category).count() < most {
                out.push(i);
            }
        }
    }
    out.sort_by(|a, b| b.rank().total_cmp(&a.rank()));
    out
}

pub fn package(a: &Analysis, want: &Want) -> Result<Value> {
    let end = query::end(a);
    let name = a.head["file"]["name"].as_str().unwrap_or("Recording").to_string();
    let mut made = folder(Path::new(crate::files::OUT), &name)?;
    let dir = made.dir.clone();
    for d in ["sheets", "evidence", "data"] {
        fs::create_dir(dir.join(d))?;
    }
    say(0.05, "Drawing the sheets");
    let sheets = charts::NAMES
        .par_iter()
        .filter(|n| match **n {
            "masking-matrix" => a.stage("stems").is_some(),
            _ => true,
        })
        .map(|n| -> Result<Option<String>> {
            // A sheet without any reading is left out.
            match charts::draw(a, n, 0., end) {
                Ok(c) => {
                    c.save(&dir.join("sheets").join(format!("{n}.png")))?;
                    Ok(Some(n.to_string()))
                }
                Err(e) if e.to_string().starts_with("This audition h") => Ok(None),
                Err(e) => Err(e),
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let sheets: Vec<String> = sheets.into_iter().flatten().collect();

    say(0.25, "Cutting evidence");
    let kit = Kit::new(a)?;
    let evidence = chosen(a, want.evidence)
        .into_par_iter()
        .map(|i| -> Result<Value> {
            let mut v = kit.collect(i, &dir.join("evidence").join(&i.id), &evidence::Want::default())?;
            if let Some(o) = v.as_object_mut() {
                o.remove("readings");
                o.remove("source");
                o.insert("folder".into(), json!(slash(&dir.join("evidence").join(&i.id))));
            }
            Ok(v)
        })
        .collect::<Result<Vec<_>>>()?;

    let compared = match want.against {
        Some(old) => {
            say(0.5, "Comparing both versions");
            let v = compare::run(old, a)?;
            let from = compare::folder(old, a);
            fs::create_dir(dir.join("comparison"))?;
            for f in ["comparison.json", "comparison.png", "change-per-second.csv"] {
                if from.join(f).is_file() {
                    fs::copy(from.join(f), dir.join("comparison").join(f))?;
                }
            }
            v
        }
        None => Value::Null,
    };

    say(0.6, "Writing the tables");
    let data = dir.join("data");
    query::seconds(a).csv(&data.join("seconds.csv"))?;
    store::jsonl(&data.join("findings.jsonl"), &a.issues.iter().map(|i| json!(i)).collect::<Vec<_>>())?;
    fs::write(data.join("findings.csv"), findings_csv(&a.issues))?;
    let sections = query::sections(a);
    crate::files::write(data.join("sections.json"), &json!(sections))?;

    let overview = query::overview(a);
    let mut out = json!({
        "schema": SCHEMA, "created": crate::audition::engine::now(), "software": format!("soundCLI {}", env!("CARGO_PKG_VERSION")), "engine": a.head["engine"],
        "audition": a.id, "file": a.head["file"], "media": a.head["media"], "origin": a.head["origin"],
        "status": status(a), "notes": want.notes, "overview": overview, "findings": a.issues, "evidence": evidence,
        "sound": a.data("sound"), "stems": query::stems(a, None, None, 0., end).unwrap_or(Value::Null), "voice": a.data("voice"), "playback": a.data("playback"),
        "sections": sections, "comparison": compared,
    });
    let text = markdown(a, &out, &sheets);
    let report = dir.join("Audition report.md");
    fs::write(&report, text)?;
    crate::files::write(dir.join("report.json"), &out)?;
    made.keep = true;
    let files = walk(&dir)?;
    out = json!({
        "schema": SCHEMA, "audition": a.id, "folder": slash(&dir), "report": slash(&report), "data": slash(&dir.join("report.json")),
        "sheets": sheets.iter().map(|s| slash(&dir.join("sheets").join(format!("{s}.png")))).collect::<Vec<_>>(),
        "evidence": out["evidence"].as_array().into_iter().flatten().map(|e| json!({"issue": e["issue"]["id"], "folder": e["folder"], "picture": e["picture"]})).collect::<Vec<_>>(),
        "comparison": (!out["comparison"].is_null()).then(|| slash(&dir.join("comparison").join("comparison.png"))),
        "files": files.0, "bytes": files.1, "issues": out["overview"]["issues"], "first": out["overview"]["first"], "picture": slash(&dir.join("sheets").join("song-map.png")),
        "note": "Nothing was played. The audited file and all its sources are unchanged",
    });
    say(1., "The package is complete");
    Ok(out)
}
fn walk(dir: &Path) -> Result<(usize, u64)> {
    let (mut n, mut size) = (0, 0);
    for e in fs::read_dir(dir)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            let (a, b) = walk(&e.path())?;
            n += a;
            size += b;
        } else {
            n += 1;
            size += e.metadata()?.len();
        }
    }
    Ok((n, size))
}
fn status(a: &Analysis) -> Value {
    let has = |s: &str| a.stage(s).is_some();
    let areas =
        [("sound", "Sound of the finished file"), ("stems", "Placed stems, balance and masking"), ("voice", "Voices"), ("playback", "Other loudspeakers, simulated")];
    json!({
        "measured": areas.iter().filter(|x| has(x.0)).map(|x| x.1).collect::<Vec<_>>(),
        "notMeasured": areas.iter().filter(|x| !has(x.0)).map(|x| x.1).collect::<Vec<_>>(),
        "visuallyInspected": "Not by this software. It draws sheets for a reviewer",
        "auditioned": "No. Nothing was played or listened to",
        "unverified": query::limits(a),
    })
}
fn findings_csv(list: &[Issue]) -> String {
    let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let mut out = String::from(
        "id,area,kind,severity,score,confidence,start_seconds,end_seconds,peak_seconds,peak_sample,places,parts,summary,possible_causes,suggested_actions\n",
    );
    for i in list {
        let word = |v: Value| v.as_str().unwrap_or("").to_string();
        let peak = i.location.as_ref().map_or(Value::Null, |l| l["peak"].clone());
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            i.id,
            word(json!(i.domain)),
            word(json!(i.class)),
            word(json!(i.severity)),
            i.score,
            i.confidence,
            i.start_seconds,
            i.end_seconds,
            i.peak_seconds,
            peak["sample"].as_u64().map_or(String::new(), |v| v.to_string()),
            i.occurrences.len().max(1),
            q(&i.affected_tracks.join("; ")),
            q(&i.summary),
            q(&i.possible_causes.join("; ")),
            q(&i.suggested_actions.join("; ")),
        );
    }
    out
}

fn kind(c: Class) -> &'static str {
    match c {
        Class::ConfirmedError => "Confirmed error",
        Class::MeasuredAnomaly => "Measured anomaly",
        Class::ArtisticIssue => "Matter of taste",
        Class::IntentionalEffect => "Intended",
        Class::InsufficientEvidence => "Not enough evidence",
    }
}
fn cell(s: &str) -> String {
    s.replace('|', "/").replace('\n', " ")
}
/// A number with its unit, or a dash.
fn num(v: &Value, places: usize, unit: &str) -> String {
    v.as_f64().map_or("–".into(), |x| {
        // No minus sign in front of a value that rounds to zero.
        let k = 10f64.powi(places as i32);
        let x = (x * k).round() / k + 0.;
        format!("{x:.places$}{}{unit}", if unit.is_empty() || unit.starts_with('%') { "" } else { " " })
    })
}
fn digits(trial: &Value) -> usize {
    if trial["unit"] == "%" { 0 } else { 2 }
}
fn percent(v: &Value) -> String {
    v.as_f64().map_or("–".into(), |x| format!("{:.0}%", x * 100.))
}
fn row(out: &mut String, cells: &[String]) {
    let _ = writeln!(out, "| {} |", cells.iter().map(|c| cell(c)).collect::<Vec<_>>().join(" | "));
}
fn head(out: &mut String, cells: &[&str]) {
    let _ = writeln!(out, "| {} |\n|{}", cells.join(" | "), " --- |".repeat(cells.len()));
}
fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn clock(v: &Value) -> String {
    v.as_f64().map_or("–".into(), |t| when(t, t))
}
fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The report for people. Every number comes from the stored readings.
fn markdown(a: &Analysis, all: &Value, sheets: &[String]) -> String {
    let mut o = String::new();
    let v = &all["overview"];
    let w = &mut o;
    let title = Path::new(text(&v["file"])).file_stem().and_then(|s| s.to_str()).unwrap_or("Recording").to_string();
    let _ = writeln!(w, "# Audition report\n\n**{title}**\n");
    let mut facts = vec![when(0., query::end(a)).split(" to ").last().unwrap_or("").to_string()];
    let s = a.data("sound");
    if !s.is_null() {
        facts.push(format!("{}, {} kHz", if s["channels"] == 1 { "mono" } else { "stereo" }, s["rate"].as_f64().unwrap_or(0.) / 1000.));
    }
    let _ = writeln!(w, "{}. {}, analysis `{}`.\n", facts.join(", "), text(&all["software"]), a.id);
    let _ = writeln!(
        w,
        "Every statement comes from measurement of the decoded sound and the placed stems. No model was used, nothing was played and nothing was changed. The software cannot hear, so matters of taste are questions for a listener, not verdicts.\n"
    );

    if let Some(n) = all["notes"].as_str() {
        let _ = writeln!(w, "## Reviewer's notes\n\n{}\n", n.trim());
    }

    let c = &v["issues"];
    let count = |k: &str| c[k].as_u64().unwrap_or(0) as usize;
    let _ = writeln!(w, "## In short\n");
    let _ = writeln!(
        w,
        "- {}, {}, {}, {}{}.",
        plural(count("confirmedErrors"), "confirmed technical error", "confirmed technical errors"),
        plural(count("measuredAnomalies"), "measured anomaly", "measured anomalies"),
        plural(count("artisticIssues"), "matter of taste", "matters of taste"),
        plural(count("intentionalEffects"), "intended effect", "intended effects"),
        match count("insufficientEvidence") {
            0 => String::new(),
            n => format!(" and {} without enough evidence", plural(n, "observation", "observations")),
        }
    );
    let l = &s["levels"];
    if !l.is_null() {
        let _ = writeln!(
            w,
            "- Sound: {} integrated, true peak {} at {}, {}, {}.",
            num(&l["integratedLufs"], 1, "LUFS"),
            num(&l["truePeakDbtp"], 1, "dBTP"),
            clock(&l["truePeakAtSeconds"]),
            plural(s["defects"]["clicks"].as_u64().unwrap_or(0) as usize, "break in the wave", "breaks in the wave"),
            plural(s["defects"]["dropouts"].as_u64().unwrap_or(0) as usize, "dropout", "dropouts"),
        );
    }
    if let Some(x) = v["stems"]["leadHeard"]["heardClearly"].as_f64() {
        let who: Vec<&str> = list(&v["stems"]["leadHeard"]["coveredBy"]).filter_map(|c| c["part"].as_str()).collect();
        let _ = writeln!(w, "- While the lead sings, {:.0}% of its word-carrying range stands clear of the other parts. Covering most: {}.", x * 100., who.join(", "));
    }
    let _ = writeln!(w);

    // Findings.
    let open = charts::open(a);
    // The most telling picture of each finding with evidence.
    let shown: std::collections::BTreeMap<&str, &str> =
        list(&all["evidence"]).filter_map(|e| Some((e["issue"]["id"].as_str()?, e["picture"].as_str()?.rsplit('/').next()?))).collect();
    if !open.is_empty() {
        let _ = writeln!(
            w,
            "## Look here first\n\nOne entry for each kind of finding, the strongest place first. Links lead to the most telling picture. The folder around it holds excerpts, single parts and a sheet with all readings on one time axis.\n"
        );
        for (k, g) in kinds(&open).iter().take(12).enumerate() {
            let i = g[0];
            let name = capital(&i.category.replace('-', " "));
            let name = shown.get(i.id.as_str()).map_or(name.clone(), |f| format!("[{name}](evidence/{}/{f})", i.id));
            let mut also: Vec<String> = g[1..].iter().map(|i| when(i.start_seconds, i.start_seconds)).collect();
            also.dedup();
            let more = also.len().saturating_sub(8);
            also.truncate(8);
            let also = match (also.is_empty(), more) {
                (true, _) => String::new(),
                (_, 0) => format!(" Also at {}.", also.join(", ")),
                (_, n) => format!(" Also at {} and {n} more places.", also.join(", ")),
            };
            let _ = writeln!(
                w,
                "{}. **{name}**, {}. {}.{also} *{}, {} severity, {} sure.* Suggested: {}",
                k + 1,
                when(i.start_seconds, i.end_seconds),
                i.summary.trim_end_matches('.'),
                kind(i.class),
                text(&json!(i.severity)),
                percent(&json!(i.confidence)),
                if i.suggested_actions.is_empty() { "look at the evidence".to_string() } else { i.suggested_actions.join(". ") }
            );
        }
        let _ = writeln!(w, "\n## Every finding in order of attention\n\nConfidence says how certain the reading is, not how audible it is.\n");
        head(w, &["", "When", "What", "Kind", "Severity", "Confidence", "Suggested correction"]);
        for (k, i) in open.iter().enumerate() {
            let id = i.category.replace('-', " ");
            let id = shown.get(i.id.as_str()).map_or(id.clone(), |f| format!("[{id}](evidence/{}/{f})", i.id));
            row(
                w,
                &[
                    format!("{}", k + 1),
                    when(i.start_seconds, i.end_seconds),
                    format!("**{id}**. {}", i.summary),
                    kind(i.class).into(),
                    text(&json!(i.severity)).to_string(),
                    percent(&json!(i.confidence)),
                    i.suggested_actions.join(". "),
                ],
            );
        }
        let _ = writeln!(w);
    }
    let tried: Vec<&Value> = list(&all["evidence"]).filter(|e| e["sound"]["trial"]["made"] == true).collect();
    if !tried.is_empty() {
        let _ = writeln!(
            w,
            "## Corrections tried on the excerpts\n\nEach suggestion was applied to a copy of its excerpt only. `ab.wav` holds the sound as it is and then the trial at equal loudness.\n"
        );
        head(w, &["Finding", "Trial", "Reading", "Before", "After", "Listen"]);
        for e in tried {
            let (id, t) = (text(&e["issue"]["id"]), &e["sound"]["trial"]);
            row(
                w,
                &[
                    id.into(),
                    capital(text(&t["what"])),
                    text(&t["reading"]).into(),
                    num(&t["before"], digits(t), text(&t["unit"])),
                    num(&t["after"], digits(t), text(&t["unit"])),
                    format!("[ab.wav](evidence/{id}/ab.wav), [difference.wav](evidence/{id}/difference.wav)"),
                ],
            );
        }
        let _ = writeln!(w);
    }

    delivery(w, a);
    balance(w, a, &all["stems"]);
    voice(w, a.data("voice"));
    sections(w, &all["sections"]);
    playback(w, a.data("playback"));
    comparison(w, &all["comparison"]);

    let calm: Vec<&Issue> = a.issues.iter().filter(|i| i.class == Class::IntentionalEffect).collect();
    if !calm.is_empty() {
        let _ = writeln!(w, "## Treated as intended\n");
        let why = |i: &Issue| {
            i.evidence.iter().rev().find_map(|e| e.strip_prefix("Marked as intended: ")).map_or("A fade or silence at the start or end".to_string(), str::to_owned)
        };
        let mut reasons: Vec<String> = calm.iter().map(|i| why(i)).collect();
        reasons.sort();
        reasons.dedup();
        for r in reasons {
            let _ = writeln!(w, "{}:\n", r.trim_end_matches('.'));
            let mut own: Vec<&&Issue> = calm.iter().filter(|i| why(i) == r).collect();
            own.sort_by(|a, b| a.start_seconds.total_cmp(&b.start_seconds));
            for i in own {
                let _ = writeln!(w, "- {}: {}", when(i.start_seconds, i.end_seconds), i.summary.trim_end_matches('.'));
            }
            let _ = writeln!(w);
        }
    }
    let clean: Vec<(Domain, Vec<String>)> = [Domain::Sound, Domain::Balance, Domain::Voice]
        .into_iter()
        .map(|d| {
            (d, KINDS.iter().filter(|k| k.1 == d && query::looked_for(a, k) && !a.issues.iter().any(|i| i.category == k.0)).map(|k| k.0.replace('-', " ")).collect())
        })
        .filter(|x: &(_, Vec<String>)| !x.1.is_empty())
        .collect();
    if !clean.is_empty() {
        let _ = writeln!(w, "## Looked for and not found\n");
        for (d, kinds) in clean {
            let _ = writeln!(w, "- {}: {}", capital(text(&json!(d))), kinds.join(", "));
        }
        let _ = writeln!(w);
    }
    let _ = writeln!(w, "## Status of these statements\n");
    let t = &all["status"];
    let join = |k: &str| list(&t[k]).filter_map(Value::as_str).collect::<Vec<_>>().join(". ");
    let _ = writeln!(w, "- Measured: {}", join("measured"));
    if !join("notMeasured").is_empty() {
        let _ = writeln!(w, "- Not measured: {}", join("notMeasured"));
    }
    let _ = writeln!(w, "- Visually inspected: {}\n- Auditioned: {}", text(&t["visuallyInspected"]), text(&t["auditioned"]));
    for l in list(&t["unverified"]).filter_map(Value::as_str).skip(1) {
        let _ = writeln!(w, "- Unverified: {l}");
    }
    let _ = writeln!(w, "\n## Files\n");
    for s in sheets {
        let _ = writeln!(w, "- [{}](sheets/{s}.png)", s.replace('-', " "));
    }
    let _ = writeln!(
        w,
        "- [report.json](report.json): everything in this report and more, for programs\n- [findings.csv](data/findings.csv), [findings.jsonl](data/findings.jsonl), [seconds.csv](data/seconds.csv)"
    );
    o
}
/// Findings grouped by kind, each group and the groups in order of attention.
fn kinds<'a>(open: &[&'a Issue]) -> Vec<Vec<&'a Issue>> {
    let mut out: Vec<Vec<&Issue>> = Vec::new();
    for i in open {
        match out.iter_mut().find(|g| g[0].category == i.category) {
            Some(g) => g.push(i),
            None => out.push(vec![i]),
        }
    }
    out
}
fn delivery(w: &mut String, a: &Analysis) {
    let s = a.data("sound");
    let _ = writeln!(w, "## Technical delivery\n");
    head(w, &["Reading", "Value", "Note"]);
    let mut add = |n: &str, value: String, note: &str| row(w, &[n.into(), value, note.into()]);
    if !s.is_null() {
        let l = &s["levels"];
        add("Integrated loudness", num(&l["integratedLufs"], 1, "LUFS"), "Streaming services play music back near -14 LUFS");
        add("Loudness range", num(&l["loudnessRangeLu"], 1, "LU"), "");
        add("Loudest three seconds", format!("{} at {}", num(&l["maxShortTerm"]["value"], 1, "LUFS"), clock(&l["maxShortTerm"]["atSeconds"])), "");
        add("True peak", format!("{} at {}", num(&l["truePeakDbtp"], 2, "dBTP"), clock(&l["truePeakAtSeconds"])), "-1 dBTP leaves room for lossy encoding");
        add("Samples at full scale", format!("{}", l["fullScaleSamples"]), "");
        add("Flat tops", format!("{}", l["flatTopRuns"]), "Runs of equal peaks, the mark of clipping");
        add("Peak above average", num(&l["crestDb"]["median"], 1, "dB"), "Median over 3 s");
        add("Constant offset", num(&l["dcOffset"]["worstDbfs"], 0, "dBFS"), "Harmless below -60 dBFS");
        let d = &s["defects"];
        add("Breaks, dropouts, repeated blocks", format!("{}, {}, {}", d["clicks"], d["dropouts"], d["repeatedBlocks"]), "");
        let t = &s["stereo"];
        add("Worst loss in mono", num(&json!(t["worstMonoDeltaDb"].as_f64().map(|v| -v)), 1, "dB"), "Over half a second");
        add("Mains hum", if list(&s["spectrum"]["mainsHum"]).any(|h| h["present"] == true) { "Found".into() } else { "None".into() }, "");
        let h = &s["harmony"];
        add("Tuning", num(&h["tuningA4"], 1, "Hz"), "Concert pitch A4, from all sound together");
        let b = &s["rhythm"]["bpm"];
        add("Tempo", format!("{} (from {} to {})", num(&b["median"], 1, "BPM"), num(&b["p5"], 0, ""), num(&b["p95"], 0, "")), "");
    }
    let _ = writeln!(w);
}
fn balance(w: &mut String, a: &Analysis, s: &Value) {
    if s.is_null() || a.stage("stems").is_none() {
        return;
    }
    let _ = writeln!(w, "## Stems, balance and masking\n\nThe placed stems rebuild {} of the finished sound.\n", percent(&s["explained"]));
    head(w, &["Part", "Starts at", "Placement", "Share of loudness", "Stands clear", "Mostly covered by"]);
    let of = |n: &str| list(&s["placement"]).find(|p| p["name"] == n).cloned().unwrap_or(Value::Null);
    for p in list(&s["parts"]) {
        let q = of(text(&p["name"]));
        let m = &q["measured"];
        let place = match text(&q["state"]) {
            "confirmed" => format!("confirmed within {}", num(&json!(m["lagMs"].as_f64().map(|v| v.abs().max(0.001))), 3, "ms")),
            "confirmed in part" => {
                format!("confirmed within {} in {} of the windows", num(&json!(m["lagMs"].as_f64().map(|v| v.abs().max(0.001))), 3, "ms"), percent(&m["agreement"]))
            }
            _ if !q["arrivesAfter"].is_null() => format!("{} after {}", num(&q["arrivesAfter"]["ms"], 1, "ms"), text(&q["arrivesAfter"]["part"])),
            other => other.to_string(),
        };
        row(w, &[text(&p["name"]).into(), num(&q["startsAt"], 3, "s"), place, percent(&p["loudnessShare"]), percent(&p["clarity"]), text(&p["mostlyCoveredBy"]).into()]);
    }
    let _ = writeln!(
        w,
        "\nStarts at is the time at which the file begins in the mix. Stands clear is the share of a part that no other part hides, half of the time or more.\n"
    );
    if let Some((names, grid)) = query::matrix(a, 0., query::end(a)) {
        let mut pairs: Vec<(f64, usize, usize)> = (0..names.len())
            .flat_map(|i| (0..names.len()).map(move |j| (i, j)))
            .filter(|(i, j)| i != j && grid[*i][*j].is_finite())
            .map(|(i, j)| (grid[i][j], i, j))
            .collect();
        pairs.sort_by(|x, y| y.0.total_cmp(&x.0));
        let _ = writeln!(
            w,
            "Strongest masking over the whole file, as the share of a part that another one hides: {}.\n",
            pairs.iter().take(8).map(|p| format!("{} {:.0}% by {}", names[p.1], p.0 * 100., names[p.2])).collect::<Vec<_>>().join(", ")
        );
    }
    let g = &a.data("stems")["gainAfterKicks"];
    if let Some(d) = g["dipDb"].as_f64() {
        let _ = writeln!(
            w,
            "After {} bass drum hits the finished mix turns its upper bands down by {d:.1} dB. {}\n",
            g["hits"],
            if d < 1. { "The master does not pump." } else { "The master pumps." }
        );
    }
}
fn voice(w: &mut String, v: &Value) {
    if v.is_null() {
        return;
    }
    let mut any = false;
    for t in list(&v["traces"]) {
        let s = &t["summary"];
        if !any {
            let _ = writeln!(w, "## Voices\n");
        }
        any = true;
        let _ = writeln!(w, "**{}**, followed from {} to the mix:\n", text(&t["name"]), text(&s["original"]));
        head(w, &["Version", "Same movement", "Consonants", "Syllable movement", "Clean tone", "Pitch", "Formants"]);
        for x in list(&s["versions"]) {
            let f: Vec<f64> = list(&x["formantRatio"]).filter_map(Value::as_f64).collect();
            row(
                w,
                &[
                    text(&x["name"]).into(),
                    num(&x["envelopeScore"], 2, ""),
                    num(&x["consonantChangeDb"], 1, "dB"),
                    num(&x["syllableMovementDb"], 1, "dB"),
                    num(&x["harmonicityChangeDb"], 1, "dB"),
                    num(&x["pitchCents"], 1, "cents"),
                    if f.is_empty() {
                        "–".into()
                    } else {
                        format!("{:+.1}%", f.iter().map(|v| v - 1.).max_by(|a, b| a.abs().total_cmp(&b.abs())).unwrap_or(0.) * 100.)
                    },
                ],
            );
        }
        let _ = writeln!(
            w,
            "\nSame movement is 1 when every band moves like the original. The other columns are changes against the original. Columns without a value cannot be read inside a mixture.\n"
        );
        for c in list(&s["causes"]) {
            let _ = writeln!(w, "- {}: from \"{}\" on, {}", capital(text(&c["cause"])), text(&c["entersAt"]), text(&c["words"]));
        }
        let _ = writeln!(w);
    }
    let layers: Vec<&Value> = list(&v["layers"]).filter(|l| l["apart"].as_f64().unwrap_or(0.) > 0.5).take(8).collect();
    if !layers.is_empty() {
        let _ = writeln!(w, "Phrases in which another take differs most from the lead:\n");
        head(w, &["When", "Take", "Differs in", "Comes in", "Syllables", "Lets go", "Pitch", "Level"]);
        for l in layers {
            let when = when(l["start"].as_f64().unwrap_or(0.), l["end"].as_f64().unwrap_or(0.));
            // Without a match the shift of the syllables means nothing.
            let shift = if l["agreement"].as_f64().unwrap_or(0.) > 0.35 { num(&l["lagMs"], 0, "ms") } else { num(&Value::Null, 0, "ms") };
            row(
                w,
                &[
                    when,
                    text(&l["voice"]).into(),
                    text(&l["mostly"]).into(),
                    num(&l["startGapMs"], 0, "ms"),
                    shift,
                    num(&l["endGapMs"], 0, "ms"),
                    num(&l["cents"], 0, "cents"),
                    num(&l["levelAgainstLeadDb"], 1, "dB"),
                ],
            );
        }
        let _ = writeln!(w, "\nPositive times are later than the lead. A dash means that the two could not be matched there.\n");
    }
}
fn sections(w: &mut String, v: &Value) {
    if list(v).count() < 2 {
        return;
    }
    let _ = writeln!(w, "## Section by section\n");
    head(w, &["Section", "Time", "Loudness", "Loss in mono", "Lead stands clear", "Tone against the song", "First findings"]);
    for s in list(v) {
        let x = &s["sound"];
        let tone: Vec<String> =
            super::spectrum::REGIONS.iter().filter_map(|b| Some(format!("{} {:+.1} dB", band(b.0), x["bandsAgainstSongDb"][b.0].as_f64()?))).collect();
        let time = when(s["start"].as_f64().unwrap_or(0.), s["end"].as_f64().unwrap_or(0.));
        row(
            w,
            &[
                text(&s["name"]).into(),
                time,
                num(&x["loudnessLufs"], 1, "LUFS"),
                num(&x["monoLossDb"], 1, "dB"),
                percent(&s["lead"]["heardClearly"]),
                if tone.is_empty() { "as usual".into() } else { tone.join(", ") },
                list(&s["issues"]).filter_map(Value::as_str).take(3).collect::<Vec<_>>().join(", "),
            ],
        );
    }
    let _ = writeln!(w);
}
/// Region names as frequencies.
fn band(name: &str) -> String {
    super::spectrum::REGIONS.iter().find(|b| b.0 == name).map_or(name.to_string(), super::spectrum::figures)
}
fn playback(w: &mut String, v: &Value) {
    if v.is_null() || list(&v["systems"]).next().is_none() {
        return;
    }
    let _ = writeln!(w, "## On other loudspeakers\n\nSimulated by filters. They show tendencies, not a particular product.\n");
    head(w, &["System", "Loudness", "Largest loss", "Parts that fall behind the lead most"]);
    for s in list(&v["systems"]) {
        let behind: Vec<String> = list(&s["parts"])
            .filter(|p| p["againstLeadDb"].as_f64().unwrap_or(0.) < -3.)
            .take(3)
            .map(|p| format!("{} {}", text(&p["part"]), num(&p["againstLeadDb"], 0, "dB")))
            .collect();
        row(
            w,
            &[
                format!("{}. {}", capital(text(&s["system"])), text(&s["about"])),
                num(&s["loudnessChangeLu"], 1, "LU"),
                format!("{} at {}", num(&s["largestShortTermLossLu"], 1, "LU"), clock(&s["atSeconds"])),
                if behind.is_empty() { "–".into() } else { behind.join(", ") },
            ],
        );
    }
    let l = &v["lossy"];
    if !l.is_null() {
        let _ = writeln!(w, "\n{}: true peak {}, loudness change {}.", text(&l["about"]), num(&l["truePeakDbtp"], 2, "dBTP"), num(&l["loudnessChangeLu"], 2, "LU"));
    }
    let _ = writeln!(w);
}
fn comparison(w: &mut String, c: &Value) {
    if c.is_null() {
        return;
    }
    let _ = writeln!(w, "## Compared with {}\n", text(&c["before"]["audition"]));
    let (g, l) = (&c["alignment"], &c["loudness"]);
    let (late, louder, left) = (g["laterMs"].as_f64().unwrap_or(0.), l["louderLu"].as_f64().unwrap_or(0.), c["sound"]["leftAfterMatchingDb"].as_f64().unwrap_or(0.));
    let _ = writeln!(
        w,
        "{} {} Everything below is read at equal loudness. After subtracting the earlier version, what is left lies {:.1} dB below this version{}.\n",
        if late.abs() < 0.1 {
            "The same moment lies at the same time in both versions.".to_string()
        } else {
            format!("The same moment comes {:.1} ms {} in this version.", late.abs(), if late > 0. { "later" } else { "earlier" })
        },
        if louder.abs() < 0.1 {
            "Both are equally loud.".to_string()
        } else {
            format!("This version is {:.1} LU {}.", louder.abs(), if louder > 0. { "louder" } else { "softer" })
        },
        -left,
        if left < -30. { ", so both hold the same mix with local changes" } else { "" },
    );
    head(w, &["Reading", "Before", "This version", "Change"]);
    for x in list(&c["overall"]) {
        let u = text(&x["unit"]);
        let d = if u == "Hz" { 0 } else { 2 };
        row(
            w,
            &[
                capital(text(&x["reading"])),
                num(&x["before"], d, u),
                num(&x["after"], d, u),
                format!("{}{}", num(&x["change"], d, u), x["verdict"].as_str().map_or(String::new(), |v| format!(", {v}"))),
            ],
        );
    }
    let _ = writeln!(w);
    if let Some(s) = list(&c["sectionsByChange"]).next() {
        let _ = writeln!(w, "- {} changed most, with {} left after matching", text(&s["name"]), num(&s["leftAfterMatchingDb"], 1, "dB"));
    }
    let tone: Vec<String> = c["sound"]["toneChangeDb"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|t| t.1.as_f64().unwrap_or(0.).abs() >= 0.3)
        .map(|(k, v)| format!("{} {:+.1} dB", band(k), v.as_f64().unwrap_or(0.)))
        .collect();
    let _ = writeln!(w, "- Tone: {}", if tone.is_empty() { "no band moved by more than 0.3 dB".into() } else { tone.join(", ") });
    let f = &c["findings"];
    for (k, t) in [("resolved", "No longer found"), ("introduced", "New")] {
        let v: Vec<String> =
            list(&f[k]).take(12).map(|i| format!("{} at {}", text(&i["category"]).replace('-', " "), text(&i["when"]).split(" to ").next().unwrap_or(""))).collect();
        let _ = writeln!(w, "- {t} ({}): {}", list(&f[k]).count(), if v.is_empty() { "nothing".into() } else { v.join(", ") });
    }
    let edge = list(&f["atTheirLimit"]).count();
    if edge > 0 {
        let _ = writeln!(w, "- At their limit ({edge}): found in one version only, though they come from stems that are the same files in both");
    }
    let _ = writeln!(w, "- Remaining: {}\n\nSee [comparison.png](comparison/comparison.png).\n", f["remaining"]);
}

#[cfg(test)]
mod tests {
    use super::{super::issues::Domain, *};
    #[test]
    fn a_new_folder_every_time_and_none_left_after_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = folder(dir.path(), "Song.wav").unwrap();
        a.keep = true;
        let b = folder(dir.path(), "Song.wav").unwrap();
        assert!(a.dir.ends_with("Song - Audition") && b.dir.ends_with("Song - Audition 2"));
        let gone = b.dir.clone();
        drop(b);
        assert!(!gone.exists() && a.dir.exists());
    }
    #[test]
    fn tables_survive_awkward_text() {
        let i = Issue::new("mud", Domain::Sound, Class::ArtisticIssue, 1., 2.).say("A \"wide\", loud | part");
        let t = findings_csv(&[i]);
        assert!(t.lines().count() == 2 && t.contains("\"A \"\"wide\"\", loud | part\""));
        let mut s = String::new();
        row(&mut s, &["a|b".into(), num(&json!(-0.0), 1, "dB"), num(&Value::Null, 1, "dB")]);
        assert_eq!(s, "| a/b | 0.0 dB | – |\n");
    }
    #[test]
    fn kinds_keep_the_order_of_attention() {
        let make = |c: &str, at: f64| Issue::new(c, Domain::Sound, Class::ArtisticIssue, at, at + 1.);
        let all = [make("mud", 1.), make("harsh", 2.), make("mud", 3.)];
        let g = kinds(&all.iter().collect::<Vec<_>>());
        assert!(g.len() == 2 && g[0].len() == 2 && g[0][1].start_seconds == 3. && g[1][0].category == "harsh");
    }
    #[test]
    fn regions_read_as_frequencies() {
        for b in super::super::spectrum::REGIONS {
            let t = band(b.0);
            assert!(t.ends_with("Hz") && t.contains(" to "), "{t}");
        }
    }
}
