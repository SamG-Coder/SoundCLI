//! Dynamics: compressors, limiter, gate, ducking, levelling.
use super::{Effect, Job, apply_db, loudness, no_tail, restore, spectra::Spectra};
use crate::{
    audio,
    dsp::{self, Frame},
    filter::{Follow, Shape, Slope, Split, Svf, pace},
    meter,
    param::{Param, Values, auto, choice, data, num, text, time},
    problem,
};
use anyhow::{Result, ensure};
use rayon::prelude::*;
use serde_json::{Value, json};

const THRESHOLD: Param = auto("threshold", "dB", -80., 0., "Level where it starts. Usually set from the sound itself");
const RATIO: Param = num("ratio", "to 1", 1., 100., 3., "Strength. 2 is gentle, 4 firm, 10 and more is limiting");
const KNEE: Param = num("knee", "dB", 0., 30., 6., "Softness of the start");
const ATTACK: Param = num("attack", "ms", 0.01, 500., 10., "Time to react");
const RELEASE: Param = auto("release", "ms", 1., 5000., "Time to let go. Usually adapts: quick after peaks, slow after long loud parts");
const MAKEUP: Param = auto("makeup", "dB", -24., 36., "Gain afterwards. Usually keeps the loudness as it was");
const BY: Param = text("by", "Listen to this track or file instead of the sound itself");

pub const LIST: &[Effect] = &[
    Effect {
        name: "compressor",
        group: "dynamics",
        about: "Even out loud and quiet moments",
        params: &[
            THRESHOLD,
            RATIO,
            KNEE,
            ATTACK,
            RELEASE,
            MAKEUP,
            choice("detect", &["rms", "peak"], "React to the average or to every peak"),
            num("low-cut", "Hz", 0., 1000., 0., "Do not react to anything below, so bass does not pump the rest"),
            num("lookahead", "ms", 0., 20., 0., "React early by this much"),
            num("range", "dB", 1., 60., 40., "Most reduction"),
            BY,
        ],
        tail: no_tail,
        run: |j, v, x| {
            let key = v.text("by").map(|n| (j.other)(n)).transpose()?;
            let before = loudness(x, j.rate);
            let level = envelope(key.as_deref().map_or(&x[..], |k| &k[..]), x.len(), j, v.word("detect") == "peak", v.num("low-cut"));
            let threshold = v.maybe("threshold").unwrap_or_else(|| usual(&level));
            let mut c = Curve { threshold, ratio: v.num("ratio"), knee: v.num("knee"), range: v.num("range") }.follow(j.hz(), v.num("attack"), v.maybe("release"));
            let ahead = j.ms(v.num("lookahead"));
            let gain: Vec<f32> = (0..x.len()).map(|i| -c(level[(i + ahead).min(level.len() - 1)] as f64) as f32).collect();
            apply_db(x, &gain);
            let makeup = match v.maybe("makeup") {
                Some(g) => {
                    audio::scale(x, dsp::gain(g) as f32);
                    g
                }
                None => restore(x, j.rate, before),
            };
            Ok(json!({"thresholdDb": dsp::r(threshold, 1), "reductionDb": reduction(&gain), "makeupDb": dsp::r(makeup, 1)}))
        },
    },
    Effect {
        name: "multiband",
        group: "dynamics",
        about: "Compress low, middle and high parts separately. Settings may be one number or a list with one per band",
        params: &[
            data("split", "Frequencies between the bands. Usually [120, 1200, 6000]"),
            data("threshold", "Level where each band starts, dB. Usually set from the band itself"),
            data("ratio", "Strength per band. Usually 2.5"),
            data("attack", "Time to react per band, ms. Usually slower for lower bands"),
            data("release", "Time to let go per band, ms. Usually 160"),
            data("gain", "Gain per band afterwards, dB. Usually 0"),
            MAKEUP,
        ],
        tail: no_tail,
        run: multiband,
    },
    Effect {
        name: "limiter",
        group: "dynamics",
        about: "Hold every peak below a ceiling, also the ones between samples. Raise gain to make the sound louder",
        params: &[
            num("ceiling", "dBTP", -30., 0., -1., "Highest peak that may remain"),
            num("gain", "dB", -24., 36., 0., "Turn up first"),
            num("release", "ms", 1., 2000., 90., "Time to let go"),
            num("lookahead", "ms", 0.2, 20., 3., "Time to turn down smoothly before a peak"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            audio::scale(x, dsp::gain(v.num("gain")) as f32);
            let r = limit(x, j.rate, v.num("ceiling"), v.num("release"), v.num("lookahead"));
            Ok(json!({"reductionDb": reduction(&r), "truePeakDb": dsp::r(meter::true_peak(x), 2)}))
        },
    },
    Effect {
        name: "gate",
        group: "dynamics",
        about: "Close while the sound is quiet, to remove spill and noise between notes. A low ratio only lowers it gently",
        params: &[
            auto("threshold", "dB", -90., 0., "Level where it opens. Usually between the quiet and the loud parts"),
            num("hysteresis", "dB", 0., 20., 4., "It closes this much lower than it opens"),
            num("ratio", "to 1", 1., 100., 100., "Strength below the threshold. 2 is a gentle expander"),
            num("range", "dB", 1., 100., 60., "Most reduction"),
            num("attack", "ms", 0.05, 200., 1., "Time to open"),
            num("hold", "ms", 0., 2000., 40., "Time to stay open"),
            num("release", "ms", 1., 5000., 120., "Time to close"),
            num("low-cut", "Hz", 0., 5000., 0., "Do not react to anything below"),
            BY,
        ],
        tail: no_tail,
        run: gate,
    },
    Effect {
        name: "de-esser",
        group: "dynamics",
        about: "Soften sharp S and T sounds in a voice",
        params: &[
            num("freq", "Hz", 2000., 14000., 5800., "Where the sharp sounds start"),
            num("threshold", "dB", -40., 10., -14., "Level of the high part where it starts, counted from the level of the voice"),
            num("ratio", "to 1", 1., 20., 4., "Strength"),
            num("range", "dB", 1., 30., 9., "Most reduction"),
        ],
        tail: no_tail,
        run: de_ess,
    },
    Effect {
        name: "transient",
        group: "dynamics",
        about: "Make attacks sharper or softer and the ringing longer or shorter, whatever the level",
        params: &[num("attack", "dB", -18., 18., 0., "Change of the start of each hit"), num("sustain", "dB", -18., 18., 0., "Change of what rings on")],
        tail: no_tail,
        run: |j, v, x| {
            let (attack, sustain) = (v.num("attack"), v.num("sustain"));
            let rate = j.hz();
            let mut e = [Follow::new(rate, 0.4, 50., 0.), Follow::new(rate, 22., 75., 0.), Follow::new(rate, 0.4, 420., 0.)];
            let ahead = j.ms(1.);
            let raw: Vec<f32> = (0..x.len())
                .map(|i| {
                    let s = x[(i + ahead).min(x.len() - 1)];
                    let p = s[0].abs().max(s[1].abs()) as f64;
                    let [a, b, c] = [0, 1, 2].map(|k| e[k].step(p) + 1e-6);
                    let start = (20. * (a / b).log10()).clamp(0., 12.) / 12.;
                    let ring = (20. * (c / a).log10()).clamp(0., 12.) / 12.;
                    (start * attack + ring * sustain) as f32
                })
                .collect();
            let mut s = 0f32;
            let k = pace(rate, 0.6) as f32;
            let gain: Vec<f32> = raw
                .iter()
                .map(|g| {
                    s += (g - s) * k;
                    s
                })
                .collect();
            apply_db(x, &gain);
            Ok(
                json!({"changeDb": {"highest": dsp::r(gain.iter().fold(0f32, |m, g| m.max(*g)) as f64, 1), "lowest": dsp::r(gain.iter().fold(0f32, |m, g| m.min(*g)) as f64, 1)}}),
            )
        },
    },
    Effect {
        name: "duck",
        group: "dynamics",
        about: "Step back while another track plays, or in a steady pulse when no track is named",
        params: &[
            BY,
            num("amount", "dB", 0., 60., 6., "How far to step back"),
            time("every", 0.05, 30., "1/4", "Length of the pulse when no track is named"),
            num("attack", "ms", 0.1, 1000., 8., "Time to step back"),
            num("release", "ms", 5., 5000., 180., "Time to return"),
            auto("threshold", "dB", -80., 0., "Level of the other track that counts. Usually 18 dB below its loud parts"),
        ],
        tail: no_tail,
        run: duck,
    },
    Effect {
        name: "carve",
        group: "dynamics",
        about: "Make room for another track: lower only the frequencies that track needs, only while it needs them",
        params: &[
            BY,
            num("amount", "dB", 0., 24., 4., "Most reduction"),
            num("from", "Hz", 20., 10000., 120., "Leave everything below alone"),
            num("to", "Hz", 60., 20000., 9000., "Leave everything above alone"),
            num("attack", "ms", 1., 500., 15., "Time to step back"),
            num("release", "ms", 10., 3000., 160., "Time to return"),
        ],
        tail: no_tail,
        run: carve,
    },
    Effect {
        name: "leveler",
        group: "dynamics",
        about: "Ride the volume slowly like a careful hand, for speech and vocals that wander in level",
        params: &[
            auto("target", "LUFS", -60., 0., "Loudness to hold. Usually the sound's own middle loudness"),
            num("range", "dB", 1., 30., 9., "Most change up or down"),
            num("speed", "ms", 50., 10000., 700., "Time over which the hand moves"),
            num("amount", "", 0., 1., 0.8, "Share of the difference to correct"),
        ],
        tail: no_tail,
        run: level,
    },
];

/// Level in dB per frame, both channels linked.
fn envelope(key: &[Frame], n: usize, j: &Job, peak: bool, low_cut: f64) -> Vec<f32> {
    let mut cut = (low_cut > 0.).then(|| Slope::new(true, j.hz(), low_cut, 12.));
    let mut mean = Follow::new(j.hz(), 5., 5., 0.);
    (0..n)
        .map(|i| {
            let mut s = key.get(i).copied().unwrap_or_default().map(f64::from);
            if let Some(f) = &mut cut {
                s = [f.step(0, s[0]), f.step(1, s[1])];
            }
            let p = if peak { (s[0] * s[0]).max(s[1] * s[1]) } else { mean.step(0.5 * (s[0] * s[0] + s[1] * s[1])) };
            dsp::db(p) as f32
        })
        .collect()
}
/// A threshold that touches the louder third of the sound.
fn usual(level: &[f32]) -> f64 {
    let some: Vec<f32> = level.iter().step_by(97).copied().filter(|l| *l > -70.).collect();
    if some.is_empty() {
        return -20.;
    }
    let top = dsp::percentile(&some, 0.95);
    let loud: Vec<f32> = some.into_iter().filter(|l| *l as f64 > top - 35.).collect();
    dsp::percentile(&loud, 0.62)
}
struct Curve {
    threshold: f64,
    ratio: f64,
    knee: f64,
    range: f64,
}
impl Curve {
    /// Reduction in dB for a steady level.
    fn at(&self, level: f64) -> f64 {
        let over = level - self.threshold;
        let share = 1. - 1. / self.ratio;
        let r = if 2. * over <= -self.knee {
            0.
        } else if 2. * over < self.knee {
            share * (over + self.knee / 2.).powi(2) / (2. * self.knee)
        } else {
            share * over
        };
        r.min(self.range)
    }
    /// Reduction over time. Without a release it adapts to the music.
    fn follow(self, rate: f64, attack: f64, release: Option<f64>) -> impl FnMut(f64) -> f64 {
        let mut fast = Follow::new(rate, attack, release.unwrap_or(90.), 0.);
        let mut slow = release.is_none().then(|| Follow::new(rate, 280., 900., 0.));
        move |level| {
            let want = self.at(level);
            let f = fast.step(want);
            match &mut slow {
                Some(s) => f.max(0.75 * s.step(want)),
                None => f,
            }
        }
    }
}
/// What a gain curve in dB did, for the report.
pub fn reduction(gain: &[f32]) -> Value {
    let some: Vec<f32> = gain.iter().step_by(31).map(|g| -*g).collect();
    let active: Vec<f32> = some.iter().copied().filter(|g| *g > 0.3).collect();
    let most = gain.iter().fold(0f32, |m, g| m.max(-g));
    json!({"typical": dsp::r(if active.is_empty() { 0. } else { dsp::median(&active) }, 1), "most": dsp::r(most as f64, 1), "activeShare": dsp::r(active.len() as f64 / some.len().max(1) as f64, 2)})
}

/// One number for all bands, or a list with one per band.
fn per_band(v: &Values, name: &str, n: usize, usual: &[f64]) -> Result<Vec<Option<f64>>> {
    let wrong = || problem("bad-value", format!("multiband {name} cannot be {}", v.data(name)), format!("Use one number or a list of {n} numbers"));
    match v.data(name) {
        Value::Null => Ok((0..n).map(|i| usual.get(i.min(usual.len().saturating_sub(1))).copied()).collect()),
        Value::Array(l) => {
            ensure!(l.len() == n, wrong());
            l.iter().map(|x| if x.is_null() { Ok(None) } else { x.as_f64().map(Some).ok_or_else(wrong) }).collect()
        }
        x => Ok(vec![Some(x.as_f64().ok_or_else(wrong)?); n]),
    }
}
/// Frequencies between the bands of `multiband`.
fn edges(v: &Values) -> Result<Vec<f64>> {
    let edges: Vec<f64> = match v.data("split") {
        Value::Null => vec![120., 1200., 6000.],
        s => s.as_array().map(|l| l.iter().filter_map(Value::as_f64).collect()).unwrap_or_default(),
    };
    let fine = (1..=5).contains(&edges.len()) && edges.windows(2).all(|w| w[1] > w[0] * 1.3) && edges[0] >= 30. && edges[edges.len() - 1] <= 16000.;
    ensure!(fine, problem("bad-value", format!("multiband split cannot be {}", v.data("split")), "Use one to five rising frequencies such as [120, 1200, 6000]"));
    Ok(edges)
}
/// Find mistakes before any work starts.
pub fn check(v: &Values) -> Result<()> {
    let n = edges(v)?.len() + 1;
    ["threshold", "ratio", "attack", "release", "gain"].iter().try_for_each(|k| per_band(v, k, n, &[]).map(|_| ()))
}
fn multiband(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let edges = edges(v)?;
    let n = edges.len() + 1;
    let (threshold, ratio, attack, release, gain) = (
        per_band(v, "threshold", n, &[])?,
        per_band(v, "ratio", n, &[2.5])?,
        per_band(v, "attack", n, &[25., 15., 8., 4., 3., 2.])?,
        per_band(v, "release", n, &[160.])?,
        per_band(v, "gain", n, &[0.])?,
    );
    let before = loudness(x, j.rate);
    let bands = Split::new(j.hz(), &edges).bands(x);
    let done: Vec<(Vec<Frame>, Value)> = bands
        .into_par_iter()
        .enumerate()
        .map(|(i, mut b)| {
            let level = envelope(&b, b.len(), j, false, 0.);
            let t = threshold[i].unwrap_or_else(|| usual(&level));
            let mut c = Curve { threshold: t, ratio: ratio[i].unwrap_or(2.5).max(1.), knee: 6., range: 30. }.follow(j.hz(), attack[i].unwrap_or(10.), release[i]);
            let g: Vec<f32> = level.iter().map(|l| -c(*l as f64) as f32).collect();
            apply_db(&mut b, &g);
            audio::scale(&mut b, dsp::gain(gain[i].unwrap_or(0.)) as f32);
            let from = if i == 0 { 20. } else { edges[i - 1] };
            let to = edges.get(i).copied().unwrap_or(20000.);
            (b, json!({"hz": [from, to], "thresholdDb": dsp::r(t, 1), "reductionDb": reduction(&g)}))
        })
        .collect();
    x.par_iter_mut().enumerate().for_each(|(i, s)| *s = done.iter().fold([0.; 2], |a, (b, _)| [a[0] + b[i][0], a[1] + b[i][1]]));
    let makeup = match v.maybe("makeup") {
        Some(g) => {
            audio::scale(x, dsp::gain(g) as f32);
            g
        }
        None => restore(x, j.rate, before),
    };
    Ok(json!({"bands": done.into_iter().map(|d| d.1).collect::<Vec<_>>(), "makeupDb": dsp::r(makeup, 1)}))
}

/// Peak at each frame, reading three points up to the next one.
fn peaks_between(x: &[Frame], floor: f32) -> Vec<f32> {
    const TAPS: usize = 24;
    let table: Vec<[f32; TAPS]> = (1..4)
        .map(|p| {
            let d = p as f64 / 4.;
            let h: [f64; TAPS] = std::array::from_fn(|i| {
                let t = i as f64 - 11. - d;
                dsp::kaiser(t / 12., 7.) * if t.abs() < 1e-9 { 1. } else { (std::f64::consts::PI * t).sin() / (std::f64::consts::PI * t) }
            });
            let s: f64 = h.iter().sum();
            h.map(|v| (v / s) as f32)
        })
        .collect();
    let n = x.len();
    let mut out: Vec<f32> = x.par_iter().map(|v| v[0].abs().max(v[1].abs())).collect();
    let own = out.clone();
    out.par_chunks_mut(8192).enumerate().for_each(|(c, part)| {
        for (k, o) in part.iter_mut().enumerate() {
            let i = c * 8192 + k;
            // Well below the ceiling nothing between the samples can reach it.
            let near = own[i.saturating_sub(2)..(i + 4).min(n)].iter().fold(0f32, |m, v| m.max(*v));
            if near < floor {
                continue;
            }
            for h in &table {
                let mut y = [0f32; 2];
                for (t, w) in h.iter().enumerate() {
                    if let Some(s) = (i + t).checked_sub(11).and_then(|p| x.get(p)) {
                        y[0] += w * s[0];
                        y[1] += w * s[1];
                    }
                }
                *o = o.max(y[0].abs()).max(y[1].abs());
            }
        }
    });
    out
}
/// Lowest value among each frame and the next `n - 1`.
fn lowest_ahead(v: &[f32], n: usize) -> Vec<f32> {
    let mut out = vec![0f32; v.len()];
    let mut q = std::collections::VecDeque::new();
    for i in (0..v.len()).rev() {
        while q.back().is_some_and(|k: &usize| v[*k] >= v[i]) {
            q.pop_back();
        }
        q.push_back(i);
        if q[0] >= i + n {
            q.pop_front();
        }
        out[i] = v[q[0]];
    }
    out
}
/// Mean of each value and the `n - 1` before it. Starts with the first value.
fn average_behind(v: &[f32], n: usize) -> Vec<f32> {
    let Some(first) = v.first() else { return Vec::new() };
    let mut sum = *first as f64 * n as f64;
    (0..v.len())
        .map(|i| {
            sum += v[i] as f64 - if i >= n { v[i - n] } else { *first } as f64;
            (sum / n as f64) as f32
        })
        .collect()
}
/// Hold the true peak at or below the ceiling. Returns the gain used in dB.
pub fn limit(x: &mut [Frame], rate: u32, ceiling_db: f64, release: f64, lookahead: f64) -> Vec<f32> {
    let n = x.len();
    let mut used = vec![0f32; n];
    if n == 0 {
        return used;
    }
    let reach = ((lookahead * rate as f64 / 1000.) as usize).max(4);
    let goal = dsp::gain(ceiling_db);
    for round in 0..3 {
        let peak = peaks_between(x, goal as f32 * 0.5);
        if round > 0 && peak.iter().all(|p| *p <= goal as f32 * 1.0005) {
            break;
        }
        // A peak between two samples concerns both.
        let need: Vec<f32> = (0..n)
            .map(|i| {
                let p = peak[i].max(if i > 0 { peak[i - 1] } else { 0. });
                if p > goal as f32 { (20. * (goal as f32 * 0.9995 / p).log10()).max(-100.) } else { 0. }
            })
            .collect();
        let first = lowest_ahead(&need, reach + 1);
        // Let go in two speeds: quickly after a short peak, slowly after many.
        let (quick, slow) = (pace(rate as f64, release) as f32, pace(rate as f64, release * 6.) as f32);
        let (mut a, mut b) = (0f32, 0f32);
        let sag = pace(rate as f64, release * 2.) as f32;
        let held: Vec<f32> = first
            .iter()
            .map(|w| {
                a = w.min(a + (0. - a) * quick);
                b += (w - b) * if *w < b { sag } else { slow };
                a = a.min(0.6 * b);
                a.min(*w)
            })
            .collect();
        let half = reach.div_ceil(2);
        let smooth = average_behind(&average_behind(&held, half), reach + 1 - half);
        apply_db(x, &smooth);
        used.iter_mut().zip(&smooth).for_each(|(u, s)| *u += s);
    }
    let over = meter::true_peak(x) - ceiling_db;
    if over > 0. {
        audio::scale(x, dsp::gain(-over) as f32);
        used.iter_mut().for_each(|u| *u -= over as f32);
    }
    used
}

fn gate(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let key = v.text("by").map(|n| (j.other)(n)).transpose()?;
    let raw = envelope(key.as_deref().map_or(&x[..], |k| &k[..]), x.len(), j, true, v.num("low-cut"));
    let mut hold = Follow::new(j.hz(), 0.05, 12., -120.);
    let level: Vec<f32> = raw.iter().map(|l| hold.step(*l as f64) as f32).collect();
    let open = v.maybe("threshold").unwrap_or_else(|| between(&level));
    let close = open - v.num("hysteresis");
    let (ratio, range, stay) = (v.num("ratio"), v.num("range"), j.ms(v.num("hold")));
    // Following in dB, most of the way takes four time constants.
    let mut gain = Follow { up: pace(j.hz(), v.num("attack") / 4.), down: pace(j.hz(), v.num("release") / 3.), v: -range };
    let ahead = j.ms(v.num("attack").min(5.) * 1.2);
    let (mut is_open, mut left, mut opened) = (false, 0usize, 0usize);
    let g: Vec<f32> = (0..x.len())
        .map(|i| {
            let l = level[(i + ahead).min(level.len() - 1)] as f64;
            if l >= open {
                opened += usize::from(!is_open);
                is_open = true;
                left = stay;
            } else if l < close {
                if left > 0 { left -= 1 } else { is_open = false }
            }
            let want = if is_open { 0. } else { ((l - open).min(0.) * (ratio - 1.)).max(-range) };
            gain.step(want) as f32
        })
        .collect();
    apply_db(x, &g);
    let shut = g.iter().filter(|g| **g < -3.).count() as f64 / g.len().max(1) as f64;
    Ok(json!({"thresholdDb": dsp::r(open, 1), "opened": opened, "closedShare": dsp::r(shut, 2)}))
}
/// The level that best separates quiet from loud moments.
fn between(level: &[f32]) -> f64 {
    let some: Vec<f32> = level.iter().step_by(61).copied().filter(|l| *l > -100.).collect();
    if some.is_empty() {
        return -50.;
    }
    let (low, high) = (dsp::percentile(&some, 0.1), dsp::percentile(&some, 0.95));
    if high - low < 12. {
        return low - 6.;
    }
    low + 0.4 * (high - low)
}

fn de_ess(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    const STEP: usize = 16;
    let hz = v.num("freq");
    let voice = loudness(x, j.rate);
    if voice <= dsp::FLOOR {
        return Ok(Value::Null);
    }
    let threshold = voice + v.num("threshold");
    let mut high = Slope::new(true, j.hz(), hz, 24.);
    let (mut a, mut b) = (Follow::new(j.hz(), 0.6, 8., 0.), Follow::new(j.hz(), 0.6, 8., 0.));
    let level: Vec<(f32, f32)> = x
        .chunks(STEP)
        .map(|part| {
            for s in part {
                let y = [high.step(0, s[0] as f64), high.step(1, s[1] as f64)];
                a.step((y[0] * y[0]).max(y[1] * y[1]));
                b.step(((s[0] * s[0]).max(s[1] * s[1])) as f64);
            }
            (dsp::db(a.v) as f32, dsp::db(b.v) as f32)
        })
        .collect();
    let share = 1. - 1. / v.num("ratio");
    let mut move_ = Follow::new(j.hz() / STEP as f64, 0.8, 45., 0.);
    let mut f = Svf::new(Shape::HighShelf, j.hz(), hz * 0.85, 0.8, 0.);
    let mut used = Vec::with_capacity(level.len());
    for (k, part) in x.chunks_mut(STEP).enumerate() {
        // Sharp sounds are loud in the high part and have little below it.
        let (h, all) = level[(k + 2).min(level.len() - 1)];
        let sharp = ((h as f64 - all as f64 + 14.) / 6.).clamp(0., 1.);
        let want = ((h as f64 - threshold).max(0.) * share * sharp).min(v.num("range"));
        let g = -move_.step(want);
        f.set(Shape::HighShelf, j.hz(), hz * 0.85, 0.8, g);
        f.run(part);
        used.push(g as f32);
    }
    let hits = dsp::join(dsp::runs(used.iter().map(|g| *g < -1.5)), (j.hz() * 0.05) as usize / STEP, 1).len();
    Ok(json!({"softened": hits, "reductionDb": reduction(&used)}))
}

fn duck(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let amount = v.num("amount");
    let (attack, release) = (v.num("attack"), v.num("release"));
    let mut env = Follow::new(j.hz(), attack / 2., release / 2., 0.);
    let gain: Vec<f32> = if let Some(name) = v.text("by") {
        let key = (j.other)(name)?;
        let mut hold = Follow::new(j.hz(), 0.5, 30., -120.);
        let level: Vec<f32> = envelope(&key, x.len(), j, true, 0.).iter().map(|l| hold.step(*l as f64) as f32).collect();
        let some: Vec<f32> = level.iter().step_by(61).copied().filter(|l| *l > -90.).collect();
        let threshold = v.maybe("threshold").unwrap_or_else(|| if some.is_empty() { 0. } else { dsp::percentile(&some, 0.9) - 18. });
        let ahead = j.ms(attack.min(10.));
        (0..x.len())
            .map(|i| {
                let l = level[(i + ahead).min(level.len() - 1)] as f64;
                -(env.step(((l - threshold + 3.) / 6.).clamp(0., 1.)) * amount) as f32
            })
            .collect()
    } else {
        // A pulse steps back at once and returns before the next one.
        let every = v.num("every");
        let back = (release / 1000.).min(every * 0.95);
        (0..x.len())
            .map(|i| {
                let t = (i as f64 / j.hz()) % every;
                let a = attack / 1000.;
                let p = if t < a { 1. } else { 1. - dsp::ease(((t - a) / back).min(1.)) };
                -(p * amount) as f32
            })
            .collect()
    };
    apply_db(x, &gain);
    Ok(json!({"reductionDb": reduction(&gain)}))
}

/// Bands of a third of an octave: a band steps back as far as the other track
/// is present in it and this one is strong enough to hide it.
fn carve(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let name = v.text("by").ok_or_else(|| problem("missing-setting", "carve needs the track to make room for", "Write carve by=Vocals"))?;
    let (lo, hi) = (v.num("from"), v.num("to").min(j.hz() * 0.45));
    ensure!(hi > lo * 1.2, problem("bad-value", format!("carve cannot work from {lo} to {hi} Hz"), "Choose to well above from"));
    let key = (j.other)(name)?;
    let s = Spectra::new(j.hz(), 40.);
    let (step, count) = (j.hz() / s.n as f64, s.count(x.len()));
    let bands = ((hi / lo).log2() * 3.).ceil() as usize;
    let centre = |b: usize| lo * 2f64.powf((b as f64 + 0.5) / 3.);
    let edges: Vec<(usize, usize)> = (0..bands)
        .map(|b| ((lo * 2f64.powf(b as f64 / 3.) / step).round() as usize, ((lo * 2f64.powf((b + 1) as f64 / 3.) / step).round() as usize).min(s.half - 1)))
        .collect();
    // Bands narrower than a bin read the bin they lie in.
    let levels = |x: &[Frame]| -> Vec<Vec<f32>> {
        s.power(x, count).into_iter().map(|p| edges.iter().map(|(a, z)| dsp::db(p[*a..(*z).max(a + 1)].iter().map(|v| *v as f64).sum()) as f32).collect()).collect()
    };
    let (own, other) = (levels(x), levels(&key));
    let loud: Vec<f32> = other.iter().map(|b| b.iter().fold(f32::MIN, |m, v| m.max(*v))).collect();
    let playing: Vec<f32> = loud.iter().copied().filter(|l| *l > -80.).collect();
    if playing.is_empty() {
        return Ok(json!({"note": format!("{name} is silent here, so nothing steps back")}));
    }
    let top = dsp::percentile(&playing, 0.9);
    let amount = v.num("amount");
    let want = |i: usize, b: usize| -> f64 {
        let (k, y) = (other[i][b] as f64, own[i][b] as f64);
        amount * ((k - top + 30.) / 12.).clamp(0., 1.) * ((y - k + 18.) / 12.).clamp(0., 1.)
    };
    let frame = j.hz() / s.hop as f64;
    let (down, up) = (pace(frame, v.num("attack")), pace(frame, v.num("release")));
    let mut now = vec![0f64; bands];
    // The next window is known, so a step back is ready when it is needed.
    let cut: Vec<Vec<f32>> = (0..count)
        .map(|i| {
            for (b, g) in now.iter_mut().enumerate() {
                let w = want(i, b).max(want((i + 1).min(count - 1), b));
                *g += (w - *g) * if w > *g { down } else { up };
            }
            // Soft shoulders without losing depth in the middle.
            let side = |b: Option<usize>| b.and_then(|b| now.get(b)).map_or(0., |g| 0.6 * g);
            (0..bands).map(|b| now[b].max(side(b.checked_sub(1))).max(side(Some(b + 1))) as f32).collect()
        })
        .collect();
    // Where every bin lies between the centres of two bands.
    let place: Vec<Option<(usize, f32)>> = (0..s.half)
        .map(|k| {
            let hz = k as f64 * step;
            (hz >= lo && hz <= hi).then(|| {
                let p = ((hz / centre(0)).log2() * 3.).clamp(0., bands as f64 - 1.);
                (p as usize, p.fract() as f32)
            })
        })
        .collect();
    s.shape(x, |i| place.iter().map(|p| p.map_or(1., |(b, f)| 10f32.powf(-(cut[i][b] * (1. - f) + cut[i][(b + 1).min(bands - 1)] * f) / 20.))).collect());
    let mean = |b: usize| dsp::mean(&cut.iter().map(|c| c[b]).collect::<Vec<_>>());
    let most = (0..bands).max_by(|a, b| mean(*a).total_cmp(&mean(*b))).unwrap();
    let deepest: Vec<f32> = cut.iter().map(|c| -c.iter().fold(0f32, |m, v| m.max(*v))).collect();
    Ok(json!({"reductionDb": reduction(&deepest), "mostlyAroundHz": centre(most).round()}))
}
fn level(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let hop = (j.rate / 10) as usize;
    let (_, short) = meter::course(x, j.rate, 2);
    let top = short.iter().fold(dsp::FLOOR, |m, l| m.max(*l));
    let loud: Vec<f32> = short.iter().filter(|l| **l > top - 24. && **l > -65.).map(|l| *l as f32).collect();
    if loud.len() < 3 {
        return Ok(json!({"note": "Too short or too quiet to level"}));
    }
    let target = v.maybe("target").unwrap_or_else(|| dsp::median(&loud));
    let (range, amount) = (v.num("range"), v.num("amount"));
    // Quiet gaps keep the gain of the speech around them.
    let mut want: Vec<Option<f64>> = short.iter().map(|l| (*l > top - 24. && *l > -65.).then(|| ((target - l) * amount).clamp(-range, range))).collect();
    let known: Vec<usize> = (0..want.len()).filter(|i| want[*i].is_some()).collect();
    for i in 0..want.len() {
        if want[i].is_none() {
            let k = known.partition_point(|n| *n < i);
            let (a, b) = (k.checked_sub(1).map(|k| known[k]), known.get(k).copied());
            want[i] = match (a, b) {
                (Some(a), Some(b)) => {
                    let f = (i - a) as f64 / (b - a) as f64;
                    Some(want[a].unwrap() * (1. - f) + want[b].unwrap() * f)
                }
                (Some(a), None) => want[a],
                (None, Some(b)) => want[b],
                _ => Some(0.),
            };
        }
    }
    let raw: Vec<f32> = want.iter().map(|w| w.unwrap() as f32).collect();
    let radius = ((v.num("speed") / 100. / 2.).round() as usize).max(1);
    let hand = dsp::smooth(&dsp::smooth(&raw, radius), radius);
    let gain: Vec<f32> = (0..x.len())
        .map(|i| {
            // Each reading covers 0.4 s, so its centre lies 0.2 s after its start.
            let p = (i as f64 / hop as f64 - 2.).clamp(0., (hand.len() - 1) as f64);
            let k = p as usize;
            let f = p.fract() as f32;
            hand[k] + f * (hand[(k + 1).min(hand.len() - 1)] - hand[k])
        })
        .collect();
    apply_db(x, &gain);
    let (_, after) = meter::course(x, j.rate, 2);
    let wander = |s: &[f64]| {
        let v: Vec<f32> = s.iter().filter(|l| **l > top - 24. && **l > -65.).map(|l| *l as f32).collect();
        if v.is_empty() { 0. } else { dsp::percentile(&v, 0.9) - dsp::percentile(&v, 0.1) }
    };
    Ok(
        json!({"targetLufs": dsp::r(target, 1), "wanderDb": {"before": dsp::r(wander(&short), 1), "after": dsp::r(wander(&after), 1)}, "gainDb": {"lowest": dsp::r(gain.iter().fold(99f32, |m, g| m.min(*g)) as f64, 1), "highest": dsp::r(gain.iter().fold(-99f32, |m, g| m.max(*g)) as f64, 1)}}),
    )
}

#[cfg(test)]
mod tests {
    use super::super::tests::{RATE, level, noise, play};
    use super::*;
    use crate::audio::tests::sine;
    fn step(quiet: f64, loud: f64) -> Vec<Frame> {
        let mut x = sine(1000., RATE, 1., quiet);
        x.extend(sine(1000., RATE, 1., loud));
        x
    }
    #[test]
    fn compression_follows_threshold_and_ratio() {
        // A sine at -23 dB mean and one at -9 dB, threshold -21, ratio 4.
        let x = step(dsp::gain(-20.), dsp::gain(-6.));
        let (y, n) = play("compressor threshold=-21 ratio=4 knee=0 makeup=0 release=100", &x);
        assert!((level(&y[..48000]) + 23.01).abs() < 0.05);
        let out = level(&y[48000..]);
        assert!((out - (-21. + (21. - 9.01) / 4.)).abs() < 0.15, "{out} {n:?}");
        // The loudness stays by default, and another sound can steer it.
        let (y, _) = play("compressor ratio=6", &x);
        assert!((loudness(&y, RATE) - loudness(&x, RATE)).abs() < 0.1);
        let steady = sine(1000., RATE, 2., 0.2);
        let (y, _) = play("compressor by=bursts threshold=-40 ratio=10 makeup=0 release=20", &steady);
        assert!(level(&y[12000..22000]) < level(&steady) - 20. && (level(&y[36000..47000]) - level(&steady)).abs() < 0.5);
    }
    #[test]
    fn the_limiter_never_lets_a_peak_through() {
        let mut x = noise(2., 0.4);
        x.extend(sine(11025., RATE, 1., 1.4));
        x.extend(sine(55., RATE, 1., 1.2));
        for (c, g) in [(-1., 0.), (-6., 12.), (-0.1, 6.)] {
            let (y, n) = play(&format!("limiter ceiling={c} gain={g}"), &x);
            let p = meter::true_peak(&y);
            assert!(p <= c + 0.01 && p > c - 0.6, "{p} {c} {n:?}");
        }
        // Nothing happens below the ceiling.
        let q = sine(1000., RATE, 1., 0.5);
        assert_eq!(play("limiter ceiling=-1", &q).0, q);
        // A steady tone stays clean.
        let (y, _) = play("limiter ceiling=-6", &sine(100., RATE, 1., 1.));
        let mut z = y.clone();
        let fit = dsp::gain(-6.) as f32;
        let ideal = sine(100., RATE, 1., 1.);
        z.iter_mut().zip(&ideal).for_each(|(a, b)| a[0] -= b[0] * fit);
        let rest: f64 = z[24000..].iter().map(|v| (v[0] as f64).powi(2)).sum::<f64>() / 24000.;
        assert!(dsp::db(rest) < -38., "{}", dsp::db(rest));
    }
    #[test]
    fn a_gate_closes_between_sounds() {
        let x = step(0.002, 0.5);
        let (y, n) = play("gate threshold=-30", &x);
        assert!(level(&y[..47000]) < level(&x[..47000]) - 50., "{n:?}");
        assert!((level(&y[48500..]) - level(&x[48500..])).abs() < 0.05);
        assert_eq!(n[0]["opened"], 1);
        // The first wave of the loud part is kept.
        assert!((y[48012][0] - x[48012][0]).abs() < 0.05);
    }
    #[test]
    fn sharp_sounds_are_softened_and_vowels_kept() {
        let mut x = Vec::new();
        for _ in 0..4 {
            x.extend(sine(220., RATE, 0.4, 0.25));
            x.extend(play("high-pass freq=6000 slope=24", &noise(0.12, 0.15)).0);
        }
        let (y, n) = play("de-esser", &x);
        assert_eq!(n[0]["softened"], 4, "{n:?}");
        let (s, v) = (19200 + 1500..24000, 2000..17000);
        assert!(level(&y[s.clone()]) < level(&x[s]) - 4., "{n:?}");
        assert!((level(&y[v.clone()]) - level(&x[v])).abs() < 0.2);
    }
    #[test]
    fn carving_touches_only_what_the_other_track_needs() {
        // Noise under a tone at 1 kHz that sounds during the second half.
        let x = noise(4., 0.1);
        let (y, note) = play("carve by=late-tone amount=6", &x);
        let at = |x: &[Frame], hz: f64, a: usize, b: usize| {
            let mut f = Svf::new(Shape::BandPass, RATE as f64, hz, 40., 0.);
            let mut z = x.to_vec();
            f.run(&mut z);
            level(&z[a..b])
        };
        let change = |hz: f64, a: usize, b: usize| at(&y, hz, a, b) - at(&x, hz, a, b);
        assert!((change(1070., 110_000, 180_000) + 6.).abs() < 1., "{} {note:?}", change(1070., 110_000, 180_000));
        assert!(change(1070., 10_000, 80_000).abs() < 0.2 && change(5000., 110_000, 180_000).abs() < 0.3 && change(200., 110_000, 180_000).abs() < 0.3);
        assert!((note[0]["mostlyAroundHz"].as_f64().unwrap() / 1000.).log2().abs() < 0.2, "{note:?}");
        assert!(play("carve by=silence", &x).0 == x);
    }
    #[test]
    fn ducking_transients_and_levelling() {
        let x = sine(1000., RATE, 3., 0.2);
        let (y, _) = play("duck by=bursts amount=10", &x);
        assert!((level(&y[10000..23000]) - level(&x) + 10.).abs() < 0.3 && (level(&y[42000..47000]) - level(&x)).abs() < 0.3);
        let (y, _) = play(r#"duck every="1/4" amount=12"#, &x);
        assert!((level(&y[24000..24300]) - level(&x) + 12.).abs() < 1. && (level(&y[40000..47000]) - level(&x)).abs() < 0.3);
        let hits: Vec<Frame> = (0..96000).map(|i| [((i % 24000) as f64 * -0.0004).exp() as f32 * (i as f32 * 0.1).sin() * 0.3; 2]).collect();
        let sharp = play("transient attack=9", &hits).0;
        assert!(level(&sharp[48000..48480]) > level(&hits[48000..48480]) + 3. && (level(&sharp[60000..70000]) - level(&hits[60000..70000])).abs() < 1.);
        let mut talk = sine(300., RATE, 6., 0.05);
        talk.extend(sine(300., RATE, 6., 0.3));
        let (_, n) = play("leveler", &talk);
        assert!(n[0]["wanderDb"]["after"].as_f64().unwrap() < 0.35 * n[0]["wanderDb"]["before"].as_f64().unwrap(), "{n:?}");
        let m = noise(2., 0.1);
        let (y, n) = play("multiband threshold=-60 ratio=1", &m);
        assert!((level(&y) - level(&m)).abs() < 0.1, "{n:?}");
    }
}
