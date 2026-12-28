//! A session prepared for an audition: its mix, and every track and bus as a
//! file of its own, so a finding can name what causes it.
use super::{Options, Song, render};
use crate::{
    audition::{
        clock::Stem,
        layout::{Intent, Layout, Named, VoiceTrace},
    },
    cache, files, wav,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct Audit {
    /// The whole mix as a file.
    pub mix: PathBuf,
    pub layout: Layout,
    pub warnings: Vec<String>,
    /// Stands for this exact state of the session and its recordings.
    pub key: String,
}
/// Render what an audition needs, or use the files of an earlier one.
pub fn prepare(name: &str, v: &Value) -> Result<Audit> {
    let song = Song::read(v)?;
    let mut stamps = Vec::new();
    cache::stamps(v, &mut stamps);
    let key = cache::key(&json!(["audition", v, stamps]));
    let dir = Path::new(files::CACHE).join("parts").join(format!("{}-{}", files::slug(name), &key[..10]));
    let mix = dir.join(format!("{}.wav", files::slug(name)));
    if let Ok(layout) = files::read(dir.join("layout.json")).and_then(|l| Ok(serde_json::from_value::<Layout>(l)?))
        && mix.is_file()
        && layout.stems.iter().all(|s| Path::new(&s.file).is_file())
    {
        return Ok(Audit { mix, layout, warnings: song.warnings, key });
    }
    let r = render(&song, &Options { stems: Some(dir.clone()), raw: true, ..Default::default() })?;
    if mix.exists() {
        std::fs::remove_file(&mix)?;
    }
    wav::write(&mix, &r.mix, r.rate, 2, wav::Width::Float)?;
    let seconds = r.mix.len() as f64 / r.rate as f64;
    let silent = |n: &str| r.strips.iter().any(|s| s["name"] == n && s["note"] == "silent");
    // Tracks that only feed a bus with effects have no file of their own.
    let known = |n: &&String| r.stems.iter().any(|s| s.name == **n && !silent(n));
    let mut stems: Vec<Stem> = r
        .stems
        .iter()
        .filter(|s| !silent(&s.name))
        .map(|s| Stem {
            name: s.name.clone(),
            role: s.role.clone(),
            file: files::show(&s.file),
            at: 0.,
            wet: s.wet,
            in_mix: true,
            from: s.from.iter().filter(known).cloned().collect(),
        })
        .collect();
    let mut traces = Vec::new();
    for (track, file) in &r.raw {
        // The voice reaches the master by itself, or alone in a bus.
        let Some(own) = r.stems.iter().find(|s| s.name == *track || s.from == [track.clone()] && !s.wet) else { continue };
        let name = format!("{track} before effects");
        stems.push(Stem { name: name.clone(), role: own.role.clone(), file: files::show(file), at: 0., wet: false, in_mix: false, from: Vec::new() });
        traces.push(VoiceTrace { name: track.clone(), stages: vec![name, own.name.clone()] });
    }
    let ends = song.sections.iter().skip(1).map(|s| s.0).chain([seconds]);
    let sections = song.sections.iter().zip(ends).filter(|(s, _)| s.0 < seconds).map(|(s, end)| Named { name: s.1.clone(), start: s.0, end: end.min(seconds) }).collect();
    let mut intents = song.intended.clone();
    if song.looped {
        let kinds = ["abrupt-start", "abrupt-ending", "silent-start", "silent-ending"];
        intents.push(Intent {
            start: 0.,
            end: 1e6,
            categories: kinds.map(String::from).to_vec(),
            tracks: Vec::new(),
            reason: "The session is a loop, so its end flows into its start".into(),
        });
    }
    let layout = Layout { stems, exact: true, voice_traces: traces, sections, intents, ..Default::default() };
    files::write(dir.join("layout.json"), &json!(layout))?;
    Ok(Audit { mix, layout, warnings: r.warnings, key })
}
