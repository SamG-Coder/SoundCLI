//! Reverberation. Where an effect return exists it is measured directly. On a
//! finished mix only freely falling sound can be used, and since instruments
//! ring too, such a reading is an upper limit for the room.
use super::{
    balance::Balance,
    clock::Placed,
    dsp::{self, Biquad, correlate, db, median, percentile, r, smooth, vertex},
    media::Pcm,
    rhythm::Section,
};
use anyhow::Result;
use rayon::prelude::*;
use serde_json::{Value, json};
use std::sync::Arc;

pub const OCTAVES: [f64; 7] = [125., 250., 500., 1000., 2000., 4000., 8000.];
#[derive(Clone, Debug)]
pub struct Decay {
    pub start: f64,
    pub octave: usize,
    /// Time to fall 60 dB at the measured slope, seconds.
    pub t60: f64,
    /// Fall actually observed, dB.
    pub drop: f64,
}

/// Every clean fall of at least 15 dB in each octave band.
pub fn decays(pcm: &Pcm, start: f64) -> Result<Vec<Decay>> {
    let rate = pcm.rate as f64;
    let hop = pcm.rate as usize / 100;
    let count = pcm.frames / hop;
    let x = pcm.mono(0, count * hop)?;
    let out: Vec<Vec<Decay>> = OCTAVES
        .par_iter()
        .enumerate()
        .map(|(o, hz)| {
            if hz * 1.42 > rate * 0.46 {
                return Vec::new();
            }
            let (lo, hi) = (hz / 2f64.sqrt(), hz * 2f64.sqrt());
            let mut f = [Biquad::high_pass(rate, lo, 0.541), Biquad::high_pass(rate, lo, 1.307), Biquad::low_pass(rate, hi, 0.541), Biquad::low_pass(rate, hi, 1.307)];
            let mut level = Vec::with_capacity(count);
            for c in x.chunks_exact(hop) {
                let e: f64 = c.iter().map(|v| f.iter_mut().fold(*v as f64, |y, b| b.step(y)).powi(2)).sum();
                level.push((e / hop as f64) as f32);
            }
            // Narrow bands fluctuate more, so average low octaves for longer.
            // Averaging does not change the slope of an exponential fall.
            let reach = (600. / (hi - lo)).round().max(1.) as usize;
            let level: Vec<f32> = smooth(&level, reach).into_iter().map(|v| db(v as f64) as f32).collect();
            let loud = percentile(&level, 0.6).max(-70.);
            let floor = percentile(&level, 0.01).max(-95.);
            let mut found = Vec::new();
            let mut i = 0;
            while i + 10 < level.len() {
                if (level[i] as f64) < loud || level[i + 1] >= level[i] {
                    i += 1;
                    continue;
                }
                let mut j = i;
                let mut low = level[i];
                while j + 1 < level.len() && level[j + 1] < low + 2.5 && level[j + 1] as f64 > floor + 6. {
                    j += 1;
                    low = low.min(level[j]);
                    // A held note is not a decay.
                    if j - i > 40 && level[j] > level[j - 40] - 1.5 {
                        break;
                    }
                }
                let drop = (level[i] - low) as f64;
                if drop >= 15. && j - i >= 8 {
                    // Skip the first 3 dB, where the source itself is stopping.
                    let points: Vec<(f64, f64)> =
                        (i..=j).filter(|k| level[*k] < level[i] - 3. && level[*k] > low + 1.).map(|k| (k as f64 * 0.01, level[k] as f64)).collect();
                    if points.len() >= 6
                        && let Some((slope, _, fit)) = dsp::line(&points)
                        && slope < -2.
                        && fit > 0.93
                    {
                        found.push(Decay { start: start + i as f64 * 0.01, octave: o, t60: -60. / slope, drop });
                    }
                }
                i = j.max(i + 1);
            }
            found
        })
        .collect();
    Ok(out.into_iter().flatten().collect())
}
/// Median and shortest-fifth decay per octave. The shortest falls come from
/// sources that stopped abruptly, so they sit closest to the room itself.
pub fn table(d: &[Decay]) -> Value {
    json!(
        OCTAVES
            .iter()
            .enumerate()
            .map(|(o, hz)| {
                let v: Vec<f32> = d.iter().filter(|d| d.octave == o).map(|d| d.t60 as f32).collect();
                json!({"hz": hz, "falls": v.len(), "medianT60": r(median(&v), 2), "shortestFifthT60": r(percentile(&v, 0.2), 2)})
            })
            .collect::<Vec<_>>()
    )
}

/// Delay from a dry signal to its effect return, and how clearly it shows.
pub fn arrival(dry: &Placed, wet: &Placed, frames: usize, rate: u32) -> Result<Option<(f64, f64)>> {
    let factor = (rate / 16000).max(1) as usize;
    let slow = rate as f64 / factor as f64;
    let len = (4. * rate as f64) as usize;
    let max = (0.15 * slow) as usize;
    let mut sum = vec![0f32; 2 * max + 1];
    let mut used = 0;
    for at in (0..frames.saturating_sub(len)).step_by(len) {
        let a = dsp::decimate(&dry.mono(at as i64, len)?, factor);
        let b = dsp::decimate(&wet.mono(at as i64, len)?, factor);
        let e = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32;
        if e(&a) < 1e-7 || e(&b) < 1e-9 {
            continue;
        }
        used += 1;
        correlate(&a, &b, max, true).iter().zip(&mut sum).for_each(|(c, s)| *s += c.abs());
    }
    if used < 2 {
        return Ok(None);
    }
    let noise = median(&sum);
    let top = (max..sum.len()).max_by(|i, j| sum[*i].total_cmp(&sum[*j])).unwrap();
    let near = |i: usize| sum.get(i).copied().unwrap_or(0.);
    let (dx, h) = vertex(near(top.wrapping_sub(1)), near(top), near(top + 1));
    let clear = h / noise.max(1e-9);
    Ok((clear > 4.).then_some(((top as f64 + dx - max as f64) / slow * 1000., clear)))
}

pub struct Space {
    pub mix: Vec<Decay>,
    pub returns: Vec<(String, Vec<Decay>)>,
    pub summary: Value,
}
pub fn measure(mix: &Pcm, parts: &[Arc<Placed>], b: Option<&Balance>, sections: &[Section], start: f64) -> Result<Space> {
    let own = decays(mix, start)?;
    let wet: Vec<usize> = (0..parts.len()).filter(|i| parts[*i].stem.wet).collect();
    let lead = b.and_then(|b| b.lead);
    let mut returns = Vec::new();
    let mut rows = Vec::new();
    for &i in &wet {
        let p = &parts[i];
        let x = p.read(0, mix.frames)?.into_owned();
        let d = decays(&Pcm::from_frames(x, mix.rate, 2), start)?;
        let early = lead.map(|l| arrival(&parts[l], p, mix.frames, mix.rate)).transpose()?.flatten();
        let low = b.map(|b| {
            let of = |g: &str| b.bands.get(&format!("{}.{g}", b.names[i])).to_vec();
            let sum = |names: &[&str]| -> f64 { names.iter().map(|g| of(g).iter().map(|v| dsp::power(*v as f64)).sum::<f64>()).sum() };
            db(sum(&["subBass", "bass", "upperBass"])) - db(sum(&["mids", "highMids", "upperMids"]))
        });
        rows.push(json!({
            "name": p.stem.name,
            "decay": table(&d),
            "preDelayMs": early.map(|e| r(e.0, 1)),
            "lowAgainstMidsDb": low.map(|v| r(v, 1)),
        }));
        returns.push((p.stem.name.clone(), d));
    }
    // Direct against reverberant power by section, from the solved balance.
    let blend = b.filter(|_| !wet.is_empty()).map(|b| {
        sections
            .iter()
            .map(|s| {
                let rows = b.level.range(s.start, s.end);
                let sum = |keep: bool| -> f64 {
                    b.level
                        .columns
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| b.wet[*i] == keep)
                        .map(|(_, c)| c.values[rows.clone()].iter().map(|v| dsp::power(*v as f64)).sum::<f64>())
                        .sum()
                };
                json!({"start": r(s.start, 1), "end": r(s.end, 1), "wetAgainstDryDb": r(db(sum(true)) - db(sum(false)), 1)})
            })
            .collect::<Vec<_>>()
    });
    let summary = json!({
        "mixDecay": table(&own),
        "returns": rows,
        "wetBySection": blend,
        "note": "Falls in the mix include instruments that ring, so treat them as an upper limit. Clarity indices need an impulse response and are not claimed",
    });
    Ok(Space { mix: own, returns, summary })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::{clock::Stem, fixture::*};
    fn placed(name: &str, wet: bool, x: Vec<f32>) -> Arc<Placed> {
        Arc::new(Placed { stem: serde_json::from_value::<Stem>(json!({"name":name,"role":"lead-vocal","file":"x.wav","wet":wet})).unwrap(), offset: 0, pcm: both(&x) })
    }
    #[test]
    fn known_decay_times_are_read_back() {
        for t60 in [0.6, 1.8] {
            let mut x = noise(24., 0.3, 7);
            for (i, v) in x.iter_mut().enumerate() {
                let t = (i as f64 / RATE as f64) % 3.;
                // Half a second of sound, then an exponential tail.
                if t > 0.5 {
                    *v *= 10f64.powf(-3. * (t - 0.5) / t60) as f32;
                }
            }
            let d = decays(&both(&x), 0.).unwrap();
            for o in 1..6 {
                let v: Vec<f32> = d.iter().filter(|d| d.octave == o && d.drop > 20.).map(|d| d.t60 as f32).collect();
                assert!(v.len() >= 5, "{t60} {o}: {}", v.len());
                assert!((median(&v) / t60 - 1.).abs() < 0.12, "{t60} octave {o}: {}", median(&v));
            }
        }
    }

    #[test]
    fn the_return_is_timed_against_the_dry_voice() {
        let mut dry = noise(16., 0.2, 3);
        dry.iter_mut().enumerate().for_each(|(i, v)| {
            if (i / 24000) % 2 == 1 {
                *v = 0.
            }
        });
        let mut wet = vec![0f32; dry.len()];
        // Direct reflection at 23 ms with a weaker one at 41 ms.
        for (at, g) in [(1104, 0.5), (1968, 0.25)] {
            let y: Vec<f32> = dry.iter().map(|v| v * g).collect();
            add(&mut wet, &y, at);
        }
        let n = dry.len();
        let (a, b) = (placed("dry", false, dry), placed("wet", true, wet));
        let (ms, clear) = arrival(&a, &b, n, RATE).unwrap().unwrap();
        assert!((ms - 23.).abs() < 0.1 && clear > 4., "{ms} {clear}");
    }
}
