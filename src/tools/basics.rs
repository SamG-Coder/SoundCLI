//! Finding out what is there: this computer, the project and the catalog.
use super::Tool;
use crate::{
    audio, cache, command, files, fx, master,
    music::theory,
    param::{Values, text},
    problem, session, synth,
};
use anyhow::Result;
use serde_json::{Value, json};

pub const LIST: &[Tool] = &[
    Tool {
        name: "doctor",
        about: "Check this computer and show the project: folder, FFmpeg, sessions, recordings and stored measurements. Run it first when something does not work.",
        params: &[],
        needs: &[],
        plain: &[],
        example: "soundcli doctor",
        reads: true,
        run: doctor,
    },
    Tool {
        name: "cache_clear",
        about: "Delete regenerable cached measurements and renders. Ask before clearing the cache.",
        params: &[],
        needs: &[],
        plain: &[],
        example: "soundcli cache_clear",
        reads: false,
        run: |_| {
            let (files, bytes) = cache::clear();
            Ok(json!({"filesRemoved":files,"bytesRemoved":bytes}))
        },
    },
    Tool {
        name: "guide",
        about: "Read how to work with this program, by topic. Without a topic it lists them. Read start once before the first production and sessions before writing one.",
        params: &[text("topic", "Name of the topic")],
        needs: &[],
        plain: &["topic"],
        example: "soundcli guide sessions",
        reads: true,
        run: guide,
    },
    Tool {
        name: "catalog",
        about: "Look up effects, instruments, ready-made chains, drums, scales, loudness goals and file formats. Without a name it lists the groups. With the name of a group, an effect or an instrument it gives every setting with range and default.",
        params: &[
            text("name", "effects, instruments, chains, drums, scales, goals, formats, a group such as dynamics or keys, or one name such as compressor or piano"),
            text("find", "Search names and descriptions for a word"),
        ],
        needs: &[],
        plain: &["name"],
        example: "soundcli catalog compressor",
        reads: true,
        run: catalog,
    },
];

/// First line of a program's version, or nothing when it is missing.
fn version(name: &str) -> Option<String> {
    let out = command(name).arg("-version").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().next()?.split_whitespace().nth(2).map(str::to_owned)
}
fn doctor(_: &Values) -> Result<Value> {
    let (count, bytes) = cache::size();
    let takes = std::fs::read_dir(files::TAKES).into_iter().flatten().flatten().count();
    let mut o = json!({
        "soundcli": env!("CARGO_PKG_VERSION"),
        "source": env!("SOUNDCLI_SOURCE"),
        "project": std::env::current_dir()?.to_string_lossy().replace('\\', "/"),
        "system": std::env::consts::OS,
        "ffmpeg": version("ffmpeg"),
        "ffprobe": version("ffprobe"),
        "sessions": session::names(),
        "takes": takes,
        "cache": {"files": count, "megabytes": (bytes as f64 / 1e6).round()},
        "microphone": cfg!(feature = "record"),
        "recorderWindow": cfg!(all(windows, feature="record")), "strict":files::strict(),
    });
    if o["ffmpeg"].is_null() || o["ffprobe"].is_null() {
        o["warnings"] = json!(["FFmpeg is missing. Everything works with WAV files, but other formats cannot be read or written. Install FFmpeg and put it on PATH"]);
    }
    Ok(o)
}

fn guide(v: &Values) -> Result<Value> {
    let topics = || json!(crate::guide::TOPICS.iter().map(|t| (t.name.to_owned(), json!(t.about))).collect::<serde_json::Map<_, _>>());
    let Some(name) = v.text("topic") else { return Ok(json!({"topics": topics(), "next": "soundcli guide start"})) };
    let names = crate::guide::TOPICS.iter().map(|t| t.name);
    let t = crate::guide::TOPICS.iter().find(|t| t.name.eq_ignore_ascii_case(name));
    let t = t.ok_or_else(|| {
        problem(
            "unknown-name",
            format!("There is no topic {name}"),
            files::nearest(name, names.clone()).map_or_else(|| format!("There are {}", names.collect::<Vec<_>>().join(", ")), |n| format!("Did you mean {n}?")),
        )
    })?;
    Ok(json!({"topic": t.name, "text": t.text}))
}
fn catalog(v: &Values) -> Result<Value> {
    if let Some(word) = v.text("find") {
        return Ok(search(word));
    }
    let Some(name) = v.text("name") else {
        let groups = |o: Value| {
            Value::Object(
                o.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), json!(v.as_object().map(|g| g.keys().cloned().collect::<Vec<_>>().join(", "))))).collect(),
            )
        };
        return Ok(json!({
            "effects": groups(fx::overview()),
            "chains": fx::CHAINS.iter().map(|c| c.name).collect::<Vec<_>>().join(", "),
            "instruments": groups(synth::overview()),
            "also": "catalog NAME explains one entry or group. There are also scales, goals and formats",
        }));
    };
    let plain = name.to_lowercase().replace([' ', '_'], "-");
    Ok(match plain.as_str() {
        "effects" => fx::overview(),
        "instruments" => synth::overview(),
        "chains" => {
            json!({"chains": fx::CHAINS.iter().map(|c| json!({"name": c.name, "about": c.about, "fx": c.steps})).collect::<Vec<_>>(), "use": "Write the name as fx, alone or between other effects: \"vocal-lead | reverb mix=0.1\""})
        }
        "scales" => json!({"scales": theory::SCALES.map(|s| s.0), "use": "A key is a note and a scale: \"A minor\", \"F# dorian\""}),
        "goals" => json!({"goals": master::GOALS.map(|g| json!({"name": g.0, "loudness": g.1, "ceiling": g.2, "about": g.3}))}),
        "formats" => json!({"formats": audio::FORMATS, "use": "format, with bits (16, 24, 32) for wav and kbps for mp3, m4a, opus and ogg"}),
        p => {
            if let Some(c) = fx::CHAINS.iter().find(|c| c.name == p) {
                return Ok(json!({"chain": c.name, "about": c.about, "fx": c.steps}));
            }
            if let Some(e) = fx::all().iter().find(|e| e.name == p) {
                return Ok(
                    json!({"effect": e.name, "group": e.group, "about": e.about, "settings": crate::param::describe_all(e.params), "alsoAccepts": "on, mix, channel, during"}),
                );
            }
            if let Some(o) = synth::describe(p) {
                return Ok(o);
            }
            let (a, b) = (fx::catalog(Some(p)), synth::group(p));
            if a.as_object().is_some_and(|a| !a.is_empty()) {
                return Ok(a);
            }
            if let Some(b) = b {
                return Ok(json!({ p: b }));
            }
            let names: Vec<&str> = fx::all()
                .iter()
                .map(|e| e.name)
                .chain(synth::PRESETS.iter().map(|x| x.name))
                .chain(fx::CHAINS.iter().map(|c| c.name))
                .chain(fx::all().iter().map(|e| e.group))
                .chain(synth::PRESETS.iter().map(|x| x.group))
                .collect();
            return Err(problem(
                "unknown-name",
                format!("The catalog has no {name}"),
                files::nearest(p, names).map_or_else(|| "Try catalog with find, or without a name".into(), |n| format!("Did you mean {n}?")),
            ));
        }
    })
}
fn search(word: &str) -> Value {
    let w = word.to_lowercase();
    let hit = |a: &str, b: &str| a.contains(&w) || b.to_lowercase().contains(&w);
    let row = |n: &str, a: &str| json!(format!("{n}: {a}"));
    json!({
        "effects": fx::all().iter().filter(|e| hit(e.name, e.about) || e.group == w).map(|e| row(e.name, e.about)).collect::<Vec<_>>(),
        "chains": fx::CHAINS.iter().filter(|c| hit(c.name, c.about)).map(|c| row(c.name, c.about)).collect::<Vec<_>>(),
        "instruments": synth::PRESETS.iter().filter(|p| hit(p.name, p.about) || p.group == w).map(|p| row(p.name, p.about)).collect::<Vec<_>>(),
        "drums": synth::drums::PIECES.iter().filter(|p| hit(p.name, "")).map(|p| p.name).collect::<Vec<_>>(),
    })
}
