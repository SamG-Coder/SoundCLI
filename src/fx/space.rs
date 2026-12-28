//! Rooms and echoes.
use super::{Effect, Job, motion::share};
use crate::{
    audio,
    dsp::{self, Frame},
    filter::{Dice, Follow, Line, Slope, pace},
    param::{Values, auto, choice, file, num, time},
};
use anyhow::Result;
use rayon::prelude::*;
use rustfft::{FftPlanner, num_complex::Complex32};
use serde_json::{Value, json};
use std::f64::consts::{PI, TAU};

/// Character of each kind of room: decay in seconds, size, pre-delay in ms,
/// level of the first reflections, share of the decay left at 6 kHz, top.
struct Room {
    name: &'static str,
    decay: f64,
    size: f64,
    pre: f64,
    early: f64,
    high: f64,
    top: f64,
}
const ROOMS: [Room; 7] = [
    Room { name: "hall", decay: 2.4, size: 1., pre: 20., early: 0.35, high: 0.42, top: 9500. },
    Room { name: "room", decay: 0.7, size: 0.42, pre: 4., early: 0.8, high: 0.55, top: 9000. },
    Room { name: "chamber", decay: 1.4, size: 0.65, pre: 10., early: 0.5, high: 0.5, top: 10000. },
    Room { name: "plate", decay: 1.8, size: 0.38, pre: 0., early: 0., high: 0.62, top: 13000. },
    Room { name: "ambience", decay: 0.4, size: 0.3, pre: 2., early: 1.2, high: 0.6, top: 9000. },
    Room { name: "cathedral", decay: 6., size: 1.7, pre: 45., early: 0.25, high: 0.3, top: 7000. },
    Room { name: "dark", decay: 3.2, size: 1.1, pre: 30., early: 0.2, high: 0.2, top: 3800. },
];
fn room(v: &Values) -> &'static Room {
    ROOMS.iter().find(|r| r.name == v.word("kind")).unwrap_or(&ROOMS[0])
}

pub const LIST: &[Effect] = &[
    Effect {
        name: "reverb",
        group: "space",
        about: "Put the sound in a room. On a bus of its own use mix=1 and send tracks to it",
        params: &[
            choice("kind", &["hall", "room", "chamber", "plate", "ambience", "cathedral", "dark"], "Kind of room"),
            auto("decay", "s", 0.1, 30., "Time until the sound has fallen by 60 dB. Usually from the kind"),
            auto("size", "", 0.1, 3., "Size of the room. 1 is a hall. Usually from the kind"),
            auto("pre-delay", "ms", 0., 500., "Gap before the room answers. Keeps voices close. Usually from the kind"),
            auto("high-decay", "", 0.05, 1.2, "Share of the decay that is left at 6 kHz. Low values are dark. Usually from the kind"),
            num("low-cut", "Hz", 10., 2000., 140., "Remove bass from the room"),
            auto("high-cut", "Hz", 500., 22000., "Remove treble from the room. Usually from the kind"),
            num("width", "", 0., 1.5, 1., "Width of the room"),
            num("duck", "dB", 0., 30., 0., "Hold the room back while the sound plays, so it blooms in the gaps"),
            num("mix", "", 0., 1., 0.2, "Share of the room"),
        ],
        tail: |v| v.maybe("decay").unwrap_or(room(v).decay) * 1.15 + 0.1 + v.maybe("pre-delay").unwrap_or(room(v).pre) / 1000.,
        run: reverb,
    },
    Effect {
        name: "convolution",
        group: "space",
        about: "Put the sound in a recorded room or through a recorded device, from an impulse response file",
        params: &[
            file("file", "Impulse response"),
            num("pre-delay", "ms", 0., 500., 0., "Gap before the room answers"),
            num("shorten", "", 0.05, 1., 1., "Length of the response to use. Below 1 it fades out early"),
            num("low-cut", "Hz", 10., 2000., 60., "Remove bass from the room"),
            num("mix", "", 0., 1., 0.2, "Share of the room"),
        ],
        tail: |_| 6.,
        run: |j, v, x| {
            let mut ir = (*(j.other)(v.need("file")?)?).clone();
            ir.truncate(((ir.len() as f64 * v.num("shorten")) as usize).clamp(1, 30 * j.rate as usize));
            if v.num("shorten") < 1. {
                let n = ir.len();
                audio::fade(&mut ir, 0, n / 2);
            }
            let energy: f64 = ir.iter().map(|s| 0.5 * (s[0] * s[0] + s[1] * s[1]) as f64).sum();
            if energy <= 0. {
                return Ok(json!({"note": "The impulse response is silent"}));
            }
            audio::scale(&mut ir, (1. / energy.sqrt()) as f32);
            let mut wet = convolve(x, &ir);
            Slope::new(true, j.hz(), v.num("low-cut"), 12.).run(&mut wet);
            blend(x, &wet, v.num("mix"), j.ms(v.num("pre-delay")));
            Ok(json!({"responseSeconds": dsp::r(ir.len() as f64 / j.hz(), 2)}))
        },
    },
    Effect {
        name: "delay",
        group: "space",
        about: "Echoes, in time with the music",
        params: &[
            time("time", 0.001, 8., "1/8.", "Gap between echoes"),
            num("feedback", "", 0., 0.97, 0.35, "Share that returns for the next echo"),
            choice("mode", &["stereo", "ping-pong", "wide"], "Echoes stay in place, jump from side to side, or come slightly later on the right"),
            num("low-cut", "Hz", 10., 3000., 180., "Every echo loses bass"),
            num("high-cut", "Hz", 300., 20000., 5500., "Every echo loses treble"),
            num("wobble", "", 0., 1., 0.1, "Unsteady speed of an old tape machine"),
            num("duck", "dB", 0., 30., 0., "Hold echoes back while the sound plays"),
            num("mix", "", 0., 1., 0.25, "Share of the echoes"),
        ],
        tail: |v| v.num("time") * if v.num("feedback") > 0.01 { (0.001f64.ln() / v.num("feedback").ln()).ceil().min(200.) + 1. } else { 1. },
        run: delay,
    },
];

fn blend(x: &mut [Frame], wet: &[Frame], mix: f64, pre: usize) {
    let (d, w) = share(mix);
    audio::scale(x, d);
    audio::add(x, wet, pre as isize, w);
}
/// Lower the wet sound while the dry one is loud.
fn step_back(dry: &[Frame], wet: &mut [Frame], rate: f64, amount: f64) {
    if amount <= 0. {
        return;
    }
    let some: Vec<f32> = dry.iter().step_by(41).map(|s| s[0].abs().max(s[1].abs())).collect();
    let top = dsp::percentile(&some, 0.97).max(1e-6);
    let mut e = Follow::new(rate, 12., 220., 0.);
    for (w, d) in wet.iter_mut().zip(dry) {
        let l = e.step(d[0].abs().max(d[1].abs()) as f64) / top;
        let g = dsp::gain(-amount * (l * 1.6).min(1.)) as f32;
        *w = [w[0] * g, w[1] * g];
    }
}

const N: usize = 16;
/// First reflections of a box-shaped room: delay in seconds, gain left, right.
fn reflections(size: f64) -> Vec<(f64, f32, f32)> {
    let dims = [9.4 * size + 2.2, 13.1 * size + 2.8, 4.1 * size + 1.9];
    let ear = [dims[0] * 0.5, dims[1] * 0.36, 1.6];
    let from = [dims[0] * 0.44, dims[1] * 0.36 + 2.4 * size + 0.9, 1.7];
    let direct: f64 = (0..3).map(|i| (from[i] - ear[i]).powi(2)).sum::<f64>().sqrt();
    let mut out = Vec::new();
    for a in -2i32..=2 {
        for b in -2i32..=2 {
            for c in -1i32..=1 {
                let order = a.abs() + b.abs() + c.abs();
                if !(1..=2).contains(&order) {
                    continue;
                }
                let image = |n: i32, d: f64, s: f64| if n % 2 == 0 { n as f64 * d + s } else { n as f64 * d + d - s };
                let p = [image(a, dims[0], from[0]) - ear[0], image(b, dims[1], from[1]) - ear[1], image(c, dims[2], from[2]) - ear[2]];
                let far = p.iter().map(|v| v * v).sum::<f64>().sqrt();
                let gain = direct / far * 0.78f64.powi(order);
                let pan = (p[0] / far + 1.) * PI / 4.;
                out.push(((far - direct) / 343., (gain * pan.cos()) as f32, (gain * pan.sin()) as f32));
            }
        }
    }
    out
}
struct Plan {
    decay: f64,
    size: f64,
    high: f64,
    early: f64,
}
/// Sixteen damped delays that feed each other, behind scattering filters.
fn network(x: &[Frame], rate: f64, p: &Plan) -> Vec<Frame> {
    let mut dice = Dice::new(71);
    // Lengths spread evenly in ratio, made odd and unequal.
    let mut taken = Vec::new();
    let length: [usize; N] = std::array::from_fn(|i| {
        let ms = (17. + 9. * p.size) * (3.4f64).powf(i as f64 / 15.) * (0.55 + 0.75 * p.size) * (1. + 0.03 * dice.both());
        let mut n = (ms * rate / 1000.) as usize | 1;
        while taken.iter().any(|t: &usize| n.is_multiple_of(*t) || (n as isize - *t as isize).abs() < 8) || (3..60).step_by(2).any(|d| n.is_multiple_of(d) && n > d) {
            n += 2;
        }
        taken.push(n);
        n
    });
    let (mut b, mut g) = ([0f32; N], [0f32; N]);
    let w = (TAU * 6000. / rate).min(PI * 0.98).cos();
    for i in 0..N {
        let mid = 10f64.powf(-3. * length[i] as f64 / (rate * p.decay));
        let high = 10f64.powf(-3. * length[i] as f64 / (rate * p.decay * p.high.min(0.999)));
        let q = (high / mid).powi(2);
        let k = 1. - q * w;
        b[i] = ((k - (k * k - (1. - q).powi(2)).max(0.).sqrt()) / (1. - q)) as f32;
        g[i] = mid as f32;
    }
    let mut lines: Vec<Line> = length.iter().map(|n| Line::new(n + 32)).collect();
    let swing = 0.00022 * rate;
    let sweep: [(f64, f64); N] = std::array::from_fn(|i| (TAU * (0.11 + 0.047 * i as f64) / rate, dice.unit() * TAU));
    let scatter: Vec<[(usize, f32); 2]> = [(4.77, 0.72), (3.59, 0.72), (12.73, 0.62), (9.31, 0.62)]
        .iter()
        .map(|(ms, g)| [1., 1.063].map(|k| (((ms * k * (0.5 + 0.5 * p.size) * rate / 1000.) as usize).max(1), *g)))
        .collect();
    let mut pre: Vec<[(Vec<f32>, usize); 2]> = scatter.iter().map(|s| s.map(|(n, _)| (vec![0f32; n], 0))).collect();
    let taps: Vec<(usize, f32, f32)> =
        if p.early > 0. { reflections(p.size).into_iter().map(|(t, l, r)| ((t * rate) as usize, l * p.early as f32, r * p.early as f32)).collect() } else { Vec::new() };
    let longest = taps.iter().map(|t| t.0).max().unwrap_or(0);
    let mut past = [Line::new(longest + 2), Line::new(longest + 2)];
    let mut damp = [0f32; N];
    let mut at = [0f64; N];
    let mut out = Vec::with_capacity(x.len());
    for (i, s) in x.iter().enumerate() {
        let mut y = [0f32; 2];
        if !taps.is_empty() {
            past[0].push(s[0]);
            past[1].push(s[1]);
            for (d, l, r) in &taps {
                let (a, b) = (past[0].tap(*d), past[1].tap(*d));
                y[0] += l * (0.75 * a + 0.25 * b);
                y[1] += r * (0.75 * b + 0.25 * a);
            }
        }
        // Scatter the input so single clicks do not stand out.
        let mut feed = *s;
        for (d, k) in pre.iter_mut().zip(&scatter) {
            for c in 0..2 {
                let (buf, p) = &mut d[c];
                let old = buf[*p];
                let new = feed[c] - k[c].1 * old;
                buf[*p] = new;
                *p = if *p + 1 == buf.len() { 0 } else { *p + 1 };
                feed[c] = old + k[c].1 * new;
            }
        }
        let mut v = [0f32; N];
        for k in 0..N {
            if i % 32 == 0 {
                at[k] = swing * (sweep[k].0 * i as f64 + sweep[k].1).sin();
            }
            let raw = if k % 2 == 0 { lines[k].read(length[k] as f64 + at[k]) } else { lines[k].tap(length[k]) };
            damp[k] = raw * (1. - b[k]) + damp[k] * b[k];
            v[k] = damp[k] * g[k];
        }
        for k in 0..N {
            // Orthogonal sign patterns keep both sides independent.
            y[0] += if k & 2 == 0 { v[k] } else { -v[k] };
            y[1] += if (k ^ (k >> 2)) & 1 == 0 { v[k] } else { -v[k] };
        }
        let mut step = 1;
        while step < N {
            for a in (0..N).step_by(2 * step) {
                for c in a..a + step {
                    let (p, q) = (v[c], v[c + step]);
                    v[c] = p + q;
                    v[c + step] = p - q;
                }
            }
            step *= 2;
        }
        for k in 0..N {
            lines[k].push(0.25 * v[k] + if k & 1 == 0 { feed[0] } else { feed[1] } * if k & 4 == 0 { 0.25 } else { -0.25 });
        }
        out.push(y);
    }
    out
}
fn reverb(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let kind = room(v);
    let plan = Plan {
        decay: v.maybe("decay").unwrap_or(kind.decay),
        size: v.maybe("size").unwrap_or(kind.size),
        high: v.maybe("high-decay").unwrap_or(kind.high),
        early: kind.early,
    };
    let top = v.maybe("high-cut").unwrap_or(kind.top);
    let render = |x: &[Frame]| {
        let mut wet = x.to_vec();
        Slope::new(true, j.hz(), v.num("low-cut"), 12.).run(&mut wet);
        Slope::new(false, j.hz(), top, 12.).run(&mut wet);
        network(&wet, j.hz(), &plan)
    };
    // One click tells how loud this room is, so every setting answers a sound
    // with the same energy.
    let mut click = vec![[0f32; 2]; (j.hz() * (plan.decay * 0.7 + 0.2)) as usize];
    click[0] = [1., 1.];
    let energy = render(&click).iter().map(|s| 0.5 * (s[0] * s[0] + s[1] * s[1]) as f64).sum::<f64>();
    let mut wet = render(x);
    let w = v.num("width") as f32;
    let g = (1. / energy.max(1e-12).sqrt()) as f32;
    wet.iter_mut().for_each(|s| {
        let (m, d) = (0.5 * (s[0] + s[1]) * g, 0.5 * (s[0] - s[1]) * g * w);
        *s = [m + d, m - d];
    });
    let before = audio::power(x);
    step_back(x, &mut wet, j.hz(), v.num("duck"));
    let level = dsp::db(audio::power(&wet)) + 2. * dsp::db(share(v.num("mix")).1 as f64) - dsp::db(before);
    blend(x, &wet, v.num("mix"), j.ms(v.maybe("pre-delay").unwrap_or(kind.pre)));
    Ok(json!({"decaySeconds": dsp::r(plan.decay, 2), "roomToDryDb": if before > 0. { dsp::r(level, 1) } else { Value::Null }}))
}

/// Filter each channel with its own response.
pub fn convolve(x: &[Frame], ir: &[Frame]) -> Vec<Frame> {
    let n = (ir.len() * 2).next_power_of_two().max(1 << 15);
    let step = n - ir.len();
    let mut planner = FftPlanner::new();
    let (fwd, inv) = (planner.plan_fft_forward(n), planner.plan_fft_inverse(n));
    let response = [0, 1].map(|c| {
        let mut h: Vec<Complex32> = (0..n).map(|i| Complex32::new(ir.get(i).map_or(0., |s| s[c]) / n as f32, 0.)).collect();
        fwd.process(&mut h);
        h
    });
    let parts: Vec<Vec<Frame>> = x
        .par_chunks(step)
        .map(|part| {
            let mut b: Vec<Complex32> = (0..n).map(|i| part.get(i).map_or(Complex32::default(), |s| Complex32::new(s[0], s[1]))).collect();
            fwd.process(&mut b);
            let mut y = vec![Complex32::default(); n];
            for k in 0..n {
                let (p, q) = (b[k], b[(n - k) % n].conj());
                let left = (p + q) * 0.5;
                let right = (p - q) * Complex32::new(0., -0.5);
                y[k] = left * response[0][k] + right * response[1][k] * Complex32::new(0., 1.);
            }
            inv.process(&mut y);
            y.iter().map(|v| [v.re, v.im]).collect()
        })
        .collect();
    let mut out = vec![[0f32; 2]; x.len()];
    for (i, p) in parts.iter().enumerate() {
        audio::add(&mut out, p, (i * step) as isize, 1.);
    }
    out
}

fn delay(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let gap = v.num("time") * j.hz();
    let fb = v.num("feedback") as f32;
    let mode = v.word("mode");
    let wobble = v.num("wobble") * 0.0011 * j.hz();
    let mut lines = [0, 1].map(|_| Line::new((gap * 1.04 + 2. * wobble) as usize + 16));
    let mut low = Slope::new(true, j.hz(), v.num("low-cut"), 6.);
    let mut high = Slope::new(false, j.hz(), v.num("high-cut"), 12.);
    let gaps = [gap, if mode == "wide" { gap * 1.03 } else { gap }];
    let mut wet = Vec::with_capacity(x.len());
    let k = pace(j.hz(), 300.);
    let mut drift = 0.;
    let mut dice = Dice::new(9);
    let mut goal = 0.;
    for (i, s) in x.iter().enumerate() {
        if i % 12000 == 0 {
            goal = dice.both();
        }
        drift += (goal - drift) * k;
        let t = i as f64 / j.hz();
        let move_ = wobble * (1. + 0.6 * (TAU * 0.7 * t).sin() * (t * 4.).min(1.) + 0.4 * drift);
        // The first echo comes on time. The unsteadiness adds a little after.
        let y = [0, 1].map(|c| lines[c].read((gaps[c] - 1. + move_).max(1.)));
        let back = [0, 1].map(|c| high.step(c, low.step(c, y[c] as f64)) as f32);
        let feed =
            if mode == "ping-pong" { [std::f32::consts::FRAC_1_SQRT_2 * (s[0] + s[1]) + fb * back[1], back[0]] } else { [s[0] + fb * back[0], s[1] + fb * back[1]] };
        lines[0].push(feed[0]);
        lines[1].push(feed[1]);
        wet.push(back);
    }
    step_back(x, &mut wet, j.hz(), v.num("duck"));
    let (d, w) = share(v.num("mix"));
    x.iter_mut().zip(&wet).for_each(|(s, y)| *s = [d * s[0] + w * y[0], d * s[1] + w * y[1]]);
    Ok(json!({"seconds": dsp::r(v.num("time"), 3)}))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{RATE, level, noise, play};
    use super::*;
    fn click(seconds: f64) -> Vec<Frame> {
        let mut x = vec![[0f32; 2]; (seconds * RATE as f64) as usize];
        x[0] = [1., 1.];
        x
    }
    /// Decay time from the slope between -5 and -35 dB of the energy left.
    fn decay(x: &[Frame], lo: f64, hi: f64) -> f64 {
        let mut y = x.to_vec();
        Slope::new(true, RATE as f64, lo, 24.).run(&mut y);
        Slope::new(false, RATE as f64, hi, 24.).run(&mut y);
        let mut left: Vec<f64> = y.iter().map(|s| (s[0] * s[0] + s[1] * s[1]) as f64).collect();
        for i in (0..left.len() - 1).rev() {
            left[i] += left[i + 1];
        }
        let at = |db: f64| left.iter().position(|v| *v < left[0] * dsp::power(db)).unwrap() as f64 / RATE as f64;
        2. * (at(-35.) - at(-5.))
    }
    #[test]
    fn rooms_last_as_long_as_asked() {
        for (kind, d) in [("hall", 2.5), ("room", 0.6), ("plate", 1.5)] {
            let (y, _) = play(&format!("reverb kind={kind} decay={d} mix=1 high-cut=20000 low-cut=20"), &click(d * 1.6));
            let got = decay(&y, 300., 1500.);
            assert!((got / d - 1.).abs() < 0.12, "{kind} {d}: {got}");
            assert!(decay(&y, 5000., 8000.) < 0.8 * got);
        }
    }
    #[test]
    fn every_room_answers_equally_loud_wide_and_dense() {
        let x = noise(3., 0.1);
        for kind in ROOMS.map(|r| r.name) {
            let (y, n) = play(&format!("reverb kind={kind} mix=1 low-cut=20 high-cut=20000 decay=0.8"), &x);
            let d = level(&y) - level(&x);
            assert!(d.abs() < 2.5, "{kind} {d} {n:?}");
            assert!(super::super::stereo::correlation(&y[24000..]).abs() < 0.35, "{kind}");
        }
        // No single echo stands out late in the decay.
        let (y, _) = play("reverb kind=hall decay=2 mix=1", &click(2.));
        let part = &y[24000..48000];
        let peak = audio::peak(part);
        assert!(2. * dsp::db(peak) - dsp::db(audio::power(part)) < 17.);
    }
    #[test]
    fn echoes_arrive_on_time_and_fade() {
        let (y, _) = play("delay time=0.25 feedback=0.5 mix=1 wobble=0 low-cut=10 high-cut=20000", &click(1.2));
        let at = |t: f64| y[(t * 48000.) as usize - 20..(t * 48000.) as usize + 40].iter().map(|s| s[0].abs()).fold(0f32, f32::max);
        assert!(at(0.25) > 0.6 && at(0.13) < 1e-3, "{}", at(0.25));
        assert!((at(0.5) / at(0.25) - 0.5).abs() < 0.12 && (at(0.75) / at(0.25) - 0.25).abs() < 0.1, "{} {}", at(0.5) / at(0.25), at(0.75) / at(0.25));
        let (y, _) = play("delay time=0.25 feedback=0.5 mode=ping-pong mix=1 wobble=0", &click(1.2));
        let side = |t: f64, c: usize| y[(t * 48000.) as usize - 20..(t * 48000.) as usize + 200].iter().map(|s| s[c].abs()).fold(0f32, f32::max);
        assert!(side(0.25, 0) > 0.3 && side(0.25, 1) < 1e-4 && side(0.5, 1) > 0.15 && side(0.5, 0) < 1e-4);
    }
    #[test]
    fn convolution_with_a_click_returns_the_sound() {
        let x = noise(2., 0.1);
        let ir = vec![[0.5, 0.25], [0., 0.], [0.25, 0.]];
        let y = convolve(&x, &ir);
        for i in [0, 5, 32767, 32768, 40000, 95999] {
            let want = [0.5 * x[i][0] + if i > 1 { 0.25 * x[i - 2][0] } else { 0. }, 0.25 * x[i][1]];
            assert!((y[i][0] - want[0]).abs() < 1e-5 && (y[i][1] - want[1]).abs() < 1e-5, "{i}");
        }
    }
}
