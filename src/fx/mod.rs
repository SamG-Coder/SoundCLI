//! Effects. Every effect describes its settings, works on the whole sound at
//! once without adding delay, and reports in numbers what it did.
//!
//! A chain is a list of steps such as `{"type":"compressor","threshold":-20}`,
//! or text such as `"high-pass freq=80 | compressor threshold=-20"`.
mod chains;
mod color;
mod dynamics;
mod eq;
mod level;
mod motion;
mod pitch;
mod repair;
mod space;
pub(crate) mod spectra;
mod stereo;

use crate::{
    audio,
    clock::Clock,
    dsp::{self, Frame},
    files,
    music::theory::Scale,
    param::{self, Param, Values},
    problem,
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use std::sync::{Arc, OnceLock};

pub use chains::CHAINS;
pub use dynamics::limit;
pub use stereo::pan;

/// What an effect may ask for while it works.
pub struct Job<'a> {
    pub rate: u32,
    pub clock: &'a Clock,
    /// Key of the music, for effects that follow it.
    pub scale: Option<&'a Scale>,
    /// Another sound by track name or file, for effects that listen to it.
    pub other: &'a (dyn Fn(&str) -> Result<Arc<Vec<Frame>>> + Sync),
}
impl Job<'_> {
    pub fn hz(&self) -> f64 {
        self.rate as f64
    }
    /// Frames in a number of milliseconds.
    pub fn ms(&self, ms: f64) -> usize {
        (ms * self.rate as f64 / 1000.).round().max(0.) as usize
    }
}
/// A lookup for work outside a session: names are files.
pub fn from_file(rate: u32) -> impl Fn(&str) -> Result<Arc<Vec<Frame>>> + Sync {
    move |name| Ok(Arc::new(audio::Sound::open(&files::input(name)?, Some(rate))?.1.frames))
}

pub struct Effect {
    pub name: &'static str,
    pub group: &'static str,
    pub about: &'static str,
    pub params: &'static [Param],
    /// Seconds the effect may ring on after the sound ends.
    pub tail: fn(&Values) -> f64,
    pub run: fn(&Job, &Values, &mut Vec<Frame>) -> Result<Value>,
}
fn no_tail(_: &Values) -> f64 {
    0.
}
/// Every effect, in the order of the catalog.
pub fn all() -> &'static [&'static Effect] {
    static LIST: OnceLock<Vec<&'static Effect>> = OnceLock::new();
    LIST.get_or_init(|| {
        [level::LIST, eq::LIST, dynamics::LIST, color::LIST, space::LIST, motion::LIST, stereo::LIST, pitch::LIST, repair::LIST].into_iter().flatten().collect()
    })
}
pub fn find(name: &str) -> Result<&'static Effect> {
    let word = name.trim().to_lowercase().replace([' ', '_'], "-");
    let word = match word.as_str() {
        "highpass" | "hpf" | "low-cut" => "high-pass",
        "lowpass" | "lpf" | "high-cut" => "low-pass",
        "comp" => "compressor",
        "deesser" => "de-esser",
        "sidechain" | "ducker" => "duck",
        "stereo-width" => "width",
        "autotune" | "pitch-correction" => "tune",
        "peak" | "peaking" => "bell",
        "distortion" | "overdrive" | "saturation" => "saturate",
        "expander" | "noise-gate" => "gate",
        "autopan" => "auto-pan",
        "invert" | "phase-invert" | "phase" => "polarity",
        "echo" => "delay",
        "trim" | "volume" => "gain",
        "stereo-widener" | "widener" => "widen",
        "noise-reduction" | "denoiser" => "denoise",
        "impulse" | "impulse-response" => "convolution",
        w => w,
    };
    all().iter().copied().find(|e| e.name == word).ok_or_else(|| {
        let near = files::nearest(word, all().iter().map(|e| e.name).chain(CHAINS.iter().map(|c| c.name)));
        problem("unknown-effect", format!("There is no effect {name}"), near.map_or("Run catalog effects to see all of them".into(), |n| format!("Did you mean {n}?")))
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Channel {
    Both,
    Mid,
    Side,
    Left,
    Right,
}
#[derive(Clone)]
pub struct Step {
    pub effect: &'static Effect,
    pub values: Values,
    on: bool,
    mix: f64,
    channel: Channel,
    /// Act only inside these times.
    during: Vec<(f64, f64)>,
}
/// Settings every effect has.
const SHARED: [&str; 5] = ["type", "on", "mix", "channel", "during"];

/// Read a chain from JSON or text. Names of ready-made chains are expanded.
pub fn parse(v: &Value, clock: &Clock) -> Result<Vec<Step>> {
    let mut out = Vec::new();
    match v {
        Value::Null => {}
        Value::String(s) => {
            for part in to_json(s)?.as_array().into_iter().flatten() {
                step(part, clock, &mut out)?;
            }
        }
        Value::Array(list) => {
            for (i, e) in list.iter().enumerate() {
                parse(e, clock).map(|s| out.extend(s)).with_context(|| format!("Effect {i}"))?;
            }
        }
        Value::Object(_) => step(v, clock, &mut out)?,
        _ => {
            return Err(problem(
                "bad-chain",
                format!("{v} is not a chain of effects"),
                "Use [{\"type\":\"compressor\",\"threshold\":-20}] or \"high-pass freq=80 | compressor threshold=-20\"",
            ));
        }
    }
    Ok(out)
}
/// A chain written as text, as a list of objects. Names of ready-made chains
/// stay as they are.
pub fn to_json(text: &str) -> Result<Value> {
    text.split('|').map(str::trim).filter(|p| !p.is_empty()).map(words).collect::<Result<Vec<_>>>().map(Value::Array)
}
/// `compressor threshold=-20 ratio=3` as an object.
fn words(text: &str) -> Result<Value> {
    let mut parts = Vec::new();
    let (mut depth, mut quoted, mut start) = (0, false, None);
    for (i, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '[' | '{' if !quoted => depth += 1,
            ']' | '}' if !quoted => depth -= 1,
            _ => {}
        }
        if c.is_whitespace() && depth <= 0 && !quoted {
            if let Some(s) = start.take() {
                parts.push(&text[s..i]);
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    parts.extend(start.map(|s| &text[s..]));
    let mut o = Map::new();
    let first = parts.first().copied().unwrap_or_default();
    ensure!(!first.contains('='), problem("bad-chain", format!("{text:?} does not start with the name of an effect"), "Write \"compressor threshold=-20 ratio=3\""));
    o.insert("type".into(), json!(first));
    for p in &parts[1..] {
        let (k, v) = p
            .split_once('=')
            .ok_or_else(|| problem("bad-chain", format!("{p:?} in {text:?} is not a setting"), "Write settings as name=value without spaces, or use JSON"))?;
        o.insert(k.into(), serde_json::from_str(v).unwrap_or_else(|_| json!(v)));
    }
    Ok(Value::Object(o))
}
fn step(v: &Value, clock: &Clock, out: &mut Vec<Step>) -> Result<()> {
    let o = v.as_object().context("Expected an effect")?;
    let name = o
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| problem("bad-chain", format!("{v} names no effect"), "Give each effect a type, such as {\"type\":\"reverb\"}"))?;
    if let Some(c) = CHAINS.iter().find(|c| c.name == name.trim().to_lowercase()) {
        ensure!(
            o.keys().all(|k| k == "type" || k == "on"),
            problem("bad-chain", format!("The ready-made chain {name} takes no settings"), "Run catalog to see what it contains and copy the steps you want to change")
        );
        return if o.get("on") == Some(&json!(false)) { Ok(()) } else { parse(&json!(c.steps), clock).map(|s| out.extend(s)) };
    }
    let effect = find(name)?;
    let own = effect.params.iter().any(|p| p.name == "mix");
    let skip: Vec<&str> = SHARED.into_iter().filter(|s| *s != "mix" || !own).collect();
    let values = Values::read(effect.name, effect.params, o, &skip, clock)?;
    let checked = match effect.name {
        "eq" => eq::check(&values, clock),
        "multiband" => dynamics::check(&values),
        "harmonize" | "vocoder" => pitch::check(&values),
        "chopper" => motion::check(&values),
        "duck" if values.text("by").is_none() && !values.given("every") && !clock.musical() => {
            Err(problem("missing-setting", "duck needs by or every", "Name the track to step back for, or give every such as \"1/4\""))
        }
        _ => effect.params.iter().filter(|p| matches!(p.kind, param::Kind::File)).try_for_each(|p| values.need(p.name).map(|_| ())),
    };
    checked?;
    let mix = match o.get("mix").filter(|_| !own) {
        None => 1.,
        Some(m) => {
            param::quantity(m, "share").filter(|m| (0.0..=1.).contains(m)).ok_or_else(|| problem("bad-value", format!("{name} mix cannot be {m}"), "Use 0 to 1"))?
        }
    };
    let channel = match o.get("channel").and_then(Value::as_str) {
        None if o.get("channel").is_none_or(Value::is_null) => Channel::Both,
        Some("both" | "stereo") => Channel::Both,
        Some("mid" | "center" | "centre") => Channel::Mid,
        Some("side" | "sides") => Channel::Side,
        Some("left") => Channel::Left,
        Some("right") => Channel::Right,
        _ => return Err(problem("bad-value", format!("{name} channel cannot be {}", o["channel"]), "Use both, mid, side, left or right")),
    };
    let mut during = Vec::new();
    if let Some(d) = o.get("during").filter(|d| !d.is_null()) {
        let list =
            d.as_array().filter(|l| !l.is_empty()).ok_or_else(|| problem("bad-value", format!("{name} during cannot be {d}"), "Use a list of [from, to] pairs"))?;
        let single = list.len() == 2 && !list[0].is_array();
        for p in if single { std::slice::from_ref(d) } else { list } {
            let (a, b) = (clock.place(&p[0])?, clock.place(&p[1])?);
            ensure!(b > a, problem("bad-value", format!("{name} during {p} ends before it starts"), "Use [from, to]"));
            during.push((a, b));
        }
        during.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    out.push(Step { effect, values, on: o.get("on").is_none_or(|v| v != &json!(false)), mix, channel, during });
    Ok(())
}
/// Seconds to leave after the sound for echoes to end.
pub fn tail(steps: &[Step]) -> f64 {
    steps.iter().filter(|s| s.on).map(|s| (s.effect.tail)(&s.values)).sum()
}
/// Other sounds the chain listens to.
pub fn listens(steps: &[Step]) -> Vec<String> {
    let mut out = Vec::new();
    for s in steps.iter().filter(|s| s.on) {
        for p in s.effect.params.iter().filter(|p| p.name == "by") {
            out.extend(s.values.text(p.name).map(str::to_owned));
        }
    }
    out
}

/// Run the chain and return one report per step.
pub fn run(steps: &[Step], job: &Job, x: &mut Vec<Frame>) -> Result<Vec<Value>> {
    let mut notes = Vec::new();
    for s in steps.iter().filter(|s| s.on) {
        let before = audio::power(x);
        let plain = s.channel == Channel::Both && s.during.is_empty() && s.mix >= 1.;
        let dry = (!plain).then(|| x.clone());
        if s.channel != Channel::Both {
            x.par_iter_mut().for_each(|v| {
                let m = match s.channel {
                    Channel::Mid => 0.5 * (v[0] + v[1]),
                    Channel::Side => 0.5 * (v[0] - v[1]),
                    Channel::Left => v[0],
                    _ => v[1],
                };
                *v = [m, m];
            });
        }
        let length = x.len();
        let mut note = (s.effect.run)(job, &s.values, x).with_context(|| format!("The effect {} failed", s.effect.name))?;
        ensure!(x.len() == length, "The effect {} changed the length", s.effect.name);
        if let Some(d) = dry {
            let hold = gates(&s.during, job, x.len());
            x.par_iter_mut().zip(&d).enumerate().for_each(|(i, (y, d))| {
                let w = 0.5 * (y[0] + y[1]);
                let wet = match s.channel {
                    Channel::Both => *y,
                    Channel::Mid => {
                        let side = 0.5 * (d[0] - d[1]);
                        [w + side, w - side]
                    }
                    Channel::Side => {
                        let mid = 0.5 * (d[0] + d[1]);
                        [mid + w, mid - w]
                    }
                    Channel::Left => [w, d[1]],
                    Channel::Right => [d[0], w],
                };
                let g = s.mix as f32 * hold.as_ref().map_or(1., |h| h[i]);
                *y = [d[0] + g * (wet[0] - d[0]), d[1] + g * (wet[1] - d[1])];
            });
        }
        if let Some(i) = x.par_iter().position_any(|v| !(v[0].is_finite() && v[1].is_finite())) {
            return Err(problem("unstable", format!("{} produced invalid samples at {:.2} s", s.effect.name, i as f64 / job.hz()), "Choose gentler settings"));
        }
        let after = audio::power(x);
        let mut o = json!({"type": s.effect.name});
        if before > 0. && after > 0. {
            o["levelChangeDb"] = dsp::r(dsp::db(after) - dsp::db(before), 1);
        }
        if let Some(n) = note.as_object_mut() {
            o.as_object_mut().unwrap().append(n);
        }
        notes.push(o);
    }
    Ok(notes)
}
/// One inside the times and zero outside, with 20 ms fades.
fn gates(during: &[(f64, f64)], job: &Job, n: usize) -> Option<Vec<f32>> {
    if during.is_empty() {
        return None;
    }
    let mut g = vec![0f32; n];
    let f = 0.02;
    for &(a, b) in during {
        let (i, j) = (job.ms(a * 1000. - f * 1000.), job.ms(b * 1000. + f * 1000.).min(n));
        for k in i.min(n)..j {
            let t = k as f64 / job.hz();
            let v = dsp::ease(((t - a + f) / f).clamp(0., 1.)).min(dsp::ease(((b + f - t) / f).clamp(0., 1.)));
            g[k] = g[k].max(v as f32);
        }
    }
    Some(g)
}
/// Multiply by a gain in dB per frame.
fn apply_db(x: &mut [Frame], gain: &[f32]) {
    x.par_chunks_mut(1 << 14).zip(gain.par_chunks(1 << 14)).for_each(|(x, g)| {
        for (v, g) in x.iter_mut().zip(g) {
            if *g != 0. {
                let k = 10f32.powf(g / 20.);
                *v = [v[0] * k, v[1] * k];
            }
        }
    });
}
/// Bring the loudness back to what it was and return the gain used.
fn restore(x: &mut [Frame], rate: u32, before: f64) -> f64 {
    let after = crate::meter::loudness(x, rate, 2);
    if before <= dsp::FLOOR || after <= dsp::FLOOR {
        return 0.;
    }
    let g = (before - after).clamp(-40., 40.);
    audio::scale(x, dsp::gain(g) as f32);
    g
}
/// Loudness for `restore`.
fn loudness(x: &[Frame], rate: u32) -> f64 {
    crate::meter::loudness(x, rate, 2)
}

/// The catalog of effects, all or one group.
pub fn catalog(group: Option<&str>) -> Value {
    let mut groups = Map::new();
    for e in all().iter().filter(|e| group.is_none_or(|g| g == e.group || g == e.name)) {
        let list = groups.entry(e.group).or_insert_with(|| json!({}));
        list[e.name] = json!({"about": e.about, "settings": param::describe_all(e.params)});
    }
    Value::Object(groups)
}
/// Effect names with one line each.
pub fn overview() -> Value {
    let mut groups = Map::new();
    for e in all() {
        groups.entry(e.group).or_insert_with(|| json!({}))[e.name] = json!(e.about);
    }
    Value::Object(groups)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::audio::{power, tests::sine};
    pub const RATE: u32 = 48000;
    pub fn job<T>(f: impl FnOnce(&Job) -> T) -> T {
        let clock = Clock::steady(120.);
        let other = |name: &str| -> Result<Arc<Vec<Frame>>> {
            let (hz, height, on): (f64, f64, fn(usize) -> bool) = match name {
                // Half a second on and off.
                "bursts" => (200., 0.5, |i| i / 24000 % 2 == 0),
                "late-tone" => (1000., 0.01, |i| i >= 96000),
                _ => (1000., 0., |_| true),
            };
            Ok(Arc::new(sine(hz, RATE, 4., height).into_iter().enumerate().map(|(i, v)| if on(i) { v } else { [0.; 2] }).collect()))
        };
        f(&Job { rate: RATE, clock: &clock, scale: None, other: &other })
    }
    /// Run a chain written as text.
    pub fn play(chain: &str, x: &[Frame]) -> (Vec<Frame>, Vec<Value>) {
        job(|j| {
            let steps = parse(&json!(chain), j.clock).unwrap_or_else(|e| panic!("{chain}: {e:#}"));
            let mut y = x.to_vec();
            let notes = run(&steps, j, &mut y).unwrap_or_else(|e| panic!("{chain}: {e:#}"));
            (y, notes)
        })
    }
    /// Level in dB of the middle part.
    pub fn level(x: &[Frame]) -> f64 {
        let n = x.len();
        dsp::db(power(&x[n / 4..n * 3 / 4]))
    }
    /// Level of one frequency in dB.
    pub fn tone(x: &[Frame], hz: f64) -> f64 {
        let (mut a, mut b) = (0., 0.);
        for (i, v) in x.iter().enumerate() {
            let p = std::f64::consts::TAU * hz * i as f64 / RATE as f64;
            let w = (std::f64::consts::PI * i as f64 / x.len() as f64).sin().powi(2);
            a += w * v[0] as f64 * p.cos();
            b += w * v[0] as f64 * p.sin();
        }
        dsp::db(8. * (a * a + b * b) / (x.len() as f64).powi(2))
    }
    pub fn noise(seconds: f64, level: f64) -> Vec<Frame> {
        let mut d = crate::filter::Dice::new(5);
        (0..(seconds * RATE as f64) as usize).map(|_| [(d.normal() * level) as f32, (d.normal() * level) as f32]).collect()
    }
    #[test]
    fn chains_are_read_from_text_and_json() {
        let c = Clock::steady(120.);
        let n = |v: Value| parse(&v, &c).unwrap().iter().map(|s| s.effect.name).collect::<Vec<_>>();
        assert_eq!(n(json!("high-pass freq=80 | comp threshold=-20 ratio=3|reverb")), ["high-pass", "compressor", "reverb"]);
        assert_eq!(n(json!([{"type":"Limiter","ceiling":-1}, "gain db=-3"])), ["limiter", "gain"]);
        let say = |v: Value| format!("{:#}", parse(&v, &c).err().unwrap());
        assert!(say(json!("compresor")).contains("Did you mean compressor"));
        assert!(say(json!([{"type":"gain","db":-3},{"type":"gain","bd":-3}])).contains("Effect 1"), "{}", say(json!([{"type":"gain","bd":-3}])));
        assert!(say(json!([{"threshold":-3}])).contains("names no effect"));
        for e in all() {
            assert!(!e.about.is_empty() && e.params.iter().all(|p| !p.about.is_empty() && (p.name == "mix" || !SHARED.contains(&p.name))), "{}", e.name);
        }
        for c2 in CHAINS {
            parse(&json!(c2.name), &c).unwrap_or_else(|e| panic!("{}: {e:#}", c2.name));
        }
    }
    #[test]
    fn effects_can_be_limited_in_time_channel_and_amount() {
        let x = sine(500., RATE, 2., 0.5);
        let (y, _) = play("gain db=-12 during=[0.5,1]", &x);
        assert_eq!(y[..20000], x[..20000]);
        assert!((level(&y[26000..46000]) - level(&x) + 12.).abs() < 0.01);
        assert_eq!(y[50000..], x[50000..]);
        let (y, _) = play("gain db=-6.0206 channel=left", &x);
        assert!((y[1000][0] - 0.5 * x[1000][0]).abs() < 1e-5 && y[1000][1] == x[1000][1]);
        let wide: Vec<Frame> = x.iter().map(|v| [v[0], -v[1]]).collect();
        assert!(level(&play("gain db=-60 channel=side", &wide).0) < level(&wide) - 59.);
        assert!((level(&play("gain db=-60 channel=mid", &wide).0) - level(&wide)).abs() < 0.01);
        let (y, _) = play("polarity mix=0.25", &x);
        assert!((level(&y) - level(&x) + 6.02).abs() < 0.01);
        assert_eq!(play("gain db=3 on=false", &x).0, x);
    }
    #[test]
    fn every_effect_survives_silence_noise_and_full_scale() {
        let mut full = noise(1.5, 0.3);
        full.extend(vec![[0.; 2]; 12000]);
        full.extend(sine(60., RATE, 0.5, 1.));
        for e in all() {
            let mut o = json!({"type": e.name});
            for (k, v) in [("by", json!("bursts")), ("key", json!("A minor")), ("bands", json!(["bell 300 -3"]))] {
                if k == "bands" && e.name != "eq" {
                    continue;
                }
                if e.params.iter().any(|p| p.name == k) {
                    o[k] = v;
                }
            }
            if e.params.iter().any(|p| matches!(p.kind, param::Kind::File)) {
                continue;
            }
            job(|j| {
                let s = parse(&o, j.clock).unwrap_or_else(|x| panic!("{}: {x:#}", e.name));
                for mut x in [vec![[0.; 2]; 30000], full.clone(), vec![[0.3, -0.2]; 700], vec![[0.1; 2]; 1], Vec::new()] {
                    let quiet = x.iter().all(|v| *v == [0.; 2]);
                    run(&s, j, &mut x).unwrap_or_else(|x| panic!("{}: {x:#}", e.name));
                    assert!(audio::peak(&x) < 12., "{} {}", e.name, audio::peak(&x));
                    assert!(!quiet || audio::peak(&x) < 1e-4, "{} turns silence into sound", e.name);
                }
            });
        }
    }
}
