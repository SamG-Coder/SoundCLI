//! Runs a complete audition of one file and keeps the result. Each stage is
//! stored under the fingerprint of everything it depends on, so a second run
//! only measures what changed.
use super::{
    balance,
    clock::{self, Clock, Placed},
    defects, dsp, findings, harmony, interplay,
    issues::{self, Issue},
    layout::{self, Layout},
    levels,
    media::{self, Info, Pcm},
    monitor, pumping, rhythm,
    settings::Settings,
    space, spectrum,
    stage::{self, Output, Stage, digest},
    stereo,
    store::Table,
    trace,
    voice::{self, Phrase, Voice},
};
use crate::{files, problem};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub const SCHEMA: &str = "soundcli/audition/1";
/// Results of another state of the program are not reused.
const REVISION: &str = env!("SOUNDCLI_SOURCE");

#[derive(Clone, Debug)]
pub struct Options {
    /// Stems, sections and wishes. None measures the file alone.
    pub layout: Option<Layout>,
    /// Where the file comes from, kept with the result.
    pub origin: Value,
    /// Measure again even when a stored result fits.
    pub fresh: bool,
    /// Also judge the file on small and coded playback.
    pub playback: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self { layout: None, origin: Value::Null, fresh: false, playback: true }
    }
}
/// A finished audition.
pub struct Analysis {
    pub id: String,
    pub dir: PathBuf,
    pub head: Value,
    pub stages: BTreeMap<String, Stage>,
    pub clock: Clock,
    pub issues: Vec<Issue>,
    pub layout: Option<Layout>,
}
impl Analysis {
    pub fn path(&self) -> PathBuf {
        PathBuf::from(self.head["file"]["path"].as_str().unwrap_or(""))
    }
    pub fn stage(&self, name: &str) -> Option<&Stage> {
        self.stages.get(name)
    }
    pub fn need(&self, name: &str) -> Result<&Stage> {
        self.stages.get(name).ok_or_else(|| {
            let hint = if name == "stems" { "Audition a session, or give the stems of the mix" } else { "Run the audition again" };
            problem("not-measured", format!("The audition {} has no {name} results", self.id), hint)
        })
    }
    pub fn data(&self, stage: &str) -> &Value {
        self.stages.get(stage).map_or(&Value::Null, |s| &s.data)
    }
    pub fn settings(&self) -> Settings {
        serde_json::from_value(self.head["settings"].clone()).unwrap_or_default()
    }
    pub fn info(&self) -> Result<Info> {
        media::probe(&self.path())
    }
    /// Sections of the song, named by its maker or found by measurement.
    pub fn sections(&self) -> Vec<layout::Named> {
        let list: Vec<layout::Named> = match self.layout.as_ref().filter(|l| !l.sections.is_empty()) {
            Some(l) => l.sections.clone(),
            None => serde_json::from_value(self.data("sound")["sections"].clone()).unwrap_or_default(),
        };
        let end = self.clock.end();
        list.into_iter().filter(|s| s.start < end).map(|s| layout::Named { end: s.end.min(end), ..s }).collect()
    }
}

/// How a stem's stated position compares with the mix.
pub struct Place {
    pub seen: Option<clock::Alignment>,
    /// The part it was made from and how long after it this one arrives, ms.
    pub after: Option<(String, f64)>,
    pub shift_ms: f64,
    pub state: &'static str,
}
/// Tuning of one part against A4 at 440 Hz.
pub struct Tuned {
    pub name: String,
    pub a4: f64,
    pub cents: f64,
    /// Agreement of its partials about that tuning, 0 to 1.
    pub agreement: f64,
}
struct Work<'a> {
    path: &'a Path,
    hash: String,
    info: Info,
    settings: Settings,
    layout: Option<Layout>,
    fresh: bool,
    mix: Mutex<Option<Arc<Pcm>>>,
    parts: Mutex<BTreeMap<String, Arc<Placed>>>,
    hashes: BTreeMap<String, String>,
}
impl Work<'_> {
    fn start(&self) -> f64 {
        self.info.audio.as_ref().map_or(0., |a| a.start)
    }
    fn mix(&self) -> Result<Arc<Pcm>> {
        let mut kept = self.mix.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = &*kept {
            return Ok(m.clone());
        }
        stage::report("read", 0., "decoding the mix");
        let audio = self.info.audio.as_ref().context("The file has no sound")?;
        let pcm = Arc::new(media::decode(self.path, audio, &Default::default())?);
        *kept = Some(pcm.clone());
        Ok(pcm)
    }
    /// Decode several stems at once and keep them for later stages.
    fn stems(&self, names: &[String]) -> Result<Vec<Arc<Placed>>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let layout = self.layout.as_ref().context("Stems need a layout")?;
        let rate = self.mix()?.rate;
        let missing: Vec<&String> = {
            let kept = self.parts.lock().unwrap_or_else(|e| e.into_inner());
            names.iter().filter(|n| !kept.contains_key(*n)).collect()
        };
        if !missing.is_empty() {
            stage::report("read", 0.5, &format!("decoding {} stems", missing.len()));
        }
        // Each decoder is its own process, so a few at a time is plenty.
        for group in missing.chunks(6) {
            let list = group
                .par_iter()
                .map(|n| Ok(((*n).clone(), Arc::new(Placed::open(layout.stem(n)?, rate).with_context(|| format!("Open stem {n}"))?))))
                .collect::<Result<Vec<_>>>()?;
            self.parts.lock().unwrap_or_else(|e| e.into_inner()).extend(list);
        }
        let kept = self.parts.lock().unwrap_or_else(|e| e.into_inner());
        names.iter().map(|n| kept.get(n).cloned().with_context(|| format!("Stem {n} is missing"))).collect()
    }
    /// The part of a stem that lies under the mix, on the grid of the mix.
    fn cut(&self, p: &Placed) -> Result<Pcm> {
        let mix = self.mix()?;
        Ok(Pcm::from_frames(p.read(0, mix.frames)?.into_owned(), mix.rate, p.pcm.channels))
    }
    fn stem_key(&self, names: &[String]) -> Result<String> {
        let layout = self.layout.as_ref().context("Stems need a layout")?;
        let mut parts = Vec::new();
        for n in names {
            let s = layout.stem(n)?;
            parts.push(format!("{}|{}", serde_json::to_string(s)?, self.hashes[&s.file]));
        }
        Ok(digest(&parts.iter().map(String::as_str).collect::<Vec<_>>()))
    }
    fn key(&self, stage: &str, rest: &[&str]) -> String {
        let mut v = vec![REVISION, stage, &self.hash];
        v.extend(rest);
        digest(&v)
    }
    fn in_mix(&self) -> Vec<String> {
        self.layout.iter().flat_map(|l| l.stems.iter().filter(|s| s.in_mix).map(|s| s.name.clone())).collect()
    }

    fn sound(&self) -> Result<Stage> {
        let s = &self.settings.audio;
        let key = self.key("sound", &[&serde_json::to_string(s)?]);
        stage::cached("sound", &key, self.fresh, || {
            let pcm = self.mix()?;
            let start = self.start();
            let l = levels::measure(&pcm, start, s)?;
            stage::report("sound", 0.2, "loudness measured");
            let sp = spectrum::measure(&pcm, start, s)?;
            stage::report("sound", 0.5, "spectrum measured");
            let st = stereo::measure(&pcm, start, &l.fine, &sp.regions)?;
            let d = defects::measure(&pcm, start, &l.fine, s)?;
            stage::report("sound", 0.7, "stereo image and defects measured");
            let rh = rhythm::measure(&pcm, start, &sp.thirds)?;
            let h = harmony::measure(&pcm, start)?;
            let pump = pumping::measure(&pcm, start, &rh.onsets)?;
            let mut found = findings::sound(&pcm, start, self.info.audio.as_ref().unwrap(), &l, &sp, &st, &d, &rh, &pump, s);
            found.extend(findings::shape(&l.loudness, &rh.sections, l.range, &self.settings));
            let fades = levels::fades(&l, s.silence_dbfs);
            let col = |f: &dyn Fn(&rhythm::Onset) -> f64| rh.onsets.iter().map(|o| f(o) as f32).collect::<Vec<f32>>();
            let onsets = Table::events("onsets", rh.onsets.iter().map(|o| o.time).collect())
                .with("strength", "0-1", col(&|o| o.strength))
                .with("attack", "ms", col(&|o| o.attack_ms))
                .with("low", "share", col(&|o| o.bands[0]))
                .with("mid", "share", col(&|o| o.bands[1]))
                .with("high", "share", col(&|o| o.bands[2]))
                .with("peak", "dBFS", col(&|o| o.peak));
            let data = json!({
                "rate": pcm.rate, "samples": pcm.frames, "channels": pcm.channels, "seconds": dsp::r(pcm.seconds(), 4), "decoderNote": pcm.note,
                "levels": l.summary, "spectrum": sp.summary, "stereo": st.summary, "defects": d.summary, "rhythm": rh.summary, "harmony": h.summary, "pumping": pump.summary(),
                "pumpingPath": pump.path.iter().map(|v| dsp::r(*v as f64, 2)).collect::<Vec<_>>(),
                "average": sp.average.iter().map(|(hz, v)| json!([dsp::r(*hz, 1), dsp::r(*v, 2)])).collect::<Vec<_>>(),
                "sections": rh.sections.iter().map(|x| json!({"name": x.label, "start": dsp::r(x.start, 3), "end": dsp::r(x.end, 3)})).collect::<Vec<_>>(),
                "fades": fades.iter().map(|f| json!({"start": dsp::r(f.start, 2), "end": dsp::r(f.end, 2), "in": f.into})).collect::<Vec<_>>(),
            });
            let mut tables =
                vec![rename(l.fine, "levels"), rename(l.loudness, "loudness"), rename(sp.tone, "tone"), rename(sp.thirds, "thirds"), rename(sp.regions, "regions")];
            tables.extend([rename(st.image, "image"), rename(rh.curve, "attacks"), rename(rh.beats, "beats"), rename(h.chroma, "chroma"), onsets]);
            Ok(Output { data, tables, issues: found })
        })
    }

    fn voices(&self, sound: &Stage) -> Result<Stage> {
        let s = &self.settings.voice;
        let a4 = a4(sound);
        let mut names: Vec<String> = Vec::new();
        let mut lead = None;
        let mut sums: Vec<String> = Vec::new();
        if let Some(l) = &self.layout {
            for x in l.stems.iter().filter(|x| x.in_mix && !x.wet && balance::is_voice(&x.role)) {
                if x.role == "lead-vocal" && lead.is_none() {
                    lead = Some(x.name.clone());
                    names.insert(0, x.name.clone());
                } else {
                    names.push(x.name.clone());
                }
            }
            // A version that sums stems is read when it is compared, and has no
            // pitch track of its own.
            let more = l
                .voice_traces
                .iter()
                .flat_map(|t| &t.stages)
                .filter(|s| !s.contains(" + "))
                .chain(l.voice_layers.iter().flat_map(|v| std::iter::once(&v.lead).chain(&v.voices)));
            for n in more {
                if !names.contains(n) {
                    names.push(n.clone());
                }
            }
            sums = l.voice_traces.iter().flat_map(|t| &t.stages).flat_map(|s| s.split(" + ")).filter(|n| !names.iter().any(|x| x == n)).map(str::to_owned).collect();
        }
        let traces = json!(self.layout.as_ref().map(|l| (&l.voice_traces, &l.voice_layers)));
        let stems = if names.is_empty() { String::new() } else { self.stem_key(&names.iter().chain(&sums).cloned().collect::<Vec<_>>())? };
        let key = self.key("voice", &[&serde_json::to_string(s)?, &format!("{a4:.3}"), &stems, &traces.to_string()]);
        stage::cached("voice", &key, self.fresh, || {
            let mix = self.mix()?;
            let start = self.start();
            let mut list: Vec<(String, Voice, bool)> = Vec::new();
            if names.is_empty() && self.layout.as_ref().is_some_and(|l| l.exact) {
                // Every part is known and none of them is a voice.
                return Ok(Output { data: json!({"lead": null, "voices": [], "traces": [], "layers": []}), tables: Vec::new(), issues: Vec::new() });
            }
            if names.is_empty() {
                // Without stems the voice is heard through everything else.
                list.push(("mix".into(), voice::measure(&mix, start, a4, s)?, false));
            }
            for (i, p) in self.stems(&names)?.iter().enumerate() {
                list.push((names[i].clone(), voice::measure(&self.cut(p)?, start, a4, s)?, true));
                stage::report("voice", 0.7 * (i + 1) as f64 / names.len() as f64, &format!("{} followed", names[i]));
            }
            let find = |n: &str| list.iter().find(|v| v.0 == n).map(|v| &v.1);
            let mut found = Vec::new();
            let mut layers = Vec::new();
            let main = lead.clone().unwrap_or_else(|| list[0].0.clone());
            let made_from = |n: &str| self.layout.as_ref()?.voice_traces.iter().find(|t| t.stages.iter().skip(1).any(|s| s == n)).and_then(|t| find(&t.stages[0]));
            let takes: Vec<&Voice> =
                self.layout.iter().flat_map(|l| l.voice_layers.iter().flat_map(|v| &v.voices)).filter(|n| **n != main).filter_map(|n| find(n)).collect();
            found.extend(findings::voice(&main, find(&main).unwrap(), made_from(&main), &takes, list[0].2, s));
            if let Some(l) = &self.layout {
                let set = l.voice_layers.clone().or_else(|| {
                    let voices = l.stems.iter().filter(|x| x.in_mix && !x.wet && balance::is_voice(&x.role) && Some(&x.name) != lead.as_ref());
                    Some(layout::VoiceLayers { lead: lead.clone()?, voices: voices.map(|x| x.name.clone()).collect() })
                });
                if let Some(set) = set {
                    let own = find(&set.lead).context("The lead of the voice layers was not measured")?;
                    let level = |n: &str| l.stem(n).ok().filter(|x| x.in_mix).map(|_| 0.);
                    let others: Vec<(String, &Voice, Option<f64>)> = set.voices.iter().filter_map(|n| Some((n.clone(), find(n)?, level(n)))).collect();
                    layers = trace::layers(own, &others, s);
                    found.extend(findings::layered(&set.lead, &layers, s));
                }
            }
            let mut traced = Vec::new();
            if let Some(l) = &self.layout {
                for t in &l.voice_traces {
                    let parts = t.stages.iter().map(|s| self.stems(&s.split(" + ").map(str::to_owned).collect::<Vec<_>>())).collect::<Result<Vec<_>>>()?;
                    let shift = (start * mix.rate as f64).round() as i64;
                    let mut versions: Vec<trace::Stage> = parts
                        .iter()
                        .zip(&t.stages)
                        .map(|(p, n)| trace::Stage {
                            name: n.clone(),
                            read: Box::new(move |a, len| {
                                let mut sum = p[0].mono(a - shift, len)?;
                                for q in &p[1..] {
                                    sum.iter_mut().zip(q.mono(a - shift, len)?).for_each(|(s, v)| *s += v);
                                }
                                Ok(sum)
                            }),
                            voice: find(n),
                            mixed: false,
                        })
                        .collect();
                    let whole = mix.clone();
                    versions.push(trace::Stage { name: "mix".into(), read: Box::new(move |a, len| whole.mono((a - shift) as isize, len)), voice: None, mixed: true });
                    let original = versions.remove(0);
                    let phrases = &original.voice.context("The original voice was not measured")?.phrases;
                    let result = trace::measure(&original, &versions, phrases, mix.rate)?;
                    found.extend(findings::traced(&t.name, &result, phrases));
                    let changes: Vec<Value> = result
                        .stages
                        .iter()
                        .map(|v| {
                            json!({"name": v.name, "phrases": v.changes.iter().map(|c| json!({"start": dsp::r(phrases[c.phrase].start, 2), "end": dsp::r(phrases[c.phrase].end, 2),
                                "lagMs": dsp::r(c.lag_ms, 1), "score": dsp::r(c.score, 3), "consonantsDb": dsp::r(c.consonants, 1), "movementDb": dsp::r(c.movement, 1), "coherence": dsp::r(c.coherence, 2),
                                "echo": c.echo.map(|e| json!({"ms": dsp::r(e.0, 1), "height": dsp::r(e.1, 2)}))})).collect::<Vec<_>>()})
                        })
                        .collect();
                    traced.push(json!({"name": t.name, "summary": result.summary, "versions": changes}));
                    stage::report("voice", 0.9, &format!("{} compared with its original", t.name));
                }
            }
            let sections: Vec<rhythm::Section> = sections(sound);
            let data = json!({
                "lead": main, "isolated": list[0].2, "tuningA4": dsp::r(a4, 2),
                "voices": list.iter().map(|(n, v, own)| json!({"name": n, "isolated": own, "summary": v.summary,
                    "phrases": v.phrases.iter().map(|p| json!({"start": dsp::r(p.start, 3), "end": dsp::r(p.end, 3), "level": dsp::r(p.level, 1)})).collect::<Vec<_>>(),
                    "notes": v.notes.iter().map(|n| json!({"start": dsp::r(n.start, 2), "end": dsp::r(n.end, 2), "note": dsp::note_name(n.midi), "cents": dsp::r(n.cents, 0), "hz": dsp::r(n.hz, 1),
                        "driftCents": dsp::r(n.drift, 0), "vibratoHz": dsp::r(n.vibrato_hz, 1), "vibratoCents": dsp::r(n.vibrato_cents, 0)})).collect::<Vec<_>>(),
                    "events": v.events.iter().map(|e| json!({"kind": format!("{:?}", e.kind), "start": dsp::r(e.start, 2), "end": dsp::r(e.end, 2), "size": dsp::r(e.size, 1)})).collect::<Vec<_>>(),
                    "articulation": trace::articulation(v, &sections)})).collect::<Vec<_>>(),
                "traces": traced,
                "layers": layers.iter().map(|l| json!({"voice": l.voice, "phrase": l.phrase, "mostly": Some(l.apart(s)).filter(|a| a.1 > 0.).map(|a| a.0), "apart": dsp::r(l.apart(s).1, 2), "start": dsp::r(l.start, 2), "end": dsp::r(l.end, 2), "lagMs": dsp::r(l.lag_ms, 0), "agreement": dsp::r(l.agreement, 2),
                    "startGapMs": dsp::r(l.start_gap_ms, 0), "endGapMs": dsp::r(l.end_gap_ms, 0), "intervalSemitones": l.interval, "cents": dsp::r(l.cents, 0), "steadyCents": dsp::r(l.steady, 0), "levelAgainstLeadDb": dsp::r(l.level, 1), "together": dsp::r(l.shared, 2)})).collect::<Vec<_>>(),
            });
            Ok(Output { data, tables: list.into_iter().map(|(n, v, _)| rename(v.track, &format!("voice-{}", files::slug(&n)))).collect(), issues: found })
        })
    }

    fn balance(&self, sound: &Stage, voices: &Stage) -> Result<Stage> {
        let s = &self.settings.balance;
        let names = self.in_mix();
        let key = self.key("stems", &[&serde_json::to_string(s)?, &self.stem_key(&names)?, &digest(&[&voices.data["voices"][0]["phrases"].to_string()])]);
        stage::cached("stems", &key, self.fresh, || {
            let mix = self.mix()?;
            let start = self.start();
            let shift = (start * mix.rate as f64).round() as i64;
            ensure!(shift == 0 || shift.abs() < mix.rate as i64 * 10, "The sound starts too far from zero to place stems");
            let parts = self.stems(&names)?;
            stage::report("stems", 0.1, "checking every stem's position");
            let places = self.places(&mix, &parts)?;
            let lags: Vec<f64> = places.iter().map(|p| p.shift_ms / 1000. * mix.rate as f64).collect();
            stage::report("stems", 0.25, "solving the balance");
            let b = balance::measure(&mix, &parts, start, &lags, s)?;
            stage::report("stems", 0.7, "looking for parts that collide");
            let phrases = phrases(&voices.data["voices"][0]);
            let ip = interplay::measure(&parts, &b, &phrases, start, mix.frames, mix.rate, s)?;
            let sp = space::measure(&mix, &parts, Some(&b), &sections(sound), start)?;
            // What the finished mix does to the sum of its parts after a hit.
            let upper: Vec<(Vec<f32>, f64)> = parts
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let g: Vec<f32> = b.gains[i][5..8].iter().filter(|g| g.is_finite()).map(|g| *g as f32).collect();
                    Ok((p.mono(0, mix.frames)?, if g.is_empty() { 0. } else { dsp::gain(dsp::median(&g)) }))
                })
                .collect::<Result<_>>()?;
            let hits: Vec<f64> = (0..ip.kicks.rows()).map(|i| ip.kicks.time(i)).collect();
            let follow = pumping::follow(&mix, &upper, &hits, start)?;
            // Every break found in the mix, traced to the part that made it.
            let usual: Vec<f64> = b
                .gains
                .iter()
                .map(|g| dsp::median(&g.iter().filter(|v| v.is_finite()).map(|v| *v as f32).collect::<Vec<_>>()))
                .map(|g| if g.is_finite() { dsp::gain(g) } else { 0. })
                .collect();
            let breaks = sound.data["defects"]["places"]
                .as_array()
                .into_iter()
                .flatten()
                .take(60)
                .filter_map(|c| Some((c["atSeconds"].clone(), c["sample"].as_u64()? as usize)))
                .map(|(t, at)| {
                    let o = defects::origin(&mix, &parts, &lags, &usual, at)?;
                    let (t, at) = if o.part.is_some() { (dsp::r(start + o.sample as f64 / mix.rate as f64, 6), o.sample) } else { (t, at) };
                    Ok(json!({"atSeconds": t, "sample": at, "part": o.part.map(|p| b.names[p].clone()), "own": o.own, "before": dsp::r(o.gain[0], 2), "after": dsp::r(o.gain[1], 2), "stepByChannel": o.close.map(|v| dsp::r(v, 3)), "explained": dsp::r(o.explained, 2)}))
                })
                .collect::<Result<Vec<_>>>()?;
            // The part behind hum, narrow tones and whatever cancels in mono.
            let strongest = |own: &[f64]| -> Result<(String, Value)> {
                let k = (0..own.len()).max_by(|a, b| own[*a].total_cmp(&own[*b])).context("There are no stems")?;
                Ok((b.names[k].clone(), dsp::r(own[k] / own.iter().sum::<f64>().max(1e-15), 2)))
            };
            let sides = sound
                .issues
                .iter()
                .filter(|i| ["mono-loss", "wide-bass"].contains(&i.category.as_str()))
                .map(|i| {
                    let below = (i.category == "wide-bass").then_some(120.);
                    let own = parts
                        .par_iter()
                        .zip(&usual)
                        .map(|(p, g)| Ok(stereo::side(&self.cut(p)?, i.start_seconds - start, i.end_seconds - start, below)? * g * g))
                        .collect::<Result<Vec<_>>>()?;
                    let (part, share) = strongest(&own)?;
                    Ok(json!({"kind": i.category, "start": i.start_seconds, "part": part, "share": share}))
                })
                .collect::<Result<Vec<_>>>()?;
            let hum = sound.data["spectrum"]["mainsHum"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|h| h["present"] == true)
                .filter_map(|h| {
                    let mains = h["mainsHz"].as_f64()?;
                    let line =
                        h["harmonics"].as_array()?.iter().max_by(|a, b| a["prominenceDb"].as_f64().unwrap_or(0.).total_cmp(&b["prominenceDb"].as_f64().unwrap_or(0.)))?;
                    Some((mains, mains * line["harmonic"].as_f64()?))
                })
                .map(|(mains, hz)| {
                    let own =
                        parts.par_iter().zip(&usual).map(|(p, g)| Ok(spectrum::tone(&self.cut(p)?, hz, 0., mix.seconds())?.0 * g * g)).collect::<Result<Vec<_>>>()?;
                    let (part, share) = strongest(&own)?;
                    Ok(json!({"mainsHz": mains, "part": part, "share": share}))
                })
                .collect::<Result<Vec<_>>>()?;
            let heard = |key: &str| sound.data["spectrum"][key].as_array().cloned().unwrap_or_default();
            let tones = heard("persistentTones")
                .iter()
                .chain(&heard("passingTones"))
                // Tones on a note of the scale are music and need no trace.
                .filter(|t| t["cents"].as_f64().is_none_or(|c| c.abs() >= 20.))
                .take(16)
                .filter_map(|t| Some((t["hz"].as_f64()?, t["start"].as_f64().map_or(0., |s| s - start), t["end"].as_f64().map_or(mix.seconds(), |s| s - start))))
                .map(|(hz, a, z)| {
                    let own = parts
                        .par_iter()
                        .zip(&usual)
                        .map(|(p, g)| spectrum::tone(&self.cut(p)?, hz, a, z).map(|(v, moves)| (v * g * g, moves)))
                        .collect::<Result<Vec<_>>>()?;
                    let (part, share) = strongest(&own.iter().map(|v| v.0).collect::<Vec<_>>())?;
                    let moves = own.iter().max_by(|a, b| a.0.total_cmp(&b.0)).map_or(0., |v| v.1);
                    Ok(json!({"hz": dsp::r(hz, 1), "part": part, "share": share, "movesDb": dsp::r(moves, 1)}))
                })
                .collect::<Result<Vec<_>>>()?;
            let tuning = self.tuning(&parts, start)?;
            let mut found = findings::balance(&b, &ip, b.explained, s);
            found.extend(findings::tuned(&tuning, start, start + mix.seconds()));
            found.extend(findings::misplaced(&places, &parts, mix.seconds()));
            let data = json!({
                "balance": b.summary, "interplay": ip.summary, "space": sp.summary, "kick": ip.kick_name,
                "names": b.names, "roles": b.roles, "wet": b.wet, "lead": b.lead.map(|l| b.names[l].clone()), "end": dsp::r(start + mix.seconds(), 3),
                "breaks": breaks, "tones": tones, "sides": sides, "hum": hum,
                "tuning": tuning.iter().map(|t| json!({"part": t.name, "a4": dsp::r(t.a4, 1), "cents": dsp::r(t.cents, 1), "agreement": dsp::r(t.agreement, 2)})).collect::<Vec<_>>(),
                "gainAfterKicks": follow.as_ref().map(|f| json!({"hits": f.hits, "dipDb": dsp::r(f.dip, 2), "recoveryMs": dsp::r(f.recovery_ms, 0), "path": f.path.iter().map(|v| dsp::r(*v as f64, 2)).collect::<Vec<_>>(),
                    "meaning": "1.5 to 8 kHz gain of the finished mix against the sum of its parts, 5 ms rows from 100 ms before each hit. A real compressor shows here, an arrangement does not"})),
                "placement": parts.iter().zip(&places).map(|(p, q)| json!({
                    "name": p.stem.name, "role": p.stem.role, "file": p.stem.file, "startsAt": dsp::r(p.stem.at, 6), "offsetSamples": p.offset,
                    "state": q.state, "shiftUsedMs": dsp::r(q.shift_ms, 3), "arrivesAfter": q.after.as_ref().map(|(n, ms)| json!({"part": n, "ms": dsp::r(*ms, 2)})),
                    "measured": q.seen.as_ref().map(|a| json!({"lagMs": dsp::r(a.lag_ms, 3), "agreement": dsp::r(a.agreement, 2), "windows": a.windows, "prominence": dsp::r(a.prominence, 1), "driftMsPerMinute": dsp::r(a.drift_ms_per_minute, 3)})),
                })).collect::<Vec<_>>(),
                "pairs": b.pairs.iter().map(|p| json!({"a": b.names[p.a], "b": b.names[p.b], "overlap": dsp::r(p.overlap, 3), "seconds": dsp::r(p.seconds, 1), "worstAt": dsp::r(p.worst, 1), "worstOverlap": dsp::r(p.worst_overlap, 2), "hz": dsp::r(p.hz, 0), "apart": dsp::r(p.apart, 2)})).collect::<Vec<_>>(),
            });
            let mut tables = vec![
                rename(b.level, "partLevel"),
                rename(b.share, "partShare"),
                rename(b.clarity, "partClarity"),
                rename(b.masker, "partMasker"),
                rename(b.cover, "leadCover"),
            ];
            tables.extend([rename(b.crowd, "crowd"), rename(b.bands, "partBands"), rename(b.fit, "fit"), rename(b.low_sum, "lowSum"), rename(ip.kicks, "kicks")]);
            Ok(Output { data, tables, issues: found })
        })
    }

    /// Tuning of every part that plays notes.
    fn tuning(&self, parts: &[Arc<Placed>], start: f64) -> Result<Vec<Tuned>> {
        let list: Vec<&Arc<Placed>> = parts.iter().filter(|p| !p.stem.wet && !["drum", "percussion", "kick"].iter().any(|w| p.stem.role.contains(w))).collect();
        list.par_iter()
            .map(|p| {
                let h = harmony::measure(&self.cut(p)?, start)?;
                Ok(Tuned { name: p.stem.name.clone(), a4: h.a4, cents: 1200. * (h.a4 / 440.).log2(), agreement: h.agreement })
            })
            .collect()
    }
    /// Check every stem against the mix. An effect return lines up with the
    /// sound that feeds it, so its lag is the effect's own delay.
    fn places(&self, mix: &Pcm, parts: &[Arc<Placed>]) -> Result<Vec<Place>> {
        if self.layout.as_ref().is_some_and(|l| l.exact) {
            return Ok(parts.iter().map(|_| Place { seen: None, after: None, shift_ms: 0., state: "written with the mix" }).collect());
        }
        let good = |a: &clock::Alignment| a.agreement > 0.6 && a.lag_ms.abs() < 100.;
        let seen = parts.par_iter().map(|p| clock::align(mix, p, 0.12)).collect::<Result<Vec<_>>>()?;
        let exact: Vec<usize> =
            (0..parts.len()).filter(|i| seen[*i].as_ref().is_some_and(|a| good(a) && a.lag_ms.abs() < 1.) && parts[*i].stem.from.is_empty()).collect();
        parts
            .par_iter()
            .zip(&seen)
            .enumerate()
            .map(|(i, (p, a))| -> Result<Place> {
                let mut out = Place { seen: a.clone(), after: None, shift_ms: 0., state: "not enough in common with the mix to check" };
                let known = p.stem.from.first().and_then(|f| parts.iter().position(|x| x.stem.name == *f));
                let near = a.as_ref().filter(|a| good(a));
                if known.is_none() && near.is_some_and(|a| a.lag_ms.abs() < 1.) {
                    out.state = "confirmed";
                    return Ok(out);
                }
                // A soft part is drowned in some windows. Agreement by chance
                // would not fall within a millisecond of the declared place.
                if known.is_none() && a.as_ref().is_some_and(|a| a.agreement > 0.35 && a.windows >= 6 && a.lag_ms.abs() < 1.) {
                    out.state = "confirmed in part";
                    return Ok(out);
                }
                // Look for the part this one was made from.
                let mut best: Option<(f64, usize, f64)> = None;
                for &k in known.iter().chain(if known.is_none() { exact.as_slice() } else { &[] }).filter(|k| **k != i) {
                    let base = self.cut(&parts[k])?;
                    if let Some(x) = clock::align(&base, p, 0.12)?.filter(|x| good(x))
                        && best.as_ref().is_none_or(|b| x.prominence > b.0)
                    {
                        best = Some((x.prominence, k, x.lag_ms));
                    }
                }
                if let Some((_, k, lag)) = best {
                    // A positive lag means the part is late, a delay it brings
                    // itself is seen as an early match.
                    if near.is_none_or(|a| (a.lag_ms - lag).abs() < 2.) || known.is_some() {
                        out.after = Some((parts[k].stem.name.clone(), -lag));
                        out.state = "follows another part";
                        return Ok(out);
                    }
                }
                if known.is_some() {
                    out.state = "made from another part, place as given";
                } else if let Some(a) = near {
                    out.shift_ms = a.lag_ms;
                    out.state = "shifted to the measured position";
                }
                Ok(out)
            })
            .collect()
    }
    fn playback(&self, stems: Option<&Stage>) -> Result<Stage> {
        let base = stems.map_or(String::new(), |s| s.dir.to_string_lossy().into_owned());
        let key = self.key("playback", &[&base]);
        stage::cached("playback", &key, self.fresh, || {
            let mix = self.mix()?;
            let mut parts = None;
            if let Some(s) = stems {
                parts = Some(monitor::Parts {
                    names: serde_json::from_value(s.data["names"].clone())?,
                    lead: s.data["lead"].as_str().map(str::to_owned),
                    bands: s.table("partBands")?,
                });
            }
            let systems = monitor::survey(&mix, self.start(), parts.as_ref())?;
            stage::report("playback", 0.8, "testing a low bit rate");
            let coded = monitor::lossy(self.path, &mix, 96)?;
            Ok(Output { data: json!({"systems": systems, "lossy": coded}), tables: Vec::new(), issues: Vec::new() })
        })
    }
}
fn rename(mut t: Table, name: &str) -> Table {
    t.name = name.into();
    t
}
fn a4(sound: &Stage) -> f64 {
    let h = &sound.data["harmony"];
    match (h["tuningA4"].as_f64(), h["tuningAgreement"].as_f64()) {
        (Some(a), Some(sure)) if sure > 0.25 => a,
        _ => 440.,
    }
}
fn phrases(v: &Value) -> Vec<Phrase> {
    v["phrases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some(Phrase { start: p["start"].as_f64()?, end: p["end"].as_f64()?, level: p["level"].as_f64()? }))
        .collect()
}
fn sections(sound: &Stage) -> Vec<rhythm::Section> {
    sound.data["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some(rhythm::Section { start: s["start"].as_f64()?, end: s["end"].as_f64()?, label: s["name"].as_str()?.into(), contrast: 0. }))
        .collect()
}

pub fn run(path: &Path, opt: &Options) -> Result<Analysis> {
    let info = media::probe(path)?;
    ensure!(info.audio.is_some(), problem("no-sound", format!("{} has no sound", files::show(path)), "Choose a sound file, or a video with sound"));
    let layout = opt.layout.clone();
    layout.iter().try_for_each(Layout::check)?;
    let settings = layout.as_ref().map(|l| l.settings.clone()).unwrap_or_default();
    stage::report("read", 0., "taking fingerprints");
    let mut names: Vec<String> = layout.iter().flat_map(|l| &l.stems).map(|s| s.file.clone()).collect();
    names.sort();
    names.dedup();
    let hash = files::hash(path)?;
    let hashes = names.par_iter().map(|f| Ok((f.clone(), files::hash(&files::input(f)?)?))).collect::<Result<BTreeMap<_, _>>>()?;
    let work = Work { path, hash, info, settings, layout, fresh: opt.fresh, mix: Mutex::default(), parts: Mutex::default(), hashes };
    let mut stages: BTreeMap<String, Stage> = BTreeMap::new();
    let sound = work.sound()?;
    let voices = work.voices(&sound)?;
    if !work.in_mix().is_empty() {
        stages.insert("stems".into(), work.balance(&sound, &voices)?);
    }
    if opt.playback {
        let p = work.playback(stages.get("stems"))?;
        stages.insert("playback".into(), p);
    }
    let clock = Clock { rate: sound.data["rate"].as_u64().unwrap_or(0) as u32, audio_start: work.start(), samples: sound.data["samples"].as_u64().unwrap_or(0) as usize };
    stages.insert("sound".into(), sound);
    stages.insert("voice".into(), voices);
    let intents = work.layout.as_ref().map_or(&[][..], |l| &l.intents);
    let mut found: Vec<Issue> = stages.values().flat_map(|s| s.issues.clone()).collect();
    findings::reconcile(&mut found, stages.get("stems").map(|s| &s.data));
    if let Some(t) = stages.get("stems").and_then(|s| s.table("partBands").ok()) {
        findings::blame(&mut found, &t, &stages["stems"].data);
    }
    let found = issues::finish(found, intents, &clock);
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let settings = json!(work.settings);
    let parts = json!([stages.iter().map(|(k, s)| (k, s.dir.to_string_lossy().into_owned())).collect::<Vec<_>>(), intents, work.layout.as_ref().map(|l| &l.sections)]);
    let short: String = files::slug(&name).chars().take(44).collect();
    let id = format!("{}-{}", short.trim_end_matches('-'), &digest(&[&work.hash, &parts.to_string()])[..8]);
    let dir = Path::new(stage::ROOT).join(&id);
    std::fs::create_dir_all(&dir)?;
    let kept = files::read(dir.join("analysis.json")).ok();
    let head = json!({
        "schema": SCHEMA, "id": id, "engine": {"version": env!("CARGO_PKG_VERSION"), "revision": REVISION, "models": "none"},
        "created": kept.as_ref().map_or_else(|| json!(now()), |k| k["created"].clone()),
        "file": {"name": path.file_name().map(|n| n.to_string_lossy().into_owned()), "path": slash(path), "sha256": work.hash},
        "media": work.info,
        "sources": work.hashes,
        "origin": opt.origin,
        "clock": {"zero": "start of the file", "sampleRate": clock.rate, "audioStart": dsp::r(clock.audio_start, 6), "samples": clock.samples, "end": dsp::r(clock.end(), 4)},
        "settings": settings,
        "stages": stages.iter().map(|(k, s)| (k.clone(), json!(slash(&s.dir)))).collect::<serde_json::Map<_, _>>(),
        "issues": found.len(),
    });
    files::write(dir.join("issues.json"), &json!({"schema": issues::SCHEMA, "audition": id, "issues": found}))?;
    if let Some(l) = &work.layout {
        files::write(dir.join("layout.json"), &json!(l))?;
    }
    files::write(dir.join("analysis.json"), &head)?;
    Ok(Analysis { id, dir, head, stages, clock, issues: found, layout: work.layout })
}
/// The measurements of a file by itself, together with its samples. A later
/// audition uses the same results again.
pub fn sound(path: &Path) -> Result<(Stage, Arc<Pcm>)> {
    let work = Work {
        path,
        hash: files::hash(path)?,
        info: media::probe(path)?,
        settings: Settings::default(),
        layout: None,
        fresh: false,
        mix: Mutex::default(),
        parts: Mutex::default(),
        hashes: BTreeMap::new(),
    };
    Ok((work.sound()?, work.mix()?))
}
pub fn slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}
/// Seconds since 1970, enough to order results.
pub(super) fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Heads of all stored auditions, newest first.
pub fn list() -> Vec<Value> {
    let mut out: Vec<Value> = std::fs::read_dir(stage::ROOT)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| files::read(e.path().join("analysis.json")).ok())
        .filter(|h| h["schema"] == SCHEMA)
        .collect();
    out.sort_by(|a, b| b["created"].as_u64().cmp(&a["created"].as_u64()).then_with(|| a["id"].as_str().cmp(&b["id"].as_str())));
    out
}
/// Accepts an id, the beginning of one, or the name of a session or file. For
/// such a name the newest result counts.
pub fn open(name: &str) -> Result<Analysis> {
    ensure!(!name.trim().is_empty(), problem("missing-setting", "The audition has no name", "Give the id that audition returned"));
    let all = list();
    let id = |h: &Value| h["id"].as_str().unwrap_or("").to_string();
    let file = |h: &Value| h["file"]["name"] == name || h["file"]["path"] == name || h["origin"]["session"].as_str().is_some_and(|s| files::slug(s) == files::slug(name));
    let hit = all.iter().find(|h| id(h) == name).or_else(|| all.iter().find(|h| file(h)));
    let near: Vec<&Value> = all.iter().filter(|h| id(h).starts_with(name)).collect();
    let hit = match (hit, near.as_slice()) {
        (Some(h), _) => h,
        (None, [one]) => one,
        (None, []) => return Err(problem("no-audition", format!("There is no audition {name}"), "Run audition first, or list them with audition_read view=list")),
        (None, many) => {
            return Err(problem(
                "no-audition",
                format!("{name} fits several auditions"),
                format!("Choose one of {}", many.iter().map(|h| id(h)).collect::<Vec<_>>().join(", ")),
            ));
        }
    };
    let id = id(hit);
    let dir = Path::new(stage::ROOT).join(&id);
    let mut stages = BTreeMap::new();
    for (k, p) in hit["stages"].as_object().context("The audition lists no stages")? {
        let p = Path::new(p.as_str().unwrap_or(""));
        ensure!(p.starts_with(stage::ROOT), "The audition points outside its folder");
        stages.insert(k.clone(), Stage::open(p).with_context(|| format!("The stage {k} of {id} is missing. Run the audition again"))?);
    }
    let doc = files::read(dir.join("issues.json"))?;
    let clock = Clock {
        rate: hit["clock"]["sampleRate"].as_u64().unwrap_or(0) as u32,
        audio_start: hit["clock"]["audioStart"].as_f64().unwrap_or(0.),
        samples: hit["clock"]["samples"].as_u64().unwrap_or(0) as usize,
    };
    let layout = files::read(dir.join("layout.json")).ok().map(serde_json::from_value).transpose()?;
    Ok(Analysis { id, dir, head: hit.clone(), stages, clock, issues: serde_json::from_value(doc["issues"].clone())?, layout })
}
