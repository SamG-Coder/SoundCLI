//! Electric pianos, digital bells and organs.
use super::{Instrument, Note, tone::Adsr};
use crate::{
    dsp::Frame,
    filter::{Dice, pace},
    music::theory::hz,
    param::{Values, num, text},
};
use std::f64::consts::TAU;

pub const LIST: &[Instrument] = &[
    Instrument {
        name: "fm",
        group: "synth",
        about: "Two waves bending each other, for electric pianos, bells, glassy basses and digital sounds",
        params: &[
            num("ratio", "", 0.1, 30., 1., "Pitch of the bending wave against the note. Whole numbers sound like a string, others like a bell"),
            num("depth", "", 0., 20., 1.4, "How strongly it bends. More is brighter"),
            num("depth-time", "ms", 5., 20000., 700., "Time for the brightness to fade"),
            num("tine", "", 0., 1., 0., "Level of a second, very high pair that rings like metal"),
            num("attack", "ms", 0.1, 5000., 2., "Time to full level"),
            num("decay", "ms", 10., 60000., 2600., "Time to fall to the held level"),
            num("sustain", "", 0., 1., 0., "Level while the note is held"),
            num("release", "ms", 5., 30000., 260., "Time to silence after the note"),
            num("spread", "cents", 0., 40., 3., "Difference between left and right"),
        ],
        play: fm,
    },
    Instrument {
        name: "organ",
        group: "keys",
        about: "Organ with nine drawbars",
        params: &[
            text("drawbars", "Levels 0 to 8 of the nine pipes 16', 5 1/3', 8', 4', 2 2/3', 2', 1 3/5', 1 1/3' and 1'. Usually 888000000"),
            num("percussion", "", 0., 1., 0., "Short knock on the third overtone"),
            num("click", "", 0., 1., 0.3, "Click of the key"),
            num("attack", "ms", 0.5, 2000., 4., "Time to full level. Large values suit church organs"),
            num("release", "ms", 2., 5000., 25., "Time to silence"),
        ],
        play: organ,
    },
];
fn fm(v: &Values, n: &Note) -> Vec<Frame> {
    let r = n.rate;
    let held = (n.seconds * r) as usize;
    let fade = v.num("sustain") <= 0.001;
    let natural = if fade { (v.num("decay") * 2.4 / 1000. * r) as usize } else { usize::MAX };
    let count = held.min(natural) + (v.num("release") / 1000. * r) as usize + 64;
    let f = hz(n.pitch);
    let mut env = Adsr::new(r, v.num("attack"), v.num("decay") * 1.6, v.num("sustain"), v.num("release"));
    // High notes need less bending to stay below the limit of hearing.
    let calm = (2600. / (f * v.num("ratio"))).clamp(0.05, 1.).sqrt();
    let depth = v.num("depth") * (0.25 + n.force * 0.95) * calm;
    let (fall, tine) = (1000. / (v.num("depth-time") * r) * 2.4, v.num("tine") * n.force);
    let detune = 2f64.powf(v.num("spread") / 2400.);
    let ratio = v.num("ratio");
    let high = (f * 14.).min(9000.) / f;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let t = i as f64 / r;
        let e = env.step(i < held);
        let d = depth * (0.18 + 0.82 * (-(i as f64) * fall).exp());
        let ring = tine * (-t / 0.09).exp() * 0.28;
        let [below, middle, above] = [f / detune, f, f * detune].map(|f| {
            let p = TAU * f * t;
            ((p + d * (p * ratio).sin()).sin() * 0.5 + ring * (p * high + 0.6 * (p * 1.).sin()).sin()) * e
        });
        // One wave in the middle carries the note. Two copies alone would cancel
        // each other now and then on a single loudspeaker.
        out.push([(middle * 0.8 + below * 0.36) as f32, (middle * 0.8 + above * 0.36) as f32]);
    }
    out
}
fn organ(v: &Values, n: &Note) -> Vec<Frame> {
    let r = n.rate;
    let held = (n.seconds * r) as usize;
    let count = held + (v.num("release") / 1000. * r) as usize + 64;
    const PIPES: [f64; 9] = [0.5, 1.498, 1., 2., 2.997, 4., 5.04, 5.99, 8.];
    let bars: Vec<f64> = v
        .text("drawbars")
        .unwrap_or("888000000")
        .chars()
        .filter_map(|c| c.to_digit(10))
        .map(|d| if d == 0 { 0. } else { 10f64.powf(-3. * (8. - d.min(8) as f64) / 20.) })
        .collect();
    let f = hz(n.pitch);
    let mut dice = Dice::new(n.seed);
    let list: Vec<(f64, f64, f64)> =
        PIPES.iter().zip(&bars).filter(|(p, b)| **b > 0. && f * **p < 9000.).map(|(p, b)| (f * p * TAU / r, *b, dice.unit() * TAU)).collect();
    let scale = 0.22;
    let (up, down) = (pace(r, v.num("attack") / 3.), pace(r, v.num("release") / 6.9));
    let (knock, click) = (v.num("percussion"), v.num("click"));
    let (mut e, mut low, mut out) = (0., 0., Vec::with_capacity(count));
    for i in 0..count {
        e += if i < held { (1. - e) * up } else { -e * down };
        let t = i as f64;
        let mut y: f64 = list.iter().map(|(w, a, p)| a * (w * t + p).sin()).sum();
        if knock > 0. {
            y += knock * 1.4 * (f * 3. * TAU / r * t).sin() * (-t / (0.14 * r)).exp();
        }
        if click > 0. && (t < 0.012 * r || (i >= held && t < held as f64 + 0.006 * r)) {
            low += 0.35 * (dice.both() - low);
            y += click * 0.5 * low;
        }
        let s = (y * e * scale) as f32;
        out.push([s, s]);
    }
    out
}
