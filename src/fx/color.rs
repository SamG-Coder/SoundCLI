//! Colour: saturation, overtones, crushed sound and an amplifier.
use super::{Effect, Job, loudness, no_tail, restore};
use crate::{
    audio,
    dsp::{self, Frame},
    filter::{Follow, OnePole, Shape, Slope, Svf},
    param::{choice, flag, num},
};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::sync::OnceLock;

pub const LIST: &[Effect] = &[
    Effect {
        name: "saturate",
        group: "colour",
        about: "Add overtones and density, from a hint of tape to fuzz. The loudness stays as it was",
        params: &[
            choice("kind", &["tape", "tube", "soft", "hard", "fuzz", "fold"], "Character"),
            num("drive", "dB", -24., 48., 3., "How far the loudest parts are pushed into the curve. 0 just touches it"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let dry = x.clone();
            saturate(x, j, v.word("kind"), v.num("drive"));
            Ok(json!({"overtonesDb": dsp::r(added(&dry, x), 1)}))
        },
    },
    Effect {
        name: "exciter",
        group: "colour",
        about: "Create new overtones above a frequency, for air and presence that an equaliser cannot find",
        params: &[
            num("freq", "Hz", 500., 12000., 4000., "Where the new overtones start"),
            num("amount", "dB", -40., 6., -16., "Their level, counted from the band they come from"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let hz = v.num("freq");
            let mut band = x.clone();
            Slope::new(true, j.hz(), hz * 0.6, 12.).run(&mut band);
            let level = audio::power(&band);
            let mut extra = band.clone();
            saturate(&mut extra, j, "tube", 9.);
            let fit = slope(&band, &extra);
            extra.par_iter_mut().zip(&band).for_each(|(e, b)| *e = [e[0] - fit * b[0], e[1] - fit * b[1]]);
            Slope::new(true, j.hz(), hz, 24.).run(&mut extra);
            let got = audio::power(&extra);
            if got > 0. && level > 0. {
                let g = (level / got).sqrt().min(1000.) * dsp::gain(v.num("amount"));
                audio::add(x, &extra, 0, g as f32);
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "bitcrush",
        group: "colour",
        about: "Coarse steps and a low sample rate, like early digital machines",
        params: &[num("bits", "", 1., 24., 8., "Size of the steps"), num("rate", "Hz", 200., 96000., 12000., "Sample rate to imitate")],
        tail: no_tail,
        run: |j, v, x| {
            let steps = 2f32.powf(v.num("bits") as f32 - 1.);
            let pace = v.num("rate") / j.hz();
            let (mut at, mut held) = (1f64, [0f32; 2]);
            for s in x.iter_mut() {
                at += pace;
                if at >= 1. {
                    at = if pace >= 1. { 0. } else { at - 1. };
                    held = s.map(|v| (v * steps).round() / steps);
                }
                *s = held;
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "sub",
        group: "colour",
        about: "Add a tone one octave below the bass",
        params: &[
            num("amount", "dB", -40., 12., -9., "Level of the new octave, counted from the bass it follows"),
            num("freq", "Hz", 50., 300., 110., "Follow the sound below this"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let hz = v.num("freq");
            let mut low = Slope::new(false, j.hz(), hz, 24.);
            let mut cut = Slope::new(true, j.hz(), 28., 12.);
            let mut out = Slope::new(false, j.hz(), hz * 0.75, 24.);
            let (mut side, mut last, mut env) = (1., 0., Follow::new(j.hz(), 5., 60., 0.));
            let g = dsp::gain(v.num("amount")) * 1.6;
            for s in x.iter_mut() {
                let b = cut.step(0, low.step(0, 0.5 * (s[0] + s[1]) as f64));
                let e = env.step(b.abs());
                // Turn over once per wave, but not on noise around zero.
                if b > 0. && last <= 0. && e > 1e-5 {
                    side = -side;
                }
                last = b;
                let y = (out.step(0, b * side) * g) as f32;
                *s = [s[0] + y, s[1] + y];
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "amp",
        group: "colour",
        about: "Guitar amplifier with tone controls and loudspeaker",
        params: &[
            num("drive", "dB", -12., 60., 18., "From clean to heavy"),
            num("bass", "dB", -15., 15., 0., "Below 150 Hz"),
            num("middle", "dB", -15., 15., 0., "Around 650 Hz"),
            num("treble", "dB", -15., 15., 0., "Above 2.5 kHz"),
            flag("speaker", true, "Include the loudspeaker"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let before = loudness(x, j.rate);
            let r = j.hz();
            Slope::new(true, r, 90. + v.num("drive").max(0.) * 2., 12.).run(x);
            Svf::new(Shape::Bell, r, 800., 0.6, v.num("drive").clamp(0., 40.) * 0.12).run(x);
            shape(x, v.num("drive") * 0.65, |v| (v + 0.18).tanh() - 0.178_f32);
            Svf::new(Shape::Bell, r, 420., 0.7, -2.5).run(x);
            shape(x, v.num("drive") * 0.45, |v| v / (1. + v.abs().powf(2.2)).powf(1. / 2.2));
            Svf::new(Shape::LowShelf, r, 150., 0.7, v.num("bass")).run(x);
            Svf::new(Shape::Bell, r, 650., 0.8, v.num("middle")).run(x);
            Svf::new(Shape::HighShelf, r, 2500., 0.7, v.num("treble")).run(x);
            if v.flag("speaker") {
                Slope::new(true, r, 75., 12.).run(x);
                Svf::new(Shape::Bell, r, 110., 1.4, 3.).run(x);
                Svf::new(Shape::Bell, r, 2800., 1.2, 3.5).run(x);
                Slope::new(false, r, 4900., 24.).run(x);
            }
            centre(x, r);
            restore(x, j.rate, before);
            Ok(Value::Null)
        },
    },
];

fn centre(x: &mut [Frame], rate: f64) {
    let mut f = OnePole::new(rate, 8.);
    x.iter_mut().for_each(|s| *s = [f.high(0, s[0] as f64) as f32, f.high(1, s[1] as f64) as f32]);
}
fn saturate(x: &mut Vec<Frame>, j: &Job, kind: &str, drive: f64) {
    let before = loudness(x, j.rate);
    let r = j.hz();
    match kind {
        "tape" => {
            // Tape gives in earlier at the top and the bottom.
            Svf::new(Shape::HighShelf, r, 5000., 0.6, 5.).run(x);
            shape(x, drive, |v| v / (1. + v.abs().powf(1.8)).powf(1. / 1.8));
            Svf::new(Shape::HighShelf, r, 5000., 0.6, -5.).run(x);
            Svf::new(Shape::Bell, r, 75., 0.8, 0.8).run(x);
        }
        "tube" => {
            shape(x, drive, |v| if v >= 0. { v.tanh() } else { (0.55 * v).tanh() / 0.55 * (1. - 0.12 * (v.abs() / (1. + v.abs()))) });
            centre(x, r);
        }
        "hard" => shape(x, drive, |v| v.clamp(-1., 1.)),
        "fuzz" => {
            shape(x, drive + 12., |v| {
                let a = 1. - (-1.6 * v.abs()).exp();
                if v >= 0. { a } else { -0.72 * a.powf(0.8) }
            });
            centre(x, r);
        }
        "fold" => shape(x, drive, |v| (v * std::f32::consts::FRAC_PI_2).sin()),
        _ => shape(x, drive, f32::tanh),
    }
    restore(x, j.rate, before);
}
/// Push the loudest parts to `drive` dB over the knee of a curve, at four
/// times the sample rate so new overtones do not fold back.
fn shape(x: &mut [Frame], drive: f64, f: impl Fn(f32) -> f32 + Sync) {
    let some: Vec<f32> = x.iter().step_by(7).map(|s| s[0].abs().max(s[1].abs())).collect();
    let top = dsp::percentile(&some, 0.998);
    if top < 1e-7 {
        return;
    }
    let g = (dsp::gain(drive) / top) as f32;
    let back = (top / dsp::gain(drive.max(0.))) as f32;
    oversampled(x, |v| f(v * g) * back.max(1e-9));
}
const PHASES: usize = 4;
const TAPS: usize = 32;
fn table() -> &'static [[f32; TAPS]; PHASES] {
    static T: OnceLock<[[f32; TAPS]; PHASES]> = OnceLock::new();
    T.get_or_init(|| {
        std::array::from_fn(|p| {
            let h: [f64; TAPS] = std::array::from_fn(|i| {
                let t = i as f64 - 15. - p as f64 / PHASES as f64;
                let a = std::f64::consts::PI * t * 0.94;
                (if a.abs() < 1e-9 { 1. } else { a.sin() / a }) * dsp::kaiser(t / 16., 8.)
            });
            let s: f64 = h.iter().sum();
            h.map(|v| (v / s) as f32)
        })
    })
}
pub fn oversampled(x: &mut [Frame], f: impl Fn(f32) -> f32 + Sync) {
    const BLOCK: usize = 8192;
    let t = table();
    let src = x.to_vec();
    let read = |i: isize| if i >= 0 && (i as usize) < src.len() { src[i as usize] } else { [0.; 2] };
    x.par_chunks_mut(BLOCK).enumerate().for_each(|(c, out)| {
        let start = (c * BLOCK) as isize - 16;
        let n = out.len() + 33;
        let input: Vec<Frame> = (0..(n + TAPS) as isize).map(|k| read(start - 15 + k)).collect();
        // Four points from each frame up to the next.
        let mut up = vec![[0f32; 2]; n * PHASES];
        for i in 0..n {
            for (p, h) in t.iter().enumerate() {
                let mut y = [0f32; 2];
                for (w, s) in h.iter().zip(&input[i..i + TAPS]) {
                    y[0] += w * s[0];
                    y[1] += w * s[1];
                }
                up[i * PHASES + p] = [f(y[0]), f(y[1])];
            }
        }
        for (i, o) in out.iter_mut().enumerate() {
            // The same low pass, read at every fourth point.
            let mut y = [0f32; 2];
            let at = (i + 16) * PHASES;
            for (p, h) in t.iter().enumerate() {
                for (k, w) in h.iter().enumerate() {
                    // Tap k of phase p sits (k - 15) * 4 - p points away.
                    let q = at as isize + (15 - k as isize) * PHASES as isize + p as isize;
                    if let Some(s) = up.get(q as usize) {
                        y[0] += w * s[0];
                        y[1] += w * s[1];
                    }
                }
            }
            *o = y.map(|v| v / PHASES as f32);
        }
    });
}
/// Gain that turns `a` into the nearest copy of `b`.
fn slope(a: &[Frame], b: &[Frame]) -> f32 {
    let (ab, aa) =
        a.par_iter().zip(b).map(|(a, b)| ((a[0] * b[0] + a[1] * b[1]) as f64, (a[0] * a[0] + a[1] * a[1]) as f64)).reduce(|| (0., 0.), |x, y| (x.0 + y.0, x.1 + y.1));
    if aa > 0. { (ab / aa) as f32 } else { 0. }
}
/// Level of what is new in `b`, counted from its whole, in dB.
fn added(a: &[Frame], b: &[Frame]) -> f64 {
    let g = slope(a, b);
    let rest: f64 = a.par_iter().zip(b).map(|(a, b)| ((b[0] - g * a[0]).powi(2) + (b[1] - g * a[1]).powi(2)) as f64).sum();
    let all: f64 = b.par_iter().map(|b| (b[0] * b[0] + b[1] * b[1]) as f64).sum();
    if all > 0. { dsp::db(rest / all) } else { dsp::FLOOR }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{RATE, level, play};
    use super::*;
    use crate::audio::tests::sine;
    fn tone(x: &[Frame], hz: f64) -> f64 {
        super::super::tests::tone(&x[24000..72000], hz)
    }
    #[test]
    fn oversampling_changes_nothing_by_itself() {
        let x = sine(9000., RATE, 1., 0.5);
        let mut y = x.clone();
        oversampled(&mut y, |v| v);
        let e: f64 = x.iter().zip(&y).skip(100).take(47000).map(|(a, b)| ((a[0] - b[0]) as f64).powi(2)).sum::<f64>() / 47000.;
        assert!(dsp::db(e) < -75., "{}", dsp::db(e));
    }
    #[test]
    fn each_character_adds_its_own_overtones() {
        let x = sine(1000., RATE, 2., 0.05);
        let show = |kind: &str, d: f64| {
            let (y, n) = play(&format!("saturate kind={kind} drive={d}"), &x);
            assert!((loudness(&y, RATE) - loudness(&x, RATE)).abs() < 0.1, "{kind}");
            let one = tone(&y, 1000.);
            (tone(&y, 2000.) - one, tone(&y, 3000.) - one, n[0]["overtonesDb"].as_f64().unwrap())
        };
        let (two, three, _) = show("soft", 6.);
        assert!(two < -70. && three > -25. && three < -10., "{two} {three}");
        assert!(show("tube", 3.).0 > -32.);
        assert!(show("tape", 0.).2 < show("tape", 12.).2 - 6.);
        // Overtones above half the sample rate do not come back mirrored.
        let (y, _) = play("saturate kind=hard drive=18", &sine(9000., RATE, 2., 0.3));
        assert!(tone(&y, 48000. - 27000. - 9000.) - tone(&y, 9000.) < -50.);
    }
    #[test]
    fn sub_and_exciter_add_where_they_should() {
        let x = sine(80., RATE, 2., 0.3);
        let (y, _) = play("sub amount=-6", &x);
        assert!(tone(&y, 40.) - tone(&x, 80.) > -12. && tone(&x, 40.) < -90., "{}", tone(&y, 40.) - tone(&x, 80.));
        let x = sine(3000., RATE, 2., 0.3);
        let (y, _) = play("exciter freq=4000 amount=-20", &x);
        assert!(tone(&y, 6000.) > tone(&x, 6000.) + 40. && (level(&y) - level(&x)).abs() < 0.3);
    }
}
