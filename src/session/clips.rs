//! Clips: stretches of recordings and other files placed on a track.
use super::parts::level;
use crate::{audio, clock::Clock, curve::Curve, dsp::Frame, files, media, problem, stretch};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

const KEYS: [&str; 19] = [
    "file", "at", "from", "to", "gain", "fade-in", "fade-out", "reverse", "pitch", "voice", "stretch", "bpm", "fit", "warp", "loop", "until", "channel", "mute", "about",
];
/// Whether one ear is taken for both.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Channel {
    Both,
    Left,
    Right,
    Mono,
}
#[derive(Clone, Debug)]
pub struct Clip {
    pub file: PathBuf,
    /// Seconds in the session.
    pub at: f64,
    from: f64,
    to: f64,
    gain: Curve,
    fades: [f64; 2],
    reverse: bool,
    pitch: f64,
    voice: bool,
    /// Length afterwards against before.
    factor: f64,
    /// Seconds in the clip and where they belong, from its start.
    warp: Vec<(f64, f64)>,
    pub times: usize,
    /// Seconds of one pass.
    pub seconds: f64,
    /// Cut at this time in the session.
    until: Option<f64>,
    channel: Channel,
}
/// Length of a file. Looking twice at the same one costs nothing.
pub fn seconds_of(path: &PathBuf) -> Result<f64> {
    static SEEN: Mutex<Option<HashMap<(PathBuf, Option<SystemTime>), f64>>> = Mutex::new(None);
    let key = (path.clone(), std::fs::metadata(path).and_then(|m| m.modified()).ok());
    if let Some(s) = SEEN.lock().unwrap().get_or_insert_default().get(&key) {
        return Ok(*s);
    }
    let info = media::probe(path)?;
    let s = info.audio.as_ref().and_then(|a| a.duration).or(info.duration).with_context(|| format!("The length of {} is unknown", files::show(path)))?;
    SEEN.lock().unwrap().get_or_insert_default().insert(key, s);
    Ok(s)
}
impl Clip {
    pub fn read(v: &Value, clock: &Clock, warn: &mut Vec<String>) -> Result<Option<Self>> {
        let o = v.as_object().ok_or_else(|| problem("bad-clip", format!("{v} is not a clip"), "Write {\"file\": \"takes/voice.wav\", \"at\": \"5\"}"))?;
        super::known("a clip", o, &KEYS)?;
        if v["mute"] == true {
            return Ok(None);
        }
        let name = v["file"].as_str().ok_or_else(|| problem("bad-clip", "A clip needs a file", "Write {\"file\": \"takes/voice.wav\", \"at\": \"5\"}"))?;
        let file = files::input(name)?;
        let whole = seconds_of(&file)?;
        let at = if v["at"].is_null() { 0. } else { clock.place(&v["at"])? };
        // Places inside the file are plain time, not bars.
        let inside = |k: &str, usual: f64| -> Result<f64> {
            let Some(t) = Some(&v[k]).filter(|t| !t.is_null()) else { return Ok(usual) };
            let s =
                Clock::plain().place(t).map_err(|_| problem("bad-time", format!("{k} cannot be {t}"), "Places inside a file are seconds, such as 12.5 or \"1:02.5\""))?;
            ensure!((0.0..=whole + 0.05).contains(&s), problem("bad-time", format!("{k} {t} lies outside {name}"), format!("It lasts {whole:.3} s")));
            Ok(s.min(whole))
        };
        let (from, to) = (inside("from", 0.)?, inside("to", whole)?);
        ensure!(to > from, problem("bad-time", format!("The clip of {name} ends before it starts"), ""));
        let number = |k: &str, lo: f64, hi: f64| match &v[k] {
            Value::Null => Ok(None),
            n => n.as_f64().filter(|n| (lo..=hi).contains(n)).map(Some).ok_or_else(|| problem("bad-value", format!("{k} cannot be {n}"), format!("Use {lo} to {hi}"))),
        };
        let mut seconds = to - from;
        let given: Vec<&str> = ["stretch", "bpm", "fit", "warp"].into_iter().filter(|k| !v[*k].is_null()).collect();
        ensure!(given.len() <= 1, problem("bad-clip", format!("A clip cannot have {} together", given.join(" and ")), "Use one of them"));
        let mut factor = number("stretch", 0.1, 10.)?.unwrap_or(1.);
        if let Some(b) = number("bpm", 20., 400.)? {
            let now = clock.tempo_at(at).ok_or_else(|| problem("no-tempo", "bpm needs a session with a tempo", ""))?;
            factor = b / now;
        }
        if !v["fit"].is_null() {
            factor = clock.length(&v["fit"], at)? / seconds;
        }
        ensure!((0.1..=10.).contains(&factor), problem("bad-value", format!("The clip would become {factor:.2} times as long"), "Stretching works from 0.1 to 10"));
        if !(0.67..=1.5).contains(&factor) {
            warn.push(format!("{name} is stretched to {:.0}% of its length, which will be heard", 100. * factor));
        }
        seconds *= factor;
        let mut warp = Vec::new();
        if !v["warp"].is_null() {
            let bad = || {
                problem(
                    "bad-value",
                    format!("warp cannot be {}", v["warp"]),
                    "Write pairs of seconds in the file and places in the session, such as [[0.2, \"5\"], [2.6, \"6\"]]",
                )
            };
            for p in v["warp"].as_array().ok_or_else(bad)? {
                let source = p[0].as_f64().filter(|s| (from..=to).contains(s)).ok_or_else(bad)?;
                let place = clock.place(&p[1])? - at;
                ensure!(place >= 0. && warp.last().is_none_or(|l: &(f64, f64)| source > l.0 && place > l.1), bad());
                warp.push((source - from, place));
            }
            ensure!(!warp.is_empty(), bad());
            let (s, d) = *warp.last().unwrap();
            seconds = d + (to - from - s);
        }
        let until = if v["until"].is_null() { None } else { Some(clock.place(&v["until"])?) };
        let times = match (&v["loop"], until) {
            (Value::Null, None) => 1,
            (Value::Null, Some(u)) => {
                ensure!(u > at, problem("bad-time", "until lies before the start of the clip", ""));
                ((u - at) / seconds - 1e-6).ceil().max(1.) as usize
            }
            (l, None) => l
                .as_u64()
                .filter(|n| (1..=10000).contains(n))
                .ok_or_else(|| problem("bad-value", format!("loop cannot be {l}"), "Give the number of times to play the clip"))? as usize,
            _ => return Err(problem("bad-clip", "A clip cannot have loop and until together", "Use one of them")),
        };
        let fade = |k: &str, usual: f64| -> Result<f64> { if v[k].is_null() { Ok(usual) } else { clock.length(&v[k], at).map(|s| s.clamp(0., seconds)) } };
        let channel = match v["channel"].as_str() {
            None if v["channel"].is_null() => Channel::Both,
            Some("both" | "stereo") => Channel::Both,
            Some("left") => Channel::Left,
            Some("right") => Channel::Right,
            Some("mono") => Channel::Mono,
            _ => return Err(problem("bad-value", format!("channel cannot be {}", v["channel"]), "Use both, left, right or mono")),
        };
        Ok(Some(Self {
            at,
            from,
            to,
            gain: level(&v["gain"], "gain", "dB", -120., 40., 0., clock)?,
            // Cuts inside a recording get a short fade against clicks.
            fades: [fade("fade-in", if from > 0. || times > 1 { 0.002 } else { 0. })?, fade("fade-out", 0.005)?],
            reverse: v["reverse"] == true,
            pitch: number("pitch", -36., 36.)?.unwrap_or(0.),
            voice: v["voice"] == true,
            factor,
            warp,
            times,
            seconds,
            until,
            channel,
            file,
        }))
    }
    pub fn end(&self) -> f64 {
        let e = self.at + self.seconds * self.times as f64;
        self.until.map_or(e, |u| u.min(e))
    }
    /// Add the clip to a track.
    pub fn place(&self, rate: u32, store: &Store, out: &mut Vec<Frame>) -> Result<()> {
        let source = store.open(&self.file, rate)?;
        let at = |s: f64| ((s * rate as f64).round() as usize).min(source.len());
        let mut x = source[at(self.from)..at(self.to)].to_vec();
        match self.channel {
            Channel::Both => {}
            Channel::Left => x.iter_mut().for_each(|s| s[1] = s[0]),
            Channel::Right => x.iter_mut().for_each(|s| s[0] = s[1]),
            Channel::Mono => x.iter_mut().for_each(|s| *s = [0.5 * (s[0] + s[1]); 2]),
        }
        if self.reverse {
            x.reverse();
        }
        if !self.warp.is_empty() {
            // Before the first mark and after the last one the sound runs at
            // its own speed. A start without room is cut.
            let hz = rate as f64;
            let (skip, lead) = ((self.warp[0].0 - self.warp[0].1).max(0.), (self.warp[0].1 - self.warp[0].0).max(0.));
            x.drain(..((skip * hz) as usize).min(x.len()));
            let mut marks = vec![(0., 0.)];
            marks.extend(self.warp.iter().map(|(s, d)| ((s - skip) * hz, (d - lead) * hz)));
            marks.push((x.len() as f64, (self.seconds - lead) * hz));
            marks.dedup_by(|b, a| b.0 - a.0 < 1.);
            let y = stretch::warp(&x, rate, &marks);
            x = vec![[0.; 2]; (lead * hz).round() as usize];
            x.extend(y);
        } else if (self.factor - 1.).abs() > 1e-4 {
            x = stretch::stretch(&x, rate, self.factor);
        }
        if self.pitch != 0. {
            let ratio = 2f64.powf(self.pitch / 12.) as f32;
            let tones: Vec<f32> = if self.voice { crate::track::follow(&x, rate, 62., 1100.).iter().map(|r| r.hz).collect() } else { Vec::new() };
            let step = (crate::track::STEP * rate as f64) as usize;
            let count = x.len() / step + 2;
            x = stretch::repitch(&x, rate, &vec![ratio; count], step, self.voice, if self.voice { stretch::Source::Voice(&tones) } else { stretch::Source::Music });
        }
        audio::fade(&mut x, (self.fades[0] * rate as f64) as usize, (self.fades[1] * rate as f64) as usize);
        for k in 0..self.times {
            let start = self.at + k as f64 * self.seconds;
            let from = (start * rate as f64).round() as isize;
            let mut part = std::borrow::Cow::Borrowed(&x);
            if let Some(cut) = self.until.map(|u| ((u - start) * rate as f64).round() as usize).filter(|n| *n < x.len()) {
                part.to_mut().truncate(cut);
                let n = part.len().min(rate as usize / 200);
                audio::fade(part.to_mut(), 0, n);
            }
            if let Some(g) = self.gain.constant() {
                if g != 0. {
                    audio::scale(part.to_mut(), crate::dsp::gain(g) as f32);
                }
            } else {
                let mut w = self.gain.walk();
                for (i, s) in part.to_mut().chunks_mut(32).enumerate() {
                    let g = crate::dsp::gain(w.at(start + (i * 32) as f64 / rate as f64)) as f32;
                    s.iter_mut().for_each(|v| *v = [v[0] * g, v[1] * g]);
                }
            }
            let end = (from + part.len() as isize).max(0) as usize;
            if out.len() < end {
                out.resize(end, [0.; 2]);
            }
            audio::add(out, &part, from, 1.);
        }
        Ok(())
    }
}
/// Files read during one render, so clips of the same take share it.
#[derive(Default)]
pub struct Store(Mutex<HashMap<(PathBuf, u32), Arc<Vec<Frame>>>>);
impl Store {
    pub fn open(&self, path: &Path, rate: u32) -> Result<Arc<Vec<Frame>>> {
        let key = (path.to_path_buf(), rate);
        if let Some(x) = self.0.lock().unwrap().get(&key) {
            return Ok(x.clone());
        }
        let x = Arc::new(audio::Sound::open(path, Some(rate))?.1.frames);
        self.0.lock().unwrap().insert(key, x.clone());
        Ok(x)
    }
}
