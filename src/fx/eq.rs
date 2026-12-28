//! Tone: filters, equalisers, matching the tone of another sound.
use super::{Effect, Job, no_tail};
use crate::{
    audio,
    clock::Clock,
    curve::Curve,
    dsp::{self, Frame},
    filter::{Follow, OnePole, Shape, Slope, Svf},
    param::{Param, Values, auto, choice, curve, data, file, num, time},
    problem,
};
use anyhow::{Result, ensure};
use rayon::prelude::*;
use rustfft::{FftPlanner, num_complex::Complex32};
use serde_json::{Map, Value, json};

const Q: Param = curve("q", "", 0.1, 60., 1., "Width. Higher is narrower");
const GAIN: Param = curve("gain", "dB", -36., 24., 0., "Boost or cut");
const SLOPE: Param = num("slope", "dB per octave", 6., 48., 12., "Steepness, in steps of 6");
const PASS: &[Param] = &[curve("freq", "Hz", 10., 22000., 80., "Corner frequency"), SLOPE];
const PASS_LOW: &[Param] = &[curve("freq", "Hz", 10., 22000., 12000., "Corner frequency"), SLOPE];
const BELL: &[Param] = &[curve("freq", "Hz", 10., 22000., 1000., "Centre"), GAIN, Q];
const NARROW: &[Param] = &[curve("freq", "Hz", 10., 22000., 1000., "Centre"), curve("q", "", 0.1, 200., 8., "Width. Higher is narrower")];
const SHELF_LOW: &[Param] = &[curve("freq", "Hz", 10., 22000., 120., "Middle of the slope"), GAIN, curve("q", "", 0.1, 4., 0.707, "Shape of the bend")];
const SHELF_HIGH: &[Param] = &[curve("freq", "Hz", 10., 22000., 8000., "Middle of the slope"), GAIN, curve("q", "", 0.1, 4., 0.707, "Shape of the bend")];

/// One filter whose settings may move.
pub fn sweep(x: &mut [Frame], rate: f64, shape: Shape, freq: &Curve, q: &Curve, gain: &Curve) {
    let mut f = Svf::new(shape, rate, freq.first(), q.first(), gain.first());
    if freq.constant().is_some() && q.constant().is_some() && gain.constant().is_some() {
        return f.run(x);
    }
    let (mut a, mut b, mut c) = (freq.walk(), q.walk(), gain.walk());
    for (i, part) in x.chunks_mut(16).enumerate() {
        let t = i as f64 * 16. / rate;
        f.set(shape, rate, a.at(t), b.at(t), c.at(t));
        f.run(part);
    }
}
fn pass(high: bool, j: &Job, v: &Values, x: &mut [Frame]) {
    let c = v.curve("freq");
    let mut f = Slope::new(high, j.hz(), c.first(), v.num("slope"));
    if c.constant().is_some() {
        return f.run(x);
    }
    let mut w = c.walk();
    for (i, part) in x.chunks_mut(16).enumerate() {
        f.set(j.hz(), w.at(i as f64 * 16. / j.hz()));
        f.run(part);
    }
}
fn band(name: &str, j: &Job, v: &Values, x: &mut [Frame]) {
    let none = Curve::fixed(0.);
    let gain = if matches!(name, "bell" | "low-shelf" | "high-shelf") { v.curve("gain") } else { &none };
    let shape = match name {
        "high-pass" => return pass(true, j, v, x),
        "low-pass" => return pass(false, j, v, x),
        "bell" => Shape::Bell,
        "low-shelf" => Shape::LowShelf,
        "high-shelf" => Shape::HighShelf,
        "notch" => Shape::Notch,
        _ => Shape::BandPass,
    };
    sweep(x, j.hz(), shape, v.curve("freq"), v.curve("q"), gain);
}
/// Filter types of `eq`, with their settings and the order in short text.
const BANDS: [(&str, &[Param], &[&str]); 7] = [
    ("high-pass", PASS, &["freq", "slope"]),
    ("low-pass", PASS_LOW, &["freq", "slope"]),
    ("bell", BELL, &["freq", "gain", "q"]),
    ("low-shelf", SHELF_LOW, &["freq", "gain", "q"]),
    ("high-shelf", SHELF_HIGH, &["freq", "gain", "q"]),
    ("notch", NARROW, &["freq", "q"]),
    ("band-pass", NARROW, &["freq", "q"]),
];
/// Read `["high-pass 80", {"type":"bell","freq":300,"gain":-3}]`.
fn bands(v: &Value, clock: &Clock) -> Result<Vec<(&'static str, Values)>> {
    let list = v
        .as_array()
        .filter(|l| !l.is_empty())
        .ok_or_else(|| problem("missing-setting", "eq needs bands", "Write them as [\"high-pass 80\", \"bell 300 -3 1.2\", \"high-shelf 8000 2\"]"))?;
    list.iter()
        .map(|b| {
            let mut o = Map::new();
            let name = match b {
                Value::String(s) => {
                    let w: Vec<&str> = s.split([' ', '/']).filter(|w| !w.is_empty()).collect();
                    let name = w.first().copied().unwrap_or_default().to_owned();
                    if let Some((_, _, order)) = BANDS.iter().find(|b| b.0 == name) {
                        ensure!(
                            w.len() - 1 <= order.len(),
                            problem("bad-value", format!("The band {s:?} has too many numbers"), format!("Write {name} {}", order.join(" ")))
                        );
                        for (k, n) in order.iter().zip(&w[1..]) {
                            o.insert((*k).into(), json!(n));
                        }
                    }
                    name
                }
                Value::Object(m) => {
                    o = m.clone();
                    m.get("type").and_then(Value::as_str).unwrap_or("bell").to_owned()
                }
                _ => String::new(),
            };
            let (n, params, _) = BANDS
                .iter()
                .find(|b| b.0 == name)
                .ok_or_else(|| problem("bad-value", format!("{b} is not a band of eq"), format!("Use one of {}", BANDS.map(|b| b.0).join(", "))))?;
            Ok((*n, Values::read(n, params, &o, &["type"], clock)?))
        })
        .collect()
}

/// Find mistakes before any work starts.
pub fn check(v: &Values, clock: &Clock) -> Result<()> {
    bands(v.data("bands"), clock).map(|_| ())
}

pub const LIST: &[Effect] = &[
    Effect {
        name: "eq",
        group: "tone",
        about: "Several filters in one step. Bands are text such as \"bell 300 -3 1.2\" (type, frequency, gain, q) or objects",
        params: &[data("bands", "List of high-pass, low-pass, bell, low-shelf, high-shelf, notch and band-pass filters")],
        tail: no_tail,
        run: |j, v, x| {
            for (name, b) in bands(v.data("bands"), j.clock)? {
                band(name, j, &b, x);
            }
            Ok(Value::Null)
        },
    },
    Effect { name: "high-pass", group: "tone", about: "Remove what lies below a frequency", params: PASS, tail: no_tail, run: |j, v, x| run_band("high-pass", j, v, x) },
    Effect {
        name: "low-pass",
        group: "tone",
        about: "Remove what lies above a frequency",
        params: PASS_LOW,
        tail: no_tail,
        run: |j, v, x| run_band("low-pass", j, v, x),
    },
    Effect { name: "bell", group: "tone", about: "Boost or cut around a frequency", params: BELL, tail: no_tail, run: |j, v, x| run_band("bell", j, v, x) },
    Effect {
        name: "low-shelf",
        group: "tone",
        about: "Boost or cut everything below a frequency",
        params: SHELF_LOW,
        tail: no_tail,
        run: |j, v, x| run_band("low-shelf", j, v, x),
    },
    Effect {
        name: "high-shelf",
        group: "tone",
        about: "Boost or cut everything above a frequency",
        params: SHELF_HIGH,
        tail: no_tail,
        run: |j, v, x| run_band("high-shelf", j, v, x),
    },
    Effect { name: "notch", group: "tone", about: "Remove one frequency", params: NARROW, tail: no_tail, run: |j, v, x| run_band("notch", j, v, x) },
    Effect {
        name: "band-pass",
        group: "tone",
        about: "Keep only what lies around a frequency",
        params: NARROW,
        tail: no_tail,
        run: |j, v, x| run_band("band-pass", j, v, x),
    },
    Effect {
        name: "tilt",
        group: "tone",
        about: "Lean the whole tone towards bright or dark around a pivot",
        params: &[
            curve("gain", "dB", -18., 18., 0., "Above the pivot by this much, below it by the opposite"),
            num("pivot", "Hz", 100., 5000., 700., "Frequency that stays"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let mut f = OnePole::new(j.hz(), v.num("pivot"));
            let mut w = v.curve("gain").walk();
            for (i, part) in x.chunks_mut(64).enumerate() {
                let g = dsp::gain(w.at(i as f64 * 64. / j.hz()));
                for s in part {
                    for c in 0..2 {
                        let low = f.low(c, s[c] as f64);
                        s[c] = (low / g + (s[c] as f64 - low) * g) as f32;
                    }
                }
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "dynamic-eq",
        group: "tone",
        about: "Cut or boost a band only while it is loud. Tames resonances and harsh notes without dulling the rest",
        params: &[
            num("freq", "Hz", 20., 20000., 3000., "Centre"),
            num("q", "", 0.2, 20., 2., "Width. Higher is narrower"),
            auto("threshold", "dB", -90., 0., "Level of the band where it starts. Usually the band's own middle level"),
            num("ratio", "to 1", 1., 20., 3., "Strength"),
            num("range", "dB", -24., 24., -9., "Most change. Negative cuts, positive boosts"),
            num("attack", "ms", 0.1, 500., 8., "Time to react"),
            num("release", "ms", 1., 3000., 120., "Time to let go"),
        ],
        tail: no_tail,
        run: |j, v, x| dynamic(j, v, x),
    },
    Effect {
        name: "auto-filter",
        group: "tone",
        about: "A filter that opens and closes by itself, in time with the music or with the level",
        params: &[
            choice("kind", &["low-pass", "high-pass", "band-pass"], "Kind of filter"),
            choice("move", &["wave", "level"], "Follow a slow wave, or the loudness of the sound (wah)"),
            num("low", "Hz", 20., 20000., 300., "Lowest position"),
            num("high", "Hz", 20., 20000., 6000., "Highest position"),
            time("time", 0.02, 120., "2 bars", "Length of one movement"),
            num("q", "", 0.3, 20., 1.5, "Emphasis at the corner"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let shape = match v.word("kind") {
                "high-pass" => Shape::HighPass,
                "band-pass" => Shape::BandPass,
                _ => Shape::LowPass,
            };
            let (lo, hi, q, span) = (v.num("low"), v.num("high"), v.num("q"), v.num("time"));
            let by_level = v.word("move") == "level";
            let mut env = Follow::new(j.hz() / 16., 6., 160., 0.);
            let top = (audio::peak(x) * 0.7).max(1e-9);
            let mut f = Svf::new(shape, j.hz(), lo, q, 0.);
            for (i, part) in x.chunks_mut(16).enumerate() {
                let p = if by_level {
                    env.step(part.iter().fold(0f32, |m, s| m.max(s[0].abs()).max(s[1].abs())) as f64 / top).min(1.)
                } else {
                    0.5 - 0.5 * (std::f64::consts::TAU * i as f64 * 16. / j.hz() / span).cos()
                };
                f.set(shape, j.hz(), lo * (hi / lo).powf(p), q, 0.);
                f.run(part);
            }
            Ok(Value::Null)
        },
    },
    Effect {
        name: "match-eq",
        group: "tone",
        about: "Give the sound the average tone of another recording",
        params: &[
            file("reference", "Recording whose tone to take on"),
            num("amount", "", 0., 1., 0.6, "Share of the difference to apply"),
            num("limit", "dB", 1., 18., 6., "Largest boost or cut"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let other = (j.other)(v.need("reference")?)?;
            let (curve, note) = difference(x, &other, j.rate, v.num("amount"), v.num("limit"));
            convolve(x, &linear_phase(&curve, j.rate));
            Ok(json!({"appliedDb": note}))
        },
    },
];
fn run_band(name: &str, j: &Job, v: &Values, x: &mut [Frame]) -> Result<Value> {
    band(name, j, v, x);
    Ok(Value::Null)
}
fn dynamic(j: &Job, v: &Values, x: &mut [Frame]) -> Result<Value> {
    let (hz, q) = (v.num("freq"), v.num("q"));
    const STEP: usize = 16;
    let mut probe = Svf::new(Shape::BandPass, j.hz(), hz, q, 0.);
    let mut env = Follow::new(j.hz(), v.num("attack") * 0.3, v.num("release") * 0.5, 0.);
    let level: Vec<f32> = x
        .chunks(STEP)
        .map(|part| {
            for s in part {
                let y = probe.frame(*s);
                env.step((y[0] * y[0]).max(y[1] * y[1]) as f64);
            }
            dsp::db(env.v) as f32
        })
        .collect();
    let threshold = v.maybe("threshold").unwrap_or_else(|| {
        let top = dsp::percentile(&level, 0.95);
        let loud: Vec<f32> = level.iter().copied().filter(|l| *l as f64 > top - 30.).collect();
        dsp::median(&loud)
    });
    let range = v.num("range");
    let share = 1. - 1. / v.num("ratio");
    let mut move_ = Follow::new(j.hz() / STEP as f64, v.num("attack") * 0.7, v.num("release") * 0.5, 0.);
    let mut f = Svf::new(Shape::Bell, j.hz(), hz, q, 0.);
    let mut used = Vec::new();
    for (part, l) in x.chunks_mut(STEP).zip(&level) {
        let want = ((*l as f64 - threshold).max(0.) * share).min(range.abs());
        let g = move_.step(want) * range.signum();
        f.set(Shape::Bell, j.hz(), hz, q, g);
        f.run(part);
        used.push(g.abs() as f32);
    }
    let active = used.iter().filter(|g| **g > 0.5).count() as f64 / used.len().max(1) as f64;
    Ok(
        json!({"thresholdDb": dsp::r(threshold, 1), "changeDb": {"typical": dsp::r(dsp::percentile(&used, 0.75) * range.signum(), 1), "most": dsp::r(dsp::percentile(&used, 1.) * range.signum(), 1)}, "activeShare": dsp::r(active, 2)}),
    )
}

/// Average level in 31 third-octave bands over the louder parts, dB.
pub fn tone(x: &[Frame], rate: u32) -> Vec<f64> {
    let n = 8192;
    let stft = dsp::Stft::new(n);
    let bands = dsp::Bands::new(dsp::thirds(), n, rate);
    let mut blocks: Vec<(f64, Vec<f64>)> = (0..x.len().saturating_sub(n).div_ceil(n / 2).max(1))
        .into_par_iter()
        .map(|i| {
            let mut part = vec![[0f32; 2]; n];
            let a = (i * n / 2).min(x.len());
            let b = (a + n).min(x.len());
            part[..b - a].copy_from_slice(&x[a..b]);
            let mut w = stft.work();
            stft.run(&part, &mut w);
            let mut p = vec![[0f32; 3]; stft.half() + 1];
            stft.powers(&w, &mut p);
            let v: Vec<f64> = (0..bands.len()).map(|b| bands.sum(b, |k| p[k][0] + p[k][1])).collect();
            (v.iter().sum(), v)
        })
        .collect();
    blocks.sort_by(|a, b| b.0.total_cmp(&a.0));
    blocks.truncate((blocks.len() * 7 / 10).max(1));
    (0..bands.len()).map(|b| dsp::db(blocks.iter().map(|v| v.1[b]).sum::<f64>() / blocks.len() as f64)).collect()
}
/// Gain per third-octave band that moves one tone towards another, and a short
/// account of it.
fn difference(x: &[Frame], other: &[Frame], rate: u32, amount: f64, limit: f64) -> (Vec<f64>, Value) {
    let (a, b) = (tone(x, rate), tone(other, rate));
    let raw: Vec<f64> = a.iter().zip(&b).map(|(a, b)| if *a < -100. || *b < -100. { 0. } else { b - a }).collect();
    // Only the shape matters, so the middle of the spectrum stays level.
    let middle: Vec<f32> = raw[8..25].iter().map(|v| *v as f32).collect();
    let centre = dsp::mean(&middle);
    let level: Vec<f32> = raw.iter().map(|d| (d - centre) as f32).collect();
    let smooth = dsp::smooth(&level, 1);
    let curve: Vec<f64> = smooth.iter().map(|d| (*d as f64 * amount).clamp(-limit, limit)).collect();
    let note = [1, 5, 9, 13, 17, 21, 25, 28].map(|i| (dsp::THIRD_NAMES[i].to_owned(), dsp::r(curve[i], 1))).into_iter().collect::<Map<_, _>>();
    (curve, Value::Object(note))
}
/// Symmetric filter with the given gain per third-octave band.
fn linear_phase(curve: &[f64], rate: u32) -> Vec<f32> {
    let n = 8192;
    let centres: Vec<f64> = dsp::thirds().iter().map(|(a, b)| (a * b).sqrt().log2()).collect();
    let mut spec: Vec<Complex32> = (0..n)
        .map(|k| {
            let hz = k.min(n - k) as f64 * rate as f64 / n as f64;
            let p = hz.max(1.).log2();
            let i = centres.partition_point(|c| *c <= p);
            let g = if i == 0 {
                curve[0]
            } else if i == centres.len() {
                curve[i - 1]
            } else {
                let f = (p - centres[i - 1]) / (centres[i] - centres[i - 1]);
                curve[i - 1] + f * (curve[i] - curve[i - 1])
            };
            Complex32::new(dsp::gain(g) as f32, 0.)
        })
        .collect();
    FftPlanner::new().plan_fft_inverse(n).process(&mut spec);
    let half = n / 4;
    (0..=2 * half)
        .map(|i| {
            let t = i as f64 - half as f64;
            let w = 0.5 + 0.5 * (std::f64::consts::PI * t / (half + 1) as f64).cos();
            spec[(i + n - half) % n].re / n as f32 * w as f32
        })
        .collect()
}
/// Filter both channels with a symmetric response, without delay.
pub fn convolve(x: &mut [Frame], h: &[f32]) {
    let n = (h.len() * 4).next_power_of_two();
    let step = n - h.len() + 1;
    let half = h.len() / 2;
    let mut planner = FftPlanner::new();
    let (fwd, inv) = (planner.plan_fft_forward(n), planner.plan_fft_inverse(n));
    let mut spec: Vec<Complex32> = (0..n).map(|i| Complex32::new(h.get(i).copied().unwrap_or(0.) / n as f32, 0.)).collect();
    fwd.process(&mut spec);
    let src = x.to_vec();
    x.par_chunks_mut(step).enumerate().for_each(|(i, out)| {
        // Both channels travel as one complex signal, since the filter is real.
        let start = (i * step + half) as isize - (h.len() - 1) as isize;
        let mut b: Vec<Complex32> = (0..n as isize)
            .map(|k| {
                let p = start + k;
                if p >= 0 && (p as usize) < src.len() { Complex32::new(src[p as usize][0], src[p as usize][1]) } else { Complex32::default() }
            })
            .collect();
        fwd.process(&mut b);
        b.iter_mut().zip(&spec).for_each(|(a, s)| *a *= s);
        inv.process(&mut b);
        for (o, v) in out.iter_mut().zip(&b[h.len() - 1..]) {
            *o = [v.re, v.im];
        }
    });
}

#[cfg(test)]
mod tests {
    use super::super::tests::{RATE, level, noise, play};
    use super::*;
    use crate::audio::tests::sine;
    fn at(chain: &str, hz: f64) -> f64 {
        let x = sine(hz, RATE, 1., 0.1);
        level(&play(chain, &x).0) - level(&x)
    }
    #[test]
    fn filters_do_what_they_say() {
        assert!((at("bell freq=1000 gain=6 q=2", 1000.) - 6.).abs() < 0.02 && at("bell freq=1000 gain=6 q=2", 100.).abs() < 0.1);
        assert!(at("high-pass freq=200 slope=24", 50.) < -46. && at("high-pass freq=200 slope=24", 2000.).abs() < 0.01);
        assert!(at("notch freq=1000 q=8", 1000.) < -40.);
        assert!((at("tilt gain=4 pivot=700", 12000.) - 4.).abs() < 0.1 && (at("tilt gain=4 pivot=700", 40.) + 4.).abs() < 0.1);
        let eq = r#"eq bands=["high-pass 100 24","bell 300 -6 1.4",{"type":"high-shelf","freq":6000,"gain":3}]"#;
        assert!((at(eq, 300.) + 6.).abs() < 0.2 && at(eq, 40.) < -30. && (at(eq, 16000.) - 3.).abs() < 0.3, "{} {} {}", at(eq, 300.), at(eq, 40.), at(eq, 16000.));
    }
    #[test]
    fn a_dynamic_band_works_only_while_loud() {
        let mut x = sine(3000., RATE, 1., 0.02);
        x.extend(sine(3000., RATE, 1., 0.4));
        let (y, n) = play("dynamic-eq freq=3000 q=1 threshold=-30 ratio=4 range=-12", &x);
        assert!((level(&y[..48000]) - level(&x[..48000])).abs() < 0.3, "{n:?}");
        let cut = level(&y[48000..]) - level(&x[48000..]);
        assert!((cut + 12.).abs() < 0.5, "{cut} {n:?}");
    }
    #[test]
    fn tone_can_be_copied() {
        let x = noise(4., 0.05);
        let (target, _) = play(r#"eq bands=["low-shelf 200 5","high-shelf 4000 -5"]"#, &x);
        let (curve, _) = difference(&x, &target, RATE, 1., 12.);
        let mut y = x.clone();
        convolve(&mut y, &linear_phase(&curve, RATE));
        let (a, b) = (tone(&y, RATE), tone(&target, RATE));
        for i in 5..29 {
            assert!((a[i] - b[i] - (a[16] - b[16])).abs() < 1., "{i}: {} {}", a[i], b[i]);
        }
        // The filter adds no delay.
        let mut click = vec![[0f32; 2]; 9000];
        click[4000] = [1., 0.5];
        convolve(&mut click, &linear_phase(&vec![0.; 31], RATE));
        assert!((click[4000][0] - 1.).abs() < 1e-3 && (click[4000][1] - 0.5).abs() < 1e-3 && click[3990][0].abs() < 1e-3);
    }
}
