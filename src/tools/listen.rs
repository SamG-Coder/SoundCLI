//! Finding out what a sound holds: facts, beat, chords and notes.
use super::{Tool, note, seconds};
use crate::{
    audio::Sound,
    audition::{
        engine,
        issues::{Class, Issue, Severity},
    },
    clock::note_value,
    dsp::{self, r},
    files, listen, media, meter,
    music::{midi, notation, notation::Note, theory},
    param::{Values, choice, data, file, flag, list, num, text},
    problem,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub const LIST: &[Tool] = &[
    Tool {
        name: "listen",
        about: "Learn what a sound file holds: length, format, loudness, tempo and first bar, key, chords, pitch of a single voice, tone against released music, stereo width and whatever looks wrong. Ask for details to get the times of phrases, beats, attacks or chords.",
        params: &[
            list("files", "Sound or video files"),
            list("detail", "More of: phrases (stretches between silences), chords, beats, attacks, notes, tone"),
            num("pause", "s", 0.05, 10., 0.4, "Shortest silence that divides two phrases"),
            flag("picture", false, "Draw waveform, loudness and spectrogram"),
        ],
        needs: &["files"],
        plain: &["files"],
        example: "soundcli listen takes/voice.wav --detail phrases",
        reads: true,
        run: facts,
    },
    Tool {
        name: "notes",
        about: "Write down the melody of a single voice or instrument: as note text for a session, as a list with times and tuning, or as a MIDI file. With a tempo the notes are placed on a grid. Several voices at once are not separated.",
        params: &[
            file("file", "Recording of one voice or one instrument"),
            num("tempo", "BPM", 20., 400., 120., "Tempo of the recording. Needed for note text"),
            data("start", "Time in the file where bar 1 begins. Usually 0"),
            choice("grid", &["1/16", "1/8", "1/8t", "1/16t", "1/32", "1/4"], "Shortest step for note text"),
            num("beats", "", 1., 16., 4., "Beats in a bar"),
            text("key", "Move notes onto the scale of this key, such as A minor"),
            text("midi", "Also write a MIDI file with this name"),
            flag("list", false, "List every note with times, distance from its pitch in cents and level"),
        ],
        needs: &["file"],
        plain: &["file"],
        example: "soundcli notes takes/hum.wav --tempo 96 --key \"A minor\"",
        reads: false,
        run: melody,
    },
];

const DETAILS: [&str; 6] = ["phrases", "chords", "beats", "attacks", "notes", "tone"];

fn facts(v: &Values) -> Result<Value> {
    let want: Vec<String> = v.list("detail").iter().flat_map(|d| d.split(',')).map(|d| d.trim().to_lowercase()).collect();
    for w in &want {
        ensure!(DETAILS.contains(&w.as_str()), problem("bad-value", format!("detail cannot be {w}"), format!("Use {}", DETAILS.join(", "))));
    }
    let mut out: Vec<Value> = v.list("files").iter().map(|f| one(f, &want, v).with_context(|| f.clone())).collect::<Result<_>>()?;
    Ok(if out.len() == 1 { out.remove(0) } else { json!({"files": out}) })
}
fn one(name: &str, want: &[String], v: &Values) -> Result<Value> {
    let path = files::input(name)?;
    let info = media::probe(&path)?;
    let (sound, pcm) = engine::sound(&path)?;
    let d = &sound.data;
    let end = pcm.seconds();
    let audio = info.audio.as_ref().context("The file has no sound")?;
    let frames = pcm.read(0, pcm.frames)?;
    let mut o = json!({"file": files::show(&path), "seconds": r(end, 3), "format": audio.codec, "sampleRate": audio.sample_rate, "channels": audio.channels});
    if !info.tags.is_null() {
        o["tags"] = info.tags.clone();
    }
    if let Some(p) = &info.video {
        o["video"] = json!({"codec": p.codec, "width": p.width, "height": p.height, "framesPerSecond": r(p.frame_rate, 3)});
    }
    let l = &d["levels"];
    o["levels"] = meter::summary(&frames, pcm.rate, pcm.channels);
    o["levels"]["noiseFloor"] = l["noiseFloor"]["dbfs"].clone();
    let phrases = listen::stretches(&frames, pcm.rate, v.num("pause"));
    let (Some(first), Some(last)) = (phrases.first(), phrases.last()) else {
        o["silent"] = json!(true);
        return Ok(o);
    };
    o["silence"] = json!({"before": r(first.from, 2), "after": r(end - last.to, 2)});
    let partials = listen::Partials::new(&pcm, d["harmony"]["tuningA4"].as_f64().unwrap_or(440.))?;
    let beat = listen::beat(&sound, &partials, first.from, last.to)?;
    if let Some(b) = &beat {
        // Nobody can tell 82 from 164 by measurement alone.
        let other = if b.bpm > 110. { b.bpm / 2. } else { b.bpm * 2. };
        let places = if b.steady { 2 } else { 1 };
        o["tempo"] = json!({"bpm": r(b.bpm, places), "or": r(other, places), "sure": r(b.sure, 2), "steady": b.steady, "firstBeat": r(b.times[0].max(0.), 3), "firstBar": r(b.times[b.bar].max(0.), 3), "firstBarSure": r(b.bar_sure, 2)});
    }
    let h = &d["harmony"];
    let single = listen::single(&frames[..frames.len().min(pcm.rate as usize * 60)], pcm.rate).map(|rows| listen::notes(&frames, pcm.rate, &rows));
    if h["keyFit"].as_f64().unwrap_or(0.) > 0.5 {
        o["key"] = json!({"name": h["key"], "sure": h["keyCertain"], "or": h["runnerUp"], "cents": h["tuningCents"]});
    }
    if let Some(sung) = &single {
        let v: Vec<f32> = sung.iter().map(|n| n.pitch as f32).collect();
        if !v.is_empty() {
            let name = |q: f64| theory::name(dsp::percentile(&v, q).round() as i32);
            o["pitch"] = json!({"oneVoice": true, "lowest": name(0.), "usual": name(0.5), "highest": name(1.), "notes": sung.len()});
        }
    } else if beat.is_some() || end > 8. {
        let list = listen::chords(&partials, beat.as_ref(), end);
        if let Some(b) = &beat {
            o["chords"] = json!(listen::progression(&list, b));
        }
        if want.iter().any(|w| w == "chords") {
            o["chordTimes"] = json!(list.iter().map(|c| json!([r(c.from, 2), r(c.to, 2), c.name.as_deref().unwrap_or("none")])).collect::<Vec<_>>());
        }
    }
    let st = &d["stereo"];
    if pcm.channels > 1 {
        o["stereo"] =
            json!({"width": st["medianSideShare"], "lostInMonoDb": r(-st["medianMonoDeltaDb"].as_f64().unwrap_or(0.), 2), "rightLouderDb": st["medianBalanceDb"]});
    }
    let ask = |w: &str| want.iter().any(|x| x == w);
    if ask("tone") {
        o["tone"] = json!({"againstReleasedMusicDb": d["spectrum"]["againstReleasedMusicDb"], "fallDbPerOctave": d["spectrum"]["tiltDbPerOctave"], "centreHz": d["spectrum"]["medianCentroidHz"]});
    }
    if ask("phrases") {
        o["phrases"] = json!(phrases.iter().map(|p| json!([r(p.from, 2), r(p.to, 2), r(p.level, 1)])).collect::<Vec<_>>());
        o["phrasesAre"] = json!("[from, to, loudest dBFS]");
    }
    if let (true, Some(b)) = (ask("beats"), &beat) {
        o["beats"] = json!(b.times.iter().map(|t| r(*t, 3)).collect::<Vec<_>>());
        o["barsBeginAtBeat"] = json!(b.bar + 1);
    }
    if ask("attacks") {
        let t = sound.table("onsets")?;
        let (low, high, force) = (t.get("low"), t.get("high"), t.get("strength"));
        // The share of the rise tells a bass drum from a hi-hat.
        let kind = |i: usize| {
            if low[i] > 0.45 {
                "low"
            } else if high[i] > 0.6 {
                "high"
            } else {
                "mid"
            }
        };
        o["attacks"] = json!((0..t.rows()).map(|i| json!([r(t.time(i), 3), kind(i), r(force[i] as f64, 2)])).collect::<Vec<_>>());
        o["attacksAre"] = json!("[time, where the energy lies, strength 0 to 1]");
    }
    if ask("notes") {
        match &single {
            Some(sung) => o["notes"] = named(sung),
            None => note(&mut o, "warnings", vec!["Several notes sound together, so there is no melody to write down. Look at chords instead".into()]),
        }
    }
    let wrong: Vec<&Issue> =
        sound.issues.iter().filter(|i| matches!(i.class, Class::ConfirmedError | Class::MeasuredAnomaly) && i.severity >= Severity::Medium).collect();
    if !wrong.is_empty() {
        let mut said: Vec<&str> = Vec::new();
        let first: Vec<&&Issue> = wrong
            .iter()
            .filter(|i| {
                !said.contains(&i.category.as_str()) && {
                    said.push(&i.category);
                    true
                }
            })
            .take(6)
            .collect();
        o["looksWrong"] = json!(first.iter().map(|i| json!({"kind": i.category, "at": r(i.start_seconds, 2), "what": i.summary})).collect::<Vec<_>>());
        o["next"] = json!([format!("clean {} to measure and repair the recording", files::show(&path)), format!("audition {} for a complete check", files::show(&path))]);
    }
    if v.flag("picture") {
        o["picture"] = json!(picture(&path)?);
    }
    Ok(o)
}
/// Waveform, loudness and spectrogram of a whole file.
fn picture(path: &std::path::Path) -> Result<String> {
    use crate::audition::charts::{self, Ctx, Lane};
    let a = engine::run(path, &engine::Options { playback: false, ..Default::default() })?;
    let (_, pcm) = media::open(path, Some(48000))?;
    let file = a.dir.join("sheets").join("listen.png");
    files::folder(file.parent().context("No folder")?)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    charts::wide(
        &Ctx::new(&a, Some(&pcm)),
        &[Lane::Wave, Lane::Loudness, Lane::Spectrogram(35., 16000.)],
        &name,
        "Levels and frequencies over time",
        0.,
        pcm.seconds(),
        1600,
    )?
    .save(&file)?;
    Ok(engine::slash(&file))
}
/// Notes as rows of start, end, name, cents beside the name and level.
fn named(list: &[crate::track::Sung]) -> Value {
    let at = |i: usize| r(i as f64 * crate::track::STEP, 2);
    json!({"are": "[from, to, note, cents off, dBFS]", "list": list.iter().map(|n| json!([at(n.from), at(n.to), theory::name(n.pitch.round() as i32), r((n.pitch - n.pitch.round()) * 100., 0), r(n.level, 0)])).collect::<Vec<_>>()})
}

fn melody(v: &Values) -> Result<Value> {
    let name = v.text("file").unwrap_or("");
    let path = files::input(name)?;
    let (_, s) = Sound::open(&path, None)?;
    let sung = listen::single(&s.frames, s.rate).map(|rows| listen::notes(&s.frames, s.rate, &rows)).filter(|n| !n.is_empty()).ok_or_else(|| {
        problem("no-melody", format!("{name} has no single clear pitch"), "Only one voice or one instrument that plays single notes can be written down. separate may lift it out of a mix, and listen --detail chords names the chords")
    })?;
    let scale = theory::key(&v.text("key").map_or(Value::Null, |k| json!(k)))?;
    let pitch = |p: f64| scale.as_ref().map_or(p.round(), |k| k.nearest(p) as f64);
    let start = if v.data("start").is_null() { 0. } else { seconds(v.data("start"))? };
    let off: Vec<f32> = sung.iter().map(|n| ((n.pitch - n.pitch.round()) * 100.) as f32).collect();
    let sizes: Vec<f32> = off.iter().map(|c| c.abs()).collect();
    let mut o = json!({"file": files::show(&path), "notes": sung.len(), "medianCentsOff": r(dsp::median(&sizes), 0), "tendencyCents": r(dsp::median(&off), 0)});
    let tempo = v.num("tempo");
    let quarter = |t: f64| (t - start) * tempo / 60.;
    let loud = sung.iter().map(|n| n.level).fold(f64::MIN, f64::max);
    let force = |level: f64| (0.9 + (level - loud) / 40.).clamp(0.15, 1.);
    let time = |i: usize| i as f64 * crate::track::STEP;
    let mut lines: Vec<Note> = sung
        .iter()
        .filter(|n| time(n.from) >= start - 0.1)
        .map(|n| Note {
            at: quarter(time(n.from)).max(0.),
            length: (n.to - n.from) as f64 * crate::track::STEP * tempo / 60.,
            pitch: pitch(n.pitch),
            force: force(n.level),
        })
        .collect();
    if v.given("tempo") {
        let step = note_value(v.word("grid")).unwrap_or(0.25);
        let near = |q: f64| (q / step).round() * step;
        let ends: Vec<f64> = lines.iter().map(|n| near(n.at + n.length)).collect();
        for (n, e) in lines.iter_mut().zip(ends) {
            n.at = near(n.at);
            n.length = (e - n.at).max(step);
        }
        // Two notes that share a step stay in order, and none reaches into the
        // next one.
        lines.dedup_by(|b, a| {
            b.at <= a.at && {
                a.pitch = b.pitch;
                a.length = a.length.max(b.length);
                true
            }
        });
        for i in 1..lines.len() {
            let next = lines[i].at;
            let gap = next - lines[i - 1].at - lines[i - 1].length;
            if gap < 0. || gap < 1.01 * step && step < 0.5 {
                lines[i - 1].length = next - lines[i - 1].at;
            }
        }
        o["text"] = json!(notation::write(&lines, v.num("beats")));
    } else {
        o["next"] = json!(["Give --tempo to get note text on a grid. listen finds the tempo of rhythmic recordings"]);
    }
    if v.flag("list") {
        o["list"] = named(&sung);
    }
    if let Some(m) = v.text("midi") {
        let file = files::output(m, files::OUT, "mid")?;
        midi::write(&file, &[midi::Part { name: "Melody".into(), channel: 1, program: None, notes: lines }], &[(0., tempo)], (v.num("beats") as u8, 4))?;
        o["midi"] = json!(files::show(&file));
    }
    Ok(o)
}
