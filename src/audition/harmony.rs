//! Tuning reference, pitch classes and key. A recording is rarely tuned to
//! exactly 440 Hz, so singers are judged against the instruments they followed.
use super::{
    dsp::{self, Stft, db, r},
    media::Pcm,
    spectrum::length,
    store::Table,
};
use anyhow::Result;
use rayon::prelude::*;
use serde_json::{Value, json};
use std::f64::consts::TAU;

pub struct Harmony {
    pub a4: f64,
    /// Agreement of all partials about the tuning, 0 to 1.
    pub agreement: f64,
    pub key: String,
    pub key_margin: f64,
    /// One-second rows of twelve pitch classes, each row summing to one.
    pub chroma: Table,
    pub summary: Value,
}
const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
/// Krumhansl and Kessler probe-tone ratings.
const MAJOR: [f64; 12] = [6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88];
const MINOR: [f64; 12] = [6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17];

/// Partials every `hop` samples from a frequency up to 2 kHz, as distance from
/// A440 in semitones with their strength.
pub fn peaks(pcm: &Pcm, hop: usize, from: f64) -> Result<Vec<Vec<(f64, f64)>>> {
    let rate = pcm.rate;
    let f = Stft::new(length(rate, 0.3));
    let step = rate as f64 / f.n as f64;
    let (lo, hi) = ((from / step) as usize, (2000. / step) as usize);
    (0..pcm.frames.div_ceil(hop))
        .into_par_iter()
        .map(|i| -> Result<_> {
            let x = pcm.read((i * hop) as isize - (f.n / 2) as isize, f.n)?;
            let mut w = f.work();
            f.run(&x, &mut w);
            let mut p = vec![[0f32; 3]; f.half()];
            f.powers(&w, &mut p);
            let level: Vec<f32> = p[..hi + 4].iter().map(|v| db(0.5 * (v[0] + v[1]) as f64) as f32).collect();
            let mut out = Vec::new();
            let mut floor = 0.;
            for k in lo..hi {
                if (k - lo) % 32 == 0 {
                    floor = dsp::median(&level[k.saturating_sub(40)..(k + 72).min(level.len())]);
                }
                let v = level[k];
                if v > -90. && v as f64 > floor + 14. && v > level[k - 1] && v >= level[k + 1] && v > level[k - 2] && v > level[k + 2] {
                    let (dx, h) = dsp::vertex(level[k - 1], v, level[k + 1]);
                    out.push((12. * ((k as f64 + dx) * step / 440.).log2(), dsp::gain(h)));
                }
            }
            Ok(out)
        })
        .collect()
}
pub fn measure(pcm: &Pcm, start: f64) -> Result<Harmony> {
    let hop = pcm.rate as usize / 4;
    let peaks = peaks(pcm, hop, 100.)?;
    let count = peaks.len();
    let (mut re, mut im, mut all) = (0., 0., 0.);
    for &(p, w) in peaks.iter().flatten() {
        re += w * (TAU * p).cos();
        im += w * (TAU * p).sin();
        all += w;
    }
    let shift = im.atan2(re) / TAU;
    let agreement = if all > 0. { (re * re + im * im).sqrt() / all } else { 0. };
    // Weak agreement says nothing about tuning, so keep the standard.
    let shift = if agreement > 0.12 { shift } else { 0. };
    let rows = count.div_ceil(4);
    let mut chroma = vec![[0f64; 12]; rows];
    let mut total = [0f64; 12];
    for (i, v) in peaks.iter().enumerate() {
        for &(p, w) in v {
            let c = ((p - shift).round() as i64 + 9).rem_euclid(12) as usize;
            chroma[i / 4][c] += w;
            total[c] += w;
        }
    }
    let mut keys: Vec<(f64, String)> = (0..24)
        .map(|k| {
            let profile = if k < 12 { MAJOR } else { MINOR };
            let a: Vec<f32> = (0..12).map(|i| total[(i + k) % 12] as f32).collect();
            let b: Vec<f32> = profile.iter().map(|v| *v as f32).collect();
            let c = dsp::correlation(&a, &b);
            // Keys are written with the fewest accidentals.
            let name = if k < 12 {
                ["C", "Db", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B"]
            } else {
                ["C", "C#", "D", "Eb", "E", "F", "F#", "G", "G#", "A", "Bb", "B"]
            }[k % 12];
            (if c.is_finite() { c } else { -1. }, format!("{name} {}", if k < 12 { "major" } else { "minor" }))
        })
        .collect();
    keys.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut table = Table::new("chroma", start, 1.);
    for (c, name) in NAMES.iter().enumerate() {
        table.push(
            *name,
            "share",
            chroma
                .iter()
                .map(|v| {
                    let s: f64 = v.iter().sum();
                    if s > 0. { (v[c] / s) as f32 } else { f32::NAN }
                })
                .collect(),
        );
    }
    let a4 = 440. * 2f64.powf(shift / 12.);
    let margin = keys[0].0 - keys[1].0;
    let summary = json!({
        "tuningA4": r(a4, 2), "tuningCents": r(shift * 100., 1), "tuningAgreement": r(agreement, 2),
        "key": keys[0].1, "keyFit": r(keys[0].0, 2), "runnerUp": keys[1].1, "margin": r(margin, 2),
        "keyCertain": margin > 0.05,
    });
    Ok(Harmony { a4, agreement, key: keys[0].1.clone(), key_margin: margin, chroma: table, summary })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::fixture::*;

    #[test]
    fn tuning_and_key_of_a_flat_guitar() {
        // G D Em C chords, everything 18 cents flat of A440.
        let mut x = noise(16., 0.001, 5);
        let k = 2f64.powf(-18. / 1200.);
        for (i, chord) in [[43, 50, 59, 62, 67], [50, 57, 62, 66, 69], [40, 52, 55, 59, 64], [48, 52, 55, 60, 64]].iter().enumerate() {
            for (j, m) in chord.iter().enumerate() {
                let hz = 440. * 2f64.powf((*m as f64 - 69.) / 12.) * k;
                for h in 1..5 {
                    add(&mut x, &sine(hz * h as f64, 4., 0.08 / (h * (j + 2)) as f64), i * 4 * 48000);
                }
            }
        }
        let h = measure(&both(&x), 0.).unwrap();
        assert!((1200. * (h.a4 / 440.).log2() + 18.).abs() < 2., "{}", h.summary);
        assert_eq!(h.key, "G major", "{}", h.summary);
        let n = measure(&both(&noise(6., 0.2, 3)), 0.).unwrap();
        assert!(n.a4 == 440., "{}", n.summary);
    }
}
