//! One voice at a time: pitch, notes, vibrato, breaths, consonants, formants
//! and signs of processing. These readings need an isolated voice. On a full
//! mix they describe whatever is loudest, so callers lower their confidence.
use super::{
    dsp::{self, Biquad, db, decimate, median, nearest_note, note_name, percentile, r, smooth},
    media::Pcm,
    settings,
    store::Table,
};
use anyhow::Result;
use rayon::prelude::*;
use rustfft::{FftPlanner, num_complex::Complex32};
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Note {
    pub start: f64,
    pub end: f64,
    pub hz: f64,
    pub midi: i32,
    /// Distance from the nearest note of the song's own tuning, cents.
    pub cents: f64,
    /// Pitch movement across the note after vibrato is removed, cents.
    pub drift: f64,
    /// Scatter around the smoothed pitch, cents.
    pub wobble: f64,
    /// Robust spread of the pitch inside the held part, cents. Large when the
    /// singer moves through the note instead of holding it.
    pub spread: f64,
    pub vibrato_hz: f64,
    pub vibrato_cents: f64,
    pub level: f64,
}
#[derive(Clone, Debug)]
pub struct Phrase {
    pub start: f64,
    pub end: f64,
    pub level: f64,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Sound {
    Breath,
    Sibilant,
    Pop,
    PitchJump,
}
#[derive(Clone, Debug)]
pub struct Event {
    pub kind: Sound,
    pub start: f64,
    pub end: f64,
    /// Decibels for noises, semitones for a pitch jump.
    pub size: f64,
}
pub struct Voice {
    /// 10 ms rows.
    pub track: Table,
    pub phrases: Vec<Phrase>,
    pub notes: Vec<Note>,
    pub events: Vec<Event>,
    pub summary: Value,
}

#[derive(Clone, Copy)]
struct Row {
    hz: f32,
    periodicity: f32,
    level: f32,
    sibilance: f32,
    low: f32,
    breath: f32,
    centroid: f32,
    formants: [f32; 3],
}

/// `a4` is the tuning reference that notes are judged against.
pub fn measure(pcm: &Pcm, start: f64, a4: f64, s: &settings::Voice) -> Result<Voice> {
    let rate = pcm.rate as f64;
    let count = (pcm.seconds() * 100.).ceil() as usize;
    let block = 1000;
    let parts = (0..count.div_ceil(block)).into_par_iter().map(|b| block_rows(pcm, b * block..((b + 1) * block).min(count), s)).collect::<Result<Vec<_>>>()?;
    let (rows, picks): (Vec<_>, Vec<_>) = parts.into_iter().flatten().unzip();
    let mut rows: Vec<Row> = rows;
    let path = settle(&picks, s);
    for (r, p) in rows.iter_mut().zip(&path) {
        (r.hz, r.periodicity) = *p;
    }
    let level: Vec<f32> = rows.iter().map(|r| r.level).collect();
    let loud = percentile(&level, 0.9);
    let floor = percentile(&level, 0.05).max(-90.);
    // Sound counts as voice well above the floor and within reach of the
    // loudest singing. Separation residue sits lower than that. A part that
    // never pauses shows no floor, so only the loudness test applies to it.
    let paused = floor + 6. < loud - 15.;
    let gate = (loud - 32.).max(if paused { floor + 6. } else { -62. }).max(-62.);
    let active: Vec<bool> = level.iter().map(|v| *v as f64 > gate).collect();
    for (r, a) in rows.iter_mut().zip(&active) {
        if !a {
            r.hz = f32::NAN;
        }
    }
    // Isolated voiced rows are chance.
    let voiced = dsp::join(dsp::runs(rows.iter().map(|r| r.hz.is_finite())), 0, 4);
    let mut keep = vec![false; count];
    voiced.iter().for_each(|&(a, b)| keep[a..b].fill(true));
    for (r, k) in rows.iter_mut().zip(&keep) {
        if !k {
            r.hz = f32::NAN;
            r.formants = [f32::NAN; 3];
        }
    }
    let time = |i: usize| start + i as f64 * 0.01;
    let col = |f: &dyn Fn(&Row) -> f32| rows.iter().map(f).collect::<Vec<f32>>();
    let track = Table::new("voice", start, 0.01)
        .with("pitch", "Hz", col(&|r| r.hz))
        .with("periodicity", "", col(&|r| r.periodicity))
        .with(
            "harmonicity",
            "dB",
            col(&|r| {
                if r.hz.is_finite() {
                    let p = r.periodicity.clamp(1e-4, 0.9999);
                    10. * (p / (1. - p)).log10()
                } else {
                    f32::NAN
                }
            }),
        )
        .with("level", "dBFS", level.clone())
        .with("sibilance", "dBFS", col(&|r| r.sibilance))
        .with("lowRumble", "dBFS", col(&|r| r.low))
        .with("centroid", "Hz", col(&|r| r.centroid))
        .with("formant1", "Hz", col(&|r| r.formants[0]))
        .with("formant2", "Hz", col(&|r| r.formants[1]))
        .with("formant3", "Hz", col(&|r| r.formants[2]));
    let gap = (s.phrase_gap * 100.) as usize;
    let phrases: Vec<Phrase> = dsp::join(dsp::runs(active.iter().copied()), gap, 15)
        .into_iter()
        .filter(|&(a, b)| (a..b).filter(|i| keep[*i]).count() >= 10)
        .map(|(a, b)| Phrase { start: time(a), end: time(b), level: db(level[a..b].iter().map(|v| dsp::power(*v as f64)).sum::<f64>() / (b - a) as f64) })
        .collect();
    let pitch: Vec<f32> = rows.iter().map(|r| r.hz).collect();
    let notes = notes(&pitch, &level, start, a4, s);
    let events = events(&rows, &keep, &phrases, start, loud, s);
    let voiced: Vec<f32> = pitch.iter().copied().filter(|v| v.is_finite()).collect();
    let of = |f: fn(&Note) -> f64| notes.iter().map(|n| f(n) as f32).collect::<Vec<_>>();
    let tuned = processing(&pitch, &notes, a4);
    let kinds = |k: Sound| events.iter().filter(|e| e.kind == k).count();
    let summary = json!({
        "voicedSeconds": r(voiced.len() as f64 * 0.01, 2),
        "activeSeconds": r(active.iter().filter(|a| **a).count() as f64 * 0.01, 2),
        "phrases": phrases.len(),
        "notes": notes.len(),
        "range": if voiced.is_empty() { Value::Null } else {
            let name = |q| note_name(nearest_note(percentile(&voiced, q), a4).0);
            json!({"low": name(0.03), "median": name(0.5), "high": name(0.97)})
        },
        "medianPeriodicity": r(median(&rows.iter().filter(|r| r.hz.is_finite()).map(|r| r.periodicity).collect::<Vec<_>>()), 3),
        "medianHarmonicityDb": r(median(track.get("harmonicity")), 1),
        "intonation": {"tuningA4": r(a4, 2), "medianAbsCents": r(median(&of(|n| n.cents.abs())), 1), "p90AbsCents": r(percentile(&of(|n| n.cents.abs()), 0.9), 1)},
        "medianDriftCents": r(median(&of(|n| n.drift.abs())), 1),
        "medianWobbleCents": r(median(&of(|n| n.wobble)), 1),
        "vibratoNotes": notes.iter().filter(|n| n.vibrato_cents > 15.).count(),
        "breaths": kinds(Sound::Breath), "sibilants": kinds(Sound::Sibilant), "pops": kinds(Sound::Pop), "pitchLeaps": kinds(Sound::PitchJump),
        "medianFormantsHz": [r(median(track.get("formant1")), 0), r(median(track.get("formant2")), 0), r(median(track.get("formant3")), 0)],
        "medianCentroidHz": r(median(&rows.iter().filter(|r| r.hz.is_finite()).map(|r| r.centroid).collect::<Vec<_>>()), 0),
        "pitchCorrection": tuned,
        "sampleRate": rate,
    });
    Ok(Voice { track, phrases, notes, events, summary })
}

/// Pitch candidates and level readings for a block of 10 ms rows.
type Picks = Vec<(f32, f32)>;
fn block_rows(pcm: &Pcm, range: std::ops::Range<usize>, s: &settings::Voice) -> Result<Vec<(Row, Picks)>> {
    let rate = pcm.rate as f64;
    let factor = (pcm.rate / 16000).max(1) as usize;
    let slow = rate / factor as f64;
    let hop = rate / 100.;
    let window = (2.2 * slow / s.low_hz) as usize;
    let longest = (slow / s.low_hz).ceil() as usize + 2;
    let shortest = (slow / s.high_hz).floor() as usize;
    let lead = 4800 * factor;
    let from = (range.start as f64 * hop) as isize - lead as isize;
    let len = (range.len() as f64 * hop) as usize + 2 * lead + factor;
    let x = pcm.mono(from, len)?;
    let slow_x = decimate(&x, factor);
    // Whole-sample lags misjudge the period of high harmonics, so pitch and
    // periodicity are read below 2.2 kHz.
    let mut calm = [Biquad::low_pass(slow, 2200., 0.541), Biquad::low_pass(slow, 2200., 1.307)];
    let pitch_x: Vec<f32> = slow_x.iter().map(|v| calm.iter_mut().fold(*v as f64, |y, b| b.step(y)) as f32).collect();
    // Sibilance and rumble come from filters, which track fast consonants.
    let chain = |f: &mut [Biquad]| -> Vec<f32> { x.iter().map(|v| f.iter_mut().fold(*v as f64, |y, b| b.step(y)) as f32).collect() };
    let hiss = chain(&mut [Biquad::high_pass(rate, 5000., 0.707), Biquad::high_pass(rate, 5000., 0.707), Biquad::low_pass(rate, 9000., 0.707)]);
    let rumble = chain(&mut [Biquad::low_pass(rate, 70., 0.707), Biquad::low_pass(rate, 70., 0.707)]);
    let airy = chain(&mut [Biquad::high_pass(rate, 1500., 0.707), Biquad::low_pass(rate, 7000., 0.707)]);
    let level = |v: &[f32], i: usize, reach: f64| {
        let c = (i as f64 + 0.5) * hop + lead as f64;
        let (a, b) = ((c - reach * hop) as usize, (c + reach * hop) as usize);
        db(v[a..b.min(v.len())].iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / (b - a) as f64) as f32
    };
    let n = (window + longest).next_power_of_two();
    let mut plan = FftPlanner::new();
    let (forward, inverse) = (plan.plan_fft_forward(n), plan.plan_fft_inverse(n));
    // Formants need the lower band only.
    let narrow = (rate / 11500.).round().max(1.);
    let tract = decimate(&x, narrow as usize);
    let tract_rate = rate / narrow;
    let mut out = Vec::with_capacity(range.len());
    for i in 0..range.len() {
        let centre = ((i as f64 + 0.5) * hop + lead as f64) / factor as f64;
        let a = (centre - (window + longest) as f64 / 2.) as usize;
        let w = &pitch_x[a..a + window + longest];
        let energy = w.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / w.len() as f64;
        let mut picks = Vec::new();
        let mut row = Row {
            hz: f32::NAN,
            periodicity: 0.,
            level: level(&x, i, 1.),
            sibilance: level(&hiss, i, 1.),
            low: level(&rumble, i, 2.),
            breath: level(&airy, i, 1.),
            centroid: f32::NAN,
            formants: [f32::NAN; 3],
        };
        if db(energy) > -65. {
            // YIN difference function by FFT: energy terms minus twice the
            // correlation of the first window with the whole block.
            let mut head = vec![Complex32::default(); n];
            let mut all = vec![Complex32::default(); n];
            for k in 0..window {
                head[k].re = w[k];
            }
            for k in 0..w.len() {
                all[k].re = w[k];
            }
            forward.process(&mut head);
            forward.process(&mut all);
            let mut mix: Vec<Complex32> = head.iter().zip(&all).map(|(h, a)| h.conj() * a).collect();
            inverse.process(&mut mix);
            let mut sum = vec![0f64; w.len() + 1];
            for k in 0..w.len() {
                sum[k + 1] = sum[k] + (w[k] as f64).powi(2);
            }
            let first = sum[window];
            let mut running = 0.;
            let mut d = vec![1f32; longest];
            for lag in 1..longest {
                let e = first + sum[lag + window] - sum[lag] - 2. * mix[lag].re as f64 / n as f64;
                running += e.max(0.);
                d[lag] = if running > 0. { (e.max(0.) * lag as f64 / running) as f32 } else { 1. };
            }
            for lag in shortest.max(2)..longest - 1 {
                if d[lag] < d[lag - 1] && d[lag] <= d[lag + 1] && d[lag] < 0.6 {
                    let (dx, v) = dsp::vertex(d[lag - 1], d[lag], d[lag + 1]);
                    picks.push(((slow / (lag as f64 + dx)) as f32, (1. - v.max(0.)) as f32));
                }
            }
            picks.sort_by(|a, b| dislike(*a, s).total_cmp(&dislike(*b, s)));
            picks.truncate(6);
            let size = 512;
            let c = centre as usize - size / 2;
            let mut z: Vec<Complex32> =
                (0..size).map(|k| Complex32::new(slow_x[c + k] * (0.5 - 0.5 * (std::f32::consts::TAU * k as f32 / size as f32).cos()), 0.)).collect();
            plan.plan_fft_forward(size).process(&mut z);
            let (mut top, mut all) = (0f64, 1e-20f64);
            for (k, v) in z[1..size / 2].iter().enumerate() {
                let p = v.norm_sqr() as f64;
                top += p * (k + 1) as f64 * slow / size as f64;
                all += p;
            }
            row.centroid = (top / all) as f32;
            if picks.first().is_some_and(|p| p.1 > 0.8 && p.0 < 380.) {
                let c = ((i as f64 + 0.5) * hop + lead as f64) / rate * tract_rate;
                row.formants = formants(&tract, c, tract_rate);
            }
        }
        out.push((row, picks));
    }
    Ok(out)
}

/// Every multiple of a period repeats as well as the period itself, so a lower
/// reading must be clearly better to win.
fn dislike(pick: (f32, f32), s: &settings::Voice) -> f32 {
    1. - pick.1 + 0.035 * (s.high_hz as f32 / pick.0).log2().max(0.)
}

/// Choose one pitch per row. Continuity beats a slightly better period, which
/// prevents isolated octave errors, and silence is always allowed.
fn settle(picks: &[Picks], s: &settings::Voice) -> Vec<(f32, f32)> {
    let mut cost: Vec<Vec<f32>> = Vec::with_capacity(picks.len());
    let mut from: Vec<Vec<u8>> = Vec::with_capacity(picks.len());
    let rest = 1. - s.periodicity as f32;
    for (t, p) in picks.iter().enumerate() {
        // State zero is unvoiced.
        let own: Vec<f32> = std::iter::once(rest).chain(p.iter().map(|c| dislike(*c, s))).collect();
        if t == 0 {
            from.push(vec![0; own.len()]);
            cost.push(own);
            continue;
        }
        let last = &picks[t - 1];
        let before = &cost[t - 1];
        let (mut c, mut f) = (Vec::with_capacity(own.len()), Vec::with_capacity(own.len()));
        for (j, o) in own.iter().enumerate() {
            let (k, v) = before
                .iter()
                .enumerate()
                .map(|(k, b)| {
                    let move_cost = match (k, j) {
                        (0, 0) => 0.,
                        (0, _) | (_, 0) => 0.08,
                        _ => 0.5 * (p[j - 1].0 / last[k - 1].0).log2().abs().min(1.),
                    };
                    (k, b + move_cost)
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap();
            c.push(v + o);
            f.push(k as u8);
        }
        // Keep totals small on long recordings.
        let least = c.iter().fold(f32::MAX, |m, v| m.min(*v));
        c.iter_mut().for_each(|v| *v -= least);
        cost.push(c);
        from.push(f);
    }
    let mut out = vec![(f32::NAN, 0.); picks.len()];
    let Some(end) = cost.last() else { return out };
    let mut k = (0..end.len()).min_by(|a, b| end[*a].total_cmp(&end[*b])).unwrap();
    for t in (0..picks.len()).rev() {
        out[t] = if k == 0 { (f32::NAN, picks[t].first().map_or(0., |p| p.1)) } else { picks[t][k - 1] };
        k = from[t][k] as usize;
    }
    out
}

/// First three vocal-tract resonances from a 12th-order linear predictor. The
/// first reads up to a quarter low when the lowest harmonics are strong. That
/// bias is the same for every version of one take, so compare versions with it
/// rather than quoting it as the singer's true resonance.
fn formants(x: &[f32], centre: f64, rate: f64) -> [f32; 3] {
    const P: usize = 12;
    let n = (0.03 * rate) as usize;
    let a = centre as usize - n / 2;
    if a == 0 || a + n > x.len() {
        return [f32::NAN; 3];
    }
    let w: Vec<f64> = (0..n)
        .map(|i| {
            let g = 0.54 - 0.46 * (std::f64::consts::TAU * i as f64 / n as f64).cos();
            (x[a + i] as f64 - 0.95 * x[a + i - 1] as f64) * g
        })
        .collect();
    let auto: Vec<f64> = (0..=P).map(|l| w.iter().zip(&w[l..]).map(|(p, q)| p * q).sum()).collect();
    if auto[0] < 1e-12 {
        return [f32::NAN; 3];
    }
    let mut c = [0f64; P + 1];
    c[0] = 1.;
    let mut e = auto[0] * 1.000001;
    for i in 1..=P {
        let k = -(auto[i] + (1..i).map(|j| c[j] * auto[i - j]).sum::<f64>()) / e;
        let old = c;
        for j in 1..i {
            c[j] = old[j] + k * old[i - j];
        }
        c[i] = k;
        e *= 1. - k * k;
    }
    // Durand-Kerner finds all roots together from spread starting points.
    let mut z: [(f64, f64); P] = std::array::from_fn(|i| {
        let t = 0.4 + std::f64::consts::TAU * i as f64 / P as f64;
        (0.9 * t.cos(), 0.9 * t.sin())
    });
    let mul = |a: (f64, f64), b: (f64, f64)| (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0);
    for _ in 0..60 {
        let mut shift = 0f64;
        for i in 0..P {
            let mut v = (1., 0.);
            for k in &c[1..] {
                v = mul(v, z[i]);
                v.0 += k;
            }
            let mut d = (1., 0.);
            for j in 0..P {
                if j != i {
                    d = mul(d, (z[i].0 - z[j].0, z[i].1 - z[j].1));
                }
            }
            let m = d.0 * d.0 + d.1 * d.1 + 1e-300;
            let q = ((v.0 * d.0 + v.1 * d.1) / m, (v.1 * d.0 - v.0 * d.1) / m);
            z[i].0 -= q.0;
            z[i].1 -= q.1;
            shift = shift.max(q.0.abs() + q.1.abs());
        }
        if shift < 1e-9 {
            break;
        }
    }
    let mut f: Vec<f64> = z
        .iter()
        .filter(|z| z.1 > 0.)
        .filter_map(|z| {
            let hz = z.1.atan2(z.0) * rate / std::f64::consts::TAU;
            let width = -(z.0.hypot(z.1)).ln() * rate / std::f64::consts::PI;
            (hz > 180. && hz < rate * 0.45 && width < 450.).then_some(hz)
        })
        .collect();
    f.sort_by(f64::total_cmp);
    std::array::from_fn(|i| f.get(i).map_or(f32::NAN, |v| *v as f32))
}

fn notes(pitch: &[f32], level: &[f32], start: f64, a4: f64, s: &settings::Voice) -> Vec<Note> {
    let cents = |hz: f32| 1200. * (hz as f64 / a4).log2();
    let least = (s.note_seconds * 100.).round() as usize;
    let mut out = Vec::new();
    for (a, b) in dsp::runs(pitch.iter().map(|v| v.is_finite())) {
        let c: Vec<f32> = pitch[a..b].iter().map(|v| cents(*v) as f32).collect();
        // A new note begins where the pitch settles more than 70 cents away.
        let calm = smooth(&c, 5);
        let mut i = 0;
        while i < c.len() {
            let mut j = i + 1;
            let mut sum = calm[i] as f64;
            while j < c.len() {
                let mean = sum / (j - i) as f64;
                let ahead = &calm[j..(j + 4).min(c.len())];
                if ahead.iter().all(|v| (*v as f64 - mean).abs() > 70.) {
                    break;
                }
                sum += calm[j] as f64;
                j += 1;
            }
            if j - i >= least {
                out.push(note(&c[i..j], &level[a + i..a + j], start + (a + i) as f64 * 0.01, a4));
            }
            i = j;
        }
    }
    out
}
fn note(c: &[f32], level: &[f32], start: f64, a4: f64) -> Note {
    let n = c.len();
    // Judge the held part. Scoops and releases are expression.
    let edge = (n / 5).min(6);
    let held = &c[edge..n - edge];
    let mid = median(held);
    let hz = a4 * 2f64.powf(mid / 1200.);
    let (midi, off) = nearest_note(hz, a4);
    let points: Vec<_> = held.iter().enumerate().map(|(i, v)| (i as f64, *v as f64)).collect();
    let (slope, at, _) = dsp::line(&points).unwrap_or((0., mid, 0.));
    let flat: Vec<f32> = points.iter().map(|p| (p.1 - at - slope * p.0) as f32).collect();
    let calm = smooth(&flat, 1);
    let (mut rate, mut depth) = (f64::NAN, 0.);
    if held.len() >= 30 {
        // A sinusoid between 3.5 and 9 Hz that explains most of the movement.
        let e: f64 = calm.iter().map(|v| (*v as f64).powi(2)).sum();
        let best = (35..=90)
            .step_by(1)
            .map(|k| {
                let hz = k as f64 / 10.;
                let (re, im) = calm.iter().enumerate().fold((0., 0.), |(a, b), (i, v)| {
                    let (s, c) = (std::f64::consts::TAU * hz * i as f64 * 0.01).sin_cos();
                    (a + *v as f64 * c, b + *v as f64 * s)
                });
                (hz, 2. * (re * re + im * im) / held.len() as f64)
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        if best.1 > 0.45 * e {
            rate = best.0;
            depth = (2. * best.1 / held.len() as f64).sqrt();
        }
    }
    let scatter: Vec<f32> = flat.iter().zip(&smooth(&flat, 3)).map(|(a, b)| a - b).collect();
    Note {
        start,
        end: start + n as f64 * 0.01,
        hz,
        midi,
        cents: off,
        drift: slope * held.len() as f64,
        spread: dsp::spread(held),
        wobble: dsp::deviation(&scatter),
        vibrato_hz: rate,
        vibrato_cents: depth,
        level: db(level.iter().map(|v| dsp::power(*v as f64)).sum::<f64>() / n as f64),
    }
}

fn events(rows: &[Row], voiced: &[bool], phrases: &[Phrase], start: f64, loud: f64, s: &settings::Voice) -> Vec<Event> {
    let time = |i: usize| start + i as f64 * 0.01;
    let mut out = Vec::new();
    let mut push = |kind: Sound, a: usize, b: usize, size: f64| out.push(Event { kind, start: time(a), end: time(b), size });
    // Hiss that dominates the frame is a sibilant. Size is its height over the
    // singer's usual hiss, so a dull recording is not blamed for being dull.
    let hiss: Vec<f32> = rows.iter().map(|r| r.sibilance).collect();
    let marks = rows.iter().map(|r| r.level as f64 > loud - 38. && r.sibilance > r.level - 8.);
    let runs = dsp::join(dsp::runs(marks), 1, 3);
    let peaks: Vec<f32> = runs.iter().map(|&(a, b)| hiss[a..b].iter().fold(-120f32, |m, v| m.max(*v))).collect();
    let usual = median(&peaks);
    for (&(a, b), p) in runs.iter().zip(&peaks) {
        push(Sound::Sibilant, a, b, *p as f64 - usual);
    }
    // Air before a phrase: noisy, unvoiced and far below the singing.
    for p in phrases {
        let at = ((p.start - start) * 100.).round() as usize;
        let from = at.saturating_sub(90);
        let breath = rows[from..(at + 25).min(rows.len())]
            .iter()
            .enumerate()
            .map(|(i, r)| !voiced[from + i] && r.breath as f64 > loud - 50. && r.breath > r.level - 6. && r.sibilance < r.breath + 3.);
        if let Some((a, b)) = dsp::join(dsp::runs(breath), 2, 10).into_iter().last() {
            let top = rows[from + a..from + b].iter().fold(-120f32, |m, r| m.max(r.breath));
            push(Sound::Breath, from + a, from + b, top as f64 - loud);
        }
    }
    // A burst under 70 Hz that rises 15 dB and carries much of the frame is
    // wind on the capsule. No voice reaches that low.
    let low: Vec<f32> = rows.iter().map(|r| r.low).collect();
    let calm = |i: usize| percentile(&low[i.saturating_sub(40)..i.max(1)], 0.7);
    for (a, b) in dsp::join(
        dsp::runs((0..rows.len()).map(|i| i > 10 && low[i] as f64 > loud - 20. && low[i] > rows[i].level - 12. && low[i] as f64 > calm(i.saturating_sub(4)) + 15.)),
        3,
        2,
    ) {
        if b - a < 25 {
            let top = low[a..b].iter().fold(-120f32, |m, v| m.max(*v));
            push(Sound::Pop, a, b, top as f64 - loud);
        }
    }
    // Where two takes are joined inside a vowel, the pitch is lost for one to
    // three rows and then holds another note at once. A singer slides, or stops
    // the sound. A note that returns after a moment is a slip of the tracker.
    const HOLD: usize = 8;
    let leap = |p: f32, q: f32| 12. * (q / p).log2() as f64;
    let side = |r: std::ops::Range<usize>| median(&rows[r].iter().map(|r| r.hz).collect::<Vec<_>>()) as f32;
    for i in HOLD..rows.len().saturating_sub(HOLD + 3) {
        let Some(j) = (i..i + 4).find(|j| voiced[*j]).filter(|_| voiced[i - 1]) else { continue };
        if !(voiced[i - HOLD..i].iter().all(|v| *v) && voiced[j..j + HOLD].iter().all(|v| *v)) {
            continue;
        }
        let (before, after) = (side(i - HOLD..i), side(j..j + HOLD));
        let step = leap(before, after);
        let level = rows[i - 1].level.min(rows[j].level);
        if step.abs() >= s.jump_semitones
            && leap(before, rows[i - 1].hz).abs() < 0.7
            && leap(after, rows[j].hz).abs() < 0.7
            && rows[i..j].iter().all(|r| r.level > level - 10.)
        {
            push(Sound::PitchJump, i - 1, j + 1, step);
        }
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

/// Leaps of the pitch that the performance does not explain, with true where
/// the original recording contradicts them. Singers do leap, so a leap counts
/// only if neither the original recording of this voice nor another take makes
/// the same one. Without an original the vowel has to run on through the joint.
pub fn cuts<'a>(v: &'a Voice, original: Option<&Voice>, takes: &[&Voice]) -> Vec<(&'a Event, bool)> {
    let around = |t: &Table, column: &str, e: &Event| {
        let side = |a: f64, b: f64| {
            let known: Vec<f32> = t.get(column)[t.range(a, b)].iter().copied().filter(|v| v.is_finite()).collect();
            if known.len() < 4 { f64::NAN } else { median(&known) }
        };
        (side(e.start - 0.1, e.start + 0.005), side(e.end - 0.005, e.end + 0.1))
    };
    let step = |o: &Voice, e: &Event| {
        let (p, q) = around(&o.track, "pitch", e);
        12. * (q / p).log2()
    };
    v.events
        .iter()
        .filter(|e| e.kind == Sound::PitchJump)
        // A note taken for its own overtone.
        .filter(|e| [12f64, 19., 24.].iter().all(|k| (e.size.abs() - k).abs() > 1.3))
        .filter(|e| !takes.iter().any(|t| (step(t, e) - e.size).abs() < 1.5))
        .filter_map(|e| match original {
            Some(o) => Some(step(o, e)).filter(|s| s.is_finite() && (s - e.size).abs() > 1.5).map(|_| (e, true)),
            None => ["formant1", "formant2"]
                .iter()
                .all(|f| {
                    let (p, q) = around(&v.track, f, e);
                    (q / p).ln().abs() < 0.12
                })
                .then_some((e, false)),
        })
        .collect()
}

/// Signs of automatic pitch correction. Natural notes wander by several cents
/// and take time to arrive. Heavy correction leaves long perfectly level runs
/// on the grid joined by instant steps.
fn processing(pitch: &[f32], notes: &[Note], a4: f64) -> Value {
    let c: Vec<f32> = pitch.iter().map(|v| (1200. * (*v as f64 / a4).log2()) as f32).collect();
    let mut level = 0;
    let mut total = 0;
    for w in c.windows(6) {
        if w.iter().any(|v| !v.is_finite()) {
            continue;
        }
        total += 1;
        let (lo, hi) = w.iter().fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(*v), h.max(*v)));
        let grid = ((lo + hi) / 200.).round() * 100.;
        level += (hi - lo < 2.5 && ((lo + hi) / 2. - grid).abs() < 6.) as usize;
    }
    let share = level as f64 / total.max(1) as f64;
    let exact = notes.iter().filter(|n| n.cents.abs() < 5.).count() as f64 / notes.len().max(1) as f64;
    json!({
        "levelOnGridShare": r(share, 3), "notesWithinFiveCents": r(exact, 3),
        "reading": if share > 0.35 && exact > 0.6 { "strong signs of hard pitch correction" }
            else if share > 0.15 && exact > 0.45 { "possible pitch correction" }
            else { "no sign of hard pitch correction" },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::fixture::*;
    const VOWEL: [(f64, f64); 3] = [(650., 80.), (1250., 100.), (2600., 160.)];
    fn run(x: &[f32]) -> Voice {
        measure(&both(x), 0., 440., &settings::Voice::default()).unwrap()
    }

    #[test]
    fn pitch_notes_and_vibrato_are_measured() {
        let tune = |t: f64| match t {
            t if t < 1. => 196.,
            t if t < 1.3 => 0.,
            t if t < 2.8 => 246.94 * 2f64.powf(35. / 1200. * (std::f64::consts::TAU * 5.5 * t).sin()),
            t if t < 3.2 => 0.,
            _ => 220. * 2f64.powf(30. / 1200.),
        };
        let v = run(&voice(tune, 4.4, VOWEL, 0.4));
        assert_eq!(v.phrases.len(), 2, "{:?}", v.phrases);
        let n: Vec<_> = v.notes.iter().filter(|n| n.end - n.start > 0.5).collect();
        assert_eq!(n.len(), 3, "{:?}", v.notes);
        assert!((n[0].hz - 196.).abs() < 0.4 && n[0].vibrato_cents < 5.);
        assert!((n[1].vibrato_hz - 5.5).abs() < 0.3 && (n[1].vibrato_cents - 35.).abs() < 6., "{:?}", n[1]);
        assert!(n[2].midi == 57 && (n[2].cents - 30.).abs() < 3., "{:?}", n[2]);
        assert!(v.events.iter().all(|e| e.kind != Sound::PitchJump), "{:?}", v.events);
    }

    #[test]
    fn no_octave_errors_across_the_range() {
        for hz in [82.4, 110., 164.8, 261.6, 392., 587.3, 784.] {
            let v = run(&voice(|_| hz, 1.5, VOWEL, 0.3));
            let p = v.track.get("pitch");
            let good = p[10..140].iter().filter(|x| (**x as f64 / hz).log2().abs() < 0.01).count();
            assert!(good >= 126, "{hz}: {good} of 130, {:?}", &p[60..64]);
        }
    }

    #[test]
    fn formants_follow_the_vowel() {
        for f in [[(650., 80.), (1250., 100.), (2600., 160.)], [(350., 60.), (2000., 110.), (2800., 170.)]] {
            let v = run(&voice(|t| 120. + 4. * (t * 9.).sin(), 2., f, 0.4));
            for (k, name) in ["formant1", "formant2", "formant3"].iter().enumerate() {
                let got = median(v.track.get(name));
                assert!((got / f[k].0 - 1.).abs() < [0.25, 0.05, 0.05][k], "{name}: {got} for {}", f[k].0);
            }
        }
    }

    #[test]
    fn consonants_pops_and_correction() {
        let mut x = voice(|t| if (0.6..1.5).contains(&t) || t > 1.7 { 180. * (1. + 0.004 * (t * 11.).sin() + 0.003 * (t * 23.).sin()) } else { 0. }, 3., VOWEL, 0.4);
        let mut f =
            [Biquad::high_pass(48000., 5000., 0.8), Biquad::high_pass(48000., 5000., 0.8), Biquad::low_pass(48000., 9000., 0.8), Biquad::low_pass(48000., 9000., 0.8)];
        let s: Vec<f32> = noise(0.12, 0.35, 4).iter().map(|v| f.iter_mut().fold(*v as f64, |y, b| b.step(y)) as f32).collect();
        add(&mut x, &s, (1.53 * 48000.) as usize);
        add(&mut x, &strike(35., 0.04, 0.5, 3), (2.4 * 48000.) as usize);
        let v = run(&x);
        let count = |k: Sound| v.events.iter().filter(|e| e.kind == k).count();
        let hiss: Vec<_> = v.events.iter().filter(|e| e.kind == Sound::Sibilant).collect();
        assert_eq!(hiss.len(), 1, "{:?}", v.events);
        assert!((hiss[0].start - 1.53).abs() < 0.03 && (hiss[0].end - 1.65).abs() < 0.03);
        assert_eq!(count(Sound::Pop), 1, "{:?}", v.events);
        assert!(v.summary["pitchCorrection"]["reading"].as_str().unwrap().starts_with("no sign"));
        let tuned = run(&voice(|t| [196., 220., 246.94, 261.63][(t * 2.) as usize % 4], 4., VOWEL, 0.4));
        assert!(tuned.summary["pitchCorrection"]["reading"].as_str().unwrap().starts_with("strong"), "{}", tuned.summary);
    }
    #[test]
    fn only_a_leap_that_holds_is_a_jump() {
        const V: [(f64, f64); 3] = [(600., 90.), (1400., 110.), (2700., 170.)];
        let sung = |hz: &dyn Fn(f64) -> f64| measure(&both(&voice(hz, 4., V, 0.3)), 0., 440., &Default::default()).unwrap();
        let leaps = |v: &Voice| v.events.iter().filter(|e| e.kind == Sound::PitchJump).map(|e| (e.start, e.size)).collect::<Vec<_>>();
        // Two takes joined in the middle of a vowel.
        for (p, q, step) in [(200., 300., 7.), (300., 200., -7.), (220., 165., -5.)] {
            let cut = leaps(&sung(&|t| if t < 2. { p } else { q }));
            assert!(cut.len() == 1 && (cut[0].0 - 2.).abs() < 0.06 && (cut[0].1 - step).abs() < 0.3, "{p} to {q}: {cut:?}");
        }
        // The same interval for 40 ms only, and as a slide of 80 ms.
        let slip = leaps(&sung(&|t| if (2. ..2.04).contains(&t) { 300. } else { 200. }));
        assert!(slip.is_empty(), "{slip:?}");
        let slide = leaps(&sung(&|t| 200. * 1.5f64.powf(((t - 2.) / 0.08).clamp(0., 1.))));
        assert!(slide.is_empty(), "{slide:?}");
        // A singer may leap as well. The original recording or a second take
        // that makes the same leap settles it.
        let (cut, plain) = (sung(&|t| if t < 2. { 200. } else { 267. }), sung(&|_| 200.));
        assert_eq!(cuts(&cut, Some(&plain), &[]).len(), 1);
        assert!(cuts(&cut, Some(&cut), &[]).is_empty() && cuts(&cut, None, &[&cut]).is_empty() && cuts(&plain, None, &[]).is_empty());
        // Without either, the same vowel on both sides speaks for a cut.
        assert_eq!(cuts(&cut, None, &[]).iter().map(|c| c.1).collect::<Vec<_>>(), [false]);
        let mut two = voice(|_| 200., 2., V, 0.3);
        two.extend(voice(|_| 267., 2., [(320., 70.), (2300., 120.), (3000., 170.)], 0.3));
        let two = measure(&both(&two), 0., 440., &Default::default()).unwrap();
        assert!(cuts(&two, None, &[]).is_empty(), "{:?}", two.events);
    }
}
