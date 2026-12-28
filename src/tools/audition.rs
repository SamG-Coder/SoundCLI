//! Tools for the audition: check a sound by measurement and ask about the
//! result.
use super::{Tool, note, seconds};
use crate::{
    audition::{
        charts,
        clock::Stem,
        compare,
        engine::{self, Analysis},
        evidence::{self, Kit},
        issues::Issue,
        layout::{self, Layout, Named},
        query::{self, Filter, METRICS, Rank},
        report,
        settings::Settings,
    },
    clock::Clock,
    files,
    param::{Param, Values, choice, data, flag, list, num, text},
    problem, progress, session,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use std::path::Path;

const WHICH: Param = text("audition", "Id of an audition, or the name of the session or file. The newest one without it");
const FROM: Param = data("from", "Start in seconds or as 1:02.5");
const TO: Param = data("to", "End");
const HEAR: Param = flag("hear", false, "Send the sound itself along, for a model that can hear");

pub const LIST: &[Tool] = &[
    Tool {
        name: "audition",
        about: "Check a session or a sound file completely by measurement: loudness, tone, stereo, faults such as clicks and dropouts, which track hides which, voices, rhythm, and how it holds up on small speakers. Returns the findings that matter most, each with time, cause and a suggested change. A second run only measures what changed.",
        params: &[
            text("input", "A session or a sound file. The newest session without it"),
            list("stems", "For a sound file: the files of its parts, or a folder with them. Names come from the file names"),
            data("roles", "Roles of stems by name, such as {\"vox 1\": \"lead-vocal\"}. Guessed from the names without it"),
            data("sections", "Sections of a sound file, such as [[0, \"Intro\"], [\"0:31\", \"Verse\"]]. Found by measurement without it"),
            data("intended", "Places that are meant to be so: [{\"from\": 0, \"to\": 4, \"kinds\": [\"fade-in\"], \"why\": \"slow opening\"}]"),
            data("limits", "Other limits, such as {\"audio\": {\"mono-loss-db\": 3}}. The guide topic audition lists them"),
            flag("playback", true, "Also judge phones, laptops, one speaker and coded files"),
            flag("fresh", false, "Measure everything again"),
        ],
        needs: &[],
        plain: &["input"],
        example: "soundcli audition night-drive",
        reads: true,
        run: audition,
    },
    Tool {
        name: "audition_issues",
        about: "List the findings of an audition in order of attention, and filter them by kind, area, track, severity or time. Names a kind that was looked for and not found. With full every finding comes with its measurements, causes and suggestions.",
        params: &[
            WHICH,
            text("kind", "One kind such as lead-covered, mud, click or mono-loss"),
            choice("area", &["any", "sound", "balance", "voice"], "Area to look at"),
            text("track", "Only findings about this track"),
            choice("severity", &["low", "medium", "high", "critical"], "Least severity"),
            choice("class", &["open", "confirmed-error", "measured-anomaly", "artistic-issue", "intentional-effect", "insufficient-evidence"], "Kind of statement"),
            FROM,
            TO,
            text("id", "One finding with everything known about it"),
            num("count", "", 1., 200., 20., "Most findings to return"),
            flag("full", false, "Return everything about each finding"),
        ],
        needs: &[],
        plain: &["audition"],
        example: "soundcli audition_issues --kind lead-covered --full",
        reads: true,
        run: issues,
    },
    Tool {
        name: "audition_read",
        about: "Ask about an audition: overview, every section, a short range in detail, one topic of the sound, the voices, the tracks and what hides them, or the places where a reading is highest or lowest. seconds writes a table with every reading per second.",
        params: &[
            WHICH,
            choice("view", &["overview", "sections", "range", "rank", "sound", "voices", "tracks", "seconds", "list"], "What to read"),
            FROM,
            TO,
            text("track", "For tracks and rank: one track. For voices: one voice"),
            text("by", "For tracks: how much this track hides the other one"),
            choice("topic", &["all", "levels", "spectrum", "stereo", "defects", "rhythm", "harmony", "pumping", "space", "playback"], "For sound: one topic"),
            text("metric", "For rank: the reading. A wrong name lists all"),
            choice("unit", &["second", "section", "phrase", "window"], "For rank: what to compare"),
            num("window", "s", 0.05, 60., 0.5, "For rank by window: its length"),
            choice("order", &["usual", "highest", "lowest"], "For rank: which end first"),
            num("count", "", 1., 100., 10., "For rank: how many places"),
            flag("full", false, "For range: also a summary of every stored table"),
        ],
        needs: &[],
        plain: &["audition", "view"],
        example: "soundcli audition_read --view rank --metric mono-loss --count 3",
        reads: true,
        run: read,
    },
    Tool {
        name: "audition_sheet",
        about: "Draw readings on one time axis as a picture: the whole song or a few seconds. Sheets are song-map (wave, loudness, spectrogram, findings), tone-and-stereo, parts-and-masking, masking-matrix, voice and rhythm.",
        params: &[WHICH, choice("sheet", &charts::NAMES, "Which sheet"), FROM, TO],
        needs: &[],
        plain: &["audition", "sheet"],
        example: "soundcli audition_sheet --sheet parts-and-masking --from 0:40 --to 1:10",
        reads: true,
        run: sheet,
    },
    Tool {
        name: "audition_evidence",
        about: "Collect everything needed to judge one finding or a range: the passage as sound, every track in it alone, a picture of the readings, the exact sample of a break, and a careful trial of the suggested change with its reading before and after. Nothing in the session changes.",
        params: &[WHICH, text("id", "The finding, such as lead-covered-0041.20"), FROM, TO, num("around", "s", 0., 10., 1.5, "Seconds before and after"), HEAR],
        needs: &[],
        plain: &["id"],
        example: "soundcli audition_evidence lead-covered-0041.20",
        reads: true,
        run: collect,
    },
    Tool {
        name: "audition_compare",
        about: "Compare two auditions at equal loudness: what became louder, what changed its tone, what is new or missing, and which findings came or went. With from and to it writes the passage from both versions, their difference and an A/B file.",
        params: &[text("before", "The earlier audition or file"), text("after", "The later one. The newest without it"), FROM, TO, HEAR],
        needs: &["before"],
        plain: &["before", "after"],
        example: "soundcli audition_compare night-drive-1a2b3c4d night-drive-5e6f7a8b",
        reads: true,
        run: versions,
    },
    Tool {
        name: "session_fix",
        about: "Let the program repair a session: it takes the findings of the audition, makes a small change for each, renders and measures again, and keeps only what helped, as a new version that can be undone. Reports every change with its reading before and after, and what is left for you to decide.",
        params: &[
            text("session", "Name of the session. The newest one without it"),
            list("findings", "Only these findings, by id. The most important ones without it"),
            num("count", "", 1., 20., 6., "Most findings to work on"),
            flag("propose", false, "Only show the changes as operations for session_edit. Nothing is tried"),
            choice("keep", &["better", "all", "none"], "What to save: changes that helped, all of them, or nothing"),
        ],
        needs: &[],
        plain: &["session"],
        example: "soundcli session_fix night-drive --count 4",
        reads: false,
        run: fix,
    },
    Tool {
        name: "audition_report",
        about: "Write a complete report into a new folder: a readable text, all sheets, evidence for the strongest findings, and every number as JSON and CSV. For handing results to people or other programs.",
        params: &[
            WHICH,
            num("evidence", "", 0., 40., 8., "Findings that get a folder of their own"),
            text("before", "Also compare with this earlier audition"),
            text("notes", "Remarks to print at the top"),
        ],
        needs: &[],
        plain: &["audition"],
        example: "soundcli audition_report night-drive",
        reads: false,
        run: package,
    },
];

/// Name and time line of the session behind an audition.
fn origin(a: &Analysis) -> Option<Clock> {
    let o = &a.head["origin"];
    Clock::new(&o["tempo"], &o["meter"]).ok().filter(|c| o["session"].is_string() && c.musical())
}
/// Add bars and beats beside every start and end, for auditions of sessions.
fn bars(a: &Analysis, v: &mut Value) {
    fn walk(c: &Clock, v: &mut Value) {
        match v {
            Value::Object(o) => {
                if let (Some(s), Some(e)) = (o.get("start").and_then(Value::as_f64), o.get("end").and_then(Value::as_f64))
                    && let (Some(s), Some(e)) = (c.name(s), c.name(e))
                {
                    o.insert("bars".into(), json!(if s == e { s } else { format!("{s} to {e}") }));
                }
                o.values_mut().for_each(|x| walk(c, x));
            }
            Value::Array(l) => l.iter_mut().for_each(|x| walk(c, x)),
            _ => {}
        }
    }
    if let Some(c) = origin(a) {
        walk(&c, v);
    }
}
/// The audition a caller means.
fn chosen(v: &Values, key: &str) -> Result<Analysis> {
    match v.text(key) {
        Some(n) => engine::open(n),
        None => {
            let all = engine::list();
            let id = all
                .first()
                .and_then(|h| h["id"].as_str())
                .ok_or_else(|| problem("no-audition", "Nothing was auditioned yet", "Run audition with a session or a sound file"))?;
            engine::open(id)
        }
    }
}
fn time(v: &Values, key: &str) -> Result<Option<f64>> {
    let x = v.data(key);
    if x.is_null() { Ok(None) } else { seconds(x).map(Some) }
}
fn range(v: &Values, a: &Analysis) -> Result<(f64, f64)> {
    let (from, to) = (time(v, "from")?.unwrap_or(0.), time(v, "to")?.unwrap_or(query::end(a)));
    ensure!(to > from, problem("bad-time", format!("The range from {from} to {to} is empty"), format!("Choose times inside {:.1} s", query::end(a))));
    Ok((from, to))
}

/// Number of the newest version of a session.
fn latest(name: &str) -> Option<usize> {
    session::history(name).ok()?.last().map(|h| h.number)
}
/// Run the audition of a session as it is handed over. `version` is None for
/// one that is not saved. `share` is the part of the progress this takes.
fn of_session(name: &str, s: &Value, version: Option<usize>, v: Option<&Values>, share: (f64, f64)) -> Result<(Analysis, Vec<String>)> {
    let middle = share.0 + 0.4 * (share.1 - share.0);
    let mut p = progress::within(share.0, middle, || session::prepare(name, s))?;
    let (mut fresh, mut playback) = (false, true);
    if let Some(v) = v {
        p.layout.intents.extend(layout::intents(v.data("intended"), seconds)?);
        p.layout.settings = limits(v.data("limits"))?;
        (fresh, playback) = (v.flag("fresh"), v.flag("playback"));
    }
    let origin = json!({"session": name, "version": version, "state": p.key, "tempo": s["tempo"], "meter": s["meter"]});
    let a = progress::within(middle, share.1, || engine::run(&p.mix, &engine::Options { layout: Some(p.layout), origin, fresh, playback }))?;
    Ok((a, p.warnings))
}
fn audition(v: &Values) -> Result<Value> {
    let input = v.text("input");
    // A path is a file. A plain name is a session, unless only a file has it.
    let file = input.filter(|n| !session::path(n).is_file() && !n.ends_with(".json")).and_then(|n| files::input(n).ok());
    let (a, warnings) = match file {
        Some(path) => {
            let layout = Layout {
                stems: stems(v)?,
                sections: sections(v.data("sections"), &path)?,
                intents: layout::intents(v.data("intended"), seconds)?,
                settings: limits(v.data("limits"))?,
                ..Default::default()
            };
            (engine::run(&path, &engine::Options { layout: Some(layout), origin: Value::Null, fresh: v.flag("fresh"), playback: v.flag("playback") })?, Vec::new())
        }
        None => {
            if let Some(n) = input.filter(|n| n.contains('.') && !n.ends_with(".json")) {
                files::input(n)?;
            }
            ensure!(
                !v.given("stems") && !v.given("roles") && !v.given("sections"),
                problem("bad-value", "stems, roles and sections belong to sound files", "A session brings its own tracks and sections")
            );
            let (name, s) = session::open(input)?;
            of_session(&name, &s, latest(&name), Some(v), (0., 1.))?
        }
    };
    let mut o = query::overview(&a);
    bars(&a, &mut o);
    note(&mut o, "warnings", warnings);
    let mut next = vec!["audition_sheet to see the song map".to_owned()];
    if let Some(i) = charts::open(&a).first() {
        next.insert(0, format!("audition_evidence {} to judge the first finding", i.id));
        if a.head["origin"]["session"].is_string() {
            next.push(format!("session_fix {} to try the suggested changes", a.head["origin"]["session"].as_str().unwrap_or_default()));
        }
    }
    o["next"] = json!(next);
    Ok(o)
}
fn stems(v: &Values) -> Result<Vec<Stem>> {
    let mut paths = Vec::new();
    for n in v.list("stems") {
        if Path::new(n).is_dir() {
            files::check_input(Path::new(n))?;
            let known = |p: &Path| {
                p.extension().and_then(|e| e.to_str()).is_some_and(|e| ["wav", "flac", "mp3", "m4a", "ogg", "opus", "aif", "aiff"].contains(&e.to_lowercase().as_str()))
            };
            let mut inside: Vec<_> = std::fs::read_dir(n)?.flatten().map(|e| e.path()).filter(|p| known(p)).collect();
            ensure!(!inside.is_empty(), problem("no-file", format!("There are no sound files in {n}"), "Name the folder that holds the stems"));
            for path in &inside {
                files::check_input(path)?;
            }
            inside.sort();
            paths.append(&mut inside);
        } else {
            paths.push(files::input(n)?);
        }
    }
    let roles = v.data("roles");
    ensure!(roles.is_null() || roles.is_object(), problem("bad-value", "roles is not an object", "Write {\"vox 1\": \"lead-vocal\"}"));
    let list: Vec<Stem> = paths
        .iter()
        .map(|p| {
            let name = p.file_stem().unwrap_or_default().to_string_lossy().replace(',', " ");
            let role = roles[&name].as_str().map_or_else(|| session::role(&name), str::to_owned);
            Stem { wet: role == "effect", name, role, file: files::show(p), at: 0., in_mix: true, from: Vec::new() }
        })
        .collect();
    if let Some(k) = roles.as_object().into_iter().flat_map(Map::keys).find(|k| !list.iter().any(|s| s.name == **k)) {
        return Err(problem(
            "bad-value",
            format!("There is no stem {k}"),
            files::nearest(k, list.iter().map(|s| s.name.as_str())).map_or_else(String::new, |n| format!("Did you mean {n}?")),
        ));
    }
    Ok(list)
}
fn sections(v: &Value, path: &Path) -> Result<Vec<Named>> {
    let Some(l) = v.as_array() else {
        ensure!(v.is_null(), problem("bad-value", "sections is not a list", "Write [[0, \"Intro\"], [\"0:31\", \"Verse\"]]"));
        return Ok(Vec::new());
    };
    // The end of the file cuts this off when the audition is read.
    let end = crate::media::probe(path)?.audio.and_then(|a| Some(a.start + a.duration?)).unwrap_or(1e6);
    let marks = l
        .iter()
        .map(|s| Ok((seconds(&s[0])?, s[1].as_str().ok_or_else(|| problem("bad-value", format!("{s} is not a section"), "Write [\"0:31\", \"Verse\"]"))?)))
        .collect::<Result<Vec<_>>>()?;
    ensure!(marks.windows(2).all(|w| w[0].0 < w[1].0), problem("bad-value", "The sections are not in order", "Write them in order of time"));
    let ends = marks.iter().skip(1).map(|m| m.0).chain([end]);
    Ok(marks.iter().zip(ends).map(|(m, end)| Named { name: m.1.into(), start: m.0, end }).collect())
}
fn limits(v: &Value) -> Result<Settings> {
    if v.is_null() {
        return Ok(Settings::default());
    }
    serde_json::from_value(v.clone()).map_err(|e| problem("bad-value", format!("limits cannot be read: {e}"), "See the guide topic audition"))
}

fn issues(v: &Values) -> Result<Value> {
    let a = chosen(v, "audition")?;
    if let Some(id) = v.text("id") {
        let mut o = json!(find(&a, id)?);
        bars(&a, &mut o);
        return Ok(o);
    }
    let class: Option<String> = Some(v.word("class")).filter(|c| *c != "open").map(|c| {
        let mut words = c.split('-');
        let first = words.next().unwrap_or_default().to_owned();
        words.fold(first, |s, w| s + &w[..1].to_uppercase() + &w[1..])
    });
    let f = Filter {
        category: v.text("kind"),
        domain: Some(v.word("area")).filter(|a| *a != "any"),
        class: class.as_deref(),
        severity: Some(v.word("severity")).filter(|s| *s != "low"),
        track: v.text("track"),
        range: if v.given("from") || v.given("to") { Some(range(v, &a)?) } else { None },
        limit: v.num("count") as usize,
        full: v.flag("full"),
    };
    let mut o = query::issues(&a, &f)?;
    bars(&a, &mut o);
    Ok(o)
}
/// A finding by its id, or by the beginning of one.
pub fn find<'a>(a: &'a Analysis, id: &str) -> Result<&'a Issue> {
    a.issues.iter().find(|i| i.id == id).or_else(|| a.issues.iter().find(|i| i.id.starts_with(id))).ok_or_else(|| {
        let near = files::nearest(id, a.issues.iter().map(|i| i.id.as_str()));
        problem(
            "no-finding",
            format!("The audition {} has no finding {id}", a.id),
            near.map_or_else(|| "List them with audition_issues".into(), |n| format!("Did you mean {n}?")),
        )
    })
}
fn read(v: &Values) -> Result<Value> {
    if v.word("view") == "list" {
        let all = engine::list();
        return Ok(
            json!({"auditions": all.iter().take(50).map(|h| json!({"id": h["id"], "file": h["file"]["name"], "session": h["origin"]["session"], "version": h["origin"]["version"], "seconds": h["clock"]["end"], "findings": h["issues"]})).collect::<Vec<_>>()}),
        );
    }
    let a = chosen(v, "audition")?;
    let (from, to) = range(v, &a)?;
    let mut o = match v.word("view") {
        "sections" => json!({"audition": a.id, "sections": query::sections(&a)}),
        "range" => {
            ensure!(v.given("from"), problem("missing-setting", "A range needs from and to", "soundcli audition_read --view range --from 0:40 --to 0:48"));
            query::range(&a, from, to, v.flag("full"))?
        }
        "rank" => {
            let known = || METRICS.iter().map(|m| (m.name.to_owned(), json!(m.about))).collect::<Map<_, _>>();
            let Some(metric) = v.text("metric") else { return Ok(json!({"metrics": known()})) };
            let order = Some(v.word("order")).filter(|o| *o != "usual");
            query::rank(
                &a,
                &Rank { metric, part: v.text("track"), unit: v.word("unit"), seconds: v.num("window"), count: v.num("count") as usize, order, range: (from, to) },
            )?
        }
        "sound" => query::audio(&a, Some(v.word("topic")).filter(|t| *t != "all"))?,
        "voices" => query::voice(&a, v.text("track"))?,
        "tracks" => query::stems(&a, v.text("track"), v.text("by"), from, to)?,
        "seconds" => {
            let t = query::seconds(&a);
            let p = a.dir.join("seconds.csv");
            t.csv(&p)?;
            json!({"audition": a.id, "file": files::show(&p), "rows": t.rows(), "columns": t.columns.iter().map(|c| (c.name.clone(), json!(c.unit))).collect::<Map<_, _>>()})
        }
        _ => query::overview(&a),
    };
    bars(&a, &mut o);
    Ok(o)
}
fn sheet(v: &Values) -> Result<Value> {
    let a = chosen(v, "audition")?;
    let (from, to) = range(v, &a)?;
    let to = to.min(query::end(&a));
    let name = v.word("sheet");
    let image = charts::draw(&a, name, from, to)?;
    let dir = files::folder(a.dir.join("sheets"))?;
    let whole = from <= 0. && to >= query::end(&a);
    let p = dir.join(if whole { format!("{name}.png") } else { format!("{name}-{from:.2}-{to:.2}.png") });
    image.save(&p)?;
    Ok(json!({"audition": a.id, "sheet": name, "from": from, "to": to, "picture": files::show(&p)}))
}
fn collect(v: &Values) -> Result<Value> {
    let a = chosen(v, "audition")?;
    let kit = Kit::new(&a)?;
    let want = evidence::Want { context: v.num("around") };
    let mut o = match v.text("id") {
        Some(id) => {
            let i = find(&a, id)?;
            kit.collect(i, &a.dir.join("evidence").join(&i.id), &want)?
        }
        None => {
            ensure!(v.given("from") && v.given("to"), problem("missing-setting", "Name a finding, or give from and to", "soundcli audition_issues lists the findings"));
            let (from, to) = range(v, &a)?;
            kit.stretch(from, to, &a.dir.join("evidence").join(format!("range-{from:.2}-{to:.2}")), &want)?
        }
    };
    bars(&a, &mut o);
    hear(v, &mut o);
    Ok(o)
}
/// Let the server send the sound itself.
fn hear(v: &Values, o: &mut Value) {
    if v.flag("hear") && o["audio"].is_string() {
        o["clip"] = o["audio"].clone();
    }
}
fn versions(v: &Values) -> Result<Value> {
    let (a, b) = (engine::open(v.need("before")?)?, chosen(v, "after")?);
    if !v.given("from") && !v.given("to") {
        return compare::run(&a, &b);
    }
    let (from, to) = range(v, &b)?;
    let mut o = compare::excerpt(&a, &b, from, to)?;
    hear(v, &mut o);
    Ok(o)
}
fn package(v: &Values) -> Result<Value> {
    let a = chosen(v, "audition")?;
    let before = v.text("before").map(engine::open).transpose().context("The earlier audition")?;
    report::package(&a, &report::Want { evidence: v.num("evidence") as usize, against: before.as_ref(), notes: v.text("notes").map(str::to_owned) })
}

fn fix(v: &Values) -> Result<Value> {
    use session::fix::{self, Outcome, Remedy};
    let (name, s) = session::open(v.text("session"))?;
    let count = v.num("count") as usize;
    let (before, mut warnings) = of_session(&name, &s, latest(&name), None, (0., 0.34))?;
    let named = v.list("findings");
    let list: Vec<&Issue> = if named.is_empty() { charts::open(&before) } else { named.iter().map(|n| find(&before, n)).collect::<Result<_>>()? };
    let (mut remedies, mut left) = fix::plan(&s, &list, !named.is_empty())?;
    if named.is_empty() {
        remedies.truncate(count);
    }
    let count_open = |a: &Analysis| query::overview(a)["issues"]["openBySeverity"].clone();
    let rest = |left: &[(String, String)]| json!(left.iter().take(12).map(|(id, why)| json!({"finding": id, "why": why})).collect::<Vec<_>>());
    let mut o = json!({"session": name, "audition": before.id, "openBefore": count_open(&before)});
    let refs: Vec<&Remedy> = remedies.iter().collect();
    let (tried, notes) = fix::apply(&s, &refs);
    for (r, n) in remedies.iter().zip(&notes) {
        if let Err(e) = n {
            left.push((r.finding.id.clone(), format!("The change does not fit this session: {e}")));
        }
    }
    let fits: Vec<&Remedy> = remedies.iter().zip(&notes).filter(|(_, n)| n.is_ok()).map(|(r, _)| r).collect();
    if v.flag("propose") || fits.is_empty() {
        o["proposals"] = json!(fits.iter().map(|r| json!({"finding": r.finding.id, "about": r.finding.summary, "ops": r.ops, "why": r.why})).collect::<Vec<_>>());
        o["leftToYou"] = rest(&left);
        o["next"] = json!([if fits.is_empty() {
            "audition_issues to read the findings in full".to_owned()
        } else {
            format!("session_edit {name} with the ops you want, or session_fix {name} to try them all")
        }]);
        note(&mut o, "warnings", warnings);
        return Ok(o);
    }
    // Try all of them, then only those that helped, until every change that
    // stays has proved itself in the company it stays in.
    let mode = v.word("keep");
    let (mut last, mut after) = (tried, None);
    let mut kept = vec![true; fits.len()];
    let mut result: Vec<(Outcome, Value)> = Vec::new();
    let mut caused: Vec<Vec<String>> = vec![Vec::new(); fits.len()];
    for round in 0..3 {
        let from = 0.34 + 0.22 * round as f64;
        let a = of_session(&name, &last, None, None, (from, from + 0.22))?.0;
        let now: Vec<(Outcome, Value)> = fits.iter().map(|r| fix::judge(&r.finding, &before, &a)).collect();
        // What raised something else as bad as what it cured does not count.
        let mut raised: Vec<Vec<String>> = vec![Vec::new(); fits.len()];
        for i in fix::fresh(&before, &a) {
            let touched = |r: &Remedy| r.ops.iter().any(|op| i.affected_tracks.iter().any(|t| op.to_string().contains(&format!("\"{t}\""))));
            if let Some(k) = (0..fits.len()).rev().find(|k| kept[*k] && touched(fits[*k]) && fits[*k].finding.score <= i.score) {
                raised[k].push(i.id.clone());
            }
        }
        let mut dropped = false;
        for (k, n) in now.into_iter().enumerate() {
            if round == 0 {
                result.push(n);
            } else if kept[k] {
                result[k] = n;
            } else {
                continue;
            }
            caused[k] = std::mem::take(&mut raised[k]);
            if mode == "better" && !(result[k].0.helped() && caused[k].is_empty()) {
                kept[k] = false;
                dropped = true;
            }
        }
        after = Some(a);
        if !dropped || !kept.iter().any(|k| *k) || round == 2 {
            break;
        }
        last = fix::apply(&s, &fits.iter().zip(&kept).filter(|(_, k)| **k).map(|(r, _)| *r).collect::<Vec<_>>()).0;
    }
    let after = after.context("Nothing was measured")?;
    if mode == "none" {
        kept.fill(false);
    }
    let some = kept.iter().any(|k| *k);
    if some {
        let what: Vec<&str> = fits.iter().zip(&kept).filter(|(_, k)| **k).map(|(r, _)| r.finding.id.as_str()).collect();
        o["version"] = json!(session::save(&name, &last, &format!("fix: {}", what.join(", ")))?);
    }
    o["openAfter"] = if some || mode == "none" { count_open(&after) } else { o["openBefore"].clone() };
    o["changes"] = json!((0..fits.len())
        .map(|k| {
            let mut c = json!({"finding": fits[k].finding.id, "about": fits[k].finding.summary, "change": fits[k].why, "ops": fits[k].ops, "result": result[k].0.word(), "kept": kept[k]});
            result[k].1.as_object().into_iter().flatten().for_each(|(key, x)| c[key] = x.clone());
            if !caused[k].is_empty() {
                c["alsoRaised"] = json!(caused[k]);
            }
            c
        })
        .collect::<Vec<_>>());
    if !left.is_empty() {
        o["leftToYou"] = rest(&left);
    }
    if after.id != before.id {
        o["auditionAfter"] = json!(after.id);
    }
    o["next"] = json!(if some {
        vec![format!("audition_compare {} {} to hear and see the difference", before.id, after.id), format!("session_history {name} --undo to go back")]
    } else {
        vec!["Nothing was saved. The readings show what each change did".to_owned()]
    });
    warnings.dedup();
    note(&mut o, "warnings", warnings);
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_wish_is_read_in_plain_words() {
        let l = limits(&json!({"audio": {"mono-loss-db": 3}})).unwrap();
        assert_eq!(l.audio.mono_loss_db, 3.);
        assert!(limits(&json!({"audio": {"monoLoss": 3}})).unwrap_err().to_string().contains("monoLoss"));
        let i = layout::intents(&json!({"from": "0:02", "kinds": "mud", "why": "warm"}), seconds).unwrap();
        assert!(i[0].start == 2. && i[0].categories == ["mud"]);
    }
}
