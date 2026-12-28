//! Drums and percussion, made from membranes, wires, wood and metal. Every hit
//! is calculated, so its pitch, length and strength follow the settings.
use super::struck::mode;
use crate::{
    audio,
    dsp::{self, Frame},
    filter::{Dice, Shape, Slope, Svf},
    param::{Param, auto, choice, data, num},
    problem,
};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::f64::consts::TAU;

/// One sound of a kit: its General MIDI notes, place and usual level in dB.
pub struct Piece {
    pub name: &'static str,
    pub notes: &'static [u8],
    pan: f64,
    level: f64,
}
const fn piece(name: &'static str, notes: &'static [u8], pan: f64, level: f64) -> Piece {
    Piece { name, notes, pan, level }
}
pub const PIECES: [Piece; 36] = [
    piece("kick", &[36, 35], 0., -6.),
    piece("snare", &[38, 40], 0.04, -8.),
    piece("rim", &[37], 0.08, -13.),
    piece("clap", &[39], -0.05, -10.),
    piece("snap", &[26], 0.1, -14.),
    piece("hat", &[42], 0.32, -18.),
    piece("pedal-hat", &[44], 0.32, -21.),
    piece("open-hat", &[46], 0.32, -18.),
    piece("tom-high", &[48, 50], 0.25, -10.),
    piece("tom-mid", &[45, 47], -0.08, -10.),
    piece("tom-low", &[41, 43], -0.4, -9.),
    piece("crash", &[49, 57], -0.45, -13.),
    piece("ride", &[51, 59], 0.5, -18.),
    piece("ride-bell", &[53], 0.5, -16.),
    piece("splash", &[55], -0.25, -15.),
    piece("china", &[52], 0.6, -14.),
    piece("tambourine", &[54], -0.3, -18.),
    piece("shaker", &[70, 82, 69], -0.35, -21.),
    piece("cowbell", &[56], 0.2, -16.),
    piece("triangle", &[81, 80], -0.5, -20.),
    piece("clave", &[75], -0.2, -15.),
    piece("woodblock", &[76, 77], 0.25, -15.),
    piece("bongo-high", &[60], 0.3, -12.),
    piece("bongo-low", &[61], 0.2, -12.),
    piece("conga-mute", &[62], -0.15, -13.),
    piece("conga-high", &[63], -0.2, -11.),
    piece("conga-low", &[64], -0.3, -10.),
    piece("cajon-bass", &[20], 0., -6.),
    piece("cajon-slap", &[21], 0.03, -9.),
    piece("cajon-tip", &[22], 0.05, -17.),
    piece("sticks", &[31], 0., -13.),
    piece("click", &[33], 0., -12.),
    piece("timbale-high", &[65], 0.3, -12.),
    piece("timbale-low", &[66], 0.2, -11.),
    piece("agogo", &[67, 68], -0.25, -17.),
    piece("maracas", &[71], 0.4, -21.),
];
/// Other words for the same things.
const WORDS: [(&str, &str); 26] = [
    ("bd", "kick"),
    ("bass-drum", "kick"),
    ("kick-drum", "kick"),
    ("sd", "snare"),
    ("rimshot", "rim"),
    ("side-stick", "rim"),
    ("sidestick", "rim"),
    ("cross-stick", "rim"),
    ("claps", "clap"),
    ("hh", "hat"),
    ("hats", "hat"),
    ("hihat", "hat"),
    ("hi-hat", "hat"),
    ("closed-hat", "hat"),
    ("closed-hihat", "hat"),
    ("oh", "open-hat"),
    ("open-hihat", "open-hat"),
    ("openhat", "open-hat"),
    ("tom", "tom-mid"),
    ("tom-hi", "tom-high"),
    ("floor-tom", "tom-low"),
    ("cymbal", "crash"),
    ("bell", "ride-bell"),
    ("bongo", "bongo-high"),
    ("conga", "conga-high"),
    ("shakers", "shaker"),
];
/// MIDI note of a drum by its name.
pub fn note(name: &str) -> Option<u8> {
    let word = name.trim().to_lowercase().replace([' ', '_'], "-");
    let word = WORDS.iter().find(|w| w.0 == word).map_or(word.as_str(), |w| w.1);
    PIECES.iter().find(|p| p.name == word).map(|p| p.notes[0])
}
pub fn by_note(note: i32) -> Option<&'static Piece> {
    PIECES.iter().find(|p| p.notes.iter().any(|n| *n as i32 == note))
}

pub const PARAMS: &[Param] = &[
    choice("kind", &["acoustic", "rock", "jazz", "808", "909", "trap", "lofi"], "Character of the kit"),
    num("tune", "semitones", -24., 24., 0., "Pitch of all drums"),
    num("decay", "", 0.1, 4., 1., "Length of all drums"),
    num("bright", "", 0., 1., 0.5, "From dull to sharp"),
    num("width", "", 0., 1., 0.7, "How far the pieces stand apart"),
    auto("room", "", 0., 1., "Share of a small room. Usually from the kind"),
    data("pieces", "Change single pieces, such as {\"snare\": {\"gain\": -2, \"pan\": 0.1, \"tune\": 3, \"decay\": 0.7}}"),
];
/// Changes of one piece: gain in dB, place, pitch and length.
#[derive(Clone, Copy, Debug)]
pub struct Change {
    pub gain: f64,
    pub pan: Option<f64>,
    pub tune: f64,
    pub decay: f64,
}
/// Read the setting `pieces`.
pub fn changes(v: &Value) -> Result<Vec<(u8, Change)>> {
    let Some(o) = v.as_object() else {
        ensure!(v.is_null(), problem("bad-value", format!("pieces cannot be {v}"), "Use an object such as {\"snare\": {\"gain\": -2}}"));
        return Ok(Vec::new());
    };
    o.iter()
        .map(|(k, v)| {
            let n = note(k).ok_or_else(|| {
                let near = crate::files::nearest(k, PIECES.iter().map(|p| p.name));
                problem(
                    "bad-value",
                    format!("There is no drum {k}"),
                    near.map_or_else(|| format!("Use {}", PIECES.each_ref().map(|p| p.name).join(", ")), |n| format!("Did you mean {n}?")),
                )
            })?;
            let read = |name: &str, min: f64, max: f64| match &v[name] {
                Value::Null => Ok(None),
                x => x
                    .as_f64()
                    .filter(|x| (min..=max).contains(x))
                    .map(Some)
                    .ok_or_else(|| problem("bad-value", format!("{k} {name} cannot be {x}"), format!("Use {min} to {max}"))),
            };
            if let Some(w) = v.as_object().and_then(|o| o.keys().find(|w| !["gain", "pan", "tune", "decay"].contains(&w.as_str()))) {
                return Err(problem("unknown-setting", format!("{k} has no setting {w}"), "It has gain, pan, tune, decay"));
            }
            Ok((
                n,
                Change {
                    gain: read("gain", -60., 24.)?.unwrap_or(0.),
                    pan: read("pan", -1., 1.)?,
                    tune: read("tune", -36., 36.)?.unwrap_or(0.),
                    decay: read("decay", 0.05, 8.)?.unwrap_or(1.),
                },
            ))
        })
        .collect()
}
/// How the room of a kit sounds when nothing is asked for.
pub fn usual_room(kind: &str) -> f64 {
    match kind {
        "acoustic" => 0.13,
        "rock" => 0.2,
        "jazz" => 0.17,
        "lofi" => 0.08,
        _ => 0.,
    }
}

/// Everything a hit depends on.
#[derive(Clone, Copy)]
pub struct Hit<'a> {
    pub rate: f64,
    pub kind: &'a str,
    /// Ratio of all frequencies of tuned parts.
    pub tune: f64,
    pub decay: f64,
    /// Zero is neutral, from -0.5 to 0.5.
    pub bright: f64,
    pub force: f64,
    pub width: f64,
    pub pan: Option<f64>,
    pub seed: u64,
}
/// One hit of a piece, placed between the sides, at its usual level.
pub fn play(note: i32, h: &Hit) -> Vec<Frame> {
    let Some(p) = by_note(note) else { return Vec::new() };
    let mut m = Make { h: *h, dice: Dice::new(h.seed.wrapping_mul(977) ^ (p.notes[0] as u64) << 32), out: Vec::new() };
    let second = p.notes.iter().position(|n| *n as i32 == note).unwrap_or(0) > 0;
    m.piece(p.name, second);
    let mut out = m.out;
    let top = audio::peak(&out);
    if top <= 0. {
        return out;
    }
    audio::fade(&mut out, (0.0003 * h.rate) as usize, (0.004 * h.rate) as usize);
    // Harder hits are louder, and their sound has changed already.
    audio::scale(&mut out, (dsp::gain(p.level) * h.force.max(0.01).powf(1.7) / top) as f32);
    crate::fx::pan(&mut out, h.pan.unwrap_or(p.pan * h.width));
    out
}
struct Make<'a> {
    h: Hit<'a>,
    dice: Dice,
    out: Vec<Frame>,
}
/// A drum skin: end frequency, drops of pitch as (Hz, seconds), decay.
struct Skin {
    hz: f64,
    drop: [(f64, f64); 2],
    decay: f64,
    level: f64,
}
impl Make<'_> {
    fn room(&mut self, seconds: f64) {
        let n = (seconds * self.h.rate) as usize;
        if self.out.len() < n {
            self.out.resize(n, [0.; 2]);
        }
    }
    /// A tone that starts high and falls, as a beaten skin does.
    fn skin(&mut self, s: Skin) {
        let (r, k) = (self.h.rate, self.h.tune);
        let decay = s.decay * self.h.decay;
        self.room(decay * 7. + 0.01);
        let n = (decay * 7. * r) as usize;
        // Harder hits stretch the skin further.
        let more = 0.55 + 0.55 * self.h.force;
        for (i, o) in self.out.iter_mut().take(n).enumerate() {
            let t = i as f64 / r;
            let turns = k * (s.hz * t + s.drop.iter().map(|(hz, tau)| hz * more * tau * (1. - (-t / tau).exp())).sum::<f64>());
            let y = ((TAU * turns).sin() * (-t / decay).exp() * (t / 0.0004).min(1.) * s.level) as f32;
            *o = [o[0] + y, o[1] + y];
        }
    }
    /// Filtered noise with a level given as a function of time. `apart` is how
    /// much the sides differ.
    fn noise(&mut self, filters: &[(Shape, f64, f64)], level: f64, apart: f64, seconds: f64, shape: impl Fn(f64) -> f64) {
        self.room(seconds);
        let r = self.h.rate;
        let mut f: Vec<Svf> = filters.iter().map(|(s, hz, q)| Svf::new(*s, r, hz.min(r * 0.45), *q, 0.)).collect();
        for i in 0..(seconds * r) as usize {
            let (a, b, c) = (self.dice.both(), self.dice.both(), self.dice.both());
            let mut y = [(a * (1. - apart) + b * apart) as f32, (a * (1. - apart) + c * apart) as f32];
            f.iter_mut().for_each(|f| y = f.frame(y));
            let g = (level * shape(i as f64 / r)) as f32;
            self.out[i] = [self.out[i][0] + g * y[0], self.out[i][1] + g * y[1]];
        }
    }
    /// Ringing parts as (Hz, level, seconds to fall by 60 dB).
    fn ring(&mut self, parts: &[(f64, f64, f64)], tuned: bool) {
        let longest = parts.iter().map(|p| p.2).fold(0., f64::max) * self.h.decay;
        self.room(longest * 1.2 + 0.01);
        let k = if tuned { self.h.tune } else { 1. };
        for (hz, level, t) in parts {
            mode(&mut self.out, self.h.rate, hz * k, [*level, *level], 6.9 / (t * self.h.decay), 0.);
        }
    }
    /// Many unrelated partials, as in a plate of bronze. High up there are so
    /// many that they blur into noise. `wash` is the share of that noise.
    fn metal(&mut self, count: usize, (lo, hi, body): (f64, f64, f64), long: f64, short: f64, wash: f64) {
        self.room(long * self.h.decay * 1.1);
        let (bright, decay, tune) = (self.h.bright, self.h.decay, self.h.tune.sqrt());
        let curve = |x: f64| (-0.16 * x * x).exp() * 10f64.powf(bright * x * 0.25);
        let time = |hz: f64| (short + (long - short) * (-(hz / lo).log2() * 0.55).exp()) * decay;
        let blur = |hz: f64| wash * crate::dsp::ease((hz / 700.).log2() / 2.4);
        let count = 2 * count;
        for _ in 0..count {
            let hz = lo * (hi / lo).powf(self.dice.unit().powf(0.75));
            let level = 0.7 * curve((hz / body).log2()) * (0.35 + self.dice.unit()) * (1. - blur(hz)).sqrt();
            let t = time(hz) * (0.7 + 0.6 * self.dice.unit());
            let side = 0.55 * self.dice.both();
            let phase = self.dice.unit() * TAU;
            mode(&mut self.out, self.h.rate, hz * tune, [level * (1. - side), level * (1. + side)], 6.9 / t, phase);
        }
        let bands = ((hi / lo).log2() * 2.).round().max(1.);
        for k in 0..bands as usize {
            let hz = lo * (hi / lo).powf((k as f64 + 0.5) / bands);
            // As strong as the partials it stands for, whatever the width.
            let white = (0.35 * hz / self.h.rate).sqrt() * 0.75;
            let level = 0.45 * curve((hz / body).log2()) * (count as f64 / bands * blur(hz)).sqrt() / white;
            let t = time(hz);
            if level > 0. {
                self.noise(&[(Shape::BandPass, hz * tune, 2.4)], level, 0.6, t * 1.1, move |s| (-6.9 * s / t).exp() * (s / 0.0008).min(1.));
            }
        }
    }
    /// Every partial as a small crowd, so none of them whistles.
    fn ping(&mut self, parts: &[(f64, f64, f64)]) {
        let crowd: Vec<_> = parts
            .iter()
            .flat_map(|p| [-0.031, -0.012, 0., 0.017, 0.036].map(|by| (*p, by)))
            .map(|((hz, level, tau), by)| (hz * (1. + by + 0.006 * self.dice.both()), level * 0.45, tau * (0.75 + 0.5 * self.dice.unit())))
            .collect();
        self.ring(&crowd, true);
    }
    /// Six square waves that do not fit together, the metal of old drum machines.
    fn squares(&mut self, tune: f64, tau: f64, level: f64) {
        const HZ: [f64; 6] = [205.3, 304.4, 369.6, 522.7, 540., 800.];
        let r = self.h.rate;
        let tau = tau * self.h.decay;
        let seconds = tau * 7.;
        self.room(seconds);
        let mut top = Slope::new(true, r, 7200. * 2f64.powf(self.h.bright * 0.6), 24.);
        let mut mid = Svf::new(Shape::BandPass, r, 10400., 1.1, 0.);
        for i in 0..(seconds * r) as usize {
            let t = i as f64 / r;
            let mut y = 0.;
            for (k, hz) in HZ.iter().enumerate() {
                let hz = hz * tune * self.h.tune;
                let p = (hz * t + k as f64 * 0.17).fract();
                let step = hz / r;
                // Corners rounded over one step keep mirrored tones away.
                let soft = |p: f64| {
                    if p < step {
                        let x = p / step;
                        2. * x - x * x - 1.
                    } else if p > 1. - step {
                        let x = (p - 1.) / step;
                        x * x + 2. * x + 1.
                    } else {
                        0.
                    }
                };
                y += if p < 0.5 { 1. } else { -1. } + soft(p) - soft((p + 0.5).fract());
            }
            let z = top.step(0, y);
            let z = (z + 0.8 * mid.step(0, z)) * level * (-t / tau).exp() * (t / 0.0003).min(1.);
            self.out[i] = [self.out[i][0] + z as f32, self.out[i][1] + z as f32];
        }
    }
    fn drive(&mut self, amount: f64) {
        let top = audio::peak(&self.out);
        if top > 0. {
            let k = (amount / top) as f32;
            self.out.iter_mut().for_each(|s| *s = s.map(|v| (v * k).tanh()));
        }
    }
    fn piece(&mut self, name: &str, second: bool) {
        let (kind, f, b, d) = (self.h.kind, self.h.force, self.h.bright, self.h.decay);
        let analog = matches!(kind, "808" | "909" | "trap");
        let fall = |tau: f64| move |t: f64| (-t / tau).exp();
        // Second notes of the same kind are a little higher.
        if second {
            self.h.tune *= 1.13;
        }
        match name {
            "kick" => self.kick(),
            "snare" => self.snare(),
            "hat" | "pedal-hat" | "open-hat" => {
                let tau = match name {
                    "hat" => 0.028,
                    "pedal-hat" => 0.05,
                    _ => 0.24,
                } * if kind == "trap" { 0.8 } else { 1. };
                if matches!(kind, "808" | "trap") {
                    self.squares(if kind == "trap" { 1.25 } else { 1. }, tau, 1.);
                    self.noise(&[(Shape::HighPass, 9000., 0.7)], 0.5, 0.3, tau * d * 6., fall(tau * d * 0.8));
                } else {
                    let t = tau * if name == "open-hat" { 5.5 } else { 4. };
                    self.metal(70, (2600., 16500., 8600.), t, t * 0.55, 0.85);
                    let level = if kind == "909" { 26. } else { 14. };
                    self.noise(&[(Shape::HighPass, 6500. * 2f64.powf(b), 0.8)], level, 0.35, tau * d * 6., fall(tau * d * 0.85));
                    let tap = 9. * f;
                    self.noise(&[(Shape::BandPass, 4200., 0.9)], tap, 0., 0.02, fall(0.0025));
                }
            }
            "crash" => {
                self.metal(190, (260., 17000., 4800.), 5., 2.3, 0.85);
                self.noise(&[(Shape::HighPass, 3000., 0.7)], 26., 0.5, 1.6 * d, |t| (-t / (0.26 * d)).exp() * (t / 0.004).min(1.));
            }
            "splash" => {
                self.metal(130, (700., 17000., 6000.), 0.95, 0.35, 0.85);
                self.noise(&[(Shape::HighPass, 4000., 0.7)], 18., 0.5, 0.6 * d, fall(0.09 * d));
            }
            "china" => {
                self.metal(150, (220., 15000., 2700.), 1.5, 0.5, 0.9);
                self.noise(&[(Shape::BandPass, 3200., 0.5)], 34., 0.5, 0.9 * d, |t| (-t / (0.13 * d)).exp() * (1. + 0.4 * (TAU * 61. * t).sin()));
            }
            "ride" => {
                self.metal(110, (380., 15000., 5200.), 3.4, 1.4, 0.8);
                audio::scale(&mut self.out, 0.45);
                self.ping(&[(2960., 7., 0.35), (4310., 5., 0.28), (5480., 4., 0.22), (7350., 2.5, 0.15)]);
                self.noise(&[(Shape::BandPass, 5200., 0.8)], 30. * f, 0., 0.02, fall(0.002));
            }
            "ride-bell" => {
                self.metal(60, (400., 14000., 5000.), 2.2, 0.8, 0.6);
                audio::scale(&mut self.out, 0.25);
                self.ring(&[(587., 5., 1.8), (1046., 7., 1.6), (1568., 5., 1.3), (2217., 6., 1.1), (3270., 4., 0.8), (4560., 3., 0.6)], true);
            }
            "tom-high" | "tom-mid" | "tom-low" => {
                let hz = match name {
                    "tom-high" => 172.,
                    "tom-mid" => 122.,
                    _ => 84.,
                };
                let long = if matches!(kind, "808" | "trap") { 0.21 } else { 0.15 };
                let long = long * (120f64 / hz).powf(0.3);
                self.skin(Skin { hz, drop: [(hz * 0.32, 0.035), (hz * 0.9, 0.004)], decay: long, level: 1. });
                if !analog {
                    self.skin(Skin { hz: hz * 1.58, drop: [(hz * 0.3, 0.02), (0., 1.)], decay: long * 0.42, level: 0.36 });
                    self.skin(Skin { hz: hz * 2.26, drop: [(hz * 0.3, 0.015), (0., 1.)], decay: long * 0.25, level: 0.17 });
                }
                self.noise(&[(Shape::BandPass, 2300. * 2f64.powf(b), 0.7)], 2.8 * f, 0.1, 0.05, fall(0.006));
                self.noise(&[(Shape::LowPass, 900., 0.7)], 0.5, 0.2, 0.12 * d, fall(0.02 * d));
            }
            "clap" => {
                let hz = 1150. * self.h.tune * 2f64.powf(b * 0.5);
                let late = [0., 0.0105, 0.0215].map(|t| t * (1. + 0.08 * self.dice.both()));
                let tail = if kind == "trap" { 0.055 } else { 0.085 } * d;
                let shape = move |t: f64| {
                    late.iter().filter(|l| t >= **l).map(|l| (-(t - l) / 0.0045).exp()).sum::<f64>() + if t > 0.029 { 0.75 * (-(t - 0.029) / tail).exp() } else { 0. }
                };
                self.noise(&[(Shape::BandPass, hz, 1.3)], 2.2, 0.45, 0.04 + 7. * tail, shape);
                self.noise(&[(Shape::HighPass, 2100., 0.7), (Shape::LowPass, 9000., 0.6)], 0.32, 0.6, 0.04 + 7. * tail, shape);
            }
            "snap" => {
                self.noise(&[(Shape::BandPass, 2350. * self.h.tune, 3.2)], 3., 0.1, 0.1, |t| (-t / 0.006).exp() + 0.5 * (-(t - 0.013).abs() / 0.003).exp());
                self.ring(&[(1720., 0.5, 0.03), (2450., 0.4, 0.024)], true);
                self.noise(&[(Shape::BandPass, 1900., 0.8)], 0.25, 0.8, 0.3 * d, fall(0.045 * d));
            }
            "rim" => {
                if analog {
                    self.ring(&[(1667., 1., 0.034), (455., 0.7, 0.03)], true);
                } else {
                    self.ring(&[(412., 0.9, 0.05), (835., 0.8, 0.04), (1720., 1., 0.03), (2950., 0.5, 0.018)], true);
                }
                self.noise(&[(Shape::BandPass, 3600., 0.8)], 1.6 * f, 0.1, 0.02, fall(0.0018));
            }
            "sticks" => self.ring(&[(1230., 0.8, 0.03), (2480., 1., 0.022), (4120., 0.5, 0.013)], true),
            "click" => self.ring(&[(1000. * if second { 1.33 } else { 1. }, 1., 0.05), (2000., 0.3, 0.03)], true),
            "cowbell" => {
                let r = self.h.rate;
                self.room(0.6 * d);
                let mut band = Svf::new(Shape::BandPass, r, 1050., 0.9, 0.);
                let k = self.h.tune;
                for i in 0..(0.55 * d * r) as usize {
                    let t = i as f64 / r;
                    // Odd overtones as far as they are heard.
                    let y: f64 = [(541.3, 1.), (802.6, 0.9)]
                        .iter()
                        .map(|(hz, a)| (0..9).map(|m| (2 * m + 1) as f64).map(|m| a * (TAU * hz * k * m * t).sin() / m).sum::<f64>())
                        .sum();
                    let g = 0.65 * (-t / 0.018).exp() + 0.35 * (-t / (0.09 * d)).exp();
                    let z = (band.step(0, y) * g) as f32;
                    self.out[i] = [self.out[i][0] + z, self.out[i][1] + z];
                }
            }
            "agogo" => self.ring(&[(955., 1., 0.35), (1610., 0.6, 0.3), (2480., 0.7, 0.24), (3890., 0.35, 0.15)], true),
            "triangle" => {
                self.ring(&[(1185., 0.12, 2.2), (2460., 0.4, 2.4), (4110., 1., 2.1), (5560., 0.8, 1.7), (6880., 0.7, 1.4), (8990., 0.4, 0.9), (11240., 0.25, 0.6)], true)
            }
            "clave" => self.ring(&[(2490., 1., 0.075), (5020., 0.12, 0.03)], true),
            "woodblock" => self.ring(&[(905., 1., 0.07), (1830., 0.45, 0.045), (2790., 0.2, 0.03)], true),
            "bongo-high" | "bongo-low" | "conga-high" | "conga-low" | "conga-mute" | "timbale-high" | "timbale-low" => {
                let (hz, t, slap) = match name {
                    "bongo-high" => (415., 0.05, 1.),
                    "bongo-low" => (298., 0.07, 0.7),
                    "conga-high" => (246., 0.11, 0.5),
                    "conga-low" => (178., 0.16, 0.35),
                    "conga-mute" => (252., 0.028, 1.1),
                    "timbale-high" => (440., 0.12, 1.2),
                    _ => (318., 0.15, 1.),
                };
                self.skin(Skin { hz, drop: [(hz * 0.1, 0.02), (hz * 0.35, 0.003)], decay: t, level: 1. });
                self.skin(Skin { hz: hz * 1.72, drop: [(0., 1.); 2], decay: t * 0.4, level: 0.3 });
                self.skin(Skin { hz: hz * 2.38, drop: [(0., 1.); 2], decay: t * 0.28, level: 0.2 });
                self.noise(&[(Shape::BandPass, hz * 7., 0.9)], slap * (0.4 + f), 0.1, 0.04, fall(0.004));
            }
            "shaker" | "maracas" => {
                let (rise, tau) = if name == "shaker" { (0.022, 0.026) } else { (0.006, 0.014) };
                // Grains hit the wall a little unevenly.
                let mut grain = Dice::new(self.h.seed ^ 0x51);
                let bumps: Vec<f64> = (0..400).map(|_| 0.35 + 1.3 * grain.unit().powi(3)).collect();
                self.noise(&[(Shape::BandPass, 7200. * self.h.tune, 0.9), (Shape::HighPass, 3500., 0.7)], 1., 0.2, 0.05 + tau * d * 7., move |t| {
                    let e = if t < rise { (t / rise).powi(2) } else { (-(t - rise) / (tau * d)).exp() };
                    e * bumps[(t / 0.0016) as usize % 400]
                });
            }
            "tambourine" => {
                for k in 0..5 {
                    let at = 0.0035 * k as f64 * (0.6 + self.dice.unit());
                    let mut own = Make { h: Hit { decay: d * 0.9, ..self.h }, dice: Dice::new(self.h.seed ^ (k + 90)), out: Vec::new() };
                    own.metal(16, (5200., 15500., 9000.), 0.19, 0.09, 0.25);
                    let start = (at * self.h.rate) as isize;
                    self.room(at + own.out.len() as f64 / self.h.rate + 0.01);
                    audio::add(&mut self.out, &own.out, start, (1. - 0.12 * k as f64) as f32);
                }
                self.noise(&[(Shape::HighPass, 7000., 0.7)], 5., 0.3, 0.25 * d, fall(0.03 * d));
                self.noise(&[(Shape::BandPass, 900., 0.8)], 5., 0., 0.05, fall(0.006));
            }
            "cajon-bass" => {
                self.skin(Skin { hz: 51., drop: [(116., 0.018), (160., 0.0015)], decay: 0.092, level: 1. });
                self.ring(&[(108., 0.35, 0.16), (196., 0.22, 0.1), (331., 0.13, 0.06)], true);
                self.noise(&[(Shape::LowPass, 1500. * 2f64.powf(b), 0.7)], 1.6 * f, 0.1, 0.06, fall(0.007));
            }
            "cajon-slap" | "cajon-tip" => {
                let soft = if name == "cajon-tip" { 0.45 } else { 1. };
                self.ring(&[(221., 0.5 * soft, 0.09), (408., 0.7, 0.075), (693., 0.6, 0.05), (1185., 0.55, 0.035), (2060., 0.3, 0.02)], true);
                // Wires behind the plate rattle after the hit.
                self.noise(&[(Shape::BandPass, 4300. * 2f64.powf(b), 0.55)], 1.5 * soft, 0.35, 0.5 * d, |t| 0.75 * (-t / 0.012).exp() + 0.3 * (-t / (0.055 * d)).exp());
                self.noise(&[(Shape::BandPass, 1500., 0.7)], 1.8 * f * soft, 0.05, 0.03, fall(0.003));
            }
            _ => unreachable!("{name} has no sound"),
        }
    }
    fn kick(&mut self) {
        let (f, b, d) = (self.h.force, self.h.bright, self.h.decay);
        // End frequency, slow drop, fast drop, decay, click, its frequency, drive.
        let (hz, slow, quick, decay, click, at, drive) = match self.h.kind {
            "rock" => (55., (72., 0.017), (260., 0.0022), 0.1, 2.6, 3600., 1.5),
            "jazz" => (67., (34., 0.02), (90., 0.003), 0.15, 0.7, 1700., 0.8),
            "808" => (47., (26., 0.012), (150., 0.0018), 0.36, 0.12, 2400., 0.85),
            "909" => (49., (175., 0.0115), (420., 0.0018), 0.13, 1.3, 4200., 1.7),
            "trap" => (43., (125., 0.013), (330., 0.002), 0.34, 1.1, 4200., 2.2),
            "lofi" => (56., (58., 0.019), (120., 0.003), 0.1, 1.1, 1500., 1.9),
            _ => (53., (60., 0.018), (190., 0.0025), 0.105, 1.7, 2900., 1.),
        };
        self.skin(Skin { hz, drop: [slow, quick], decay, level: 1. });
        if !matches!(self.h.kind, "808" | "909" | "trap") {
            self.skin(Skin { hz: hz * 1.63, drop: [(slow.0 * 0.6, slow.1), (0., 1.)], decay: decay * 0.45, level: 0.22 });
            self.noise(&[(Shape::LowPass, 420., 0.7)], 0.6, 0.15, 0.1 * d, |t| (-t / (0.016 * d)).exp());
        }
        self.drive(drive);
        // The beater comes after the overload, so it stays clear.
        let at = at * 2f64.powf(b * 1.2);
        self.noise(&[(Shape::BandPass, at, 0.75)], click * (0.35 + 0.9 * f), 0.05, 0.05, |t| (-t / 0.0032).exp());
        let r = self.h.rate;
        for (i, s) in self.out.iter_mut().take((0.02 * r) as usize).enumerate() {
            let t = i as f64 / r;
            let y = (0.32 * click * f * (TAU * at * 0.42 * t).sin() * (-t / 0.0024).exp()) as f32;
            *s = [s[0] + y, s[1] + y];
        }
    }
    fn snare(&mut self) {
        let (f, b, d) = (self.h.force, self.h.bright, self.h.decay);
        // Skin, its decay, level of the wires, their two decays, low and high end.
        let (hz, decay, wires, quick, slow, low, high) = match self.h.kind {
            "rock" => (172., 0.062, 2.5, 0.034, 0.12, 900., 9500.),
            "jazz" => (212., 0.055, 1.7, 0.03, 0.095, 1300., 10500.),
            "808" => (178., 0.05, 0.8, 0.06, 0.07, 1300., 12000.),
            "909" => (187., 0.045, 2., 0.045, 0.1, 900., 9000.),
            "trap" => (236., 0.034, 2.2, 0.035, 0.07, 1500., 13500.),
            "lofi" => (180., 0.06, 2., 0.03, 0.085, 800., 4300.),
            _ => (189., 0.058, 2.2, 0.031, 0.105, 1000., 10500.),
        };
        self.skin(Skin { hz, drop: [(hz * 0.22, 0.011), (hz * 0.9, 0.0016)], decay, level: 0.8 });
        self.skin(Skin { hz: hz * 1.74, drop: [(hz * 0.2, 0.008), (0., 1.)], decay: decay * 0.62, level: 0.5 });
        if !matches!(self.h.kind, "808" | "909" | "trap") {
            for (m, t, l) in [(1.36, 0.6, 0.2), (2.31, 0.42, 0.2), (3.18, 0.3, 0.12), (4.62, 0.22, 0.08)] {
                self.skin(Skin { hz: hz * m, drop: [(0., 1.); 2], decay: decay * t, level: l });
            }
        }
        let tilt = 2f64.powf(b * 1.1);
        let (quick, slow) = (quick * d, slow * d);
        // Soft hits barely move the wires.
        let wires = wires * (0.35 + 0.8 * f);
        self.noise(&[(Shape::HighPass, low * tilt, 0.7), (Shape::LowPass, high * tilt, 0.65)], wires, 0.3, 7. * slow, move |t| {
            (0.62 * (-t / quick).exp() + 0.38 * (-t / slow).exp()) * (t / 0.0012).min(1.)
        });
        self.noise(&[(Shape::BandPass, 700., 0.6)], 0.8 * wires, 0.2, 0.2 * d, move |t| (-t / (0.022 * d)).exp());
        self.noise(&[(Shape::BandPass, 5200. * tilt, 0.6)], 1.5 * f, 0.05, 0.02, |t| (-t / 0.0018).exp());
        self.drive(if self.h.kind == "lofi" { 1.7 } else { 0.9 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustfft::{FftPlanner, num_complex::Complex32};
    fn hit(note: i32, kind: &str, force: f64, seed: u64) -> Vec<Frame> {
        play(note, &Hit { rate: 48000., kind, tune: 1., decay: 1., bright: 0., force, width: 0.7, pan: None, seed })
    }
    /// Frequency below which half of the energy lies.
    fn middle(x: &[Frame]) -> f64 {
        let mut b: Vec<Complex32> = x.iter().map(|s| Complex32::new(s[0] + s[1], 0.)).collect();
        b.resize(1 << 18, Complex32::default());
        FftPlanner::new().plan_fft_forward(b.len()).process(&mut b);
        let all: f32 = b[..1 << 17].iter().map(|v| v.norm_sqr()).sum();
        let mut sum = 0.;
        let k = b
            .iter()
            .position(|v| {
                sum += v.norm_sqr();
                sum > all / 2.
            })
            .unwrap();
        k as f64 * 48000. / b.len() as f64
    }
    #[test]
    fn every_piece_of_every_kit_sounds_and_ends() {
        for kind in ["acoustic", "rock", "jazz", "808", "909", "trap", "lofi"] {
            for p in &PIECES {
                let x = hit(p.notes[0] as i32, kind, 1., 1);
                let top = dsp::db(audio::peak(&x)) * 2.;
                assert!((top - p.level).abs() < 4.1, "{kind} {}: peak {top}", p.name);
                assert!(x.iter().flatten().all(|v| v.is_finite()) && x.len() < 48000 * 6, "{kind} {}", p.name);
                assert!(x[0][0].abs() < 0.1 && x.last().unwrap()[0].abs() < 1e-3, "{kind} {} ends at {:?}", p.name, x.last());
                let quiet = hit(p.notes[0] as i32, kind, 0.4, 1);
                assert!(audio::peak(&quiet) < 0.4 * audio::peak(&x), "{kind} {}", p.name);
            }
        }
    }
    #[test]
    fn drums_lie_where_they_belong() {
        for kind in ["acoustic", "808", "909"] {
            let at = |n: i32| middle(&hit(n, kind, 0.9, 3));
            assert!(at(36) < 110., "{kind} kick {}", at(36));
            assert!((150.0..4000.).contains(&at(38)), "{kind} snare {}", at(38));
            assert!(at(42) > 5000., "{kind} hat {}", at(42));
            assert!(at(41) < at(48), "{kind} toms");
        }
    }
    #[test]
    fn names_are_understood() {
        assert_eq!([note("Kick"), note("hi-hat"), note("open hat"), note("bd"), note("spoon")], [Some(36), Some(42), Some(46), Some(36), None]);
        assert!(changes(&serde_json::json!({"snare": {"gain": -2, "tune": 3}})).is_ok());
        assert!(format!("{}", changes(&serde_json::json!({"snaer": {}})).unwrap_err()).contains("snare"));
        assert!(changes(&serde_json::json!({"snare": {"gian": -2}})).is_err());
        let two = [hit(38, "acoustic", 0.9, 1), hit(38, "acoustic", 0.9, 2)];
        assert!(two[0] != two[1] && two[0] == hit(38, "acoustic", 0.9, 1));
    }
}
