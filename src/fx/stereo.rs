//! Position and width.
use super::{Effect, no_tail};
use crate::{
    dsp::{self, Frame},
    filter::Slope,
    param::{curve, num},
};
use rayon::prelude::*;
use serde_json::{Value, json};

pub const LIST: &[Effect] = &[
    Effect {
        name: "width",
        group: "stereo",
        about: "Narrow or widen the difference between left and right",
        params: &[curve("amount", "", 0., 3., 1., "0 is mono, 1 leaves it, 2 doubles the sides"), num("above", "Hz", 0., 5000., 0., "Change only what lies above")],
        tail: no_tail,
        run: |j, v, x| {
            let mut cut = (v.num("above") > 0.).then(|| Slope::new(true, j.hz(), v.num("above"), 12.));
            let mut w = v.curve("amount").walk();
            for (i, part) in x.chunks_mut(64).enumerate() {
                let k = w.at(i as f64 * 64. / j.hz()) as f32 - 1.;
                for s in part {
                    let side = 0.5 * (s[0] - s[1]);
                    let extra = k * cut.as_mut().map_or(side, |f| f.step(0, side as f64) as f32);
                    *s = [s[0] + extra, s[1] - extra];
                }
            }
            Ok(json!({"correlation": dsp::r(correlation(x), 2)}))
        },
    },
    Effect {
        name: "pan",
        group: "stereo",
        about: "Move the sound between left and right. Nothing on the far side is lost",
        params: &[curve("position", "", -1., 1., 0., "-1 is left, 1 is right")],
        tail: no_tail,
        run: |j, v, x| {
            let mut w = v.curve("position").walk();
            for (i, part) in x.chunks_mut(32).enumerate() {
                pan(part, w.at(i as f64 * 32. / j.hz()));
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "mono-bass",
        group: "stereo",
        about: "Bring everything below a frequency to the centre, for firm bass on every loudspeaker",
        params: &[num("freq", "Hz", 30., 500., 120., "Below this the sound becomes mono")],
        tail: no_tail,
        run: |j, v, x| {
            let mut f = Slope::new(true, j.hz(), v.num("freq"), 24.);
            for s in x.iter_mut() {
                let (m, d) = (0.5 * (s[0] + s[1]), f.step(0, 0.5 * (s[0] - s[1]) as f64) as f32);
                *s = [m + d, m - d];
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "widen",
        group: "stereo",
        about: "Give a narrow or mono sound width. Played in mono it is exactly as before",
        params: &[num("amount", "", 0., 1., 0.4, "Strength"), num("above", "Hz", 50., 5000., 250., "Leave everything below in the centre")],
        tail: no_tail,
        run: |j, v, x| {
            // The new side signal is the centre with its phases scattered.
            let mut lines: Vec<(Vec<f32>, usize, f32)> =
                [(1.31, 0.62), (2.97, -0.58), (5.23, 0.55), (8.39, -0.5)].map(|(ms, g)| (vec![0f32; j.ms(ms).max(1)], 0, g)).into();
            let mut f = Slope::new(true, j.hz(), v.num("above"), 12.);
            let k = v.num("amount") as f32;
            for s in x.iter_mut() {
                let mut y = 0.5 * (s[0] + s[1]);
                for (d, at, g) in &mut lines {
                    let old = d[*at];
                    let new = y - *g * old;
                    d[*at] = new;
                    *at = (*at + 1) % d.len();
                    y = old + *g * new;
                }
                let side = k * f.step(0, y as f64) as f32;
                *s = [s[0] + side, s[1] - side];
            }
            Ok(json!({"correlation": dsp::r(correlation(x), 2)}))
        },
    },
];
/// Constant power for a centred sound, and the far side folds over.
pub fn pan(x: &mut [Frame], position: f64) {
    if position == 0. {
        return;
    }
    let a = position.abs().min(1.) * std::f64::consts::FRAC_PI_2;
    let (far, over) = (a.cos(), a.sin());
    let near = (2. - far * far).sqrt() - over;
    let (far, over, near) = (far as f32, over as f32, near as f32);
    let right = position > 0.;
    for s in x {
        let (f, n) = if right { (s[0], s[1]) } else { (s[1], s[0]) };
        let (f, n) = (f * far, n * near + f * over);
        *s = if right { [f, n] } else { [n, f] };
    }
}
pub fn correlation(x: &[Frame]) -> f64 {
    let (ab, aa, bb) =
        x.par_iter().map(|v| ((v[0] * v[1]) as f64, (v[0] * v[0]) as f64, (v[1] * v[1]) as f64)).reduce(|| (0., 0., 0.), |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2));
    if aa * bb > 0. { ab / (aa * bb).sqrt() } else { 1. }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{RATE, level, noise, play};
    use super::*;
    use crate::audio::tests::sine;
    #[test]
    fn width_pan_and_mono_bass() {
        let x = noise(2., 0.1);
        assert!(correlation(&play("width amount=0", &x).0) > 0.999 && correlation(&play("width amount=2", &x).0) < -0.5);
        let m = sine(500., RATE, 1., 0.2);
        for p in [-1., -0.4, 0.3, 1.] {
            let (y, _) = play(&format!("pan position={p}"), &m);
            assert!((level(&y) - level(&m)).abs() < 0.01, "{p}");
        }
        let (y, _) = play("pan position=-1", &x);
        assert!(y.iter().all(|v| v[1].abs() < 1e-6) && level(&y) > level(&x) - 3.);
        let low: Vec<Frame> = sine(50., RATE, 1., 0.2).iter().map(|v| [v[0], -v[0]]).collect();
        assert!(level(&play("mono-bass freq=150", &low).0) < level(&low) - 35.);
    }
    #[test]
    fn widened_sound_folds_back_to_what_it_was() {
        let x: Vec<Frame> = noise(2., 0.1).iter().map(|v| [v[0]; 2]).collect();
        let (y, n) = play("widen amount=0.8", &x);
        assert!(n[0]["correlation"].as_f64().unwrap() < 0.4, "{n:?}");
        for (a, b) in x.iter().zip(&y) {
            assert!((a[0] - 0.5 * (b[0] + b[1])).abs() < 1e-5);
        }
    }
}
