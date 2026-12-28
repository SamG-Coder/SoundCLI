//! Gain movement that follows the bass drum. After every strong low attack,
//! the level of the upper bands is averaged. A compressor that reacts to the
//! low end pushes them down together and lets them recover. Music that rests on
//! the beat gives the same shape, so attacks without low end serve as a
//! control. When stems exist, `follow` measures the gain itself.
use super::{
    dsp::{self, db, median, r},
    media::Pcm,
    rhythm::{self, FAST, Onset},
};
use anyhow::Result;
use serde_json::{Value, json};

#[derive(Clone, Debug, Default)]
pub struct Pump {
    pub hits: usize,
    /// Typical dip of the 1.5 to 8 kHz band after a low attack, dB, beyond the
    /// dip after other attacks.
    pub dip: f64,
    /// The dip after attacks without low end, dB.
    pub control: f64,
    pub recovery_ms: f64,
    /// Share of hits followed by a dip of at least 1 dB.
    pub share: f64,
    /// Average path after the hit, 5 ms rows from 100 ms before it.
    pub path: Vec<f32>,
    /// Where the deepest dips are.
    pub worst: Vec<(f64, f64)>,
}
pub fn measure(pcm: &Pcm, start: f64, onsets: &[Onset]) -> Result<Pump> {
    let x = pcm.mono(0, pcm.frames)?;
    let high = rhythm::band_envelope(&x, pcm.rate as f64, 1500., 8000.);
    let level: Vec<f32> = high.iter().map(|v| db((*v as f64).powi(2)) as f32).collect();
    let loud = dsp::percentile(&level, 0.6);
    let (before, after) = (20usize, 90usize);
    let gather = |list: &[&Onset]| -> Vec<(f64, Vec<f32>)> {
        let mut paths = Vec::new();
        for (k, o) in list.iter().enumerate() {
            let at = ((o.time - start) * FAST).round() as usize;
            // Another such attack inside the window would hide the recovery.
            if at < before || at + after >= level.len() || list.get(k + 1).is_some_and(|n| n.time - o.time < 0.3) {
                continue;
            }
            let base = dsp::mean(&level[at - before..at - 3]) as f32;
            if (base as f64) < loud - 12. {
                continue;
            }
            paths.push((o.time, level[at - before..at + after].iter().map(|v| v - base).collect()));
        }
        paths
    };
    let paths = gather(&onsets.iter().filter(|o| o.bands[0] > 0.45 && o.strength > 0.25).collect::<Vec<_>>());
    let others = gather(&onsets.iter().filter(|o| o.bands[0] < 0.25 && o.strength > 0.15).collect::<Vec<_>>());
    if paths.len() < 8 {
        return Ok(Pump { hits: paths.len(), dip: f64::NAN, control: f64::NAN, recovery_ms: f64::NAN, share: f64::NAN, ..Default::default() });
    }
    // The median path ignores consonants and hits that share only some beats.
    let typical = |p: &[(f64, Vec<f32>)]| -> Vec<f32> { (0..before + after).map(|i| median(&p.iter().map(|p| p.1[i]).collect::<Vec<_>>()) as f32).collect() };
    let path = typical(&paths);
    let control = if others.len() >= 8 { -dsp::smooth(&typical(&others), 3)[before + 8..before + 60].iter().fold(0f32, |m, v| m.min(*v)) as f64 } else { f64::NAN };
    let calm = dsp::smooth(&path, 3);
    let zone = before + 8..before + 60;
    let low = zone.clone().min_by(|a, b| calm[*a].total_cmp(&calm[*b])).unwrap();
    let dip = -calm[low] as f64 - if control.is_finite() { control.max(0.) } else { 0. };
    let back = (low..calm.len()).find(|i| calm[*i] > 0.3 * calm[low]).map_or(f64::NAN, |i| (i - before) as f64 * 5.);
    let mut each: Vec<(f64, f64)> = paths.iter().map(|(t, p)| (*t, -dsp::smooth(p, 3)[zone.clone()].iter().fold(0f32, |m, v| m.min(*v)) as f64)).collect();
    let share = each.iter().filter(|e| e.1 >= 1.).count() as f64 / each.len() as f64;
    each.sort_by(|a, b| b.1.total_cmp(&a.1));
    each.truncate(6);
    Ok(Pump { hits: paths.len(), dip: dip.max(0.), control, recovery_ms: if dip > 0.5 { back } else { f64::NAN }, share, path, worst: each })
}
/// Gain of the finished mix against the plain sum of its parts after each hit
/// of the bass drum, 1.5 to 8 kHz. The arrangement is in both, so what is left
/// is the work of a bus compressor or limiter.
pub fn follow(mix: &Pcm, parts: &[(Vec<f32>, f64)], hits: &[f64], start: f64) -> Result<Option<Pump>> {
    let mut sum = vec![0f32; mix.frames];
    for (x, g) in parts {
        sum.iter_mut().zip(x).for_each(|(s, v)| *s += v * *g as f32);
    }
    let rate = mix.rate as f64;
    let power = |x: &[f32]| dsp::smooth(&rhythm::band_envelope(x, rate, 1500., 8000.).iter().map(|v| v * v).collect::<Vec<_>>(), 2);
    let (a, b) = (power(&mix.mono(0, mix.frames)?), power(&sum));
    let least = dsp::percentile(&b, 0.5) as f32 * 0.03;
    let gain: Vec<f32> = a.iter().zip(&b).map(|(x, y)| if *y > least { (db(*x as f64) - db(*y as f64)) as f32 } else { f32::NAN }).collect();
    let (before, after) = (20usize, 90usize);
    let mut paths: Vec<(f64, Vec<f32>)> = Vec::new();
    for (k, t) in hits.iter().enumerate() {
        let at = ((t - start) * FAST).round() as usize;
        if at < before || at + after >= gain.len() || hits.get(k + 1).is_some_and(|n| n - t < 0.3) {
            continue;
        }
        let base = median(&gain[at - before..at - 3]) as f32;
        if base.is_finite() {
            paths.push((*t, gain[at - before..at + after].iter().map(|v| v - base).collect()));
        }
    }
    if paths.len() < 8 {
        return Ok(None);
    }
    let path: Vec<f32> = (0..before + after).map(|i| median(&paths.iter().map(|p| p.1[i]).collect::<Vec<_>>()) as f32).collect();
    let calm = dsp::smooth(&path, 2);
    let zone = before..before + 60;
    let low = zone.min_by(|a, b| calm[*a].total_cmp(&calm[*b])).unwrap();
    let dip = -calm[low] as f64;
    let back = (low..calm.len()).find(|i| calm[*i] > 0.3 * calm[low]).map_or(f64::NAN, |i| (i - before) as f64 * 5.);
    Ok(Some(Pump { hits: paths.len(), dip: dip.max(0.), control: 0., recovery_ms: if dip > 0.5 { back } else { f64::NAN }, share: f64::NAN, path, worst: Vec::new() }))
}
impl Pump {
    /// A dip that is deep on average is unlikely to be the arrangement alone.
    pub fn present(&self) -> bool {
        self.dip > 1.5
    }
    pub fn summary(&self) -> Value {
        json!({"lowAttacksUsed": self.hits, "typicalDipDb": r(self.dip, 2), "dipAfterOtherAttacksDb": r(self.control, 2), "recoveryMs": r(self.recovery_ms, 0),
            "note": "Level of 1.5 to 8 kHz after low attacks. Parts that rest on the beat give a similar shape, so this is an indicator"})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::fixture::*;
    #[test]
    fn ducking_after_the_kick_is_measured() {
        let n = 20.;
        let hit = |x: &mut [f32]| {
            for i in 0..36 {
                add(x, &strike(55., 0.09, 0.5, i + 1), (0.5 + i as f64 * 0.52 * 48000.) as usize + 24000);
            }
        };
        let run = |depth: f64| {
            let mut x = noise(n, 0.12, 9);
            for (i, v) in x.iter_mut().enumerate() {
                let t = (i as f64 / 48000. - 0.5).max(0.) % 0.52;
                if i > 24000 && i < 36 * 24960 + 24000 {
                    *v *= dsp::gain(-depth * (1. - (-t / 0.01).exp()) * (-t / 0.1).exp()) as f32;
                }
            }
            hit(&mut x);
            let p = both(&x);
            let c = rhythm::curve(&p, 0.).unwrap();
            measure(&p, 0., &rhythm::onsets(&p, &c).unwrap()).unwrap()
        };
        let still = run(0.);
        assert!(!still.present() && still.hits > 10, "{still:?}");
        let ducked = run(6.);
        assert!(ducked.present() && (2.5..6.).contains(&ducked.dip), "{:?} {}", ducked.dip, ducked.hits);
        assert!((60. ..300.).contains(&ducked.recovery_ms), "{}", ducked.recovery_ms);
    }
    #[test]
    fn a_rest_on_the_beat_is_told_apart_from_gain() {
        // A pad that rests after every hit, first as arrangement and then with
        // a real gain dip on top.
        let hits: Vec<f64> = (0..36).map(|i| 1. + i as f64 * 0.52).collect();
        let shape = |depth: f64, x: &mut [f32]| {
            for (i, v) in x.iter_mut().enumerate() {
                let t = (i as f64 / 48000. - 1.).max(0.) % 0.52;
                if i > 48000 {
                    *v *= dsp::gain(-depth * (1. - (-t / 0.008).exp()) * (-t / 0.1).exp()) as f32;
                }
            }
        };
        let mut pad = noise(20., 0.12, 9);
        shape(6., &mut pad);
        let parts = [(pad.clone(), 1.)];
        let f = follow(&both(&pad), &parts, &hits, 0.).unwrap().unwrap();
        assert!(f.dip < 0.2, "{}", f.dip);
        let mut out = pad;
        shape(3., &mut out);
        let f = follow(&both(&out), &parts, &hits, 0.).unwrap().unwrap();
        assert!((1.4..3.).contains(&f.dip) && f.recovery_ms > 60., "{} {}", f.dip, f.recovery_ms);
    }
}
