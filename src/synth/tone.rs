//! Oscillator instruments: a subtractive synthesizer, and string sections,
//! choirs, brass and flutes built from the same parts.
use super::{Instrument, Note};
use crate::{
    dsp::Frame,
    filter::{Dice, Follow, OnePole, Shape, Svf, pace},
    music::theory::hz,
    param::{Param, Values, choice, flag, num},
};
use rustfft::{FftPlanner, num_complex::Complex32};
use std::{f64::consts::TAU, sync::OnceLock};

const SIZE: usize = 4096;
/// Tables per octave, so little treble is lost between them.
const STEPS: f64 = 3.;
struct Tables {
    list: Vec<Vec<f32>>,
}
/// One wave with every overtone that fits below 20 kHz, per third octave.
fn tables(shape: usize) -> &'static Tables {
    static ALL: [OnceLock<Tables>; 3] = [const { OnceLock::new() }; 3];
    ALL[shape].get_or_init(|| {
        let mut planner = FftPlanner::new();
        let inv = planner.plan_fft_inverse(SIZE);
        let list = (0..31)
            .map(|i| {
                let top = (20000. / (20. * 2f64.powf((i + 1) as f64 / STEPS))).max(1.) as usize;
                let mut b = vec![Complex32::default(); SIZE];
                for k in 1..=top.min(SIZE / 2 - 1) {
                    let a = match shape {
                        0 => 1. / k as f64,
                        1 if k % 2 == 1 => 1.2 / k as f64,
                        2 if k % 4 == 1 => 1.27 / (k * k) as f64,
                        2 if k % 4 == 3 => -1.27 / (k * k) as f64,
                        _ => 0.,
                    } as f32
                        * std::f32::consts::FRAC_1_PI;
                    b[k] = Complex32::new(0., -a);
                    b[SIZE - k] = Complex32::new(0., a);
                }
                inv.process(&mut b);
                (0..SIZE + 3).map(|i| b[(i + SIZE - 1) % SIZE].re).collect()
            })
            .collect();
        Tables { list }
    })
}
/// Read a wave at a phase from 0 to 1.
#[inline]
fn wave(t: &[f32], phase: f64) -> f32 {
    let p = phase * SIZE as f64;
    let i = p as usize;
    let f = (p - i as f64) as f32;
    let (a, b, c, d) = (t[i], t[i + 1], t[i + 2], t[i + 3]);
    let (m, n) = (0.5 * (c - a), 0.5 * (d - b));
    ((2. * (b - c) + m + n) * f + 3. * (c - b) - 2. * m - n) * f * f + m * f + b
}
fn table(shape: usize, hz: f64) -> &'static [f32] {
    let t = tables(shape);
    let i = ((hz.max(20.) / 20.).log2() * STEPS) as usize;
    &t.list[i.min(t.list.len() - 1)]
}

/// Attack, decay, sustain and release with curved ends.
pub struct Adsr {
    v: f64,
    rise: f64,
    fall: f64,
    hold: f64,
    end: f64,
    up: bool,
}
impl Adsr {
    /// Times in ms at a sample rate.
    pub fn new(rate: f64, a: f64, d: f64, s: f64, r: f64) -> Self {
        Self { v: 0., rise: pace(rate, a * 0.62), fall: pace(rate, d / 3.5), hold: s, end: pace(rate, r / 6.9), up: true }
    }
    #[inline]
    pub fn step(&mut self, held: bool) -> f64 {
        if !held {
            self.v -= self.v * self.end;
        } else if self.up {
            // Aim above the top so the attack ends at a finite time.
            self.v += (1.25 - self.v) * self.rise;
            if self.v >= 1. {
                (self.v, self.up) = (1., false);
            }
        } else {
            self.v += (self.hold - self.v) * self.fall;
        }
        self.v
    }
}

const ATTACK: Param = num("attack", "ms", 0.1, 20000., 5., "Time to full level");
const DECAY: Param = num("decay", "ms", 1., 60000., 400., "Time to fall to the held level");
const SUSTAIN: Param = num("sustain", "", 0., 1., 0.7, "Level while the note is held");
const RELEASE: Param = num("release", "ms", 1., 60000., 200., "Time to silence after the note");
const VIBRATO: Param = num("vibrato", "cents", 0., 200., 0., "Depth of the vibrato");
const SPEED: Param = num("vibrato-speed", "Hz", 0.1, 20., 5.4, "Speed of the vibrato");
const VOICES: Param = num("voices", "", 1., 16., 1., "Copies per note, slightly apart in pitch");
const DETUNE: Param = num("detune", "cents", 0., 100., 12., "Distance between the outer copies");
const SPREAD: Param = num("spread", "", 0., 1., 0.6, "Width of the copies");

pub const LIST: &[Instrument] = &[
    Instrument {
        name: "synth",
        group: "synth",
        about: "Subtractive synthesizer: waves, filter and envelopes",
        params: &[
            choice("wave", &["saw", "square", "triangle", "sine", "pulse"], "Shape of the wave"),
            num("width", "", 0.02, 0.98, 0.25, "Width of the pulse wave"),
            VOICES,
            DETUNE,
            SPREAD,
            num("sub", "dB", -60., 6., -60., "Level of a sine one octave below"),
            num("noise", "dB", -60., 6., -60., "Level of added noise"),
            choice("filter", &["low-pass", "high-pass", "band-pass"], "Kind of filter"),
            num("cutoff", "Hz", 20., 20000., 8000., "Corner of the filter at middle C"),
            num("resonance", "", 0.3, 20., 0.8, "Emphasis at the corner"),
            num("sweep", "octaves", -8., 8., 0., "How far the filter opens with each note"),
            num("sweep-time", "ms", 1., 20000., 300., "Time for the filter to return"),
            num("follow", "", 0., 1., 0.5, "How much the filter follows the pitch"),
            ATTACK,
            DECAY,
            SUSTAIN,
            RELEASE,
            num("punch", "semitones", -48., 48., 0., "Start this far away in pitch and fall to the note within 40 ms"),
            num("drive", "dB", 0., 36., 0., "Overload inside the filter"),
            VIBRATO,
            SPEED,
            num("glide", "ms", 0., 2000., 0., "Slide from the note before"),
            flag("mono", false, "One note at a time, each ending the one before"),
        ],
        play: synth,
    },
    Instrument {
        name: "strings",
        group: "orchestral",
        about: "String section with bow noise and living vibrato",
        params: &[
            num("players", "", 1., 16., 8., "Size of the section"),
            num("attack", "ms", 5., 5000., 160., "Time to full level. Below 60 sounds like short strokes"),
            num("release", "ms", 20., 10000., 380., "Time to silence"),
            num("bright", "", 0., 1., 0.5, "From dark to brilliant"),
            num("vibrato", "cents", 0., 80., 14., "Depth of the vibrato"),
            SPREAD,
        ],
        play: strings,
    },
    Instrument {
        name: "choir",
        group: "orchestral",
        about: "Singing voices on one vowel",
        params: &[
            choice("vowel", &["ah", "oh", "oo", "eh", "ee"], "The vowel"),
            num("singers", "", 1., 16., 8., "Size of the choir"),
            num("attack", "ms", 5., 5000., 220., "Time to full level"),
            num("release", "ms", 20., 10000., 500., "Time to silence"),
            num("vibrato", "cents", 0., 80., 18., "Depth of the vibrato"),
            SPREAD,
        ],
        play: choir,
    },
    Instrument {
        name: "brass",
        group: "orchestral",
        about: "Brass section that brightens as it swells",
        params: &[
            num("players", "", 1., 12., 3., "Size of the section"),
            num("attack", "ms", 5., 3000., 55., "Time to full level"),
            num("release", "ms", 20., 5000., 160., "Time to silence"),
            num("bright", "", 0., 1., 0.6, "From mellow to blaring"),
            SPREAD,
        ],
        play: brass,
    },
    Instrument {
        name: "flute",
        group: "orchestral",
        about: "Flute with breath",
        params: &[
            num("breath", "", 0., 1., 0.35, "Share of air in the tone"),
            num("attack", "ms", 5., 2000., 60., "Time to full level"),
            num("release", "ms", 20., 5000., 180., "Time to silence"),
            num("vibrato", "cents", 0., 80., 16., "Depth of the vibrato, which arrives late"),
        ],
        play: flute,
    },
];

fn frames(n: &Note, release: f64) -> (usize, usize) {
    let held = (n.seconds * n.rate) as usize;
    (held, held + (release / 1000. * n.rate) as usize + 64)
}
fn synth(v: &Values, n: &Note) -> Vec<Frame> {
    let r = n.rate;
    let (held, count) = frames(n, v.num("release"));
    let kind = v.word("wave");
    let voices = v.num("voices").round() as usize;
    let (detune, spread, width) = (v.num("detune"), v.num("spread"), v.num("width"));
    let mut dice = Dice::new(n.seed);
    let level = |name: &str| if v.num(name) <= -60. { 0. } else { crate::dsp::gain(v.num(name)) as f32 };
    let (sub, noise) = (level("sub"), level("noise"));
    let set: Vec<(f64, f32, f32)> = (0..voices)
        .map(|i| {
            let p = if voices == 1 { 0. } else { 2. * i as f64 / (voices - 1) as f64 - 1. };
            // Alternate sides, so neighbours in pitch stand apart.
            let side = p * spread * if i % 2 == 0 { 1. } else { -1. };
            let a = (side + 1.) * std::f64::consts::FRAC_PI_4;
            (2f64.powf(p * detune * 0.5 / 1200.), a.cos() as f32 * 1.414, a.sin() as f32 * 1.414)
        })
        .collect();
    let mut phase: Vec<f64> = (0..voices).map(|i| if i == 0 && voices == 1 { 0. } else { dice.unit() }).collect();
    let (mut low, scale) = (0f64, 1. / (voices as f32).sqrt());
    let shape = match v.word("filter") {
        "high-pass" => Shape::HighPass,
        "band-pass" => Shape::BandPass,
        _ => Shape::LowPass,
    };
    let cutoff = v.num("cutoff") * 2f64.powf(v.num("follow") * (n.pitch - 60.) / 12. + 1.4 * (n.force - 0.8));
    let (q, sweep) = (v.num("resonance"), v.num("sweep") * (0.4 + 0.75 * n.force));
    let mut f = [Svf::new(shape, r, cutoff, q, 0.), Svf::new(shape, r, cutoff, 0.6, 0.)];
    let mut open = Adsr::new(r / 16., 1., v.num("sweep-time"), 0., v.num("sweep-time"));
    let mut env = Adsr::new(r, v.num("attack"), v.num("decay"), v.num("sustain"), v.num("release"));
    let drive = crate::dsp::gain(v.num("drive")) as f32;
    let (from, glide) = (n.from.unwrap_or(n.pitch), v.num("glide") / 1000.);
    let (depth, speed, punch) = (v.num("vibrato"), v.num("vibrato-speed"), v.num("punch"));
    let mut out = Vec::with_capacity(count);
    let mut step = vec![0f64; voices];
    let mut t: &[f32] = &[];
    let (mut base, mut air) = (0., OnePole::new(r, 9000.));
    for i in 0..count {
        if i % 16 == 0 {
            let s = i as f64 / r;
            let mut p = n.pitch;
            if glide > 0. {
                p += (from - n.pitch) * (-s / glide * 4.).exp();
            }
            if punch != 0. {
                p += punch * (-s / 0.011).exp();
            }
            if depth > 0. {
                p += depth / 100. * (TAU * speed * s).sin() * (s / 0.35).min(1.);
            }
            base = hz(p);
            step.iter_mut().zip(&set).for_each(|(a, b)| *a = base * b.0 / r);
            t = match kind {
                "square" => table(1, base),
                "triangle" => table(2, base),
                _ => table(0, base),
            };
            let c = (cutoff * 2f64.powf(sweep * open.step(i < held))).clamp(20., r * 0.45);
            f[0].set(shape, r, c, q, 0.);
            f[1].set(shape, r, c, 0.6, 0.);
        }
        let mut y = [0f32; 2];
        for k in 0..voices {
            phase[k] += step[k];
            phase[k] -= phase[k].floor();
            let s = match kind {
                "sine" => (TAU * phase[k]).sin() as f32 * 0.5,
                "pulse" => 0.75 * (wave(t, phase[k]) - wave(t, (phase[k] + width).fract())),
                _ => wave(t, phase[k]),
            };
            y[0] += s * set[k].1;
            y[1] += s * set[k].2;
        }
        low = (low + 0.5 * base / r).fract();
        let extra = sub * 0.5 * (TAU * low).sin() as f32 + if noise > 0. { noise * air.low(0, dice.both()) as f32 * 0.5 } else { 0. };
        y = y.map(|s| (s * scale + extra) * drive);
        if drive > 1. {
            y = y.map(|s| (s * 1.4).tanh() / 1.4);
        }
        let e = env.step(i < held) as f32;
        f.iter_mut().for_each(|f| y = f.frame(y));
        out.push([y[0] * e, y[1] * e]);
    }
    out
}

/// A group playing the same note, each a little different.
struct Group {
    phase: Vec<f64>,
    off: Vec<(f64, f64, f64, f32, f32)>,
}
impl Group {
    fn new(n: usize, cents: f64, spread: f64, dice: &mut Dice) -> Self {
        let off = (0..n)
            .map(|i| {
                let side = if n == 1 { 0. } else { (2. * i as f64 / (n - 1) as f64 - 1.) * spread };
                let a = (side + 1.) * std::f64::consts::FRAC_PI_4;
                (dice.normal() * cents, 4.6 + 1.6 * dice.unit(), dice.unit() * TAU, a.cos() as f32 * 1.414, a.sin() as f32 * 1.414)
            })
            .collect();
        Self { phase: (0..n).map(|_| dice.unit()).collect(), off }
    }
    /// Phase steps at a time for a pitch and a depth of vibrato in cents.
    fn steps(&self, pitch: f64, s: f64, vibrato: f64, rate: f64) -> Vec<f64> {
        self.off.iter().map(|o| hz(pitch + (o.0 + vibrato * (TAU * o.1 * s + o.2).sin()) / 100.) / rate).collect()
    }
    fn sound(&mut self, step: &[f64], t: &[f32]) -> Frame {
        let mut y = [0f32; 2];
        for ((p, d), o) in self.phase.iter_mut().zip(step).zip(&self.off) {
            *p += d;
            *p -= p.floor();
            let s = wave(t, *p);
            y[0] += s * o.3;
            y[1] += s * o.4;
        }
        let g = 1. / (self.off.len() as f32).sqrt();
        [y[0] * g, y[1] * g]
    }
}
fn strings(v: &Values, n: &Note) -> Vec<Frame> {
    let r = n.rate;
    let (held, count) = frames(n, v.num("release"));
    let mut dice = Dice::new(n.seed);
    let mut g = Group::new(v.num("players") as usize, 5.5, v.num("spread"), &mut dice);
    let mut env = Adsr::new(r, v.num("attack"), 900., 0.86, v.num("release"));
    let bright = v.num("bright") + 0.5 * (n.force - 0.8);
    let cut = (2200. * 3.4f64.powf(bright)).max(hz(n.pitch) * 3.).min(16000.);
    // Wooden body with its main resonances.
    let mut body = [(290., 1.6, 3.), (530., 1.8, 2.), (1150., 1.2, -2.5), (2600., 1., 2.5)].map(|(f, q, d)| Svf::new(Shape::Bell, r, f, q, d));
    let mut low = [Svf::new(Shape::LowPass, r, cut, 0.6, 0.), Svf::new(Shape::HighPass, r, (hz(n.pitch) * 0.7).min(400.), 0.7, 0.)];
    let mut bow = Svf::new(Shape::BandPass, r, 3200., 0.7, 0.);
    let mut out = Vec::with_capacity(count);
    let (mut step, mut t): (Vec<f64>, &[f32]) = (Vec::new(), &[]);
    for i in 0..count {
        let s = i as f64 / r;
        if i % 32 == 0 {
            step = g.steps(n.pitch, s, v.num("vibrato") * (s / 0.5).min(1.), r);
            t = table(0, hz(n.pitch));
        }
        let e = env.step(i < held) as f32;
        let mut y = g.sound(&step, t);
        let air = bow.frame([dice.both() as f32, dice.both() as f32]);
        // The bow scratches most at the start.
        let k = 0.02 + 0.09 * (-s / 0.07).exp() as f32;
        y = [y[0] + k * air[0], y[1] + k * air[1]];
        low.iter_mut().chain(&mut body).for_each(|f| y = f.frame(y));
        out.push([y[0] * e, y[1] * e]);
    }
    out
}
fn choir(v: &Values, n: &Note) -> Vec<Frame> {
    let r = n.rate;
    let (held, count) = frames(n, v.num("release"));
    let mut dice = Dice::new(n.seed);
    let mut g = Group::new(v.num("singers") as usize, 7., v.num("spread"), &mut dice);
    let mut env = Adsr::new(r, v.num("attack"), 900., 0.9, v.num("release"));
    // Resonances of the mouth: frequency, level and width.
    let vowel: [(f64, f64, f64); 5] = match v.word("vowel") {
        "oh" => [(450., 0., 80.), (800., -8., 90.), (2830., -21., 120.), (3500., -24., 130.), (4950., -40., 160.)],
        "oo" => [(325., 0., 60.), (700., -14., 80.), (2700., -30., 120.), (3500., -34., 130.), (4950., -48., 160.)],
        "eh" => [(480., 0., 80.), (1750., -14., 110.), (2700., -19., 130.), (3500., -26., 140.), (4950., -40., 170.)],
        "ee" => [(290., 0., 60.), (2150., -14., 110.), (2900., -19., 130.), (3700., -24., 140.), (4950., -40., 170.)],
        _ => [(780., 0., 90.), (1180., -5., 100.), (2850., -19., 130.), (3700., -22., 140.), (4950., -36., 170.)],
    };
    // Higher singers have shorter throats.
    let size = 2f64.powf((n.pitch - 60.) / 12. * 0.13);
    let mut mouth: Vec<(Svf, f32)> = vowel
        .iter()
        .map(|(f, d, w)| (Svf::new(Shape::BandPass, r, (f * size).max(hz(n.pitch) * 0.9).min(r * 0.4), (f / w * 0.5).max(1.5), 0.), crate::dsp::gain(*d) as f32))
        .collect();
    let mut breath = Svf::new(Shape::HighPass, r, 3000., 0.7, 0.);
    let mut out = Vec::with_capacity(count);
    let (mut step, mut t): (Vec<f64>, &[f32]) = (Vec::new(), &[]);
    for i in 0..count {
        let s = i as f64 / r;
        if i % 32 == 0 {
            step = g.steps(n.pitch, s, v.num("vibrato") * (s / 0.7).min(1.), r);
            t = table(0, hz(n.pitch));
        }
        let e = env.step(i < held) as f32;
        let x = g.sound(&step, t);
        let mut y = [0.06 * x[0], 0.06 * x[1]];
        for (f, k) in &mut mouth {
            let z = f.frame(x);
            y = [y[0] + *k * z[0], y[1] + *k * z[1]];
        }
        let a = breath.frame([dice.both() as f32, dice.both() as f32]);
        out.push([(y[0] + 0.006 * a[0]) * e, (y[1] + 0.006 * a[1]) * e]);
    }
    out
}
fn brass(v: &Values, n: &Note) -> Vec<Frame> {
    let r = n.rate;
    let (held, count) = frames(n, v.num("release"));
    let mut dice = Dice::new(n.seed);
    let mut g = Group::new(v.num("players") as usize, 4., v.num("spread"), &mut dice);
    let mut env = Adsr::new(r, v.num("attack"), 500., 0.8, v.num("release"));
    let bright = v.num("bright") * (0.45 + 0.7 * n.force);
    let mut f = [Svf::new(Shape::LowPass, r, 500., 0.75, 0.), Svf::new(Shape::LowPass, r, 500., 0.6, 0.)];
    let mut bell = Svf::new(Shape::Bell, r, 1300., 0.9, 3.);
    let mut out = Vec::with_capacity(count);
    let (mut step, mut t): (Vec<f64>, &[f32]) = (Vec::new(), &[]);
    let mut e = 0.;
    for i in 0..count {
        let s = i as f64 / r;
        if i % 16 == 0 {
            // The lips slide into the note.
            let p = n.pitch - 0.5 * (-s / 0.022).exp();
            step = g.steps(p, s, 7. * (s / 0.6).min(1.), r);
            t = table(0, hz(p));
            let c = (hz(n.pitch) * (1.6 + 21. * bright * e * e)).clamp(300., r * 0.15);
            f.iter_mut().zip([(1., 0.75), (2.8, 0.6)]).for_each(|(f, (k, q))| f.set(Shape::LowPass, r, k * c, q, 0.));
        }
        e = env.step(i < held);
        let mut y = g.sound(&step, t);
        f.iter_mut().chain([&mut bell]).for_each(|f| y = f.frame(y));
        out.push([y[0] * e as f32, y[1] * e as f32]);
    }
    out
}
fn flute(v: &Values, n: &Note) -> Vec<Frame> {
    let r = n.rate;
    let (held, count) = frames(n, v.num("release"));
    let mut dice = Dice::new(n.seed);
    let mut env = Adsr::new(r, v.num("attack"), 700., 0.9, v.num("release"));
    let breath = v.num("breath");
    let base = hz(n.pitch);
    let mut tube = Svf::new(Shape::BandPass, r, base.min(r * 0.4), 14., 0.);
    let mut top = Svf::new(Shape::BandPass, r, (base * 3.).clamp(1800., 7000.), 0.8, 0.);
    let mut flutter = Follow::new(r, 20., 20., 0.);
    let (mut p, mut out) = (0f64, Vec::with_capacity(count));
    let strong = 0.5 + 0.6 * n.force;
    for i in 0..count {
        let s = i as f64 / r;
        let late = ((s - 0.25) / 0.5).clamp(0., 1.);
        let vib = (TAU * 5.1 * s).sin() * late;
        p += base * 2f64.powf((v.num("vibrato") * vib - 25. * (-s / 0.03).exp()) / 1200.) / r;
        let noise = dice.both();
        let shake = 1. + 0.05 * flutter.step(noise * 6.) + 0.06 * vib;
        let tone = (TAU * p).sin() + 0.32 * strong * (2. * TAU * p).sin() + 0.12 * strong * (3. * TAU * p + 0.4).sin() + 0.04 * (4. * TAU * p).sin();
        let chiff = 1. + 3. * (-s / 0.035).exp();
        let air = (0.55 * tube.step(0, noise) + 0.22 * top.step(0, noise)) * breath * chiff;
        let y = ((tone * 0.4 * shake + air) * env.step(i < held)) as f32;
        out.push([y, y]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp;
    #[test]
    fn waves_hold_no_overtones_above_the_limit() {
        // A saw at 5 kHz must not contain mirrored tones.
        let t = table(0, 5000.);
        let y: Vec<f32> = (0..48000).map(|i| wave(t, (i as f64 * 5000. / 48000.).fract())).collect();
        let at = |hz: f64| {
            let (mut a, mut b) = (0., 0.);
            for (i, v) in y.iter().enumerate() {
                a += *v as f64 * (TAU * hz * i as f64 / 48000.).cos();
                b += *v as f64 * (TAU * hz * i as f64 / 48000.).sin();
            }
            dsp::db(a * a + b * b) - dsp::db(48000f64.powi(2) / 4.)
        };
        assert!(at(5000.) > -12. && at(15000.) > -24.);
        for alias in [3000., 8000., 13000., 18000., 2000.] {
            assert!(at(alias) < at(5000.) - 70., "{alias}: {}", at(alias));
        }
    }
}
