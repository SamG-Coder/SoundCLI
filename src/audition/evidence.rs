//! Everything needed to judge one finding: the sound around it, its parts alone, the band it concerns, a cautious trial of the suggested
//! change, and the numbers. Files are cut from the original sources, which
//! stay untouched. Nothing is played.
use super::{
    charts::{self, Ctx, Lane},
    clock::{self, Placed},
    dsp::{self, Frame, db, gain, r},
    engine::{Analysis, slash},
    issues::{Class, Domain, Issue, capital},
    media::{self, Info, Pcm},
    query::{self, table},
    trial::{self, Break, Excerpt, Part},
};
use crate::files::slug;
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

pub const SCHEMA: &str = "soundcli/evidence/1";
/// A longer event is shown around its worst moment.
const LONGEST: f64 = 12.;

pub struct Want {
    /// Seconds before and after the event.
    pub context: f64,
}
impl Default for Want {
    fn default() -> Self {
        Self { context: 1.5 }
    }
}
/// Decoded material of one audition, shared by all findings that need it.
pub struct Kit<'a> {
    pub a: &'a Analysis,
    info: Info,
    mix: OnceLock<Option<Arc<Pcm>>>,
    parts: Mutex<BTreeMap<String, Arc<Placed>>>,
}
struct Files {
    dir: PathBuf,
    list: Vec<Value>,
}
impl Files {
    fn add(&mut self, name: &str, about: impl Into<String>) -> PathBuf {
        let path = self.dir.join(name);
        self.list.push(json!({"name": name, "path": slash(&path), "about": about.into()}));
        path
    }
    fn wav(&mut self, name: &str, about: impl Into<String>, v: &[Frame], rate: u32) -> Result<()> {
        let path = self.add(name, about);
        media::save_wav(&path, v, rate)
    }
    fn find(&self, names: &[&str]) -> Option<&str> {
        names.iter().find_map(|n| self.list.iter().find(|f| f["name"] == **n)).and_then(|f| f["path"].as_str())
    }
}
/// K-weighted level of an excerpt.
pub(super) fn loudness(x: &[Frame], rate: u32) -> f64 {
    let mut sum = 0.;
    for c in 0..2 {
        let mut f = dsp::k_weighting(rate as f64);
        sum += x
            .iter()
            .map(|v| {
                let y = f.iter_mut().fold(v[c] as f64, |y, b| b.step(y));
                y * y
            })
            .sum::<f64>();
    }
    -0.691 + db(sum / x.len().max(1) as f64)
}
fn mono(x: &[Frame]) -> Vec<Frame> {
    x.iter().map(|v| [0.5 * (v[0] + v[1]); 2]).collect()
}
fn peak(x: &[Frame]) -> f64 {
    x.iter().flatten().fold(0f32, |m, v| m.max(v.abs())) as f64
}

impl<'a> Kit<'a> {
    pub fn new(a: &'a Analysis) -> Result<Self> {
        let path = a.path();
        ensure!(path.is_file(), "{} is no longer there", path.display());
        Ok(Self { a, info: a.info()?, mix: OnceLock::new(), parts: Mutex::default() })
    }
    pub fn mix(&self) -> Option<Arc<Pcm>> {
        self.mix.get_or_init(|| self.info.audio.as_ref().and_then(|_| media::open(&self.a.path(), None).ok()).map(|v| Arc::new(v.1))).clone()
    }
    pub fn part(&self, name: &str) -> Result<Arc<Placed>> {
        if let Some(p) = self.parts.lock().unwrap_or_else(|e| e.into_inner()).get(name) {
            return Ok(p.clone());
        }
        let l = self.a.layout.as_ref().context("This audition has no stems")?;
        let rate = self.mix().context("The file has no sound")?.rate;
        let p = Arc::new(Placed::open(l.stem(name)?, rate)?);
        self.parts.lock().unwrap_or_else(|e| e.into_inner()).insert(name.into(), p.clone());
        Ok(p)
    }
    fn stem(&self, name: &str) -> bool {
        self.a.layout.as_ref().is_some_and(|l| l.stem(name).is_ok())
    }
    /// A part at the level it has in the mix. One that is not in the mix
    /// keeps the level of its file.
    pub fn isolate(&self, name: &str, from: f64, len: usize) -> Result<Part> {
        let p = self.part(name)?;
        let rate = p.pcm.rate as f64;
        let begin = self.a.clock.audio_start;
        let x = p.read(((from - begin) * rate).round() as i64, len)?.into_owned();
        let level = table(self.a, "stems", "partLevel");
        let gain = match level.as_ref().and_then(|t| Some((t, t.find(name)?))) {
            Some((t, v)) => {
                let inside = query::energy(&v[query::rows(t, from, from + len as f64 / rate)]);
                let own = db(x.iter().flatten().map(|v| (*v as f64).powi(2)).sum::<f64>() / (2 * len.max(1)) as f64);
                if own < -100. || inside < -100. { 0. } else { gain(inside - own) }
            }
            None => 1.,
        };
        Ok(Part { name: name.into(), frames: x.iter().map(|v| v.map(|s| (s as f64 * gain) as f32)).collect(), gain })
    }
    /// Cut the evidence for a stretch of time that is not a finding.
    pub fn stretch(&self, start: f64, end: f64, dir: &Path, want: &Want) -> Result<Value> {
        ensure!(end > start && end - start <= 60., "Choose a range of up to one minute");
        let mut i = Issue::new("range", Domain::Sound, Class::InsufficientEvidence, start, end).say("Everything measured in this range");
        i.id = format!("range-{start:.2}-{end:.2}");
        i.affected_tracks = query::parts(self.a, start, end, 4).iter().filter_map(|p| p["name"].as_str().map(str::to_owned)).collect();
        self.collect(&i, dir, want)
    }
    pub fn collect(&self, issue: &Issue, dir: &Path, want: &Want) -> Result<Value> {
        std::fs::create_dir_all(dir)?;
        let end = query::end(self.a);
        let span = issue.end_seconds - issue.start_seconds;
        let range = issue.category == "range";
        let (from, to) = if span > LONGEST && !range {
            ((issue.peak_seconds - 4.).max(0.), (issue.peak_seconds + 4.).min(end))
        } else {
            ((issue.start_seconds - want.context).max(0.), (issue.end_seconds + want.context).min(end))
        };
        ensure!(to > from, "The finding lies outside the file");
        let mut files = Files { dir: dir.into(), list: Vec::new() };
        let mut out = json!({
            "schema": SCHEMA, "audition": self.a.id, "source": self.a.head["file"], "issue": issue,
            "excerpt": {"start": r(from, 3), "end": r(to, 3), "location": {"start": self.a.clock.locate(from), "peak": self.a.clock.locate(issue.peak_seconds), "end": self.a.clock.locate(to)}},
        });
        let mut sheet = Vec::new();
        if let Some(mix) = self.mix() {
            out["sound"] = self.sound(issue, &mix, from, to, &mut files, &mut sheet)?;
        }
        let title = if range { format!("{} to {}", clock::timecode(issue.start_seconds), clock::timecode(issue.end_seconds)) } else { issue.id.clone() };
        if !sheet.is_empty() {
            self.sheet(issue, &sheet, &title, from, to, &mut files)?;
        }
        out["readings"] = query::range(self.a, from, to, false)?;
        let first = files.find(&["zoom.png", "sheet.png"]).map(str::to_owned);
        let sound = files.find(&["ab.wav", "original.wav"]).map(str::to_owned);
        out["files"] = json!(files.list);
        if let Some(p) = first {
            out["picture"] = json!(p);
        }
        if let Some(p) = sound {
            out["audio"] = json!(p);
        }
        crate::files::write(dir.join("evidence.json"), &out)?;
        Ok(out)
    }

    fn sound(&self, issue: &Issue, mix: &Pcm, from: f64, to: f64, files: &mut Files, sheet: &mut Vec<Lane>) -> Result<Value> {
        let rate = mix.rate;
        let begin = self.a.clock.audio_start;
        let (at, len) = (((from - begin) * rate as f64).round() as isize, ((to - from) * rate as f64).round() as usize);
        let x = mix.read(at, len)?.into_owned();
        files.wav("original.wav", "The passage as it is, stereo", &x, rate)?;
        if mix.channels > 1 {
            files.wav("mono.wav", "The same passage on one loudspeaker", &mono(&x), rate)?;
        }
        // Parts behind the finding, at the level they have in the mix.
        let mut names: Vec<String> = issue.affected_tracks.iter().filter(|n| self.stem(n)).take(5).cloned().collect();
        if issue.domain == Domain::Voice {
            // Follow the voice from the original recording to the mix.
            for t in self.a.layout.iter().flat_map(|l| &l.voice_traces) {
                for s in t.stages.iter().flat_map(|s| s.split(" + ")).filter(|s| self.stem(s)) {
                    if !names.iter().any(|n| n == s) {
                        names.push(s.to_string());
                    }
                }
            }
            names.truncate(6);
        }
        let parts: Vec<Part> = names.par_iter().map(|n| self.isolate(n, from, len)).collect::<Result<Vec<_>>>()?.into_iter().filter(|p| peak(&p.frames) > 1e-5).collect();
        let place = |n: &str| self.a.layout.as_ref().and_then(|l| l.stem(n).ok()).map(|s| s.in_mix);
        for p in &parts {
            let about = if place(&p.name) == Some(false) {
                format!("{} alone, at the level of its own file. It is not a part of the mix by itself", p.name)
            } else {
                format!("{} alone, at its level in the mix", p.name)
            };
            files.wav(&format!("part-{}.wav", slug(&p.name)), about, &p.frames, rate)?;
        }
        if let Some((lo, hi)) = trial::range(issue) {
            let band = trial::shape(&x, rate, 4096, |_, hz| [trial::band(hz, lo, hi); 2]);
            files.wav("band.wav", format!("Only {lo:.0} to {hi:.0} Hz of the passage"), &band, rate)?;
        }
        let kicks: Vec<f64> = table(self.a, "stems", "kicks").map(|t| t.range(from, to).map(|i| t.time(i)).collect()).unwrap_or_default();
        let origin = issue.measurement.get("origin").filter(|o| o["own"] == false).and_then(|o| {
            let at = o["sample"].as_i64()? - at as i64;
            Some(Break {
                at: usize::try_from(at).ok()?,
                part: o["part"].as_str()?.into(),
                gain: [o["before"].as_f64()?, o["after"].as_f64()?],
                close: [o["stepByChannel"][0].as_f64()?, o["stepByChannel"][1].as_f64()?],
            })
        });
        let excerpt = Excerpt { mix: &x, rate, start: from, parts: &parts, kicks: &kicks, breaks: origin };
        let mut result = Value::Null;
        let mut trial_pcm = None;
        if issue.category != "range" {
            result = match trial::attempt(issue, &excerpt) {
                Ok(t) => {
                    // Leave headroom, then match loudness so that louder does not pass for better.
                    let room = (0.98 / peak(&t.frames).max(1e-9)).min(1.) as f32;
                    let y: Vec<Frame> = t.frames.iter().map(|v| v.map(|s| s * room)).collect();
                    let apart: Vec<Frame> = x.iter().zip(&t.frames).map(|(a, b)| [a[0] - b[0], a[1] - b[1]]).collect();
                    let step = loudness(&x, rate) - loudness(&t.frames, rate);
                    let match_gain = gain(step).min(0.98 / peak(&t.frames).max(1e-9)) as f32;
                    let mut ab = x.clone();
                    ab.extend(std::iter::repeat_n([0f32; 2], rate as usize / 2));
                    ab.extend(t.frames.iter().map(|v| v.map(|s| s * match_gain)));
                    files.wav("trial.wav", format!("The passage with a trial change: {}", t.what), &y, rate)?;
                    files.wav("difference.wav", "What the trial takes away or adds", &apart, rate)?;
                    files.wav("ab.wav", "First as it is, then with the trial change, at equal loudness", &ab, rate)?;
                    let mut info = t.info();
                    info["loudnessMatchDb"] = r(step, 2);
                    info["differenceDbfs"] = r(db(apart.iter().flatten().map(|v| (*v as f64).powi(2)).sum::<f64>() / (2 * apart.len().max(1)) as f64), 1);
                    trial_pcm = Some(Pcm::from_frames(t.frames, rate, 2));
                    info
                }
                Err(why) => json!({"made": false, "why": why}),
            };
        }
        // The very moment: a break sample by sample, two hits close up.
        let near = match issue.category.as_str() {
            "range" => None,
            "percussion-flam" => Some((0.08, "close up", "A sixth of a second around the two hits")),
            _ => (issue.end_seconds - issue.start_seconds < 0.05).then_some((0.006, "sample by sample", "Twelve milliseconds around the moment")),
        };
        if let Some((reach, how, about)) = near {
            let c = issue.peak_seconds;
            let mut ctx = Ctx::new(self.a, Some(mix));
            let own: Vec<Pcm> = parts.iter().map(|p| Pcm::from_frames(p.frames.clone(), rate, 2)).collect();
            ctx.extra = parts.iter().zip(&own).take(2).map(|(p, q)| (capital(&format!("{} alone", p.name)), q, from)).collect();
            if let Some(ms) = issue.measurement.get("hereMs").and_then(Value::as_f64) {
                ctx.mark = Some((c - ms / 2000., c + ms / 2000.));
            }
            // A move is easier to see in the part than in the mix.
            let moved = issue.measurement.get("later").and_then(Value::as_str).and_then(|n| parts.iter().find(|p| p.name == n)).zip(trial_pcm.as_ref()).map(
                |(p, t)| -> Result<_> {
                    let new = t.read(0, x.len())?;
                    let v = p.frames.iter().zip(&x).zip(new.iter()).map(|((p, a), b)| [p[0] + b[0] - a[0], p[1] + b[1] - a[1]]).collect();
                    Ok((capital(&format!("{} after the trial move", p.name)), Pcm::from_frames(v, rate, 2)))
                },
            );
            let moved = moved.transpose()?;
            match (&moved, &trial_pcm) {
                (Some((name, pcm)), _) => ctx.extra.push((name.clone(), pcm, from)),
                (_, Some(t)) => ctx.extra.push(("With the trial change".into(), t, from)),
                _ => {}
            }
            let mut lanes = vec![Lane::Wave];
            lanes.extend((0..ctx.extra.len()).map(Lane::Extra));
            charts::sheet(&ctx, &lanes, &format!("{}, {how}", issue.id), &issue.summary, c - reach, c + reach)?.save(&files.add("zoom.png", about))?;
        }
        let known: Vec<String> = parts.iter().filter(|p| place(&p.name) == Some(true)).map(|p| p.name.clone()).collect();
        sheet.push(Lane::Wave);
        sheet.push(match issue.domain {
            Domain::Voice => Lane::Spectrogram(90., 9000.),
            _ => Lane::Spectrogram(30., 16000.),
        });
        match issue.domain {
            Domain::Voice => {
                if issue.affected_tracks.len() > 1 {
                    sheet.push(Lane::VoiceLevels(issue.affected_tracks.clone()));
                }
                sheet.extend([Lane::Pitch, Lane::PitchError, Lane::LeadHeard]);
            }
            Domain::Balance => {
                sheet.push(Lane::Levels(known));
                if self.a.stage("stems").is_some() && query::singing(self.a).is_some_and(|l| issue.affected_tracks.contains(&l.0)) {
                    sheet.extend([Lane::LeadHeard, Lane::LeadCover]);
                }
                if issue.category.contains("kick") {
                    sheet.push(Lane::Kick);
                }
            }
            _ => match issue.category.as_str() {
                "mono-loss" | "channel-imbalance" | "channel-delay" | "comb-filter" | "wide-bass" => sheet.extend([Lane::Mono, Lane::Width, Lane::Phase]),
                "range" => sheet.extend([Lane::Loudness, Lane::PartShare, Lane::Mono, Lane::Pitch, Lane::Findings]),
                _ => sheet.extend([Lane::Tone, Lane::Loudness, Lane::Levels(known)]),
            },
        }
        Ok(json!({
            "rate": rate, "firstSample": at.max(0), "samples": len, "loudnessLufs": r(loudness(&x, rate), 1), "peakDbfs": r(db(peak(&x).powi(2)), 1),
            "parts": parts.iter().map(|p| json!({"name": p.name, "gainDb": r(db(p.gain * p.gain), 1)})).collect::<Vec<_>>(),
            "trial": result,
        }))
    }

    fn sheet(&self, issue: &Issue, lanes: &[Lane], title: &str, from: f64, to: f64, files: &mut Files) -> Result<()> {
        let mix = self.mix();
        let mut ctx = Ctx::new(self.a, mix.as_deref());
        if issue.category != "range" {
            ctx.mark = Some((issue.start_seconds.max(from), issue.end_seconds.min(to)));
        }
        charts::sheet(&ctx, lanes, title, &issue.summary, from, to)?.save(&files.add("sheet.png", "Readings around the event on one time axis"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loudness_of_a_reference_tone() {
        // A 997 Hz sine at -23 dBFS in both channels reads -23 LUFS.
        let a = 10f64.powf(-23. / 20.);
        let x: Vec<Frame> = (0..96_000).map(|i| [(a * (std::f64::consts::TAU * 997. * i as f64 / 48000.).sin()) as f32; 2]).collect();
        assert!((loudness(&x, 48000) + 23.).abs() < 0.1, "{}", loudness(&x, 48000));
    }
}
