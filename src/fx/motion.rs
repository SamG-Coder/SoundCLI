//! Movement: chorus, flanger, phaser, tremolo, vibrato and rhythmic gates.
use super::{Effect, no_tail};
use crate::{
    dsp,
    filter::{Line, Split, pace},
    music::notation::rhythm,
    param::{Values, choice, num, text, time},
};
use anyhow::Result;
use serde_json::Value;
use std::f64::consts::TAU;

pub const LIST: &[Effect] = &[
    Effect {
        name: "chorus",
        group: "movement",
        about: "Several slightly detuned copies, for warmth and width",
        params: &[
            num("depth", "ms", 0.05, 12., 2.4, "How far the copies wander"),
            time("time", 0.05, 60., "1.4 s", "Length of one movement"),
            num("voices", "", 1., 6., 3., "Number of copies on each side"),
            num("mix", "", 0., 1., 0.4, "Share of the copies"),
        ],
        tail: |_| 0.05,
        run: |j, v, x| {
            let depth = v.num("depth") * j.hz() / 1000.;
            let base = (0.007 * j.hz()).max(depth + 4.);
            let step = TAU / (v.num("time") * j.hz());
            let n = v.num("voices").round();
            let (dry, wet) = share(v.num("mix"));
            let mut lines = [0, 1].map(|_| Line::new((base + depth) as usize + 8));
            for (i, s) in x.iter_mut().enumerate() {
                for c in 0..2 {
                    lines[c].push(s[c]);
                    let mut y = 0f32;
                    for k in 0..n as usize {
                        // Every copy has its own pace and starting point.
                        let p = i as f64 * step * (1. + 0.17 * k as f64) + TAU * (k as f64 / n + 0.25 * c as f64);
                        y += lines[c].read(base * (1. + 0.23 * k as f64 / n) + depth * 0.5 * p.sin());
                    }
                    s[c] = dry * s[c] + wet * y / (n as f32).sqrt();
                }
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "flanger",
        group: "movement",
        about: "One very short moving delay fed back into itself, for a jet-like sweep",
        params: &[
            num("depth", "ms", 0.1, 12., 3., "Longest delay"),
            time("time", 0.05, 120., "2 bars", "Length of one sweep"),
            num("feedback", "", -0.95, 0.95, 0.5, "Strength of the ringing. Negative sounds hollow"),
            num("mix", "", 0., 1., 0.5, "Share of the moving copy"),
        ],
        tail: |_| 0.2,
        run: |j, v, x| {
            let depth = v.num("depth") * j.hz() / 1000.;
            let step = TAU / (v.num("time") * j.hz());
            let (fb, mix) = (v.num("feedback") as f32, v.num("mix") as f32);
            let mut lines = [0, 1].map(|_| Line::new(depth as usize + 8));
            for (i, s) in x.iter_mut().enumerate() {
                for c in 0..2 {
                    let p = 0.5 - 0.5 * (i as f64 * step + 0.6 * c as f64).cos();
                    let y = lines[c].read(1. + 0.0002 * j.hz() + depth * p);
                    lines[c].push(s[c] + fb * y);
                    s[c] += mix * (y - 0.3 * s[c]);
                }
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "phaser",
        group: "movement",
        about: "Moving notches, softer than a flanger",
        params: &[
            num("low", "Hz", 50., 5000., 300., "Lowest notch"),
            num("high", "Hz", 100., 16000., 3000., "Highest notch"),
            time("time", 0.05, 120., "2 bars", "Length of one movement"),
            num("stages", "", 2., 12., 6., "More stages give more notches"),
            num("feedback", "", 0., 0.9, 0.4, "Sharpness"),
            num("mix", "", 0., 1., 0.5, "Share of the shifted copy. 0.5 has the deepest notches"),
        ],
        tail: |_| 0.1,
        run: |j, v, x| {
            let n = (v.num("stages") / 2.).round() as usize * 2;
            let (lo, hi, fb, mix) = (v.num("low"), v.num("high"), v.num("feedback"), v.num("mix"));
            let step = TAU / (v.num("time") * j.hz());
            let mut z = [vec![0f64; n], vec![0f64; n]];
            let mut last = [0f64; 2];
            let mut g = [0f64; 2];
            for (i, s) in x.iter_mut().enumerate() {
                for c in 0..2 {
                    if i % 16 == 0 {
                        let p = 0.5 - 0.5 * (i as f64 * step + 0.5 * c as f64).cos();
                        let t = (std::f64::consts::PI * (lo * (hi / lo).powf(p) / j.hz()).min(0.45)).tan();
                        g[c] = (t - 1.) / (t + 1.);
                    }
                    let mut y = s[c] as f64 + fb * last[c];
                    for d in &mut z[c] {
                        let o = g[c] * y + *d;
                        *d = y - g[c] * o;
                        y = o;
                    }
                    last[c] = y;
                    s[c] = (s[c] as f64 * (1. - mix) + y * mix) as f32;
                }
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "tremolo",
        group: "movement",
        about: "Regular changes of volume",
        params: &[
            time("time", 0.01, 60., "1/8", "Length of one pulse"),
            num("depth", "", 0., 1., 0.6, "Strength"),
            choice("shape", &["sine", "triangle", "square", "saw"], "Course of each pulse"),
            num("offset", "", 0., 1., 0., "Shift between left and right. 0.5 makes them take turns"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let (span, depth, shape, offset) = (v.num("time") * j.hz(), v.num("depth"), v.word("shape").to_owned(), v.num("offset"));
            let k = pace(j.hz(), 1.2);
            let mut smooth = [1f64; 2];
            for (i, s) in x.iter_mut().enumerate() {
                for c in 0..2 {
                    let p = (i as f64 / span + offset * c as f64).fract();
                    let low = match shape.as_str() {
                        "square" => f64::from(p >= 0.5),
                        "triangle" => 1. - (2. * p - 1.).abs(),
                        "saw" => p,
                        _ => 0.5 - 0.5 * (TAU * p).cos(),
                    };
                    let g = 1. - depth * low;
                    smooth[c] += (g - smooth[c]) * if i == 0 { 1. } else { k };
                    s[c] *= smooth[c] as f32;
                }
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "auto-pan",
        group: "movement",
        about: "Wander between left and right",
        params: &[time("time", 0.02, 240., "2 bars", "Length of one round trip"), num("depth", "", 0., 1., 0.7, "How far to the sides")],
        tail: no_tail,
        run: |j, v, x| {
            for (i, part) in x.chunks_mut(32).enumerate() {
                super::stereo::pan(part, v.num("depth") * (TAU * i as f64 * 32. / j.hz() / v.num("time")).sin());
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "vibrato",
        group: "movement",
        about: "Regular changes of pitch",
        params: &[time("time", 0.02, 10., "180 ms", "Length of one wave"), num("depth", "cents", 0., 400., 25., "How far the pitch bends to each side")],
        tail: |_| 0.05,
        run: |j, v, x| {
            // A delay that moves by a sine bends the pitch by its slope.
            let w = TAU / v.num("time");
            let a = (2f64.powf(v.num("depth") / 1200.) - 1.) / w * j.hz();
            let mut lines = [0, 1].map(|_| Line::new(2 * a as usize + 8));
            for (i, s) in x.iter_mut().enumerate() {
                let t = i as f64 / j.hz();
                let d = 1. + a * (1. - (w * t).cos() * (t / 0.02).min(1.));
                for c in 0..2 {
                    lines[c].push(s[c]);
                    s[c] = lines[c].read(d);
                }
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "rotary",
        group: "movement",
        about: "A turning loudspeaker as used with organs",
        params: &[choice("speed", &["slow", "fast"], "Turning speed"), num("mix", "", 0., 1., 1., "Share of the turning sound")],
        tail: |_| 0.05,
        run: |j, v, x| {
            let fast = v.word("speed") == "fast";
            let (horn, drum) = if fast { (6.7, 5.7) } else { (0.8, 0.67) };
            let mix = v.num("mix") as f32;
            let bands = Split::new(j.hz(), &[800.]).bands(x);
            let mut lines = [0, 1].map(|_| Line::new(j.ms(3.) + 8));
            let far = 0.00045 * j.hz();
            for (i, s) in x.iter_mut().enumerate() {
                let t = i as f64 / j.hz();
                for (b, (rate, depth)) in [(drum, 0.25), (horn, 0.45)].into_iter().enumerate() {
                    lines[b].push(0.5 * (bands[b][i][0] + bands[b][i][1]));
                    for c in 0..2 {
                        // Two microphones a quarter turn apart hear it come and go.
                        let a = TAU * rate * t + c as f64 * TAU / 4.;
                        let y = lines[b].read(2. + far * (1. - a.cos())) * (1.22 - depth * (0.5 - 0.5 * a.cos())) as f32;
                        s[c] = if b == 0 { s[c] * (1. - mix) + mix * y } else { s[c] + mix * y };
                    }
                }
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "ring",
        group: "movement",
        about: "Multiply with a tone, for bells and robots",
        params: &[num("freq", "Hz", 0.5, 12000., 440., "The tone")],
        tail: no_tail,
        run: |j, v, x| {
            let w = TAU * v.num("freq") / j.hz();
            x.iter_mut().enumerate().for_each(|(i, s)| {
                let g = (w * i as f64).sin() as f32 * std::f32::consts::SQRT_2;
                *s = [s[0] * g, s[1] * g];
            });
            Ok(Value::Null)
        },
    },
    Effect {
        name: "chopper",
        group: "movement",
        about: "Open and close in a rhythm written as text",
        params: &[
            text("pattern", "x plays, . is silent, such as \"x.xx.xx.\". Usually \"x.\""),
            time("step", 0.01, 10., "1/16", "Length of one letter"),
            num("depth", "dB", 1., 100., 60., "How quiet the silent steps are"),
            num("smooth", "ms", 0.2, 100., 4., "Softness of the edges"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let steps: Vec<f64> = rhythm(v.text("pattern").unwrap_or("x."))?.iter().map(|s| s.0).collect();
            let (span, low, k) = (v.num("step") * j.hz(), dsp::gain(-v.num("depth")), pace(j.hz(), v.num("smooth") / 2.));
            let mut g = if steps[0] > 0. { 1. } else { low };
            for (i, s) in x.iter_mut().enumerate() {
                let want = if steps[(i as f64 / span) as usize % steps.len()] > 0. { 1. } else { low };
                g += (want - g) * k;
                *s = [s[0] * g as f32, s[1] * g as f32];
            }
            Ok(Value::Null)
        },
    },
];
/// Find mistakes before any work starts.
pub fn check(v: &Values) -> Result<()> {
    v.text("pattern").map_or(Ok(()), |p| rhythm(p).map(|_| ()))
}
/// Gains for the dry and the added sound that keep the total power.
pub fn share(mix: f64) -> (f32, f32) {
    let a = mix * std::f64::consts::FRAC_PI_2;
    if mix >= 1. { (0., 1.) } else { (a.cos() as f32, a.sin() as f32) }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{RATE, level, noise, play};
    use crate::audio::tests::sine;
    #[test]
    fn movement_follows_its_time() {
        let x = sine(1000., RATE, 2., 0.3);
        let (y, _) = play("tremolo time=0.5 depth=1", &x);
        assert!(level(&y[11700..12300]) < level(&x) - 35. && (level(&y[23700..24300]) - level(&x)).abs() < 0.2);
        let (y, _) = play(r#"chopper pattern="x..." step="1/8" depth=80"#, &x);
        assert!((level(&y[1000..11000]) - level(&x)).abs() < 0.3 && level(&y[14000..46000]) < -60.);
        // The pitch bends by the depth in cents: count zero crossings.
        let (y, _) = play("vibrato time=1 depth=100", &x);
        let hz = |a: usize| y[a..a + 4800].windows(2).filter(|w| w[0][0] <= 0. && w[1][0] > 0.).count() as f64 * 10.;
        let (up, down) = (hz(48000 + 36000 - 2400), hz(48000 + 12000 - 2400));
        assert!((up / 1000. - 1.0595).abs() < 0.012 && (down / 1000. - 0.9405).abs() < 0.012, "{up} {down}");
    }
    #[test]
    fn copies_keep_the_level() {
        let x: Vec<_> = noise(3., 0.1).iter().map(|v| [v[0]; 2]).collect();
        for c in ["chorus", "phaser", "rotary", "flanger", "ring", "auto-pan"] {
            let d = level(&play(c, &x).0) - level(&x);
            assert!(d.abs() < 3.5, "{c} {d}");
        }
    }
}
