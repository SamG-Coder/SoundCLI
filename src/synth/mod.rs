//! Instruments: they turn notes into sound. Every one is calculated, sampled
//! from files of the user, or read from a SoundFont, and starts at the same
//! loudness, so a new part never jumps out of a mix.
pub mod drums;
mod fm;
mod presets;
pub mod sample;
mod struck;
mod texture;
mod tone;

use crate::{
    audio,
    clock::Clock,
    dsp::{self, Frame},
    files, fx, meter,
    music::theory,
    param::{self, Param, Values},
    problem,
};
use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub use presets::{PRESETS, Preset, for_program, program_of};

/// What an instrument needs to know about one note.
#[derive(Clone, Copy, Debug)]
pub struct Note {
    pub rate: f64,
    /// MIDI number. Fractions are cents.
    pub pitch: f64,
    /// How long the key is held.
    pub seconds: f64,
    /// 0 to 1.
    pub force: f64,
    /// Repeats of the same note differ a little.
    pub seed: u64,
    /// Pitch to slide from.
    pub from: Option<f64>,
}
pub struct Instrument {
    pub name: &'static str,
    pub group: &'static str,
    pub about: &'static str,
    pub params: &'static [Param],
    /// One note, as long as it sounds.
    play: fn(&Values, &Note) -> Vec<Frame>,
}
fn all() -> impl Iterator<Item = &'static Instrument> {
    [struck::LIST, tone::LIST, fm::LIST, texture::LIST].into_iter().flatten()
}
/// A note of a track, in seconds from its start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event {
    pub at: f64,
    pub seconds: f64,
    pub pitch: f64,
    pub force: f64,
}

#[derive(Clone, Copy)]
enum Source {
    Tuned(&'static Instrument),
    Kit,
    Sampler,
    Font,
}
/// An instrument with its settings, ready to play.
pub struct Patch {
    pub name: String,
    source: Source,
    values: Values,
    /// Notes that sound natural.
    pub range: (i32, i32),
}
/// Repeats of the same note rotate through this many slightly different ones.
const VARIANTS: usize = 4;
/// Loudness of one note played with a force of 0.8.
const LEVEL: f64 = -23.;

fn names() -> impl Iterator<Item = &'static str> {
    PRESETS.iter().map(|p| p.name).chain(["sampler", "soundfont", "kit"]).chain(all().map(|i| i.name))
}
fn params(name: &str) -> Option<(&'static [Param], Source)> {
    Some(match name {
        "kit" => (drums::PARAMS, Source::Kit),
        "sampler" => (sample::SAMPLER, Source::Sampler),
        "soundfont" => (sample::FONT, Source::Font),
        _ => all().find(|i| i.name == name).map(|i| (i.params, Source::Tuned(i)))?,
    })
}
impl Patch {
    /// Read a name such as "piano", or an object such as
    /// `{"type": "piano", "bright": 0.7}`.
    pub fn read(v: &Value, clock: &Clock) -> Result<Self> {
        let empty = Map::new();
        let (name, given) = match v {
            Value::String(s) => (s.as_str(), &empty),
            Value::Object(o) => (
                o.get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| problem("bad-instrument", format!("{v} names no instrument"), "Give it a type, such as {\"type\": \"piano\", \"bright\": 0.7}"))?,
                o,
            ),
            _ => return Err(problem("bad-instrument", format!("{v} is not an instrument"), "Use a name such as \"piano\", or {\"type\": \"piano\", \"bright\": 0.7}")),
        };
        let word = name.trim().to_lowercase().replace([' ', '_'], "-");
        let preset = PRESETS.iter().find(|p| p.name == word);
        let (list, source) = params(preset.map_or(word.as_str(), |p| p.from)).ok_or_else(|| {
            problem(
                "unknown-instrument",
                format!("There is no instrument {name}"),
                files::nearest(&word, names()).map_or("Run catalog instruments to see all of them".into(), |n| format!("Did you mean {n}?")),
            )
        })?;
        let mut all: Map<String, Value> = preset.map(|p| serde_json::from_str(p.set).expect("Preset settings are JSON")).unwrap_or_default();
        all.extend(given.iter().filter(|(k, _)| *k != "type").map(|(k, v)| (k.clone(), v.clone())));
        let values = Values::read(&word, list, &all, &[], clock)?;
        match source {
            Source::Kit => drums::changes(values.data("pieces")).map(|_| ())?,
            Source::Sampler => sample::check_sampler(&values)?,
            Source::Font => sample::check_font(&values)?,
            Source::Tuned(_) => {}
        }
        Ok(Self { name: word, source, values, range: preset.map_or((0, 127), |p| p.range) })
    }
    /// Group in the catalog, such as "guitars".
    pub fn group(&self) -> &'static str {
        PRESETS.iter().find(|p| p.name == self.name).map(|p| p.group).unwrap_or(match self.source {
            Source::Tuned(i) => i.group,
            Source::Kit => "drums",
            _ => "files",
        })
    }
    /// Whether its notes are separate drums instead of pitches.
    pub fn drums(&self) -> bool {
        matches!(self.source, Source::Kit) || matches!(self.source, Source::Font if self.values.flag("drums"))
    }
    /// The note behind the name of a pattern row.
    pub fn row(&self, name: &str) -> Result<f64> {
        let own = match self.source {
            Source::Sampler => sample::row(&self.values, name),
            _ => None,
        };
        let drum = || drums::note(name).filter(|_| self.drums()).map(f64::from);
        own.or_else(drum).or_else(|| theory::note(name).map(f64::from)).ok_or_else(|| {
            let known: Vec<String> = match self.source {
                Source::Sampler => sample::row_names(&self.values),
                _ if self.drums() => drums::PIECES.iter().map(|p| p.name.to_owned()).collect(),
                _ => Vec::new(),
            };
            let hint = files::nearest(name, known.iter().map(String::as_str)).map(|n| format!("Did you mean {n}?"));
            problem(
                "unknown-row",
                format!("{} has no {name}", self.name),
                hint.unwrap_or_else(|| if known.is_empty() { "Name rows of a pattern by note, such as C3".into() } else { format!("It has {}", known.join(", ")) }),
            )
        })
    }
    /// Play the notes until the last one has faded.
    pub fn render(&self, events: &[Event], rate: u32) -> Result<Vec<Frame>> {
        let mut out = Vec::new();
        if events.is_empty() {
            return Ok(out);
        }
        if matches!(self.source, Source::Font) {
            return sample::play_font(&self.values, events, rate);
        }
        let sampler = matches!(self.source, Source::Sampler).then(|| sample::Sampler::load(&self.values, rate)).transpose()?;
        let changes = if matches!(self.source, Source::Kit) { drums::changes(self.values.data("pieces"))? } else { Vec::new() };
        let gain = match self.source {
            Source::Tuned(i) => self.calibrate(i, rate),
            _ => 1.,
        };
        let mut order: Vec<Event> = events.to_vec();
        order.sort_by(|a, b| a.at.total_cmp(&b.at).then(a.pitch.total_cmp(&b.pitch)));
        let ends = self.ends(&mut order);
        // Equal notes are made once. Batches keep the memory small.
        let mut seen: HashMap<[u64; 4], usize> = HashMap::new();
        let mut parts: Vec<(Note, Vec<(usize, Option<f64>)>)> = Vec::new();
        let mut index: HashMap<([u64; 4], usize), usize> = HashMap::new();
        for (i, e) in order.iter().enumerate() {
            let kit = matches!(self.source, Source::Kit);
            let seconds = if kit { 0.1 } else { (e.seconds * 2000.).round() / 2000. };
            let force = (e.force.clamp(0., 1.) * 64.).round() / 64.;
            let key = [e.pitch.to_bits(), seconds.to_bits(), force.to_bits(), ends[i].1.map_or(0, f64::to_bits)];
            let count = seen.entry(key).or_insert(0);
            let variant = if sampler.is_some() { 0 } else { *count % VARIANTS };
            *count += 1;
            let slot = *index.entry((key, variant)).or_insert_with(|| {
                let seed = (e.pitch * 8.) as u64 * 31 + variant as u64 * 7919 + 1;
                parts.push((Note { rate: rate as f64, pitch: e.pitch, seconds, force, seed, from: ends[i].1 }, Vec::new()));
                parts.len() - 1
            });
            parts[slot].1.push((i, ends[i].0));
        }
        for batch in parts.chunks(48) {
            let made: Vec<Vec<Frame>> = batch
                .par_iter()
                .map(|(note, _)| match self.source {
                    Source::Tuned(i) => {
                        let mut y = (i.play)(&self.values, note);
                        audio::scale(&mut y, gain * note.force.powf(1.7) as f32);
                        y
                    }
                    Source::Kit => self.hit(note, &changes),
                    _ => {
                        let mut y = sampler.as_ref().map(|s| s.play(&self.values, note.pitch, note.seconds)).unwrap_or_default();
                        audio::scale(&mut y, (note.force / 0.8).powf(1.7) as f32);
                        y
                    }
                })
                .collect();
            for ((_, places), y) in batch.iter().zip(&made) {
                for (i, end) in places {
                    lay(&mut out, y, (order[*i].at * rate as f64).round().max(0.) as usize, end.map(|s| (s * rate as f64) as usize), rate);
                }
            }
        }
        if matches!(self.source, Source::Kit) {
            let share = self.values.maybe("room").unwrap_or_else(|| drums::usual_room(self.values.word("kind")));
            if share > 0. {
                let clock = Clock::plain();
                let steps = fx::parse(&json!({"type": "reverb", "kind": "room", "low-cut": 170, "mix": share}), &clock)?;
                fx::run(&steps, &fx::Job { rate, clock: &clock, scale: None, other: &|_| unreachable!() }, &mut out)?;
            }
        }
        Ok(out)
    }
    fn hit(&self, note: &Note, changes: &[(u8, drums::Change)]) -> Vec<Frame> {
        let v = &self.values;
        let own = drums::by_note(note.pitch.round() as i32).and_then(|p| changes.iter().find(|c| c.0 == p.notes[0])).map(|c| c.1);
        let tune = v.num("tune") + own.map_or(0., |c| c.tune);
        let mut y = drums::play(
            note.pitch.round() as i32,
            &drums::Hit {
                rate: note.rate,
                kind: v.word("kind"),
                tune: 2f64.powf(tune / 12.),
                decay: v.num("decay") * own.map_or(1., |c| c.decay),
                bright: v.num("bright") - 0.5,
                force: note.force,
                width: v.num("width"),
                pan: own.and_then(|c| c.pan),
                seed: note.seed,
            },
        );
        if let Some(c) = own {
            audio::scale(&mut y, dsp::gain(c.gain) as f32);
        }
        y
    }
    /// Seconds after which each note is cut by a later one, and the pitch it
    /// slides from. One-voice instruments also shorten their notes.
    fn ends(&self, order: &mut [Event]) -> Vec<(Option<f64>, Option<f64>)> {
        let mut out = vec![(None, None); order.len()];
        match self.source {
            Source::Tuned(i) if i.params.iter().any(|p| p.name == "mono") && self.values.flag("mono") => {
                let glide = self.values.num("glide") > 0.;
                for i in 1..order.len() {
                    let gap = order[i].at - order[i - 1].at;
                    if gap <= 0. {
                        // Only the last of several notes at once remains.
                        out[i - 1].0 = Some(0.);
                        continue;
                    }
                    let joined = order[i - 1].seconds >= gap - 0.03;
                    order[i - 1].seconds = order[i - 1].seconds.min(gap);
                    out[i - 1].0 = Some(gap);
                    if glide && joined {
                        out[i].1 = Some(order[i - 1].pitch);
                    }
                }
            }
            Source::Kit => {
                // A closed hat ends an open one.
                let hat = |e: &Event| matches!(e.pitch.round() as i32, 42 | 44 | 46);
                for i in 0..order.len() {
                    if order[i].pitch.round() as i32 == 46 {
                        out[i].0 = order[i + 1..].iter().find(|e| hat(e) && e.at > order[i].at).map(|e| e.at - order[i].at);
                    }
                }
            }
            _ => {}
        }
        out
    }
    /// Gain that brings a note in the middle of the range to the usual level.
    fn calibrate(&self, i: &Instrument, rate: u32) -> f32 {
        let pitch = if self.range == (0, 127) { 60. } else { (self.range.0 + self.range.1) as f64 / 2. };
        let play = |k| (i.play)(&self.values, &Note { rate: rate as f64, pitch, seconds: 1.2, force: 0.8, seed: pitch as u64 * 248 + 1 + k * 7919, from: None });
        // The voices of a group beat, so one note alone says too little.
        let top = (0..VARIANTS as u64).into_par_iter().map(|k| dsp::power(loudest(&play(k), rate))).sum::<f64>() / VARIANTS as f64;
        to_level(dsp::db(top)) / 0.8f32.powf(1.7)
    }
}
/// Loudness of the loudest 0.4 seconds.
fn loudest(x: &[Frame], rate: u32) -> f64 {
    let mut x = x.to_vec();
    x.resize(x.len().max(rate as usize), [0.; 2]);
    meter::course(&x, rate, 2).1.into_iter().fold(dsp::FLOOR, f64::max)
}
/// Gain that brings a loudness to the usual level.
fn to_level(lufs: f64) -> f32 {
    if lufs <= -100. { 1. } else { dsp::gain((LEVEL - lufs).clamp(-60., 60.)) as f32 }
}
/// Add a note, faded out within a few milliseconds where it is cut.
fn lay(out: &mut Vec<Frame>, y: &[Frame], at: usize, end: Option<usize>, rate: u32) {
    let n = end.map_or(y.len(), |e| if e == 0 { 0 } else { (e + rate as usize / 170).min(y.len()) });
    if out.len() < at + n {
        out.resize(at + n, [0.; 2]);
    }
    match end.filter(|e| *e < y.len()) {
        None => audio::add(out, y, at as isize, 1.),
        Some(end) => {
            let mut part = y[..n].to_vec();
            audio::fade(&mut part, 0, n.saturating_sub(end));
            audio::add(out, &part, at as isize, 1.);
        }
    }
}

/// Names with one line each, by group.
pub fn overview() -> Value {
    let mut groups = Map::new();
    for p in PRESETS {
        let range = if p.group == "drums" || p.group == "textures" { String::new() } else { format!(" ({} to {})", theory::name(p.range.0), theory::name(p.range.1)) };
        groups.entry(p.group).or_insert_with(|| json!({}))[p.name] = json!(format!("{}{range}", p.about));
    }
    groups.insert("files".into(), json!({"sampler": "Play sound files as notes or as rows of a pattern", "soundfont": "Play a sound from an .sf2 file"}));
    Value::Object(groups)
}
/// Everything about one instrument.
pub fn describe(name: &str) -> Option<Value> {
    let preset = PRESETS.iter().find(|p| p.name == name);
    let from = preset.map_or(name, |p| p.from);
    let (list, source) = params(from)?;
    let mut settings = param::describe_all(list);
    if let Some(p) = preset {
        let own: Map<String, Value> = serde_json::from_str(p.set).ok()?;
        own.into_iter().for_each(|(k, v)| settings[k]["default"] = v);
    }
    let about = preset.map(|p| p.about).or_else(|| all().find(|i| i.name == name).map(|i| i.about)).unwrap_or(match source {
        Source::Sampler => "Play sound files as notes or as rows of a pattern",
        Source::Font => "Play a sound from an .sf2 file",
        _ => "Drum kit",
    });
    let mut o = json!({"instrument": name, "about": about});
    if let Some(p) = preset.filter(|p| !matches!(p.group, "drums" | "textures")) {
        o["range"] = json!([theory::name(p.range.0), theory::name(p.range.1)]);
    }
    if matches!(source, Source::Kit) {
        o["pieces"] = json!(drums::PIECES.iter().map(|p| p.name).collect::<Vec<_>>());
    }
    o["settings"] = settings;
    o["use"] = json!({"type": name});
    Some(o)
}
/// Names of a group, or None when there is no such group.
pub fn group(name: &str) -> Option<Value> {
    overview().get(name).cloned()
}
/// Render one note for listening or tests.
pub fn sound(v: &Value, pitch: f64, seconds: f64, force: f64, rate: u32) -> Result<Vec<Frame>> {
    let p = Patch::read(v, &Clock::plain())?;
    p.render(&[Event { at: 0., seconds, pitch, force }], rate).with_context(|| format!("The instrument {} failed", p.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::track;
    use rustfft::{FftPlanner, num_complex::Complex32};
    const RATE: u32 = 48000;
    /// Semitones between a note and the nearest strong partial.
    fn off(x: &[Frame], pitch: i32) -> f64 {
        let n = 1 << 18;
        let mut b: Vec<Complex32> = (0..n)
            .map(|i| if i < 48000 { x.get(i + 2400).map_or(0., |s| s[0] + s[1]) * (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / 48000.).cos()) } else { 0. })
            .map(|v| Complex32::new(v, 0.))
            .collect();
        FftPlanner::new().plan_fft_forward(n).process(&mut b);
        let at = |m: f64| (theory::hz(m) * n as f64 / RATE as f64) as usize;
        let k = (at(pitch as f64 - 0.7)..at(pitch as f64 + 0.7) + 1).max_by(|a, b_| b[*a].norm().total_cmp(&b[*b_].norm())).unwrap();
        theory::midi_of(k as f64 * RATE as f64 / n as f64) - pitch as f64
    }
    #[test]
    fn every_instrument_plays_in_tune_and_at_one_level() {
        let bad: Vec<String> = PRESETS
            .par_iter()
            .filter(|p| !matches!(p.group, "drums" | "textures"))
            .flat_map_iter(|p| {
                let centre = (p.range.0 + p.range.1) / 2;
                let mut out = Vec::new();
                for pitch in [p.range.0 + 5, centre, p.range.1 - 5] {
                    let x = sound(&json!(p.name), pitch as f64, 1.2, 0.8, RATE).unwrap();
                    let l = loudest(&x, RATE);
                    if (pitch == centre && (l - LEVEL).abs() > 2.) || (l - LEVEL).abs() > 14. {
                        out.push(format!("{} {}: {l:.1} LUFS", p.name, theory::name(pitch)));
                    }
                    if x.iter().flatten().any(|v| !v.is_finite()) || audio::peak(&x) > 1.6 {
                        out.push(format!("{} {}: peak {}", p.name, theory::name(pitch), audio::peak(&x)));
                    }
                    // Copies and vibrato lie up to a quarter tone apart.
                    let d = off(&x, pitch);
                    if d.abs() > 0.3 {
                        out.push(format!("{} {}: {d:.2} semitones off", p.name, theory::name(pitch)));
                    }
                }
                out
            })
            .collect();
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
    #[test]
    fn nothing_falls_apart_on_one_loudspeaker() {
        let bad: Vec<String> = PRESETS
            .par_iter()
            .filter_map(|p| {
                let x = sound(&json!(p.name), ((p.range.0 + p.range.1) / 2) as f64, 3., 0.8, RATE).unwrap();
                let power = |f: &dyn Fn(&Frame) -> f32| x.chunks(RATE as usize / 10).map(|c| c.iter().map(f).sum::<f32>()).collect::<Vec<_>>();
                let (both, middle) = (power(&|s| (s[0] * s[0] + s[1] * s[1]) / 2.), power(&|s| ((s[0] + s[1]) / 2.).powi(2)));
                let top = both.iter().fold(0f32, |m, v| m.max(*v));
                // Players drift against each other for moments, but not for long.
                let loss: Vec<f32> = both.iter().zip(&middle).filter(|(b, _)| **b > top * 0.01).map(|(b, m)| 10. * (b / m.max(1e-12)).log10()).collect();
                let usual = dsp::percentile(&loss, 0.85);
                (usual > 4.).then(|| format!("{}: {usual:.1} dB lost", p.name))
            })
            .collect();
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
    #[test]
    fn notes_end_without_a_click() {
        let bad: Vec<String> = PRESETS
            .par_iter()
            .filter_map(|p| {
                let x = sound(&json!(p.name), ((p.range.0 + p.range.1) / 2) as f64, 0.5, 0.8, RATE).unwrap();
                let last = x.iter().rposition(|s| s[0] != 0. || s[1] != 0.)?;
                let edge = x[last][0].abs().max(x[last][1].abs());
                (edge > 0.001).then(|| format!("{}: {edge}", p.name))
            })
            .collect();
        assert!(bad.is_empty(), "{bad:?}");
    }
    #[test]
    fn equal_notes_rotate_and_repeat_exactly() -> Result<()> {
        let p = Patch::read(&json!("acoustic-guitar"), &Clock::plain())?;
        let e: Vec<Event> = (0..8).map(|i| Event { at: i as f64, seconds: 0.5, pitch: 52., force: 0.8 }).collect();
        let x = p.render(&e, 24000)?;
        let part = |i: usize| x[i * 24000..i * 24000 + 10000].to_vec();
        assert!(part(0) != part(1));
        let far = part(0).iter().zip(part(4)).map(|(a, b)| (a[0] - b[0]).abs()).fold(0f32, f32::max);
        assert!(far < 0.01, "{far}");
        assert!(p.render(&e, 24000)? == x);
        Ok(())
    }
    #[test]
    fn a_single_voice_ends_the_note_before() -> Result<()> {
        let p = Patch::read(&json!({"type": "lead", "vibrato": 0}), &Clock::plain())?;
        let e = [Event { at: 0., seconds: 2., pitch: 60., force: 0.8 }, Event { at: 1., seconds: 1., pitch: 67., force: 0.8 }];
        let x = p.render(&e, RATE)?;
        let rows = track::follow(&x, RATE, 200., 1500.);
        assert!((rows[100].midi() - 60.).abs() < 0.3 && (rows[320].midi() - 67.).abs() < 0.3, "{} {}", rows[100].midi(), rows[320].midi());
        // An open hat stops when the closed one is hit.
        let k = Patch::read(&json!({"type": "drums", "room": 0}), &Clock::plain())?;
        let hats = |list: &[(f64, f64)]| k.render(&list.iter().map(|(at, p)| Event { at: *at, seconds: 0.1, pitch: *p, force: 0.8 }).collect::<Vec<_>>(), RATE);
        let tail = |x: &[Frame]| dsp::db(audio::power(&x[17000.min(x.len())..24000.min(x.len())]));
        assert!(tail(&hats(&[(0., 46.)])?) > tail(&hats(&[(0., 46.), (0.2, 42.)])?) + 15.);
        Ok(())
    }
    #[test]
    fn mistakes_are_explained() {
        let say = |v: Value| format!("{}", Patch::read(&v, &Clock::plain()).err().unwrap());
        assert!(say(json!("pinao")).contains("Did you mean piano"));
        assert!(say(json!({"type": "piano", "brigth": 1})).contains("bright"));
        assert!(say(json!({"type": "sampler"})).contains("needs a file"));
        let k = Patch::read(&json!("drums"), &Clock::plain()).unwrap();
        assert_eq!(k.row("Hi-Hat").unwrap(), 42.);
        assert!(format!("{}", k.row("snaer").unwrap_err()).contains("snare"));
        assert_eq!(for_program(33), "bass-guitar");
        assert!((0..128).all(|n| PRESETS.iter().any(|p| p.name == for_program(n))));
        for p in PRESETS {
            assert!(describe(p.name).is_some() && Patch::read(&json!(p.name), &Clock::plain()).is_ok(), "{}", p.name);
        }
    }
}
