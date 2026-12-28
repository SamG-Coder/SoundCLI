//! Strings and bars set ringing: guitars, basses, pianos, harps, mallets and
//! bells. Every partial is a decaying oscillator, so the pitch is exact and
//! nothing is recorded.
use super::{Instrument, Note};
use crate::{
    dsp::Frame,
    filter::{Dice, Shape, Svf},
    music::theory::hz,
    param::{Values, choice, num},
};
use std::f64::consts::{PI, TAU};

pub const LIST: &[Instrument] = &[
    Instrument {
        name: "pluck",
        group: "strings",
        about: "Plucked strings",
        params: &[
            choice("kind", &["steel", "nylon", "electric", "bass", "muted", "harp", "koto"], "Kind of string"),
            num("bright", "", 0., 1., 0.5, "From soft finger to hard pick"),
            num("ring", "", 0.05, 4., 1., "How long the string sounds"),
            num("release", "ms", 5., 5000., 90., "Time to silence when the hand stops the string"),
        ],
        play: pluck,
    },
    Instrument {
        name: "piano",
        group: "keys",
        about: "Piano with felt hammers, three strings per note and a soundboard",
        params: &[
            choice("kind", &["grand", "felt", "upright", "honky-tonk"], "Kind of piano"),
            num("bright", "", 0., 1., 0.5, "Hardness of the hammers"),
            num("release", "ms", 20., 10000., 220., "Time to silence after the key"),
        ],
        play: piano,
    },
    Instrument {
        name: "mallet",
        group: "keys",
        about: "Bars and bells",
        params: &[
            choice(
                "kind",
                &["marimba", "vibraphone", "glockenspiel", "xylophone", "kalimba", "music-box", "steel-drum", "tubular", "church", "glass"],
                "Kind of bar or bell",
            ),
            num("hard", "", 0., 1., 0.5, "Hardness of the mallet"),
            num("ring", "", 0.05, 4., 1., "How long it sounds"),
        ],
        play: mallet,
    },
];

/// Add a decaying sine. Stops when it can no longer be heard.
pub fn mode(out: &mut [Frame], rate: f64, hz: f64, gain: [f64; 2], decay: f64, phase: f64) {
    if hz >= rate * 0.42 || hz > 17500. || gain[0].abs().max(gain[1].abs()) < 2e-6 {
        return;
    }
    let w = TAU * hz / rate;
    let r = (-decay / rate).exp();
    let (a, b) = (2. * r * w.cos(), r * r);
    let (mut last, mut v) = ((phase - w).sin() / r, phase.sin());
    let loud = gain[0].abs().max(gain[1].abs());
    let n = (((loud * 1e6).ln().max(1.) / decay * rate) as usize).min(out.len());
    for s in &mut out[..n] {
        s[0] += (v * gain[0]) as f32;
        s[1] += (v * gain[1]) as f32;
        (last, v) = (v, a * v - b * last);
    }
}
/// Round the first moments and end the sound after the key is released.
fn shape(out: &mut [Frame], rate: f64, attack: f64, held: usize, release: f64) {
    let a = (attack * rate) as usize;
    let n = out.len();
    for (i, s) in out.iter_mut().enumerate().take(a) {
        let g = crate::dsp::ease(i as f64 / a as f64) as f32;
        *s = [s[0] * g, s[1] * g];
    }
    if held < n {
        let k = (-6.9 / (release / 1000. * rate)).exp();
        let mut g = 1f64;
        for s in &mut out[held..] {
            g *= k;
            *s = [s[0] * g as f32, s[1] * g as f32];
        }
    }
    for (i, s) in out.iter_mut().rev().enumerate().take(256) {
        let g = i as f32 / 256.;
        *s = [s[0] * g, s[1] * g];
    }
}
fn buffer(n: &Note, longest: f64, release: f64) -> (Vec<Frame>, usize) {
    let held = (n.seconds * n.rate) as usize;
    let all = ((n.seconds + release / 1000.).min(longest) * n.rate) as usize + 256;
    (vec![[0.; 2]; all], held)
}

fn pluck(v: &Values, n: &Note) -> Vec<Frame> {
    let f = hz(n.pitch);
    let kind = v.word("kind");
    // Where it is plucked, stiffness, loss, extra loss per partial and per
    // frequency, fall of the partials, contact time, noise of the pick,
    // longest time.
    let (at, stiff, loss, damp, air, fall, touch, pick, longest) = match kind {
        "nylon" => (0.255, 0.000021, 2.35, 0.022, 0.0036, 0.92, 0.0018, 0.09, 5.),
        "electric" => (0.12, 0.00005, 0.75, 0.01, 0.0012, 0.78, 0.0008, 0.12, 12.),
        "bass" => (0.23, 0.000014, 1.13, 0.012, 0.0024, 0.84, 0.002, 0.05, 9.),
        "muted" => (0.185, 0.000045, 9.4, 0.16, 0.009, 0.92, 0.0012, 0.25, 1.8),
        "harp" => (0.42, 0.00001, 1.5, 0.04, 0.0036, 1.25, 0.0025, 0.03, 7.),
        "koto" => (0.09, 0.0001, 2.6, 0.03, 0.003, 0.95, 0.0006, 0.14, 5.),
        _ => (0.158, 0.000065, 1.75, 0.012, 0.0015, 0.74, 0.0007, 0.16, 8.),
    };
    let bright = v.num("bright") - 0.5 + 0.7 * (n.force - 0.8);
    let ring = v.num("ring");
    let (mut out, held) = buffer(n, longest * ring.max(0.3), v.num("release"));
    let mut dice = Dice::new(n.seed);
    let at = at + 0.012 * dice.both();
    let fall = fall - 0.55 * bright;
    let count = ((17000. / f) as usize).clamp(6, 110);
    for k in 1..=count {
        let m = k as f64;
        let freq = f * m * ((1. + stiff * m * m) / (1. + stiff)).sqrt();
        // A string pulled aside has no partial with a node at the finger.
        let mut a = (PI * at * m).sin() / (PI * at).sin() / m.powf(fall);
        if let Some((spot, top)) = match kind {
            "electric" => Some((0.23, 3900.)),
            "bass" => Some((0.19, 2300.)),
            _ => None,
        } {
            // The pickup hears nothing where a partial stands still. Its coil
            // rings at the top of its range and lets nothing through above.
            let x = freq / top;
            a *= (PI * spot * m).sin().abs().max(0.08) * 1.4 / ((1. - x * x).powi(2) + (x / 1.3).powi(2)).sqrt();
        }
        let decay = (loss * (f / 220.).powf(0.35) + damp * (m * m - 1.) * (f / 220.).powf(0.25) + air * freq) / ring;
        let lean = 0.16 * (m * 2.4).sin();
        // Strings swing in two planes that fade at different speeds.
        mode(&mut out, n.rate, freq, [a * (1. + lean) * 0.72, a * (1. - lean) * 0.72], decay, PI * 0.5 + 0.09 * m);
        mode(&mut out, n.rate, freq * 1.0004, [a * (1. - lean) * 0.28, a * (1. + lean) * 0.28], decay * 0.42, PI * 0.5 - 0.2 * m);
    }
    if !matches!(kind, "electric" | "koto") {
        let wood = if kind == "muted" { 0.18 } else { 0.08 };
        for (hz, k, d) in [(103., 1., 53.), (193., 0.72, 64.), (371., 0.45, 72.)] {
            mode(&mut out, n.rate, hz, [wood * k; 2], d, 0.3);
        }
    }
    let mut dull = Svf::new(Shape::BandPass, n.rate, 2600. + 2200. * (bright + 0.5), 0.6, 0.);
    let count = (n.rate * 0.03) as usize;
    let k = pick * (0.6 + bright);
    for (i, s) in out.iter_mut().take(count).enumerate() {
        let y = dull.step(0, dice.both()) * k * (-(i as f64) / (0.005 * n.rate)).exp();
        *s = [s[0] + y as f32, s[1] + y as f32];
    }
    shape(&mut out, n.rate, touch, held, v.num("release"));
    out
}

fn piano(v: &Values, n: &Note) -> Vec<Frame> {
    let f = hz(n.pitch);
    let kind = v.word("kind");
    let (soft, wide, thump) = match kind {
        "felt" => (0.42, 1.2, 0.09),
        "upright" => (0.85, 2.2, 0.06),
        "honky-tonk" => (1.1, 9., 0.05),
        _ => (1., 1., 0.035),
    };
    let longest = (14. * (110. / f).powf(0.45)).clamp(0.6, 16.);
    let (mut out, held) = buffer(n, longest, v.num("release"));
    let mut dice = Dice::new(n.seed ^ (n.pitch * 8.) as u64);
    // Thick low strings and short high ones are stiffer.
    let stiff = 0.00018 * (1. + (0.09 * (n.pitch - 55.)).exp() * 0.8 + ((38. - n.pitch) * 0.08).exp() * 0.6);
    // A soft hammer stays longer on the string and takes the treble.
    let hammer = (900. + 5200. * n.force.powf(1.6) * (0.5 + v.num("bright"))) * soft * (f / 260.).powf(0.35);
    let key = ((n.pitch - 60.) / 48.).clamp(-1., 1.);
    let count = ((15000. / f) as usize).clamp(3, 44);
    for k in 1..=count {
        let m = k as f64;
        let freq = f * m * ((1. + stiff * m * m) / (1. + stiff)).sqrt();
        let a = (PI * m / 8.2).sin().abs().max(0.03) / m.powf(0.72) * (-freq / hammer).exp() * (1. + 0.25 * dice.both());
        let decay = 0.24 * (f / 110.).powf(0.72) + 0.055 * (m - 1.) * (f / 220.).powf(0.5) + 0.00011 * freq;
        let side = (0.35 * key + 0.3 * dice.both()).clamp(-0.8, 0.8);
        // Three strings lose energy together at first, then sing on slowly.
        for (cents, share, speed) in [(-0.35 * wide, 0.5, 2.9), (0.05, 0.32, 1.), (0.45 * wide, 0.18, 0.62)] {
            let p = freq * 2f64.powf(cents / 1200.);
            mode(&mut out, n.rate, p, [a * share * (1. - side), a * share * (1. + side)], decay * speed, 0.35 * m);
        }
    }
    // The key and hammer knock on wood.
    let mut wood = [Svf::new(Shape::BandPass, n.rate, 110., 1.4, 0.), Svf::new(Shape::BandPass, n.rate, 420., 1.1, 0.)];
    let k = thump * (0.4 + n.force);
    for (i, s) in out.iter_mut().take((n.rate * 0.12) as usize).enumerate() {
        let x = dice.both() * (-(i as f64) / (0.012 * n.rate)).exp();
        let y = (k * (2.2 * wood[0].step(0, x) + wood[1].step(0, x))) as f32;
        *s = [s[0] + y, s[1] + y];
    }
    shape(&mut out, n.rate, 0.0016 + 0.002 * (1. - n.force), held, v.num("release"));
    out
}

fn mallet(v: &Values, n: &Note) -> Vec<Frame> {
    let f = hz(n.pitch);
    // Partial, level, decay in seconds; damped by the hand or left ringing.
    let (list, touch, stops): (&[(f64, f64, f64)], f64, bool) = match v.word("kind") {
        "vibraphone" => (&[(1., 1., 4.2), (3.98, 0.3, 1.1), (9.9, 0.08, 0.35)], 0.002, true),
        "glockenspiel" => (&[(1., 1., 2.6), (2.756, 0.55, 1.5), (5.404, 0.32, 0.8), (8.93, 0.14, 0.4)], 0.0006, false),
        "xylophone" => (&[(1., 1., 0.32), (3., 0.5, 0.17), (6.2, 0.2, 0.08)], 0.0008, false),
        "kalimba" => (&[(1., 1., 1.3), (2.01, 0.12, 0.6), (5.4, 0.28, 0.16), (10.1, 0.08, 0.06)], 0.0015, false),
        "music-box" => (&[(1., 1., 1.9), (2.0, 0.3, 1.1), (3.01, 0.13, 0.7), (6.27, 0.22, 0.35)], 0.0007, false),
        "steel-drum" => (&[(1., 1., 0.9), (1.004, 0.4, 0.8), (2., 0.7, 0.6), (2.99, 0.34, 0.45), (4.02, 0.2, 0.3), (5.9, 0.08, 0.2)], 0.003, false),
        "tubular" => (&[(0.5, 0.18, 5.), (1., 0.7, 4.6), (1.505, 0.75, 3.8), (2.1, 0.6, 2.9), (2.71, 0.42, 2.1), (3.41, 0.27, 1.4), (4.17, 0.15, 0.9)], 0.001, false),
        "church" => (
            &[
                (0.5, 0.6, 9.),
                (1., 1., 6.5),
                (1.2, 0.8, 5.),
                (1.5, 0.45, 4.),
                (2., 0.9, 3.4),
                (2.51, 0.32, 2.1),
                (2.66, 0.3, 1.9),
                (3.01, 0.4, 1.6),
                (4.15, 0.28, 1.),
                (5.43, 0.16, 0.7),
            ],
            0.0012,
            false,
        ),
        "glass" => (&[(1., 1., 3.2), (2.32, 0.35, 2.2), (4.25, 0.2, 1.3), (6.63, 0.09, 0.8)], 0.012, false),
        _ => (&[(1., 1., 0.75), (3.93, 0.32, 0.22), (9.2, 0.1, 0.07)], 0.0022, false),
    };
    let ring = v.num("ring");
    let hard = v.num("hard") - 0.5 + 0.8 * (n.force - 0.8);
    let longest = list.iter().map(|m| m.2).fold(0., f64::max) * ring * 1.6 * (440. / f).powf(0.3);
    let own = Note { seconds: if stops { n.seconds } else { n.seconds.max(longest) }, ..*n };
    let release = if stops { 350. } else { 900. };
    let (mut out, held) = buffer(&own, longest, release);
    let mut dice = Dice::new(n.seed);
    for (i, (p, a, t)) in list.iter().enumerate() {
        let a = a * (0.55 * hard * i as f64).exp();
        let side = 0.35 * (i as f64 * 1.7).sin();
        let decay = 6.9 / (t * ring * (440. / f).powf(0.3) * 2.2);
        mode(&mut out, n.rate, f * p, [a * (1. - side), a * (1. + side)], decay, 0.);
    }
    let mut knock = Svf::new(Shape::BandPass, n.rate, (f * 2.5).clamp(500., 6000.), 0.9, 0.);
    for (i, s) in out.iter_mut().take((n.rate * 0.02) as usize).enumerate() {
        let y = (knock.step(0, dice.both()) * 0.25 * (0.6 + hard) * (-(i as f64) / (0.0025 * n.rate)).exp()) as f32;
        *s = [s[0] + y, s[1] + y];
    }
    shape(&mut out, n.rate, touch, held, release);
    if v.word("kind") == "vibraphone" {
        // Turning discs open and close the pipes.
        for (i, s) in out.iter_mut().enumerate() {
            let g = 0.86 + 0.14 * (TAU * 5.2 * i as f64 / n.rate).cos();
            *s = [s[0] * g as f32, s[1] * g as f32];
        }
    }
    out
}
