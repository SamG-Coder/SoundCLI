//! Sounds without a pitch: noise, weather, worn records, and the rises, falls
//! and impacts that join the parts of a song.
use super::{Instrument, Note, tone::Adsr};
use crate::{
    dsp::Frame,
    filter::{Dice, Follow, OnePole, Shape, Svf},
    param::{Values, choice, num},
};
use std::f64::consts::TAU;

pub const LIST: &[Instrument] = &[Instrument {
    name: "texture",
    group: "textures",
    about: "Noise, weather, record crackle and transitions. A rise or fall takes exactly as long as its note",
    params: &[
        choice("kind", &["white", "pink", "brown", "vinyl", "tape", "rain", "wind", "ocean", "riser", "fall", "impact"], "What it is"),
        num("bright", "", 0., 1., 0.5, "From dark to bright"),
        num("attack", "ms", 0.5, 20000., 20., "Time to full level"),
        num("release", "ms", 1., 30000., 200., "Time to silence"),
    ],
    play: texture,
}];

/// Noise that falls by 3 dB per octave (Kellet).
#[derive(Default)]
struct Pink([f64; 7]);
impl Pink {
    fn step(&mut self, w: f64) -> f64 {
        const K: [(f64, f64); 6] = [(0.99886, 0.0555179), (0.99332, 0.0750759), (0.969, 0.153852), (0.8665, 0.3104856), (0.55, 0.5329522), (-0.7616, -0.016898)];
        for (s, (a, b)) in self.0.iter_mut().zip(K) {
            *s = a * *s + b * w;
        }
        let y = self.0.iter().sum::<f64>() + w * 0.5362;
        self.0[6] = w * 0.115926;
        y * 0.11
    }
}
fn texture(v: &Values, n: &Note) -> Vec<Frame> {
    let r = n.rate;
    let kind = v.word("kind");
    let held = (n.seconds * r) as usize;
    let release = if kind == "impact" { v.num("release").max(2500.) } else { v.num("release") };
    let count = held + (release / 1000. * r) as usize + 64;
    let mut dice = [Dice::new(n.seed ^ 5), Dice::new(n.seed ^ 77)];
    let mut pink = [Pink::default(), Pink::default()];
    let tilt = 2f64.powf(3. * (v.num("bright") - 0.5));
    let mut env = Adsr::new(r, v.num("attack"), 1000., 1., release);
    let mut a = Svf::new(Shape::LowPass, r, 9000. * tilt, 0.7, 0.);
    let mut b = Svf::new(Shape::HighPass, r, 400., 0.7, 0.);
    let mut slow = [Follow::new(r, 400., 400., 0.); 2];
    let mut brown = [OnePole::new(r, 60. * tilt), OnePole::new(r, 60. * tilt)];
    // Drops, crackles and waves are separate events.
    let mut events: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut out: Vec<Frame> = Vec::with_capacity(count);
    let long = n.seconds.max(0.05);
    for i in 0..count {
        let t = i as f64 / r;
        let part = (t / long).min(1.);
        let w = [dice[0].both(), dice[1].both()];
        let mut y = [0f64; 2];
        match kind {
            "white" => y = w.map(|w| 0.35 * w),
            "pink" => y = [pink[0].step(w[0]), pink[1].step(w[1])],
            "brown" => y = [0, 1].map(|c| 5. * brown[c].low(0, w[c])),
            "tape" => {
                let hiss = [pink[0].step(w[0]), pink[1].step(w[1])];
                let g = 1. + 0.12 * (TAU * 0.7 * t).sin();
                y = hiss.map(|h| h * g);
                let z = b.frame(y.map(|v| v as f32));
                y = z.map(|v| v as f64);
            }
            "vinyl" | "rain" => {
                let (rate, dull) = if kind == "vinyl" { (9., 0.) } else { (420., 1.) };
                if dice[0].unit() < rate / r {
                    let loud = dice[0].unit().powi(4) * if dull > 0. { 0.5 } else { 1. } + 0.03;
                    let hz = if dull > 0. { 2200. * 2f64.powf(2.2 * dice[0].unit()) * tilt } else { 1500. * 2f64.powf(2. * dice[0].unit()) * tilt };
                    events.push((t, loud, hz.min(r * 0.4), dice[0].both()));
                }
                events.retain(|e| t - e.0 < 0.012);
                for (at, loud, hz, side) in &events {
                    let s = t - at;
                    let x = loud * (TAU * hz * s).sin() * (-s / if dull > 0. { 0.0017 } else { 0.0005 }).exp();
                    y = [y[0] + x * (1. - side * 0.8), y[1] + x * (1. + side * 0.8)];
                }
                let bed = [pink[0].step(w[0]), pink[1].step(w[1])];
                // A record turns 33 1/3 times a minute.
                let g = if dull > 0. { 0.45 } else { 0.07 + 0.02 * (TAU * t / 1.8).sin() };
                y = [y[0] + g * bed[0], y[1] + g * bed[1]];
            }
            "wind" | "ocean" => {
                let p = [pink[0].step(w[0]), pink[1].step(w[1])];
                if i % 32 == 0 {
                    let move_ = [0.13, 0.071, 0.23].iter().enumerate().map(|(k, f)| (TAU * f * t + k as f64 * 2.1 + n.seed as f64).sin()).sum::<f64>() / 3.;
                    if kind == "wind" {
                        a.set(Shape::BandPass, r, 520. * tilt * 2f64.powf(1.3 * move_), 2.4, 0.);
                    } else {
                        // Waves arrive every eight seconds or so.
                        let wave = (0.5 - 0.5 * (TAU * t / 8.3).cos()).powf(1.6);
                        a.set(Shape::LowPass, r, 350. * tilt * 2f64.powf(4. * wave), 0.7, 0.);
                        slow[0].v = 0.25 + 0.9 * wave;
                    }
                    if kind == "wind" {
                        slow[0].v = 0.7 + 0.5 * move_;
                    }
                }
                // A little of each side on the other keeps it whole in mono.
                let z = a.frame([(0.85 * p[0] + 0.15 * p[1]) as f32, (0.85 * p[1] + 0.15 * p[0]) as f32]);
                y = z.map(|v| v as f64 * slow[0].v * if kind == "wind" { 3. } else { 1.6 });
            }
            "riser" | "fall" => {
                let p = if kind == "riser" { part } else { 1. - part };
                if i % 32 == 0 {
                    let hz = 260. * tilt * 48f64.powf(p);
                    a.set(Shape::BandPass, r, hz.min(r * 0.42), 1.1 + 1.2 * p, 0.);
                }
                let wide = 0.2 + 0.8 * p;
                let m = 0.5 * (w[0] + w[1]);
                let z = a.frame([(m + wide * (w[0] - m)) as f32, (m + wide * (w[1] - m)) as f32]);
                let g = 0.9 * (0.03 + 0.97 * p * p);
                y = z.map(|v| v as f64 * g);
            }
            _ => {
                // A deep fall, a crack and a dark cloud.
                let turns = 34. * t + 62. * 0.09 * (1. - (-t / 0.09).exp());
                let deep = 0.9 * (TAU * turns).sin() * (-t / 0.7).exp();
                if i % 64 == 0 {
                    a.set(Shape::LowPass, r, (180. + 7500. * tilt * (-t / 0.16).exp()).min(r * 0.4), 0.7, 0.);
                }
                let z = a.frame([w[0] as f32, w[1] as f32]);
                let g = 0.8 * (-t / 0.05).exp() + 0.75 * (-t / 0.8).exp();
                y = z.map(|v| deep + g * v as f64);
            }
        }
        let e = if kind == "impact" { (t / 0.0008).min(1.) * if i + 2400 > count { (count - i) as f64 / 2400. } else { 1. } } else { env.step(i < held) };
        out.push(y.map(|v| (v * e) as f32));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{clock::Clock, dsp, fx::tests::tone, param::Values};
    use serde_json::json;
    fn make(kind: &str, seconds: f64) -> Vec<Frame> {
        let v = Values::read("texture", LIST[0].params, json!({"kind": kind}).as_object().unwrap(), &[], &Clock::plain()).unwrap();
        texture(&v, &Note { rate: 48000., pitch: 60., seconds, force: 0.8, seed: 3, from: None })
    }
    fn slope(x: &[Frame]) -> f64 {
        let at = |hz: f64| dsp::db((0..24).map(|k| dsp::power(tone(x, hz * (0.9 + 0.2 * k as f64 / 24.)))).sum::<f64>());
        (at(8000.) - at(250.)) / 5.
    }
    #[test]
    fn noise_has_its_colour() {
        for (kind, want) in [("white", 0.), ("pink", -3.), ("brown", -6.)] {
            let s = slope(&make(kind, 4.));
            assert!((s - want).abs() < 0.8, "{kind}: {s} dB per octave");
        }
    }
    #[test]
    fn rises_end_with_their_note() {
        let x = make("riser", 2.);
        let part = |a: f64, b: f64| dsp::db(crate::audio::power(&x[(a * 48000.) as usize..(b * 48000.) as usize]));
        assert!(part(1.8, 2.) > part(0.2, 0.4) + 12. && part(2.18, 2.2) < part(1.8, 2.) - 40.);
        for kind in ["vinyl", "tape", "rain", "wind", "ocean", "fall", "impact"] {
            let x = make(kind, 1.5);
            assert!(dsp::db(crate::audio::power(&x)) > -48. && crate::audio::peak(&x) < 4., "{kind} {}", dsp::db(crate::audio::power(&x)));
        }
    }
}
