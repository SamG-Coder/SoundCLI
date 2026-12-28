//! Tools for whole productions.
use super::{Tool, note, seconds};
use crate::{
    audio::{self, Format, Sound},
    dsp, files, meter,
    param::{Values, choice, data, flag, list, num, text},
    problem,
    session::{self, Options, Song},
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

pub const LIST: &[Tool] = &[
    Tool {
        name: "session_new",
        about: "Start a session: a whole production in one JSON file with tracks, instruments, clips, effects, buses and a master. Begin with a template or hand over a complete session. Returns an overview with a map of the bars.",
        params: &[
            text("name", "Name of the session and its file"),
            choice("template", &["empty", "song", "beat", "podcast"], "What to start with"),
            data("session", "A complete session instead of a template. The guide topic sessions explains the format"),
            num("tempo", "BPM", 20., 400., 120., "Quarter notes per minute"),
            text("meter", "Time signature such as 4/4 or 6/8"),
            text("key", "Key such as A minor. Chords and pitch effects follow it"),
        ],
        needs: &["name"],
        plain: &["name", "template"],
        example: "soundcli session_new night-drive song --tempo 96 --key \"A minor\"",
        reads: false,
        run: new,
    },
    Tool {
        name: "session_show",
        about: "Show a session: tracks, buses, effects, levels and a map of which bars each track plays. With part it returns the exact JSON of one place, such as tracks.Bass.",
        params: &[
            text("session", "Name of the session. The newest one without it"),
            text("part", "A place such as tracks.Bass, tracks.Bass.fx.0 or master"),
            flag("full", false, "Return the whole session file"),
        ],
        needs: &[],
        plain: &["session", "part"],
        example: "soundcli session_show night-drive --part tracks.Bass",
        reads: true,
        run: show,
    },
    Tool {
        name: "session_edit",
        about: "Change a session with small operations. All of them apply or none, and every change is a version that can be undone. Operations are texts: \"tracks.Bass.gain = -4\", \"add tracks.Bass.fx = compressor ratio=3\", \"add tracks = {...}\", \"remove tracks.Pad\", \"rename tracks.Bass = Low\", \"duplicate tracks.Vox = Vox 2\", \"move tracks.Pad = 0\", \"merge tracks.Bass = {...}\". Lists are reached by name, effect type or number from 0.",
        params: &[
            text("session", "Name of the session"),
            data("ops", "One operation or a list. Objects such as {\"set\": \"tracks.Bass.gain\", \"value\": -4} work too"),
            text("note", "Why, for the history"),
            flag("check", false, "Only check, save nothing"),
            flag("render", false, "Render the mix right after"),
        ],
        needs: &["session", "ops"],
        plain: &["session", "ops"],
        example: "soundcli session_edit night-drive \"tracks.Bass.gain = -4\"",
        reads: false,
        run: edit,
    },
    Tool {
        name: "session_render",
        about: "Render a session to a sound file and report loudness, peaks and what every track adds. Unchanged tracks come from the cache, so a new level or a new master takes seconds. Can render one section, some tracks, separate stems, or the notes as MIDI.",
        params: &[
            text("session", "Name of the session. The newest one without it"),
            text("out", "Name of the new file"),
            choice("format", &["wav", "flac", "mp3", "m4a", "opus", "ogg", "mid"], "File format. mid writes the notes"),
            num("bits", "", 16., 32., 24., "Bits for wav: 16, 24 or 32"),
            num("kbps", "", 16., 512., 256., "Data rate for mp3, m4a, opus and ogg"),
            flag("stems", false, "Also write every track and bus as its own file. Together they are the mix before the master"),
            list("only", "Hear only these tracks"),
            text("section", "Render only this section"),
            text("from", "Render from this place, such as 9 for bar nine"),
            text("to", "Render up to this place"),
            flag("details", false, "Also report what every effect did"),
        ],
        needs: &[],
        plain: &["session"],
        example: "soundcli session_render night-drive --section Chorus",
        reads: false,
        run: render,
    },
    Tool {
        name: "session_history",
        about: "List the versions of a session, compare two of them, or go back. Going back makes a new version, so nothing is lost.",
        params: &[
            text("session", "Name of the session"),
            flag("undo", false, "Go back to the version before"),
            num("restore", "", 1., 1e6, 1., "Go back to this version"),
            num("from", "", 1., 1e6, 1., "Compare this version"),
            num("to", "", 1., 1e6, 1., "with this one. The current one without it"),
        ],
        needs: &["session"],
        plain: &["session"],
        example: "soundcli session_history night-drive --undo",
        reads: false,
        run: history,
    },
];

const TEMPLATES: [(&str, &str); 3] =
    [("song", include_str!("../../examples/song.json")), ("beat", include_str!("../../examples/beat.json")), ("podcast", include_str!("../../examples/podcast.json"))];

fn new(v: &Values) -> Result<Value> {
    let name = files::slug(v.need("name")?);
    ensure!(!session::path(&name).exists(), problem("exists", format!("There is already a session {name}"), "Choose another name, or change it with session_edit"));
    let mut s = match (v.data("session"), v.word("template")) {
        (Value::Null, "empty") => {
            json!({"soundcli": session::SCHEMA, "title": v.word("name"), "tempo": 120, "tracks": [], "buses": [], "master": {"loudness": -14, "ceiling": -1}})
        }
        (Value::Null, t) => {
            let mut s: Value = serde_json::from_str(TEMPLATES.iter().find(|x| x.0 == t).unwrap().1)?;
            s["title"] = json!(v.word("name"));
            s
        }
        (given, _) => {
            let mut s = given.clone();
            ensure!(s.is_object(), problem("bad-session", "session is not a JSON object", "See the guide topic sessions"));
            if s["soundcli"].is_null() {
                s["soundcli"] = json!(session::SCHEMA);
            }
            if s["title"].is_null() {
                s["title"] = json!(v.word("name"));
            }
            s
        }
    };
    if v.given("tempo") {
        s["tempo"] = json!(v.num("tempo"));
    }
    for k in ["meter", "key"] {
        if let Some(t) = v.text(k) {
            s[k] = json!(t);
        }
    }
    Song::read(&s)?;
    session::save(&name, &s, "new")?;
    let mut o = session::outline(&name, &s)?;
    o["file"] = json!(files::show(&session::path(&name)));
    o["next"] = json!([format!("session_edit {name} to change it"), format!("session_render {name} to hear numbers")]);
    Ok(o)
}
fn show(v: &Values) -> Result<Value> {
    let (name, s) = session::open(v.text("session"))?;
    if let Some(p) = v.text("part") {
        return Ok(json!({"session": name, "part": p, "value": session::part(&s, p)?}));
    }
    if v.flag("full") {
        return Ok(s);
    }
    session::outline(&name, &s)
}
fn edit(v: &Values) -> Result<Value> {
    let (name, s) = session::open(v.text("session"))?;
    let ops = match v.data("ops") {
        Value::Array(l) => l.clone(),
        x => vec![x.clone()],
    };
    let (new, notes) = session::edit(&s, &ops)?;
    let song = Song::read(&new)?;
    let mut o = json!({"session": name, "changes": notes});
    if v.flag("check") {
        o["saved"] = json!(false);
    } else {
        o["version"] = json!(session::save(&name, &new, v.text("note").unwrap_or(&notes.join("; ")))?);
    }
    note(&mut o, "warnings", song.warnings.clone());
    if v.flag("render") && !v.flag("check") {
        o["render"] = produce(&name, &song, &Wish::default())?;
    }
    Ok(o)
}

#[derive(Default)]
struct Wish {
    out: Option<String>,
    format: Option<Format>,
    options: Options,
    /// Seconds.
    range: Option<(f64, f64)>,
    details: bool,
}
fn render(v: &Values) -> Result<Value> {
    let (name, s) = session::open(v.text("session"))?;
    let song = Song::read(&s)?;
    let out = v.text("out").map(str::to_owned);
    if v.word("format") == "mid" {
        let p = files::output(out.as_deref().unwrap_or(&name), files::OUT, "mid")?;
        let n = session::write_midi(&song, &s, &p)?;
        return Ok(json!({"file": files::show(&p), "notes": n}));
    }
    let number = |k: &str| v.given(k).then(|| v.num(k) as u64);
    let format = Format::parse(v.word("format"), number("bits"), number("kbps"))?;
    let place = |k: &str| v.text(k).map(|t| song.clock.place(&json!(t)).or_else(|e| seconds(&json!(t)).map_err(|_| e))).transpose();
    let mut range = match (place("from")?, place("to")?) {
        (None, None) => None,
        (a, b) => Some((a.unwrap_or(0.), b.unwrap_or(f64::INFINITY))),
    };
    if let Some(n) = v.text("section") {
        let names = song.sections.iter().map(|s| s.1.as_str());
        let i = song.sections.iter().position(|s| s.1.eq_ignore_ascii_case(n)).ok_or_else(|| {
            problem(
                "unknown-section",
                format!("There is no section {n}"),
                files::nearest(n, names.clone()).map_or_else(|| format!("There are {}", names.clone().collect::<Vec<_>>().join(", ")), |n| format!("Did you mean {n}?")),
            )
        })?;
        range = Some((song.sections[i].0, song.sections.get(i + 1).map_or(f64::INFINITY, |s| s.0)));
    }
    let mut options = Options { only: v.list("only").to_vec(), ..Default::default() };
    if v.flag("stems") {
        options.stems = Some(files::free(&Path::new(files::OUT).join(format!("{}-stems", out.as_deref().map_or_else(|| name.clone(), files::slug)))));
    }
    produce(&name, &song, &Wish { out, format: Some(format), options, range, details: v.flag("details") })
}
/// Render, save and report.
fn produce(name: &str, song: &Song, w: &Wish) -> Result<Value> {
    let start = std::time::Instant::now();
    let mut r = session::render(song, &w.options)?;
    if !w.details {
        r.strips.iter_mut().chain([&mut r.master]).filter_map(Value::as_object_mut).for_each(|o| {
            o.shift_remove("fx");
        });
    }
    let mut mix = Sound::new(r.mix, r.rate);
    if let Some((a, b)) = w.range {
        let (i, j) = (mix.index(a), mix.index(b.min(mix.seconds())));
        ensure!(j > i, problem("bad-time", "This part of the session is empty", format!("It lasts {:.1} s", mix.seconds())));
        mix.frames = mix.frames[i..j].to_vec();
        audio::fade(&mut mix.frames, 48, r.rate as usize / 100);
    }
    let format = w.format.unwrap_or(Format::parse("wav", None, None)?);
    let p = files::output(w.out.as_deref().unwrap_or(name), files::OUT, format.extension())?;
    audio::save(&p, &mix, format, &[("title".into(), song.title.clone())])?;
    let mut o = json!({"file": files::show(&p), "length": song.span(mix.seconds())});
    let m = meter::summary(&mix.frames, mix.rate, 2);
    m.as_object().into_iter().flatten().filter(|(k, _)| *k != "seconds").for_each(|(k, v)| o[k] = v.clone());
    o["tracks"] = json!(r.strips);
    o["master"] = r.master;
    if !r.stems.is_empty() {
        o["stems"] = json!(r.stems.iter().map(|s| json!({"name": s.name, "role": s.role, "file": files::show(&s.file)})).collect::<Vec<_>>());
    }
    note(&mut o, "warnings", r.warnings);
    o["took"] = json!({"seconds": dsp::r(start.elapsed().as_secs_f64(), 1), "tracksMade": r.made, "tracksKept": r.kept});
    Ok(o)
}
/// How long ago, in words.
fn ago(at: u64) -> String {
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()).saturating_sub(at);
    match s {
        0..90 => format!("{s} s ago"),
        90..5400 => format!("{} min ago", s / 60),
        5400..172800 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}
fn history(v: &Values) -> Result<Value> {
    let (name, now) = session::open(v.text("session"))?;
    if v.flag("undo") || v.given("restore") {
        let (from, number) = session::restore(&name, v.given("restore").then(|| v.num("restore") as usize))?;
        let after = session::open(Some(&name))?.1;
        return Ok(json!({"session": name, "version": number, "sameAs": from, "changes": session::difference(&now, &after)}));
    }
    let list = session::history(&name)?;
    if v.given("from") {
        let find = |n: f64| {
            list.iter()
                .find(|h| h.number == n as usize)
                .map(|h| h.session.clone())
                .ok_or_else(|| problem("no-version", format!("There is no version {n}"), format!("There are 1 to {}", list.len())))
        };
        let b = if v.given("to") { find(v.num("to"))? } else { now };
        return Ok(json!({"session": name, "changes": session::difference(&find(v.num("from"))?, &b)}));
    }
    Ok(json!({"session": name, "versions": list.iter().rev().take(50).map(|h| json!({"version": h.number, "note": h.note, "saved": ago(h.at)})).collect::<Vec<_>>()}))
}
