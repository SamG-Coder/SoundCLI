//! Follow the pitch of one voice or instrument. Candidates come from the
//! squared difference between the sound and a delayed copy (YIN), and the most
//! likely path through them avoids jumps by an octave.
use crate::dsp::{self, Frame};
use rayon::prelude::*;
use rustfft::{FftPlanner, num_complex::Complex32};

/// Time between rows in seconds.
pub const STEP: f64 = 0.005;
#[derive(Clone, Copy, Debug)]
pub struct Row {
    /// Frequency in Hz, NaN where nothing is sung.
    pub hz: f32,
    /// Regularity of the wave, 0 to 1.
    pub sure: f32,
    /// Level in dB.
    pub level: f32,
}
impl Row {
    pub fn midi(&self) -> f64 {
        crate::music::theory::midi_of(self.hz as f64)
    }
}
/// Cost of a period. Shorter ones win when both are regular.
fn price(c: &(f64, f32), most: usize) -> f32 {
    c.1 + 0.1 * (c.0 / most as f64) as f32
}
/// One row every 5 ms, centred on its time. Looks between `low` and `high` Hz.
pub fn follow(x: &[Frame], rate: u32, low: f64, high: f64) -> Vec<Row> {
    let mono: Vec<f32> = x.iter().map(|s| 0.5 * (s[0] + s[1])).collect();
    let factor = ((rate as f64 / 9000.) as usize).max(1);
    let slow = dsp::decimate(&mono, factor);
    let r = rate as f64 / factor as f64;
    let (least, most) = ((r / high).floor().max(2.) as usize, (r / low).ceil() as usize + 1);
    let window = (most * 3 / 2).max((0.024 * r) as usize);
    let n = (window + 2 * most).next_power_of_two();
    let mut planner = FftPlanner::new();
    let (fwd, inv) = (planner.plan_fft_forward(n), planner.plan_fft_inverse(n));
    let rows = (x.len() as f64 / rate as f64 / STEP).ceil() as usize;
    struct Seen {
        level: f32,
        /// Lag at the slow rate and how irregular the wave is there.
        list: Vec<(f64, f32)>,
    }
    let seen: Vec<Seen> = (0..rows)
        .into_par_iter()
        .map(|i| {
            let centre = (i as f64 * STEP * r) as isize;
            let start = centre - ((window + most) / 2) as isize;
            let at = |k: isize| if k >= 0 { slow.get(k as usize).copied().unwrap_or(0.) } else { 0. };
            let part: Vec<f32> = (0..(window + most) as isize).map(|k| at(start + k)).collect();
            let mean = part.iter().sum::<f32>() / part.len() as f32;
            let part: Vec<f32> = part.iter().map(|v| v - mean).collect();
            let power = part.iter().map(|v| (v * v) as f64).sum::<f64>() / part.len() as f64;
            let level = dsp::db(power) as f32;
            if level < -75. {
                return Seen { level, list: Vec::new() };
            }
            // Correlate the first window with everything after it.
            let mut b: Vec<Complex32> = (0..n).map(|k| Complex32::new(part.get(k).copied().unwrap_or(0.), if k < window { part[k] } else { 0. })).collect();
            fwd.process(&mut b);
            let mut c: Vec<Complex32> = (0..n)
                .map(|k| {
                    let (p, q) = (b[k], b[(n - k) % n].conj());
                    let all = (p + q) * 0.5;
                    let head = (p - q) * Complex32::new(0., -0.5);
                    all * head.conj()
                })
                .collect();
            inv.process(&mut c);
            let own: f64 = part[..window].iter().map(|v| (v * v) as f64).sum();
            let mut moving = own;
            let mut d = vec![0f32; most + 1];
            let mut total = 0f64;
            d[0] = 1.;
            for lag in 1..=most {
                moving += (part[lag + window - 1] as f64).powi(2) - (part[lag - 1] as f64).powi(2);
                let diff = (own + moving - 2. * c[lag].re as f64 / n as f64).max(0.);
                total += diff;
                d[lag] = if total > 0. { (diff * lag as f64 / total) as f32 } else { 1. };
            }
            let mut list: Vec<(f64, f32)> = (least.max(2)..most)
                .filter(|k| d[*k] < 0.55 && d[*k] <= d[k - 1] && d[*k] < d[k + 1])
                .map(|k| {
                    let (shift, low) = dsp::vertex(-d[k - 1], -d[k], -d[k + 1]);
                    (k as f64 + shift, (-low).max(0.) as f32)
                })
                .collect();
            // Every multiple of the true period fits as well.
            list.sort_by(|a, b| price(a, most).total_cmp(&price(b, most)));
            list.truncate(8);
            Seen { level, list }
        })
        .collect();
    let top = seen.iter().map(|s| s.level).fold(-120f32, f32::max);
    // Cheapest path through the candidates. The last state is silence.
    let mut costs: Vec<Vec<(f32, usize)>> = Vec::with_capacity(rows);
    const QUIET: f32 = 0.3;
    const SWITCH: f32 = 0.18;
    for (i, s) in seen.iter().enumerate() {
        let gate = if s.level < top - 45. { 0.6 } else { 0. };
        let states = s.list.len() + 1;
        let row = (0..states)
            .map(|k| {
                let own = if k < s.list.len() { price(&s.list[k], most) + gate } else { QUIET };
                if i == 0 {
                    return (own, 0);
                }
                let before = &seen[i - 1].list;
                let (cost, from) = costs[i - 1]
                    .iter()
                    .enumerate()
                    .map(|(j, (c, _))| {
                        let step = match (k < s.list.len(), j < before.len()) {
                            (true, true) => ((s.list[k].0 / before[j].0).log2().abs() as f32 * 2.2).min(1.),
                            (false, false) => 0.,
                            _ => SWITCH,
                        };
                        (c + step, j)
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .unwrap();
                (own + cost, from)
            })
            .collect::<Vec<_>>();
        costs.push(row);
    }
    let mut out = vec![Row { hz: f32::NAN, sure: 0., level: -120. }; rows];
    let Some(last) = costs.last() else { return out };
    let mut k = (0..last.len()).min_by(|a, b| last[*a].0.total_cmp(&last[*b].0)).unwrap_or(0);
    for i in (0..rows).rev() {
        out[i].level = seen[i].level;
        if let Some((lag, bad)) = seen[i].list.get(k) {
            out[i].hz = (r / lag) as f32;
            out[i].sure = (1. - bad).clamp(0., 1.);
        }
        k = costs[i][k].1;
    }
    // Read the period again at the full rate, where it is exact.
    let exact = |i: usize, hz: f32| -> f32 {
        let lag = rate as f64 / hz as f64;
        let w = ((lag * 2.) as usize).max((0.014 * rate as f64) as usize);
        let c = (i as f64 * STEP * rate as f64) as isize;
        let a = c - (w as isize + lag as isize) / 2;
        let reach = (factor + 2) as isize;
        let from = lag.round() as isize - reach;
        if a < 0 || from < 2 || (a as usize) + w + (from + 2 * reach) as usize + 1 >= mono.len() {
            return hz;
        }
        let head = &mono[a as usize..a as usize + w];
        let e: Vec<f32> = (0..=2 * reach).map(|k| head.iter().zip(&mono[(a + from + k) as usize..]).map(|(x, y)| (x - y) * (x - y)).sum()).collect();
        let k = (0..e.len()).min_by(|a, b| e[*a].total_cmp(&e[*b])).unwrap();
        if k == 0 || k + 1 == e.len() {
            return hz;
        }
        let (d, _) = dsp::vertex(-e[k - 1], -e[k], -e[k + 1]);
        (rate as f64 / ((from + k as isize) as f64 + d)) as f32
    };
    let better: Vec<f32> = out.par_iter().enumerate().map(|(i, o)| if o.hz.is_finite() { exact(i, o.hz) } else { o.hz }).collect();
    out.iter_mut().zip(better).for_each(|(o, b)| o.hz = b);
    // Sounds shorter than 25 ms are not notes.
    for (a, b) in dsp::runs(out.iter().map(|o| o.hz.is_finite()).collect::<Vec<_>>()) {
        if b - a < 5 {
            out[a..b].iter_mut().for_each(|o| o.hz = f32::NAN);
        }
    }
    out
}

/// A stretch on one note.
#[derive(Clone, Debug)]
pub struct Sung {
    pub from: usize,
    pub to: usize,
    /// Middle pitch as a MIDI number with fractions.
    pub pitch: f64,
    pub level: f64,
}
/// Divide the pitch line into notes. A new note starts when the pitch leaves
/// the old one for good, when the voice stops, or on a new attack.
pub fn notes(rows: &[Row]) -> Vec<Sung> {
    let midi: Vec<f64> = rows.iter().map(Row::midi).collect();
    let calm: Vec<f64> = (0..rows.len())
        .map(|i| {
            if !midi[i].is_finite() {
                return f64::NAN;
            }
            let mut v: Vec<f64> = midi[i.saturating_sub(5)..(i + 6).min(midi.len())].iter().copied().filter(|m| m.is_finite()).collect();
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        })
        .collect();
    let mut out: Vec<Sung> = Vec::new();
    for (a, b) in dsp::runs(calm.iter().map(|m| m.is_finite()).collect::<Vec<_>>()) {
        let mut start = a;
        let mut centre = calm[a];
        let mut i = a + 1;
        let cut = |from: usize, to: usize, out: &mut Vec<Sung>| {
            if to - from >= 10 {
                // Slides at both ends say little about the note itself.
                let edge = (to - from) / 6;
                let mut v: Vec<f64> = midi[from + edge..to - edge].to_vec();
                v.sort_by(f64::total_cmp);
                let level = rows[from..to].iter().map(|r| dsp::power(r.level as f64)).sum::<f64>() / (to - from) as f64;
                out.push(Sung { from, to, pitch: v[v.len() / 2], level: dsp::db(level) });
            }
        };
        while i < b {
            let gone = (calm[i] - centre).abs() > 0.62 && calm[i..(i + 9).min(b)].iter().all(|m| (m - centre).abs() > 0.55);
            // A dip and rise in level on the same pitch is a new attack.
            let hit = i >= start + 14 && i + 4 < b && rows[i + 4].level - rows[i.saturating_sub(4)].level > 7. && rows[i].level < rows[i + 4].level;
            if gone || hit {
                cut(start, i, &mut out);
                start = i;
                centre = calm[(i + if hit { 2 } else { 6 }).min(b - 1)];
                i += if hit { 6 } else { 1 };
                continue;
            }
            centre += 0.06 * (calm[i] - centre);
            i += 1;
        }
        cut(start, b, &mut out);
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::f64::consts::TAU;
    /// A voice-like wave with falling overtones and a moving pitch.
    pub fn voice(hz: impl Fn(f64) -> f64, seconds: f64, rate: u32) -> Vec<Frame> {
        let mut p = 0.;
        (0..(seconds * rate as f64) as usize)
            .map(|i| {
                p += hz(i as f64 / rate as f64) / rate as f64;
                let y: f64 = (1..12).map(|k| (TAU * k as f64 * p).sin() * 0.25 / k as f64).sum();
                [y as f32; 2]
            })
            .collect()
    }
    #[test]
    fn pitch_is_exact_and_never_jumps_an_octave() {
        for f in [82.4, 130., 220., 440., 880.] {
            let x = voice(|t| f * 2f64.powf(0.3 * (TAU * 5.5 * t).sin() / 12.), 1.5, 48000);
            let rows = follow(&x, 48000, 60., 1100.);
            let mut worst = 0f64;
            for (i, r) in rows.iter().enumerate().skip(20).take(250) {
                let want = f * 2f64.powf(0.3 * (TAU * 5.5 * i as f64 * STEP).sin() / 12.);
                assert!(r.hz.is_finite(), "{f} is silent at {i}");
                worst = worst.max((1200. * (r.hz as f64 / want).log2()).abs());
            }
            assert!(worst < 14., "{f}: {worst} cents");
        }
        let mut d = crate::filter::Dice::new(2);
        let hiss: Vec<Frame> = (0..48000).map(|_| [d.normal() as f32 * 0.1; 2]).collect();
        let rows = follow(&hiss, 48000, 60., 1100.);
        assert!(rows.iter().filter(|r| r.hz.is_finite()).count() < rows.len() / 12);
    }
    #[test]
    fn notes_are_divided() {
        let x = voice(
            |t| {
                if t < 0.5 {
                    220.
                } else if t < 1. {
                    246.94
                } else {
                    329.63
                }
            },
            1.5,
            44100,
        );
        let n = notes(&follow(&x, 44100, 60., 1100.));
        assert_eq!(n.iter().map(|n| n.pitch.round() as i32).collect::<Vec<_>>(), [57, 59, 64], "{n:?}");
        assert!((n[1].from as f64 * STEP - 0.5).abs() < 0.03);
    }
}
