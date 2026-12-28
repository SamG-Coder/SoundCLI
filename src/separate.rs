//! Takes a mix apart by measurement, without a learned model. Every way divides
//! the spectrum between two or more parts, so the parts always add up to the
//! original.
use crate::{
    dsp::{self, Frame},
    fx::spectra::Spectra,
    problem, progress,
};
use anyhow::{Result, ensure};
use rayon::prelude::*;

pub struct Part {
    pub name: String,
    pub frames: Vec<Frame>,
}
/// The part itself and what is left without it.
fn two(name: &str, rest: &str, x: &[Frame], part: Vec<Frame>) -> Vec<Part> {
    let left = x.iter().zip(&part).map(|(a, b)| [a[0] - b[0], a[1] - b[1]]).collect();
    vec![Part { name: name.into(), frames: part }, Part { name: rest.into(), frames: left }]
}
fn middle(v: &mut [f32]) -> f32 {
    let n = v.len() / 2;
    *v.select_nth_unstable_by(n, f32::total_cmp).1
}
/// Median over `reach` neighbours to both sides of every value.
fn medians(v: &[f32], reach: usize) -> Vec<f32> {
    let mut near: Vec<f32> = v[..reach.min(v.len())].to_vec();
    near.sort_by(f32::total_cmp);
    let place = |near: &[f32], x: f32| near.partition_point(|n| n.total_cmp(&x).is_lt());
    (0..v.len())
        .map(|i| {
            if let Some(x) = v.get(i + reach) {
                near.insert(place(&near, *x), *x);
            }
            if i > reach {
                near.remove(place(&near, v[i - reach - 1]));
            }
            near[near.len() / 2]
        })
        .collect()
}
/// Tells notes from hits in the spectra of a sound.
struct Notes<'a> {
    power: &'a [Vec<f32>],
    /// Neighbours in time and in frequency that a bin is compared with.
    time: usize,
    bins: usize,
    /// Bins of the bass drum, and the longer time that a bass note lasts.
    low: (usize, usize),
    long: usize,
}
impl<'a> Notes<'a> {
    fn new(s: &Spectra, rate: u32, power: &'a [Vec<f32>]) -> Self {
        let (row, bin) = (rate as f64 / s.hop as f64, s.n as f64 / rate as f64);
        Self { power, time: (0.15 * row) as usize, bins: (125. * bin) as usize, low: ((150. * bin) as usize, (300. * bin) as usize), long: (0.5 * row) as usize }
    }
    /// Share of steady notes in every bin of a window. Notes last in time and
    /// are narrow in frequency, hits are the other way round. A bass drum is
    /// as narrow as a bass note, but over sooner.
    fn share(&self, i: usize) -> Vec<f32> {
        let around = |reach: usize| &self.power[i.saturating_sub(reach)..(i + reach + 1).min(self.power.len())];
        let (near, far) = (around(self.time), around(self.long));
        let wide = medians(&self.power[i], self.bins);
        let mut column = vec![0f32; far.len()];
        let mut level = |rows: &[Vec<f32>], k: usize| {
            column.iter_mut().zip(rows).for_each(|(c, r)| *c = r[k]);
            middle(&mut column[..rows.len()])
        };
        let part = |note: f32, hit: f32| if note + hit > 0. { note / (note + hit) } else { 0.5 };
        wide.iter()
            .enumerate()
            .map(|(k, hit)| {
                let short = if k > self.low.0 { part(level(near, k).powi(2), hit * hit) } else { 0. };
                if k >= self.low.1 {
                    return short;
                }
                let all = self.power[i][k];
                let note = level(far, k).min(all);
                let long = part(note, (all.sqrt() - note.sqrt()).powi(2));
                let high = (k.saturating_sub(self.low.0) as f32 / (self.low.1 - self.low.0) as f32).min(1.);
                long + (short - long) * high
            })
            .collect()
    }
}
/// Drums and other hits, and everything that rings.
pub fn drums(x: &[Frame], rate: u32) -> Vec<Part> {
    let s = Spectra::new(rate as f64, 85.);
    let power = s.power(x, s.count(x.len()));
    let notes = Notes::new(&s, rate, &power);
    let mut rest = x.to_vec();
    s.shape(&mut rest, |i| notes.share(i));
    let hits = x.iter().zip(&rest).map(|(a, b)| [a[0] - b[0], a[1] - b[1]]).collect();
    vec![Part { name: "drums".into(), frames: hits }, Part { name: "rest".into(), frames: rest }]
}
/// How alike both channels are in every bin, 0 to 1, over its neighbours too.
fn alike(image: &[Vec<[f32; 2]>], i: usize) -> Vec<f32> {
    let rows = &image[i.saturating_sub(1)..(i + 2).min(image.len())];
    (0..image[i].len())
        .map(|k| {
            let mut sum = [0f32; 2];
            rows.iter().flat_map(|r| &r[k.saturating_sub(1)..(k + 2).min(r.len())]).for_each(|v| sum = [sum[0] + v[0], sum[1] + v[1]]);
            if sum[0] > 0. { (sum[1] / sum[0]).clamp(0., 1.) } else { 0. }
        })
        .collect()
}
/// What both loudspeakers share, and what only one of them or neither says.
pub fn centre(x: &[Frame], rate: u32) -> Vec<Part> {
    let s = Spectra::new(rate as f64, 85.);
    let image = s.image(x, s.count(x.len()));
    let mut part = x.to_vec();
    // Something panned half way counts for a sixteenth.
    s.shape(&mut part, |i| alike(&image, i).into_iter().map(|a| a.powi(4)).collect());
    two("centre", "sides", x, part)
}
/// A lead voice or solo, and its accompaniment. The accompaniment repeats: the
/// moments of the song that sound most alike share it, while the lead differs
/// between them. The lead also sits in the centre and is no drum.
pub fn voice(x: &[Frame], rate: u32) -> Vec<Part> {
    const ALIKE: usize = 20;
    let s = Spectra::new(rate as f64, 85.);
    let count = s.count(x.len());
    let image = s.image(x, count);
    let power: Vec<Vec<f32>> = image.par_iter().map(|r| r.iter().map(|v| v[0]).collect()).collect();
    let hz = |k: usize| k as f64 * rate as f64 / s.n as f64;
    // A coarse picture of every moment, for finding similar ones.
    let edges: Vec<usize> = (0..=48).map(|i| ((60. * 200f64.powf(i as f64 / 48.)) * s.n as f64 / rate as f64) as usize).map(|k| k.min(s.half)).collect();
    let bands: Vec<(usize, usize)> = edges.windows(2).filter(|w| w[1] > w[0]).map(|w| (w[0], w[1])).collect();
    let mut looks: Vec<Vec<f32>> = power.par_iter().map(|r| bands.iter().map(|(a, b)| r[*a..*b].iter().map(|p| p.sqrt()).sum::<f32>()).collect()).collect();
    let mean = (looks.iter().flatten().map(|v| *v as f64).sum::<f64>() / (looks.len() * bands.len()).max(1) as f64).max(1e-12) as f32;
    looks.par_iter_mut().for_each(|r| {
        r.iter_mut().for_each(|v| *v = (*v / mean * 10.).ln_1p());
        let size = r.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-9);
        r.iter_mut().for_each(|v| *v /= size);
    });
    let gap = (0.4 * rate as f64 / s.hop as f64) as usize;
    let notes = Notes::new(&s, rate, &power);
    let mut part = x.to_vec();
    s.shape(&mut part, |i| {
        let mut order: Vec<(f32, usize)> = looks.iter().enumerate().map(|(j, r)| (r.iter().zip(&looks[i]).map(|(a, b)| a * b).sum(), j)).collect();
        order.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        let mut same: Vec<usize> = Vec::with_capacity(ALIKE);
        for (_, j) in order {
            if same.iter().all(|k| k.abs_diff(j) > gap) {
                same.push(j);
                if same.len() == ALIKE {
                    break;
                }
            }
        }
        let (centre, rings) = (alike(&image, i), notes.share(i));
        let mut column = vec![0f32; same.len()];
        (0..s.half)
            .map(|k| {
                if !(90. ..12000.).contains(&hz(k)) {
                    return 0.;
                }
                column.iter_mut().zip(&same).for_each(|(c, j)| *c = power[*j][k]);
                let (all, back) = (power[i][k].sqrt(), middle(&mut column).sqrt());
                let lead = (all - back).max(0.);
                let share = lead * lead / (lead * lead + back.min(all).powi(2)).max(1e-20);
                share * centre[k] * rings[k]
            })
            .collect()
    });
    two("voice", "rest", x, part)
}
/// Frequency ranges, divided at the given frequencies.
pub fn bands(x: &[Frame], rate: u32, split: &[f64]) -> Result<Vec<Part>> {
    let half = rate as f64 / 2.;
    ensure!(
        !split.is_empty() && split.windows(2).all(|w| w[1] > 1.2 * w[0]) && split[0] >= 20. && split[split.len() - 1] < half,
        problem("bad-value", format!("The sound cannot be divided at {split:?} Hz"), format!("Use rising frequencies between 20 and {half:.0} Hz, such as [200, 3000]"))
    );
    let s = Spectra::new(rate as f64, 85.);
    // A third of an octave from one band into the next.
    let above = |hz: f64, edge: f64| dsp::ease((((hz.max(1e-3) / edge).log2() * 3.) + 0.5).clamp(0., 1.)) as f32;
    let name = |i: usize| match i {
        0 => format!("below-{:.0}", split[0]),
        _ if i == split.len() => format!("above-{:.0}", split[i - 1]),
        _ => format!("{:.0}-{:.0}", split[i - 1], split[i]),
    };
    let mut out: Vec<Part> = Vec::new();
    let mut left = x.to_vec();
    for (i, edge) in split.iter().enumerate() {
        progress::check()?;
        let gain: Vec<f32> = (0..s.half).map(|k| 1. - above(k as f64 * rate as f64 / s.n as f64, *edge)).collect();
        let mut low = left.clone();
        s.shape(&mut low, |_| gain.clone());
        left.iter_mut().zip(&low).for_each(|(a, b)| *a = [a[0] - b[0], a[1] - b[1]]);
        out.push(Part { name: name(i), frames: low });
    }
    out.push(Part { name: name(split.len()), frames: left });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::{power, tests::sine},
        session::{Options, Song, render},
    };
    use serde_json::{Value, json};
    /// How much stronger the wanted sound is than everything wrong, dB.
    fn right(want: &[Frame], got: &[Frame]) -> f64 {
        dsp::db(power(want)) - dsp::db(power(&want.iter().zip(got).map(|(a, b)| [a[0] - b[0], a[1] - b[1]]).collect::<Vec<_>>()))
    }
    fn whole(x: &[Frame], parts: &[Part]) {
        let mut sum = vec![[0f32; 2]; x.len()];
        parts.iter().for_each(|p| sum.iter_mut().zip(&p.frames).for_each(|(a, b)| *a = [a[0] + b[0], a[1] + b[1]]));
        assert!(right(x, &sum) > 90., "{}", right(x, &sum));
    }
    fn play(tracks: Value) -> Result<Vec<Frame>> {
        let song = Song::read(&json!({"soundcli": "session/1", "tempo": 100, "tracks": tracks}))?;
        let mut x = render(&song, &Options::default())?.mix;
        x.resize(48000 * 20, [0.; 2]);
        Ok(x)
    }
    fn mix(a: &[Frame], b: &[Frame]) -> Vec<Frame> {
        a.iter().zip(b).map(|(a, b)| [a[0] + b[0], a[1] + b[1]]).collect()
    }
    #[test]
    fn medians_follow_their_window() {
        let v: Vec<f32> = [5., 1., 4., 2., 8., 7., 3.].into();
        assert_eq!(medians(&v, 1), [5., 4., 2., 4., 7., 7., 7.]);
        assert_eq!(medians(&v, 9), [4.; 7]);
    }
    #[test]
    fn drums_leave_a_mix() -> Result<()> {
        let hits = play(
            json!([{"name": "Drums", "instrument": "drums", "parts": [{"at": "1", "pattern": {"snare": "....x.......x...", "hat": "x.x.x.x.x.x.x.x."}, "times": 8}]}]),
        )?;
        let keys = play(json!([{"name": "Strings", "instrument": "strings", "parts": [{"at": "1", "chords": "Am | F | C | G", "times": 2}]}]))?;
        let level = dsp::gain((dsp::db(power(&keys)) - dsp::db(power(&hits))).clamp(-40., 40.)) as f32;
        let hits: Vec<Frame> = hits.iter().map(|v| v.map(|s| s * level)).collect();
        let x = mix(&hits, &keys);
        let p = drums(&x, 48000);
        whole(&x, &p);
        assert!(right(&hits, &p[0].frames) > 7. && right(&keys, &p[1].frames) > 7., "{} {}", right(&hits, &p[0].frames), right(&keys, &p[1].frames));
        Ok(())
    }
    #[test]
    fn the_centre_leaves_the_sides() {
        let mid = sine(440., 48000, 3., 0.2);
        let sides: Vec<Frame> = sine(300., 48000, 3., 0.2).iter().zip(sine(700., 48000, 3., 0.2)).map(|(a, b)| [a[0], b[1]]).collect();
        let x = mix(&mid, &sides);
        let p = centre(&x, 48000);
        whole(&x, &p);
        assert!(right(&mid, &p[0].frames) > 25. && right(&sides, &p[1].frames) > 25., "{} {}", right(&mid, &p[0].frames), right(&sides, &p[1].frames));
    }
    #[test]
    fn a_melody_leaves_what_repeats() -> Result<()> {
        let lead = play(
            json!([{"name": "Lead", "instrument": "flute", "parts": [{"at": "1", "notes": "A4:1/2 C5:1/4 D5 | E5:1/2. G5:1/4 | F5:1/2 A5 | G5:1/4 E5 D5 B4 | C5:1/2 F#5 | E5:1/4 G#4 B4 D5 | C#5:1/1 | Eb5:1/2 Bb4"}]}]),
        )?;
        let back = play(json!([{"name": "Piano", "instrument": "piano", "parts": [{"at": "1", "chords": "Am | F", "times": 4}]}]))?;
        let level = dsp::gain(dsp::db(power(&back)) - dsp::db(power(&lead))) as f32;
        let lead: Vec<Frame> = lead.iter().map(|v| v.map(|s| s * level)).collect();
        let x = mix(&lead, &back);
        let p = voice(&x, 48000);
        whole(&x, &p);
        assert!(right(&lead, &p[0].frames) > 4., "{}", right(&lead, &p[0].frames));
        Ok(())
    }
    #[test]
    fn bands_hold_their_range() -> Result<()> {
        let tones: Vec<Vec<Frame>> = [80., 800., 6000.].iter().map(|f| sine(*f, 48000, 2., 0.2)).collect();
        let x = mix(&mix(&tones[0], &tones[1]), &tones[2]);
        let p = bands(&x, 48000, &[250., 2500.])?;
        whole(&x, &p);
        assert_eq!(p.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["below-250", "250-2500", "above-2500"]);
        for (t, p) in tones.iter().zip(&p) {
            assert!(right(t, &p.frames) > 40., "{} {}", p.name, right(t, &p.frames));
        }
        assert!(bands(&x, 48000, &[3000., 200.]).is_err());
        Ok(())
    }
}
