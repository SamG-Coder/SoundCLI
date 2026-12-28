//! Sessions: a whole production as one readable JSON file. Tracks play
//! instruments or clips, run through effects, and meet in buses and a master.
mod audit;
mod clips;
mod edit;
pub mod fix;
pub mod parts;
mod render;

use crate::{
    audition::layout::{self, Intent},
    clock::Clock,
    curve::Curve,
    files,
    fx::{self, Step},
    master::Goal,
    music::theory::{self, Scale},
    problem,
    synth::Patch,
};
use anyhow::{Context, Result, ensure};
use clips::Clip;
use parts::{Line, Swing, level};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub use audit::{Audit, prepare};
pub use edit::{History, difference, edit, history, part, restore, save};
pub use render::{Options, Rendered, render};

pub const SCHEMA: &str = "session/1";
const SONG: [&str; 15] = ["soundcli", "title", "about", "tempo", "meter", "key", "swing", "loose", "length", "loop", "rate", "sections", "intended", "tracks", "buses"];
const TRACK: [&str; 16] = ["name", "role", "about", "instrument", "parts", "clips", "fx", "gain", "pan", "mute", "solo", "sends", "to", "loose", "swing", "from"];
const BUS: [&str; 9] = ["name", "role", "about", "fx", "gain", "pan", "mute", "sends", "to"];
const MASTER: [&str; 5] = ["fx", "gain", "loudness", "ceiling", "about"];

/// Refuse settings that do not exist, and name the likely one.
fn known(what: &str, o: &Map<String, Value>, keys: &[&str]) -> Result<()> {
    if let Some(k) = o.keys().find(|k| !keys.contains(&k.as_str())) {
        let near = files::nearest(k, keys.iter().copied()).map_or(String::new(), |n| format!("Did you mean {n}? "));
        return Err(problem("unknown-setting", format!("There is no setting {k} in {what}"), format!("{near}It has {}", keys.join(", "))));
    }
    Ok(())
}

/// What tracks and buses share: effects, level, place and destinations.
pub struct Strip {
    pub name: String,
    pub role: String,
    pub fx: Vec<Step>,
    pub gain: Curve,
    pub pan: Curve,
    pub mute: bool,
    pub solo: bool,
    pub sends: Vec<(String, Curve)>,
    /// A bus, or None for the master.
    pub to: Option<String>,
}
pub struct Track {
    pub strip: Strip,
    pub patch: Option<Patch>,
    pub lines: Vec<Line>,
    pub clips: Vec<Clip>,
    pub swing: Swing,
    pub loose: f64,
    /// The track as it was written.
    raw: Value,
}
pub struct Song {
    pub title: String,
    pub clock: Clock,
    pub key: Option<Scale>,
    pub rate: u32,
    /// Seconds. Without it the session lasts until its last sound has faded.
    pub length: Option<f64>,
    /// Let the end flow back into the start.
    pub looped: bool,
    /// Start in seconds and name.
    pub sections: Vec<(f64, String)>,
    /// Places that are meant to sound the way they do.
    pub intended: Vec<Intent>,
    pub tracks: Vec<Track>,
    pub buses: Vec<Strip>,
    pub master: Vec<Step>,
    pub master_gain: Curve,
    pub goal: Goal,
    pub warnings: Vec<String>,
    /// Settings that every track depends on.
    base: Value,
}

fn strip(v: &Value, name: String, clock: &Clock) -> Result<Strip> {
    let mut sends = Vec::new();
    match &v["sends"] {
        Value::Null => {}
        Value::Object(o) => {
            for (k, g) in o {
                sends.push((k.clone(), level(g, "A send", "dB", -120., 24., 0., clock)?));
            }
        }
        x => return Err(problem("bad-value", format!("sends cannot be {x}"), "Write {\"Reverb\": -12}")),
    }
    let to = match &v["to"] {
        Value::Null => None,
        Value::String(s) if s.eq_ignore_ascii_case("master") => None,
        Value::String(s) => Some(s.clone()),
        x => return Err(problem("bad-value", format!("to cannot be {x}"), "Name a bus, or leave it out for the master")),
    };
    Ok(Strip {
        fx: fx::parse(&v["fx"], clock)?,
        gain: level(&v["gain"], "gain", "dB", -120., 40., 0., clock)?,
        pan: level(&v["pan"], "pan", "", -1., 1., 0., clock)?,
        mute: v["mute"] == true,
        solo: v["solo"] == true,
        role: v["role"].as_str().unwrap_or_default().to_owned(),
        sends,
        to,
        name,
    })
}
/// What a file is likely to hold, from its name.
pub fn role(name: &str) -> String {
    let n = name.to_lowercase();
    if ["reverb", "verb", "room", "hall", "delay", "echo", "fx", "return"].iter().any(|w| n.contains(w)) { "effect".into() } else { guess(name, None, &[]) }
}
/// What a track is for, when nobody said so.
fn guess(name: &str, patch: Option<&Patch>, lines: &[Line]) -> String {
    let n = name.to_lowercase();
    let has = |list: &[&str]| list.iter().any(|w| n.contains(w));
    if has(&["back", "harmon", "choir", "bv"]) && has(&["voc", "vox", "voice", "sing", "bv", "choir"]) {
        return "backing-vocal".into();
    }
    if has(&["vocal", "vox", "voice", "sing", "speech", "narrat", "host", "guest", "rap"]) {
        return "lead-vocal".into();
    }
    if has(&["kick"]) || patch.is_some_and(Patch::drums) && !lines.is_empty() && lines.iter().all(|l| l.pitch == 36.) {
        return "kick".into();
    }
    if has(&["snare", "clap"]) {
        return "snare".into();
    }
    for (w, role) in [
        ("bass", "bass"),
        ("drum", "drums"),
        ("percussion", "percussion"),
        ("guitar", "guitar"),
        ("piano", "piano"),
        ("pad", "pad"),
        ("string", "strings"),
        ("lead", "lead"),
        ("melody", "lead"),
        ("keys", "keys"),
        ("music", "music"),
    ] {
        if n.contains(w) {
            return role.into();
        }
    }
    match patch.map(Patch::group) {
        Some("drums") => "drums",
        Some("bass") => "bass",
        Some("guitars") => "guitar",
        Some("keys") => "keys",
        Some("bells") => "bells",
        Some("orchestral") => "orchestral",
        Some("synths") => "synth",
        Some("textures") => "texture",
        _ => "part",
    }
    .into()
}
impl Song {
    /// Read and check a whole session. Nothing is rendered yet.
    pub fn read(v: &Value) -> Result<Self> {
        let o = v.as_object().ok_or_else(|| problem("bad-session", "The session is not a JSON object", "Create one with session_new"))?;
        ensure!(
            v["soundcli"] == SCHEMA,
            problem("bad-session", format!("This file says soundcli {}", v["soundcli"]), format!("A session starts with {{\"soundcli\": \"{SCHEMA}\"}}"))
        );
        known("a session", o, &[&SONG[..], &["master"]].concat())?;
        let clock = Clock::new(&v["tempo"], &v["meter"])?;
        let key = theory::key(&v["key"])?;
        let rate = match &v["rate"] {
            Value::Null => 48000,
            r => r
                .as_u64()
                .filter(|r| [44100, 48000, 88200, 96000].contains(r))
                .ok_or_else(|| problem("bad-value", format!("rate cannot be {r}"), "Use 44100, 48000, 88200 or 96000"))? as u32,
        };
        let length = if v["length"].is_null() { None } else { Some(clock.length(&v["length"], 0.)?) };
        ensure!(length.is_none_or(|l| l > 0. && l <= 6. * 3600.), problem("bad-value", format!("length cannot be {}", v["length"]), "A session lasts up to six hours"));
        let looped = v["loop"] == true;
        ensure!(!looped || length.is_some(), problem("bad-session", "A looped session needs a length", "Give length, such as \"8 bars\""));
        let mut sections = Vec::new();
        for s in list(v, "sections")? {
            let name =
                s[1].as_str().ok_or_else(|| problem("bad-section", format!("{s} is not a section"), "Write sections as [[\"1\", \"Intro\"], [\"5\", \"Verse\"]]"))?;
            let at = clock.place(&s[0]).with_context(|| format!("Section {name}"))?;
            ensure!(
                sections.last().is_none_or(|l: &(f64, String)| l.0 < at),
                problem("bad-section", format!("The section {name} does not come after the one before"), "Write sections in order of time")
            );
            sections.push((at, name.to_owned()));
        }
        let (swing, loose) = (Swing::read(&v["swing"])?, share(&v["loose"], "loose", 0.)?);
        let mut warnings = Vec::new();
        let mut tracks: Vec<Track> = Vec::new();
        for (i, t) in list(v, "tracks")?.iter().enumerate() {
            let name = name_of(t, "track", i)?;
            let mut warn = Vec::new();
            tracks.push(track(t, &name, &clock, key.as_ref(), swing, loose, &mut warn).with_context(|| format!("Track {name}"))?);
            warnings.extend(warn.into_iter().map(|w| format!("{name}: {w}")));
        }
        let mut buses = Vec::new();
        for (i, b) in list(v, "buses")?.iter().enumerate() {
            let name = name_of(b, "bus", i)?;
            known("a bus", b.as_object().unwrap(), &BUS).with_context(|| format!("Bus {name}"))?;
            buses.push(strip(b, name.clone(), &clock).with_context(|| format!("Bus {name}"))?);
        }
        let m = &v["master"];
        if !m.is_null() {
            known("the master", m.as_object().ok_or_else(|| problem("bad-session", format!("master cannot be {m}"), "Write {\"fx\": [], \"loudness\": -14}"))?, &MASTER)?;
        }
        let song = Self {
            title: v["title"].as_str().unwrap_or("Untitled").to_owned(),
            rate,
            length,
            looped,
            sections,
            intended: layout::intents(&v["intended"], |x| clock.place(x)).context("intended")?,
            tracks,
            buses,
            master: fx::parse(&m["fx"], &clock).context("Master")?,
            master_gain: level(&m["gain"], "gain", "dB", -120., 40., 0., &clock).context("Master")?,
            goal: Goal::read(&m["loudness"], &m["ceiling"]).context("Master")?,
            base: json!([v["tempo"], v["meter"], v["key"], rate]),
            clock,
            key,
            warnings,
        };
        song.routes()?;
        Ok(song)
    }
    pub fn strips(&self) -> impl Iterator<Item = &Strip> {
        self.tracks.iter().map(|t| &t.strip).chain(&self.buses)
    }
    /// Names must be unique and point to something that exists.
    fn routes(&self) -> Result<()> {
        let mut seen: Vec<&str> = vec!["master"];
        for s in self.strips() {
            ensure!(
                !seen.iter().any(|n| n.eq_ignore_ascii_case(&s.name)),
                problem("bad-session", format!("The name {} is used twice", s.name), "Tracks and buses need names of their own")
            );
            seen.push(&s.name);
        }
        let bus = |name: &str, from: &str| {
            ensure!(
                self.buses.iter().any(|b| b.name == name),
                problem(
                    "unknown-bus",
                    format!("{from} goes to {name}, which is not a bus"),
                    files::nearest(name, self.buses.iter().map(|b| b.name.as_str())).map_or_else(|| "Add it to buses first".into(), |n| format!("Did you mean {n}?"))
                )
            );
            Ok(())
        };
        for s in self.strips() {
            s.sends.iter().map(|x| &x.0).chain(&s.to).try_for_each(|n| bus(n, &s.name))?;
            for n in fx::listens(&s.fx) {
                ensure!(
                    self.strips().any(|x| x.name == n) || files::input(&n).is_ok(),
                    problem(
                        "unknown-track",
                        format!("An effect of {} listens to {n}, which does not exist", s.name),
                        files::nearest(&n, self.strips().map(|x| x.name.as_str()))
                            .map_or_else(|| "Name a track, a bus or a sound file".into(), |n| format!("Did you mean {n}?"))
                    )
                );
            }
        }
        render::order(self).map(|_| ())
    }
    /// End of the last note or clip in seconds, before anything rings on.
    pub fn end(&self) -> f64 {
        self.tracks.iter().flat_map(|t| t.lines.iter().map(|l| self.clock.seconds(l.at + l.length)).chain(t.clips.iter().map(Clip::end))).fold(0., f64::max)
    }
    /// Bars and seconds as text, such as "32 bars (80.0 s)".
    pub fn span(&self, seconds: f64) -> String {
        if !self.clock.musical() {
            return format!("{seconds:.1} s");
        }
        let (bar, into) = self.clock.bar_of(self.clock.quarter(seconds) + 1e-6);
        format!("{} bars ({seconds:.1} s)", if into > 0.01 { bar } else { bar - 1. })
    }
}
fn list<'a>(v: &'a Value, key: &str) -> Result<&'a [Value]> {
    match &v[key] {
        Value::Null => Ok(&[]),
        Value::Array(l) => Ok(l),
        x => Err(problem("bad-session", format!("{key} cannot be {x}"), format!("Write {key} as a list"))),
    }
}
fn share(v: &Value, name: &str, usual: f64) -> Result<f64> {
    if v.is_null() { Ok(usual) } else { v.as_f64().filter(|v| (0.0..=1.).contains(v)).ok_or_else(|| problem("bad-value", format!("{name} cannot be {v}"), "Use 0 to 1")) }
}
fn name_of(v: &Value, what: &str, i: usize) -> Result<String> {
    let name = v["name"].as_str().map(str::trim).filter(|n| !n.is_empty() && v.is_object());
    let name = name.ok_or_else(|| problem("bad-session", format!("The {what} at place {i} has no name"), "Give every track and bus a name"))?;
    ensure!(
        name.len() <= 60 && !name.contains([',', '/', '\\']),
        problem("bad-session", format!("{name:?} cannot be the name of a {what}"), "Use up to 60 characters without comma and slash")
    );
    Ok(name.to_owned())
}
fn track(t: &Value, name: &str, clock: &Clock, key: Option<&Scale>, swing: Swing, loose: f64, warn: &mut Vec<String>) -> Result<Track> {
    known("a track", t.as_object().unwrap(), &TRACK)?;
    let patch = if t["instrument"].is_null() { None } else { Some(Patch::read(&t["instrument"], clock)?) };
    let mut lines = Vec::new();
    if !t["parts"].is_null() {
        let patch = patch.as_ref().ok_or_else(|| problem("missing-setting", "The track has parts but no instrument", "Give it an instrument such as \"piano\""))?;
        lines = parts::read(&t["parts"], &parts::Setting { clock, key, patch }, warn)?;
    }
    let mut clips = Vec::new();
    for (i, c) in list(t, "clips")?.iter().enumerate() {
        clips.extend(Clip::read(c, clock, warn).with_context(|| format!("Clip {i}"))?);
    }
    if lines.is_empty() && clips.is_empty() {
        warn.push("nothing plays on this track yet".into());
    }
    let mut strip = strip(t, name.to_owned(), clock)?;
    if strip.role.is_empty() {
        strip.role = guess(name, patch.as_ref(), &lines);
    }
    Ok(Track {
        strip,
        patch,
        lines,
        clips,
        swing: if t["swing"].is_null() { swing } else { Swing::read(&t["swing"])? },
        loose: share(&t["loose"], "loose", loose)?,
        raw: t.clone(),
    })
}

/// File of a session by its name.
pub fn path(name: &str) -> PathBuf {
    Path::new(files::SESSIONS).join(format!("{}.json", files::slug(name)))
}
/// Names of all sessions, the newest first.
pub fn names() -> Vec<String> {
    let mut out: Vec<_> = std::fs::read_dir(files::SESSIONS)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .map(|e| (e.metadata().and_then(|m| m.modified()).ok(), e.path().file_stem().unwrap_or_default().to_string_lossy().into_owned()))
        .collect();
    out.sort_by(|a, b| b.cmp(a));
    out.into_iter().map(|e| e.1).collect()
}
/// A session by name, or by the path of a session file. Without a name the
/// newest one is used.
pub fn open(name: Option<&str>) -> Result<(String, Value)> {
    let all = names();
    let name = match name {
        Some(n) => n.to_owned(),
        None => all.first().cloned().ok_or_else(|| problem("no-session", "There is no session yet", "Create one with session_new"))?,
    };
    if name.ends_with(".json") && Path::new(&name).is_file() && !Path::new(&name).starts_with(files::SESSIONS) {
        return Ok((files::slug(Path::new(&name).file_stem().and_then(|s| s.to_str()).unwrap_or("session")), files::read(&name)?));
    }
    let slug = files::slug(name.trim_end_matches(".json").rsplit('/').next().unwrap_or(&name));
    let p = path(&slug);
    ensure!(
        p.is_file(),
        problem(
            "no-session",
            format!("There is no session {name}"),
            files::nearest(&slug, all.iter().map(String::as_str)).map_or_else(
                || if all.is_empty() { "Create one with session_new".into() } else { format!("There are {}", all.join(", ")) },
                |n| format!("Did you mean {n}?")
            )
        )
    );
    Ok((slug, files::read(p)?))
}

/// A short description of everything in a session, with a map of its bars.
pub fn outline(name: &str, v: &Value) -> Result<Value> {
    let song = Song::read(v)?;
    let end = song.length.unwrap_or_else(|| song.end());
    let mut o = json!({"session": name, "title": song.title});
    for k in ["tempo", "meter", "key", "swing"] {
        if !v[k].is_null() {
            o[k] = v[k].clone();
        }
    }
    o["length"] = json!(song.span(end));
    if !song.sections.is_empty() {
        o["sections"] = v["sections"].clone();
    }
    let steps = |f: &[Step]| f.iter().map(|s| s.effect.name).collect::<Vec<_>>().join(" > ");
    let shared = |s: &Strip, raw: &Value, o: &mut Value| {
        if !s.fx.is_empty() {
            o["fx"] = json!(steps(&s.fx));
        }
        for k in ["gain", "pan", "sends", "to", "mute", "solo"] {
            if !raw[k].is_null() {
                o[k] = raw[k].clone();
            }
        }
    };
    let mut tracks = Vec::new();
    for t in &song.tracks {
        let mut x = json!({"name": t.strip.name, "role": t.strip.role});
        if let Some(p) = &t.patch {
            x["instrument"] = json!(p.name);
        }
        if !t.lines.is_empty() {
            x["notes"] = json!(t.lines.len());
        }
        if !t.clips.is_empty() {
            x["clips"] = json!(t.clips.len());
        }
        shared(&t.strip, &t.raw, &mut x);
        tracks.push(x);
    }
    o["tracks"] = json!(tracks);
    if !song.buses.is_empty() {
        o["buses"] = json!(
            song.buses
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    let mut x = json!({"name": b.name});
                    shared(b, &v["buses"][i], &mut x);
                    x
                })
                .collect::<Vec<_>>()
        );
    }
    let mut m = json!({});
    if !song.master.is_empty() {
        m["fx"] = json!(steps(&song.master));
    }
    if let Some(l) = song.goal.loudness {
        m["loudness"] = json!(l);
    }
    m["ceiling"] = json!(song.goal.ceiling);
    o["master"] = m;
    if song.clock.musical() && !song.tracks.is_empty() {
        o["map"] = map(&song, end);
    }
    if !song.warnings.is_empty() {
        o["warnings"] = json!(song.warnings);
    }
    Ok(o)
}
/// One character per bar: # where a track plays, . where it rests.
fn map(song: &Song, end: f64) -> Value {
    let bars = (song.clock.bar_of(song.clock.quarter(end) - 1e-6).0.max(1.) as usize).min(400);
    let mut o = Map::new();
    let scale: String = (1..=bars).step_by(4).map(|b| format!("{b:<4}")).collect();
    o.insert("bar".into(), json!(scale.chars().take(bars.max(4)).collect::<String>().trim_end()));
    for t in &song.tracks {
        let mut row = vec!['.'; bars];
        let mut mark = |a: f64, b: f64| {
            let (i, j) = (song.clock.bar_of(a + 1e-6).0 as usize - 1, song.clock.bar_of((b - 1e-6).max(a)).0 as usize - 1);
            (i..=j).filter(|k| *k < bars).for_each(|k| row[k] = '#');
        };
        t.lines.iter().for_each(|l| mark(l.at, l.at + l.length));
        t.clips.iter().for_each(|c| mark(song.clock.quarter(c.at), song.clock.quarter(c.end())));
        o.insert(t.strip.name.clone(), json!(row.iter().collect::<String>()));
    }
    Value::Object(o)
}
/// Notes of all tracks as a MIDI file.
pub fn write_midi(song: &Song, v: &Value, path: &Path) -> Result<usize> {
    use crate::music::{midi, notation::Note};
    let mut free = (1..=16).filter(|c| *c != 10).cycle();
    let parts: Vec<midi::Part> = song
        .tracks
        .iter()
        .filter(|t| !t.lines.is_empty())
        .map(|t| {
            let drums = t.patch.as_ref().is_some_and(Patch::drums);
            midi::Part {
                name: t.strip.name.clone(),
                channel: if drums { 10 } else { free.next().unwrap() },
                program: t.patch.as_ref().and_then(|p| crate::synth::program_of(&p.name)).filter(|_| !drums),
                notes: t.lines.iter().map(|l| Note { at: l.at, length: l.length, pitch: l.pitch, force: l.force }).collect(),
            }
        })
        .collect();
    ensure!(!parts.is_empty(), problem("nothing-to-write", "The session has no notes", "Clips cannot be written as MIDI"));
    let meter = v["meter"].as_str().and_then(|m| m.split_once('/')).and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?))).unwrap_or((4, 4));
    let mut tempo = Vec::new();
    match &v["tempo"] {
        Value::Array(l) => {
            for e in l {
                tempo.push((song.clock.quarters(&e[0])?, e[1].as_f64().unwrap_or(120.)));
            }
        }
        t => tempo.push((0., t.as_f64().unwrap_or(120.))),
    }
    midi::write(path, &parts, &tempo, meter)?;
    Ok(parts.iter().map(|p| p.notes.len()).sum())
}
