//! Gain, fades, normalising and other changes that keep the sound's colour.
use super::{Effect, no_tail};
use crate::{
    audio, dsp, meter,
    param::{auto, choice, curve, num, time},
};
use rayon::prelude::*;
use serde_json::{Value, json};

pub const LIST: &[Effect] = &[
    Effect {
        name: "gain",
        group: "level",
        about: "Turn up or down. The gain may follow points in time",
        params: &[curve("db", "dB", -120., 60., 0., "Gain. Below -100 is silence")],
        tail: no_tail,
        run: |j, v, x| {
            let c = v.curve("db");
            let g = |d: f64| if d <= -100. { 0. } else { dsp::gain(d) };
            if let Some(d) = c.constant() {
                audio::scale(x, g(d) as f32);
                return Ok(Value::Null);
            }
            let rate = j.hz();
            x.par_chunks_mut(4096).enumerate().for_each(|(k, part)| {
                for (i, s) in part.chunks_mut(32).enumerate() {
                    let t = (k * 4096 + i * 32) as f64 / rate;
                    let (a, b) = (g(c.at(t)), g(c.at(t + s.len() as f64 / rate)));
                    let n = s.len() as f64;
                    for (m, f) in s.iter_mut().enumerate() {
                        let k = (a + (b - a) * m as f64 / n) as f32;
                        *f = [f[0] * k, f[1] * k];
                    }
                }
            });
            Ok(Value::Null)
        },
    },
    Effect {
        name: "fade",
        group: "level",
        about: "Fade in at the start and out at the end",
        params: &[
            time("in", 0., 600., "0 ms", "Length of the fade in"),
            time("out", 0., 600., "0 ms", "Length of the fade out"),
            choice("shape", &["smooth", "linear", "exponential"], "Course of the fade"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let n = x.len();
            let (a, b) = (((v.num("in") * j.hz()) as usize).min(n), ((v.num("out") * j.hz()) as usize).min(n));
            let g = |p: f64| match v.word("shape") {
                "linear" => p,
                "exponential" => p * p * p,
                _ => dsp::ease(p),
            } as f32;
            for i in 0..a {
                x[i] = x[i].map(|s| s * g(i as f64 / a as f64));
            }
            for i in 0..b {
                x[n - 1 - i] = x[n - 1 - i].map(|s| s * g(i as f64 / b as f64));
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "normalize",
        group: "level",
        about: "Bring the whole sound to one level with a single gain",
        params: &[
            choice("measure", &["loudness", "true-peak", "peak"], "What is measured"),
            auto("to", "dB", -70., 0., "Level to reach. Usually -16 LUFS for loudness and -1 dB for peaks"),
            num("ceiling", "dBTP", -20., 0., -1., "Highest peak allowed when loudness is measured. The gain stops there"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let peak = meter::true_peak(x);
            if peak <= dsp::FLOOR {
                return Ok(json!({"note": "The sound is silent"}));
            }
            let gain = match v.word("measure") {
                "true-peak" => v.maybe("to").unwrap_or(-1.) - peak,
                "peak" => v.maybe("to").unwrap_or(-1.) - 2. * dsp::db(audio::peak(x)),
                _ => {
                    let want = v.maybe("to").unwrap_or(-16.) - meter::loudness(x, j.rate, 2);
                    let most = v.num("ceiling") - peak;
                    audio::scale(x, dsp::gain(want.min(most)) as f32);
                    let mut o = json!({"gainDb": dsp::r(want.min(most), 2)});
                    if want > most {
                        o["note"] = json!(format!("Stopped {:.1} dB below the target because of peaks. A limiter allows more", want - most));
                    }
                    return Ok(o);
                }
            };
            audio::scale(x, dsp::gain(gain) as f32);
            Ok(json!({"gainDb": dsp::r(gain, 2)}))
        },
    },
    Effect {
        name: "polarity",
        group: "level",
        about: "Turn the wave upside down on one or both sides",
        params: &[choice("side", &["both", "left", "right"], "Which side")],
        tail: no_tail,
        run: |_, v, x| {
            let (l, r) = (v.word("side") != "right", v.word("side") != "left");
            x.iter_mut().for_each(|s| *s = [if l { -s[0] } else { s[0] }, if r { -s[1] } else { s[1] }]);
            Ok(Value::Null)
        },
    },
    Effect {
        name: "dc",
        group: "level",
        about: "Centre a wave that sits off zero",
        params: &[],
        tail: no_tail,
        run: |_, _, x| {
            let n = x.len().max(1) as f64;
            let m = [0, 1].map(|c| (x.iter().map(|v| v[c] as f64).sum::<f64>() / n) as f32);
            x.iter_mut().for_each(|v| *v = [v[0] - m[0], v[1] - m[1]]);
            Ok(json!({"offset": [dsp::r(m[0] as f64, 5), dsp::r(m[1] as f64, 5)]}))
        },
    },
];

#[cfg(test)]
mod tests {
    use super::super::tests::{RATE, level, play};
    use crate::{audio::tests::sine, meter};
    #[test]
    fn levels_land_where_asked() {
        let x = sine(1000., RATE, 3., 0.1);
        let (y, n) = play("normalize to=-20", &x);
        assert!((meter::loudness(&y, RATE, 2) + 20.).abs() < 0.02, "{n:?}");
        let (y, n) = play("normalize to=-5 ceiling=-6", &x);
        assert!((meter::true_peak(&y) + 6.).abs() < 0.03 && n[0]["note"].is_string(), "{} {n:?}", meter::true_peak(&y));
        assert!((meter::true_peak(&play("normalize measure=true-peak to=-3", &x).0) + 3.).abs() < 0.03);
        let (y, _) = play(r#"gain db=[[0,0],[2,-20]]"#, &x);
        assert!((level(&y[47000..49000]) - level(&x) + 10.).abs() < 0.1);
        let (y, _) = play("fade in=1 out=1", &x);
        assert!(y[0] == [0.; 2] && (level(&y[23000..25000]) - level(&x) + 6.).abs() < 0.2);
    }
}
