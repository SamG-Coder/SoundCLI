//! Tools for finished sound files: effects, formats and mastering.
use super::{Tool, note, seconds};
use crate::{
    audio::{self, FORMATS, Format, Sound},
    clean,
    clock::Clock,
    dsp, files, fx, listen,
    master::{self, Goal},
    meter,
    music::theory,
    param::{Param, Values, choice, data, file, flag, list, num, text},
    problem, separate,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const FROM: Param = data("from", "Start inside the file, in seconds or as 1:02.5");
const TO: Param = data("to", "End inside the file");
const BITS: Param = num("bits", "", 16., 32., 24., "Bits for wav: 16, 24 or 32");
const KBPS: Param = num("kbps", "", 16., 512., 256., "Data rate for mp3, m4a, opus and ogg");
const FORMAT: Param = choice("format", &FORMATS, "Format of the new file");

pub const LIST: &[Tool] = &[
    Tool {
        name: "process",
        about: "Run effects on sound files and save the result as new files. The chain is text such as \"high-pass freq=80 | compressor ratio=3 | reverb mix=0.2\", the name of a ready-made chain, or a list of objects. Returns levels before and after and what every effect did.",
        params: &[
            list("files", "Sound files. Each becomes a new file"),
            data("fx", "The effects in order. See catalog effects and catalog chains"),
            text("out", "Name of the new file"),
            FORMAT,
            BITS,
            KBPS,
            FROM,
            TO,
            num("tempo", "BPM", 20., 400., 120., "Makes note values such as 1/8 possible in delays and movement"),
            text("key", "Key such as A minor, for pitch correction and harmonies"),
            flag("tail", true, "Let echoes and reverb ring to their end"),
        ],
        needs: &["files", "fx"],
        plain: &["files"],
        example: "soundcli process voice.wav --fx \"vocal-lead | reverb mix=0.12\"",
        reads: false,
        run: process,
    },
    Tool {
        name: "clean",
        about: "Repair a recording. Looks for cut peaks, clicks, mains hum, rumble, bursts of air, steady noise and sharp S sounds, treats only what is there, and measures after every step. A repair that does not help or changes the sound itself is taken back. Returns the effects as text, ready for process or for a track of a session.",
        params: &[
            list("files", "Recordings. Each becomes a new file"),
            list("only", "Treat only some of: offset, clipping, clicks, hum, rumble, bursts, noise, sibilance"),
            list("skip", "Leave some of them alone"),
            choice(
                "holds",
                &["auto", "voice", "music"],
                "What was recorded. A voice is also checked for bursts and sharp S sounds, and for rumble right below its own notes",
            ),
            num("amount", "dB", 3., 40., 12., "Most noise reduction. More than 15 is often heard"),
            flag("trim", false, "Cut the silence before and after the sound"),
            flag("propose", false, "Only measure and name the repairs"),
            text("out", "Name of the new file"),
            FORMAT,
            BITS,
            KBPS,
        ],
        needs: &["files"],
        plain: &["files"],
        example: "soundcli clean takes/voice.wav --trim",
        reads: false,
        run: repair,
    },
    Tool {
        name: "separate",
        about: "Take a finished mix apart by measurement, without a learned model: drums from everything that rings, the centre from the sides, a lead voice from the repeating accompaniment, or frequency ranges. The parts add up to the original exactly. Good for practice tracks, loops and a closer look. Expect traces of the other sounds in every part.",
        params: &[
            list("files", "Finished mixes"),
            choice("into", &["drums", "centre", "voice", "bands"], "What to lift out. Everything else becomes a second file"),
            data("split", "Frequencies between the bands. Usually [200, 3000]"),
            text("out", "Beginning of the names of the new files"),
            FORMAT,
            BITS,
            KBPS,
        ],
        needs: &["files", "into"],
        plain: &["files"],
        example: "soundcli separate mix.wav --into drums",
        reads: false,
        run: apart,
    },
    Tool {
        name: "convert",
        about: "Write sound files in other formats, cut them, change sample rate or channels, and set title, artist and other tags. Several formats in one call are fine. Also takes the sound out of a video.",
        params: &[
            list("files", "Sound or video files"),
            list("format", "One or more of wav, flac, mp3, m4a, opus, ogg"),
            text("out", "Name of the new file without its ending"),
            BITS,
            KBPS,
            FROM,
            TO,
            num("rate", "Hz", 8000., 192000., 48000., "New sample rate"),
            choice("channels", &["same", "mono", "stereo"], "Channels of the new file"),
            data("tags", "Object such as {\"title\": \"Night Drive\", \"artist\": \"...\", \"album\": \"...\", \"date\": \"2026\"}"),
        ],
        needs: &["files"],
        plain: &["files"],
        example: "soundcli convert mix.wav --format mp3 --kbps 320 --tags '{\"title\": \"Night Drive\"}'",
        reads: false,
        run: convert,
    },
    Tool {
        name: "master",
        about: "Finish a mix: gentle or loud tone and glue, an optional match to the tone of a reference song, a loudness goal and a true peak limit. Returns what every step did and how hard the limiter worked.",
        params: &[
            list("files", "Finished mixes. Each becomes a new file"),
            data("loudness", "LUFS, or streaming, apple, podcast, broadcast, atsc, club. Usually -14"),
            data("ceiling", "Highest true peak in dBTP. Usually -1"),
            choice("style", &["none", "gentle", "loud"], "Tone and glue before the limiter"),
            data("fx", "Own effects instead of a style"),
            file("reference", "A song whose tone balance is copied"),
            num("match", "", 0., 1., 0.5, "How far to go towards the reference"),
            text("out", "Name of the new file"),
            FORMAT,
            BITS,
            KBPS,
        ],
        needs: &["files"],
        plain: &["files"],
        example: "soundcli master mix.wav --loudness streaming --style gentle",
        reads: false,
        run: finish,
    },
];

fn format(v: &Values) -> Result<Format> {
    let n = |k: &str| v.given(k).then(|| v.num(k) as u64);
    Format::parse(v.word("format"), n("bits"), n("kbps"))
}
/// Open a file, or a stretch of it.
fn open(name: &str, v: &Values, rate: Option<u32>) -> Result<(PathBuf, Sound)> {
    let p = files::input(name)?;
    let (_, mut s) = Sound::open(&p, rate)?;
    let end = s.seconds();
    let at = |k: &str, usual: f64| if v.given(k) { seconds(v.data(k)) } else { Ok(usual) };
    let (a, b) = (at("from", 0.)?, at("to", end)?);
    ensure!(a >= 0. && a < b && a < end, problem("bad-time", format!("{a} to {b} s is not a part of {name}"), format!("It lasts {end:.3} s")));
    if a > 0. || b < end {
        s.frames = s.frames[s.index(a)..s.index(b)].to_vec();
        let n = (s.rate as usize / 500).min(s.frames.len());
        audio::fade(&mut s.frames, if a > 0. { n } else { 0 }, if b < end { n } else { 0 });
    }
    Ok((p, s))
}
/// Name for the new file: the wish, or the old name with a word behind it.
fn target(v: &Values, source: &Path, word: &str, kind: &str) -> Result<PathBuf> {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let name = match v.text("out") {
        Some(o) if v.list("files").len() > 1 => format!("{o}-{stem}"),
        Some(o) => o.to_owned(),
        None => format!("{stem}{word}"),
    };
    files::output(&name, files::OUT, kind)
}
/// One answer, or a list for several files.
fn each(v: &Values, run: impl Fn(&str) -> Result<Value>) -> Result<Value> {
    let mut out: Vec<Value> = v.list("files").iter().map(|f| run(f).with_context(|| f.clone())).collect::<Result<_>>()?;
    Ok(if out.len() == 1 { out.remove(0) } else { json!({"files": out}) })
}
fn process(v: &Values) -> Result<Value> {
    let clock = if v.given("tempo") { Clock::steady(v.num("tempo")) } else { Clock::plain() };
    let steps = fx::parse(v.data("fx"), &clock)?;
    let scale = theory::key(&v.text("key").map_or(Value::Null, |k| json!(k)))?;
    let format = format(v)?;
    let word = v.data("fx").as_str().map(files::slug).filter(|s| s.len() < 24).unwrap_or_else(|| "processed".into());
    each(v, |name| {
        let (p, mut s) = open(name, v, None)?;
        let before = meter::summary(&s.frames, s.rate, s.channels);
        let load = fx::from_file(s.rate);
        let n = s.frames.len();
        if v.flag("tail") {
            s.frames.resize(n + (fx::tail(&steps) * s.rate as f64) as usize, [0.; 2]);
        }
        let notes = fx::run(&steps, &fx::Job { rate: s.rate, clock: &clock, scale: scale.as_ref(), other: &load }, &mut s.frames)?;
        // Keep the length unless something rings on or the chain changed it.
        let end = s.frames.iter().rposition(|x| x[0].abs().max(x[1].abs()) > 1e-5).map_or(0, |i| i + 1);
        if v.flag("tail") {
            let least = n.min(s.frames.len());
            s.frames.truncate(end.max(least));
        }
        if s.frames.iter().any(|x| x[0] != x[1]) {
            s.channels = 2;
        }
        let after = meter::summary(&s.frames, s.rate, s.channels);
        let out = target(v, &p, &format!("-{word}"), format.extension())?;
        audio::save(&out, &s, format, &[])?;
        let mut o = json!({"file": files::show(&out), "before": before, "after": after, "fx": notes});
        let peak = after["truePeak"].as_f64().unwrap_or(-120.);
        if peak > 0. {
            note(&mut o, "warnings", vec![format!("Peaks reach {peak} dBTP and will distort in most formats. End the chain with limiter or gain")]);
        }
        Ok(o)
    })
}
fn repair(v: &Values) -> Result<Value> {
    let words = |k: &str| -> Result<Vec<String>> {
        v.list(k)
            .iter()
            .flat_map(|w| w.split(','))
            .map(|w| {
                let w = w.trim().to_lowercase();
                ensure!(clean::KINDS.contains(&w.as_str()), problem("bad-value", format!("{k} cannot be {w}"), format!("Use {}", clean::KINDS.join(", "))));
                Ok(w)
            })
            .collect()
    };
    let (only, skip) = (words("only")?, words("skip")?);
    let voice = match v.word("holds") {
        "voice" => Some(true),
        "music" => Some(false),
        _ => None,
    };
    let wish = clean::Wish { only: &only, skip: &skip, amount: v.num("amount"), voice, propose: v.flag("propose") };
    let format = format(v)?;
    each(v, |name| {
        let (p, mut s) = open(name, v, None)?;
        let before = meter::summary(&s.frames, s.rate, s.channels);
        let done = clean::run(&s.frames, s.rate, s.channels, &wish)?;
        let mut o = done.report;
        let mut head = json!({"file": files::show(&p), "chain": done.chain});
        s.frames = done.frames;
        if v.flag("trim")
            && let (Some(a), Some(b)) = {
                let l = listen::stretches(&s.frames, s.rate, 1.);
                (l.first().map(|x| x.from), l.last().map(|x| x.to))
            }
        {
            let (a, b) = (s.index((a - 0.05).max(0.)), s.index(b + 0.25));
            s.frames = s.frames[a..b.min(s.frames.len())].to_vec();
            let n = (s.rate as usize / 50).min(s.frames.len());
            audio::fade(&mut s.frames, n, n);
            head["trimmed"] = json!({"start": dsp::r(a as f64 / s.rate as f64, 3), "seconds": dsp::r(s.seconds(), 3)});
        }
        if !wish.propose && (!done.chain.is_empty() || v.flag("trim")) {
            let out = target(v, &p, "-clean", format.extension())?;
            audio::save(&out, &s, format, &[])?;
            head["file"] = json!(files::show(&out));
            head["before"] = before;
            head["after"] = meter::summary(&s.frames, s.rate, s.channels);
        }
        head.as_object_mut().unwrap().append(o.as_object_mut().unwrap());
        Ok(head)
    })
}
fn apart(v: &Values) -> Result<Value> {
    let format = format(v)?;
    let split: Vec<f64> = match v.data("split") {
        Value::Null => vec![200., 3000.],
        Value::Number(n) => vec![n.as_f64().unwrap_or(0.)],
        Value::Array(l) if l.iter().all(Value::is_number) => l.iter().filter_map(Value::as_f64).collect(),
        s => return Err(problem("bad-value", format!("split cannot be {s}"), "Use frequencies such as [200, 3000]")),
    };
    each(v, |name| {
        let p = files::input(name)?;
        let (_, s) = Sound::open(&p, None)?;
        let parts = match v.word("into") {
            "drums" => separate::drums(&s.frames, s.rate),
            "voice" => separate::voice(&s.frames, s.rate),
            "bands" => separate::bands(&s.frames, s.rate, &split)?,
            _ => {
                ensure!(
                    s.frames.iter().any(|x| x[0] != x[1]),
                    problem("mono", format!("{name} is the same on both sides, so everything is its centre"), "Use into drums, voice or bands")
                );
                separate::centre(&s.frames, s.rate)
            }
        };
        let all = audio::power(&s.frames).max(1e-20);
        let mut made = Vec::new();
        for part in parts {
            let out = target(v, &p, "", format.extension())?;
            let out = files::free(&out.with_file_name(format!("{}-{}.{}", out.file_stem().unwrap_or_default().to_string_lossy(), part.name, format.extension())));
            let share = audio::power(&part.frames) / all;
            let sound = Sound { rate: s.rate, channels: s.channels, frames: part.frames };
            audio::save(&out, &sound, format, &[])?;
            made.push(
                json!({"part": part.name, "file": files::show(&out), "powerShare": dsp::r(share, 3), "sound": meter::summary(&sound.frames, sound.rate, sound.channels)}),
            );
        }
        Ok(json!({"from": files::show(&p), "parts": made}))
    })
}
fn convert(v: &Values) -> Result<Value> {
    let n = |k: &str| v.given(k).then(|| v.num(k) as u64);
    let wav = ["wav".to_owned()];
    let formats = match v.list("format") {
        [] => &wav[..],
        l => l,
    };
    let formats: Vec<Format> =
        formats.iter().flat_map(|f| f.split(',')).map(|f| Format::parse(f.trim().to_lowercase().trim_start_matches('.'), n("bits"), n("kbps"))).collect::<Result<_>>()?;
    let tags: Vec<(String, String)> = match v.data("tags") {
        Value::Null => Vec::new(),
        Value::Object(o) => o.iter().map(|(k, x)| (k.clone(), x.as_str().map_or_else(|| x.to_string(), str::to_owned))).collect(),
        t => return Err(problem("bad-value", format!("tags cannot be {t}"), "Write {\"title\": \"...\", \"artist\": \"...\"}")),
    };
    each(v, |name| {
        let (p, mut s) = open(name, v, v.given("rate").then(|| v.num("rate") as u32))?;
        match v.word("channels") {
            "mono" => {
                s.frames.iter_mut().for_each(|x| *x = [0.5 * (x[0] + x[1]); 2]);
                s.channels = 1;
            }
            "stereo" => s.channels = 2,
            _ => {}
        }
        let mut made = Vec::new();
        for f in &formats {
            let out = target(v, &p, "", f.extension())?;
            audio::save(&out, &s, *f, &tags)?;
            made.push(json!({"file": files::show(&out), "megabytes": dsp::r(std::fs::metadata(&out)?.len() as f64 / 1e6, 2)}));
        }
        let mut o = json!({"made": made, "sampleRate": s.rate, "channels": s.channels, "sound": meter::summary(&s.frames, s.rate, s.channels)});
        let peak = o["sound"]["truePeak"].as_f64().unwrap_or(-120.);
        if formats.iter().any(|f| f.lossy()) && peak > -0.5 {
            note(&mut o, "warnings", vec![format!("Peaks reach {peak} dBTP. Formats such as mp3 overshoot, so a ceiling of -1 dBTP is safer. Use master first")]);
        }
        Ok(o)
    })
}
fn finish(v: &Values) -> Result<Value> {
    let format = format(v)?;
    let mut goal = Goal::read(if v.data("loudness").is_null() { &Value::Null } else { v.data("loudness") }, v.data("ceiling"))?;
    if v.data("loudness").is_null() {
        goal.loudness = Some(-14.);
    }
    let clock = Clock::plain();
    let mut chain: Vec<Value> = Vec::new();
    if let Some(r) = v.text("reference") {
        files::input(r)?;
        chain.push(json!({"type": "match-eq", "reference": r, "amount": v.num("match")}));
    }
    match (v.data("fx"), v.word("style")) {
        (Value::Null, "gentle") => chain.push(json!("master-gentle")),
        (Value::Null, "loud") => chain.push(json!("master-loud")),
        (Value::Null, _) => {}
        (f, _) => chain.push(f.clone()),
    }
    let mut steps = Vec::new();
    for c in &chain {
        steps.extend(fx::parse(c, &clock)?);
    }
    each(v, |name| {
        let p = files::input(name)?;
        let (_, mut s) = Sound::open(&p, None)?;
        let before = meter::summary(&s.frames, s.rate, s.channels);
        let load = fx::from_file(s.rate);
        let notes = fx::run(&steps, &fx::Job { rate: s.rate, clock: &clock, scale: None, other: &load }, &mut s.frames)?;
        let last = master::finish(&mut s.frames, s.rate, &goal);
        if s.frames.iter().any(|x| x[0] != x[1]) {
            s.channels = 2;
        }
        let out = target(v, &p, "-master", format.extension())?;
        audio::save(&out, &s, format, &[])?;
        let mut o = json!({"file": files::show(&out), "before": before, "after": meter::summary(&s.frames, s.rate, s.channels), "limiter": last});
        if !notes.is_empty() {
            o["fx"] = json!(notes);
        }
        Ok(o)
    })
}
