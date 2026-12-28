//! Follow one voice through its processing, and compare voices that sing
//! together. When a finished vocal sounds wrong, comparing each stage with the
//! original recording shows where a change entered and what kind it is:
//! consonants lost, resonances moved, copies out of step, or words smeared.
use super::{
    dsp::{self, Bands, Stft, correlate, db, decimate, median, percentile, r, vertex},
    rhythm::Section,
    settings,
    spectrum::length,
    store::Table,
    voice::{Phrase, Sound, Voice},
};
use anyhow::{Result, ensure};
use rayon::prelude::*;
use serde_json::{Value, json};

/// Samples of one version of the voice, addressed on the time line of the mix.
pub type Read<'a> = Box<dyn Fn(i64, usize) -> Result<Vec<f32>> + Sync + 'a>;
pub struct Stage<'a> {
    pub name: String,
    pub read: Read<'a>,
    /// Pitch and formant rows, when the voice is isolated in this version.
    pub voice: Option<&'a Voice>,
    /// True when other instruments sound as well.
    pub mixed: bool,
}
#[derive(Clone, Debug, Default)]
pub struct Change {
    pub phrase: usize,
    pub lag_ms: f64,
    /// Envelope agreement of the short-time objective intelligibility method.
    pub score: f64,
    /// Consonant band against vowel band, dB relative to the original.
    pub consonants: f64,
    /// Depth of syllable-rate movement, dB relative to the original.
    pub movement: f64,
    pub coherence: f64,
    /// Strongest second arrival: delay in ms and height against the first.
    pub echo: Option<(f64, f64)>,
}
#[derive(Clone, Debug)]
pub struct Stagewise {
    pub name: String,
    pub mixed: bool,
    pub changes: Vec<Change>,
    /// Third-octave gain against the original, level matched at 300 Hz to 3 kHz.
    pub tone: Vec<(f64, f64)>,
    pub pitch_cents: f64,
    pub pitch_spread: f64,
    pub formants: [f64; 3],
    pub harmonicity: f64,
}
#[derive(Clone, Debug)]
pub struct Cause {
    pub name: &'static str,
    /// First version in which it reaches a noticeable size.
    pub stage: String,
    pub size: f64,
    pub unit: &'static str,
    /// Size against the point where it becomes noticeable.
    pub strength: f64,
    pub phrases: Vec<usize>,
}
impl Cause {
    /// The size as a statement.
    pub fn words(&self) -> String {
        let x = self.size;
        match self.name {
            n if n.starts_with("consonants") => format!("consonants are {x:.1} dB weaker against the vowels"),
            n if n.starts_with("syllables") => format!("the level moves {x:.1} dB less from syllable to syllable"),
            n if n.starts_with("a second copy") => format!("{:.0}% of the phrases carry a second copy", x * 100.),
            n if n.starts_with("vocal resonances") => format!("vocal resonances lie {x:.1}% from the original"),
            n if n.starts_with("pitch") => format!("pitch differs by {x:.0} cents"),
            n if n.starts_with("voice became") => format!("the tone is {x:.1} dB less clean, harmonics against noise"),
            _ => format!("{:.0}% of the voice's own movement can still be followed", (1. - x) * 100.),
        }
    }
}
pub struct Trace {
    pub stages: Vec<Stagewise>,
    pub causes: Vec<Cause>,
    pub summary: Value,
}

pub fn measure(original: &Stage, later: &[Stage], phrases: &[Phrase], rate: u32) -> Result<Trace> {
    ensure!(!later.is_empty(), "Name at least two versions of the voice to compare");
    let mut stages: Vec<Stagewise> = Vec::new();
    for s in later {
        // The finished mix always sounds. It says something about this voice
        // only where the last version of the voice alone does.
        let known: Option<Vec<usize>> = stages.iter().rev().find(|x| !x.mixed).filter(|_| s.mixed).map(|x| x.changes.iter().map(|c| c.phrase).collect());
        stages.push(compare(original, s, phrases, known.as_deref(), rate)?);
    }
    let causes = causes(&stages, phrases.len());
    let summary = json!({
        "original": original.name,
        "phrases": phrases.len(),
        "versions": stages.iter().map(|s| {
            let of = |f: &dyn Fn(&Change) -> f64| median(&s.changes.iter().map(|c| f(c) as f32).collect::<Vec<_>>());
            let echoes = s.changes.iter().filter(|c| c.echo.is_some()).count();
            json!({
                "name": s.name, "mixed": s.mixed,
                "envelopeScore": r(of(&|c| c.score), 3),
                "lagMs": r(of(&|c| c.lag_ms), 1),
                "consonantChangeDb": r(of(&|c| c.consonants), 1),
                "syllableMovementDb": r(of(&|c| c.movement), 1),
                "coherence": r(of(&|c| c.coherence), 2),
                "secondArrivalPhrases": echoes,
                "pitchCents": r(s.pitch_cents, 1), "pitchSpreadCents": r(s.pitch_spread, 1),
                "formantRatio": s.formants.map(|f| r(f, 3)),
                "harmonicityChangeDb": r(s.harmonicity, 1),
                "toneDb": s.tone.iter().map(|(hz, d)| json!([r(*hz, 0), r(*d, 1)])).collect::<Vec<_>>(),
            })
        }).collect::<Vec<_>>(),
        "causes": causes.iter().map(|c| json!({"cause": c.name, "words": c.words(), "entersAt": c.stage, "size": r(c.size, 2), "unit": c.unit, "strength": r(c.strength, 2), "phrases": c.phrases.len()})).collect::<Vec<_>>(),
        "scoreMeaning": "Envelope score follows the published STOI method against the original voice. 1 is identical movement in every band. It ranks versions and does not measure how a listener understands lyrics",
    });
    Ok(Trace { stages, causes, summary })
}

fn compare(a: &Stage, b: &Stage, phrases: &[Phrase], known: Option<&[usize]>, rate: u32) -> Result<Stagewise> {
    let f = Stft::new(length(rate, 0.02));
    let hop = f.n / 2;
    // Fifteen third octaves from 150 Hz, as the method defines.
    let bands = Bands::new(
        (0..15)
            .map(|i| {
                let c = 150. * 2f64.powf(i as f64 / 3.);
                (c * 2f64.powf(-1. / 6.), c * 2f64.powf(1. / 6.))
            })
            .collect(),
        f.n,
        rate,
    );
    let wide = Bands::new(
        (0..24)
            .map(|i| {
                let c = 80. * 2f64.powf(i as f64 / 3.);
                (c * 2f64.powf(-1. / 6.), (c * 2f64.powf(1. / 6.)).min(rate as f64 * 0.48))
            })
            .collect(),
        f.n,
        rate,
    );
    let factor = (rate / 16000).max(1) as usize;
    let slow = rate as f64 / factor as f64;
    struct Part {
        change: Change,
        tone: Vec<[f64; 2]>,
        /// Level of the later version against the original, dB.
        level: f64,
    }
    let parts = phrases
        .par_iter()
        .enumerate()
        .map(|(i, p)| -> Result<Option<Part>> {
            let from = ((p.start - 0.1) * rate as f64) as i64;
            let len = ((p.end - p.start + 0.2) * rate as f64) as usize;
            if len < rate as usize / 2 || known.is_some_and(|k| !k.contains(&i)) {
                return Ok(None);
            }
            let x = (a.read)(from, len)?;
            // Read more of the later version, then line it up by its first
            // arrival, so a delay is reported once instead of spoiling the rest.
            let pad = (0.12 * rate as f64) as usize;
            let y = (b.read)(from - pad as i64, len + 2 * pad)?;
            if y.iter().all(|v| v.abs() < 1e-6) || x.iter().all(|v| v.abs() < 1e-6) {
                return Ok(None);
            }
            let max = (0.12 * slow) as usize;
            let c = correlate(&decimate(&x, factor), &decimate(&y[pad..pad + len], factor), max, true);
            let size = |k: usize| c.get(k).copied().unwrap_or(0.).abs();
            let top = (0..c.len()).max_by(|i, j| size(*i).total_cmp(&size(*j))).unwrap();
            let (dx, height) = vertex(size(top.wrapping_sub(1)), size(top), size(top + 1));
            let lag = (top as f64 + dx - max as f64) / slow;
            let shift = (lag * rate as f64).round() as i64;
            let y = &y[(pad as i64 + shift).clamp(0, 2 * pad as i64) as usize..][..len];
            let gap = (0.008 * slow) as usize;
            let floor = median(&(0..c.len()).map(&size).collect::<Vec<_>>());
            let echo = (0..c.len())
                .filter(|k| k.abs_diff(top) >= gap && k.abs_diff(top) <= (0.08 * slow) as usize)
                .max_by(|i, j| size(*i).total_cmp(&size(*j)))
                .map(|k| ((k as f64 - top as f64) / slow * 1000., size(k) as f64 / height.max(1e-9)))
                .filter(|e| e.1 > 0.3 && e.1 * height > 7. * floor);
            let env = |v: &[f32]| -> (Vec<Vec<f32>>, Vec<[f64; 24]>) {
                let mut w = f.work();
                let mut p = vec![[0f32; 3]; f.half()];
                let mut out = Vec::new();
                let mut full = Vec::new();
                let s: Vec<dsp::Frame> = v.iter().map(|x| [*x; 2]).collect();
                for at in (0..s.len().saturating_sub(f.n)).step_by(hop) {
                    f.run(&s[at..at + f.n], &mut w);
                    f.powers(&w, &mut p);
                    out.push((0..bands.len()).map(|b| bands.sum(b, |k| p[k][0]).sqrt() as f32).collect::<Vec<f32>>());
                    full.push(std::array::from_fn(|b| wide.sum(b, |k| p[k][0])));
                }
                (out, full)
            };
            let ((ex, fx), (ey, fy)) = (env(&x), env(y));
            let loud: Vec<f32> = fx.iter().map(|v| db(v.iter().sum()) as f32).collect();
            let limit = percentile(&loud, 0.98) - 35.;
            let kept: Vec<usize> = (0..loud.len()).filter(|t| loud[*t] as f64 > limit).collect();
            // Voices carry words by moving 2 to 16 times a second between
            // 1 and 4 kHz. Reverberation and copies flatten that movement.
            let movement = |e: &[[f64; 24]]| {
                let v: Vec<f32> = e.iter().map(|b| b[11..18].iter().sum::<f64>().sqrt() as f32).collect();
                let rows = rate as f64 / hop as f64;
                let calm = dsp::smooth(&v, (rows / 32.) as usize);
                let slow = dsp::smooth(&v, (rows / 3.) as usize);
                let d: Vec<f32> = calm.iter().zip(&slow).map(|(a, b)| a - b).collect();
                dsp::deviation(&d) / dsp::mean(&slow).max(1e-9)
            };
            // Hiss frames of the original show what became of its consonants.
            let hiss = |e: &[f64; 24]| e[18..22].iter().sum::<f64>();
            let body = |e: &[f64; 24]| e[4..16].iter().sum::<f64>();
            let ratio: Vec<f32> = kept.iter().map(|t| (db(hiss(&fx[*t])) - db(body(&fx[*t]))) as f32).collect();
            let sharp = percentile(&ratio, 0.9);
            let (mut ch, mut cv) = ([0f64; 2], [0f64; 2]);
            for (t, q) in kept.iter().zip(&ratio) {
                if *q as f64 >= sharp && *q > -12. {
                    ch[0] += hiss(&fx[*t]);
                    ch[1] += hiss(&fy[*t]);
                } else {
                    cv[0] += body(&fx[*t]);
                    cv[1] += body(&fy[*t]);
                }
            }
            let consonants = if ch[0] > 1e-9 { db(ch[1] / ch[0]) - db(cv[1] / cv[0].max(1e-20)) } else { f64::NAN };
            let tone: Vec<[f64; 2]> = (0..24).map(|b| [kept.iter().map(|t| fx[*t][b]).sum(), kept.iter().map(|t| fy[*t][b]).sum()]).collect();
            let whole = |c: usize| tone.iter().map(|t| t[c]).sum::<f64>();
            Ok(Some(Part {
                level: db(whole(1)) - db(whole(0)),
                change: Change {
                    phrase: i,
                    lag_ms: lag * 1000.,
                    score: score(&ex, &ey, &kept),
                    consonants,
                    movement: 20. * (movement(&fy) / movement(&fx).max(1e-9)).max(1e-6).log10(),
                    coherence: coherence(&x, y, rate),
                    echo,
                },
                tone,
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut parts: Vec<Part> = parts.into_iter().flatten().collect();
    // A layer that rests in some phrases cannot be judged by them.
    let used = percentile(&parts.iter().map(|p| p.level as f32).collect::<Vec<_>>(), 0.9);
    parts.retain(|p| known.is_some() || p.level > used - 15.);
    let gain: Vec<f64> = (0..24)
        .map(|b| {
            let (x, y) = parts.iter().fold((0., 0.), |s, p| (s.0 + p.tone[b][0], s.1 + p.tone[b][1]));
            if x > 1e-9 { db(y / x) } else { f64::NAN }
        })
        .collect();
    let level = median(&gain[6..16].iter().map(|v| *v as f32).collect::<Vec<_>>());
    let mut out = Stagewise {
        name: b.name.clone(),
        mixed: b.mixed,
        changes: parts.into_iter().map(|p| p.change).collect(),
        tone: gain.iter().enumerate().map(|(i, g)| (80. * 2f64.powf(i as f64 / 3.), g - level)).filter(|g| g.1.is_finite()).collect(),
        pitch_cents: f64::NAN,
        pitch_spread: f64::NAN,
        formants: [f64::NAN; 3],
        harmonicity: f64::NAN,
    };
    // A version made mostly of reverberation holds several notes at once, so its
    // pitch and resonances cannot be read.
    let mid = |f: &dyn Fn(&Change) -> f64| median(&out.changes.iter().map(|c| f(c) as f32).collect::<Vec<_>>());
    let washed = mid(&|c| c.coherence) < 0.3 && mid(&|c| c.score) < 0.4;
    if let (Some(p), Some(q)) = (a.voice, b.voice.filter(|_| !washed)) {
        let lag = median(&out.changes.iter().map(|c| c.lag_ms as f32).collect::<Vec<_>>());
        let sung: Vec<(f64, f64)> = out.changes.iter().map(|c| (phrases[c.phrase].start, phrases[c.phrase].end)).collect();
        let pair = |name: &str| pairs(&p.track, &q.track, name, if lag.is_finite() { lag / 1000. } else { 0. }, &sung);
        let cents: Vec<f32> = pair("pitch").iter().map(|v| 1200. * (v.1 / v.0).log2()).filter(|c| c.abs() < 250.).collect();
        out.pitch_cents = median(&cents);
        out.pitch_spread = dsp::spread(&cents);
        out.formants = ["formant1", "formant2", "formant3"].map(|n| median(&pair(n).iter().map(|v| v.1 / v.0).filter(|v| (0.6..1.6).contains(v)).collect::<Vec<_>>()));
        out.harmonicity = median(&pair("harmonicity").iter().map(|v| v.1 - v.0).collect::<Vec<_>>());
    }
    Ok(out)
}
/// Values of one column at the same musical moment in two tables, inside the
/// phrases both versions sing.
fn pairs(a: &Table, b: &Table, name: &str, lag: f64, sung: &[(f64, f64)]) -> Vec<(f32, f32)> {
    let (x, y) = (a.get(name), b.get(name));
    sung.iter()
        .flat_map(|(s, e)| a.range(*s, *e))
        .filter_map(|i| {
            let t = a.time(i) + lag;
            if t < b.start || t > b.time(b.rows()) {
                return None;
            }
            let v = (x[i], y[b.row_at(t + 0.005)]);
            (v.0.is_finite() && v.1.is_finite()).then_some(v)
        })
        .collect()
}
/// Short-time envelope correlation, averaged over bands and 384 ms segments.
fn score(x: &[Vec<f32>], y: &[Vec<f32>], kept: &[usize]) -> f64 {
    const N: usize = 36;
    if kept.len() < N {
        return f64::NAN;
    }
    let clip = 1. + 10f64.powf(15. / 20.);
    let (mut sum, mut used) = (0f64, 0f64);
    for m in (N..=kept.len()).step_by(4) {
        let part = &kept[m - N..m];
        for b in 0..x[0].len() {
            let u: Vec<f64> = part.iter().map(|t| x[*t][b] as f64).collect();
            let v: Vec<f64> = part.iter().map(|t| y[*t][b] as f64).collect();
            let norm = |z: &[f64]| z.iter().map(|k| k * k).sum::<f64>().sqrt();
            let g = norm(&u) / norm(&v).max(1e-12);
            let v: Vec<f64> = v.iter().zip(&u).map(|(k, o)| (k * g).min(o * clip)).collect();
            let mean = |z: &[f64]| z.iter().sum::<f64>() / N as f64;
            let (mu, mv) = (mean(&u), mean(&v));
            let (mut uu, mut uv, mut vv) = (0., 0., 0.);
            for (p, q) in u.iter().zip(&v) {
                uu += (p - mu).powi(2);
                uv += (p - mu) * (q - mv);
                vv += (q - mv).powi(2);
            }
            if uu > 1e-14 && vv > 1e-14 {
                sum += uv / (uu * vv).sqrt();
                used += 1.;
            }
        }
    }
    sum / f64::max(used, 1.)
}
/// Share of the later version between 300 Hz and 4 kHz that is a plain
/// filtered copy of the original. Added layers and artefacts lower it.
fn coherence(x: &[f32], y: &[f32], rate: u32) -> f64 {
    let f = Stft::new(length(rate, 0.04));
    let half = f.half();
    let (mut xx, mut yy, mut xy) = (vec![0f64; half], vec![0f64; half], vec![(0f64, 0f64); half]);
    let mut w = f.work();
    let mut used = 0;
    for at in (0..x.len().min(y.len()).saturating_sub(f.n)).step_by(f.n / 2) {
        let s: Vec<dsp::Frame> = (at..at + f.n).map(|i| [x[i], y[i]]).collect();
        f.run(&s, &mut w);
        used += 1;
        for k in 0..half {
            let b = f.bin(&w, k);
            xx[k] += b.left.norm_sqr() as f64;
            yy[k] += b.right.norm_sqr() as f64;
            let c = b.left.conj() * b.right;
            xy[k].0 += c.re as f64;
            xy[k].1 += c.im as f64;
        }
    }
    if used < 6 {
        return f64::NAN;
    }
    let range = (300. / rate as f64 * f.n as f64) as usize..(4000. / rate as f64 * f.n as f64) as usize;
    let (mut sum, mut all) = (0., 0.);
    for k in range {
        let c = (xy[k].0.powi(2) + xy[k].1.powi(2)) / (xx[k] * yy[k]).max(1e-30);
        // A finite average always finds some agreement by chance.
        let c = ((c - 1. / used as f64) / (1. - 1. / used as f64)).max(0.);
        sum += c * yy[k];
        all += yy[k];
    }
    sum / all.max(1e-30)
}

fn causes(stages: &[Stagewise], phrases: usize) -> Vec<Cause> {
    let mut out = Vec::new();
    let mut check = |name: &'static str, unit: &'static str, limit: f64, size: &dyn Fn(&Stagewise) -> f64, per: &dyn Fn(&Change) -> f64| {
        // Report where the change first becomes noticeable and its final size.
        let first = stages.iter().find(|s| size(s) >= limit);
        let last = stages.iter().rev().find(|s| size(s).is_finite());
        if let (Some(first), Some(last)) = (first, last) {
            let size = size(last).max(size(first));
            out.push(Cause {
                name,
                stage: first.name.clone(),
                size,
                unit,
                strength: size / limit,
                phrases: first.changes.iter().filter(|c| per(c) >= limit).map(|c| c.phrase).collect(),
            });
        }
    };
    let mid = |s: &Stagewise, f: &dyn Fn(&Change) -> f64| median(&s.changes.iter().map(|c| f(c) as f32).collect::<Vec<_>>());
    let never = |_: &Change| f64::NAN;
    check("consonants lost against vowels", "dB", 3., &|s| -mid(s, &|c| c.consonants), &|c| -c.consonants);
    // Other instruments flatten the movement as well, so only versions with the
    // voice alone can show what its own effects do.
    check("syllables smeared by reverberation or layers", "dB", 2., &|s| if s.mixed { f64::NAN } else { -mid(s, &|c| c.movement) }, &|c| -c.movement);
    check(
        "a second copy arriving 8 to 80 ms away",
        "share of phrases",
        0.25,
        &|s| s.changes.iter().filter(|c| c.echo.is_some()).count() as f64 / phrases.max(1) as f64,
        &|c| if c.echo.is_some() { 1. } else { 0. },
    );
    check("vocal resonances moved", "percent", 4., &|s| s.formants[1..].iter().map(|f| (f - 1.).abs() * 100.).fold(f64::NAN, f64::max), &never);
    check("pitch altered", "cents", 15., &|s| s.pitch_cents.abs().max(s.pitch_spread), &never);
    check("voice became noisier or rougher", "dB", 3., &|s| -s.harmonicity, &never);
    check("accompaniment and processing hide the voice's movement", "score lost", 0.35, &|s| if s.mixed { 1. - mid(s, &|c| c.score) } else { f64::NAN }, &|c| {
        1. - c.score
    });
    out.sort_by(|a, b| b.strength.total_cmp(&a.strength));
    out
}

#[derive(Clone, Debug)]
pub struct Layer {
    pub voice: String,
    pub phrase: usize,
    pub start: f64,
    pub end: f64,
    /// Later than the lead when positive, ms.
    pub lag_ms: f64,
    pub agreement: f64,
    pub start_gap_ms: f64,
    pub end_gap_ms: f64,
    /// Nearest interval to the lead in semitones and the error from it.
    pub interval: i32,
    pub cents: f64,
    /// Median deviation of that interval inside the phrase, cents.
    pub steady: f64,
    pub shared: f64,
    /// Level against the lead in this phrase, dB. Unknown when the voice only
    /// exists inside another stem and its share was not given.
    pub level: f64,
}
/// Voices on the same notes that begin or end further apart than this sound
/// ragged, ms. An ending is less exposed than an entrance.
pub const ENTRANCE_MS: f64 = 100.;
pub const ENDING_MS: f64 = 180.;
/// A layer this far under the lead is felt as width, not heard as a voice, dB.
pub const FELT_DB: f64 = -24.;
impl Layer {
    /// What separates the voice from the lead most, in units of what begins to
    /// be noticeable. A shift counts when the syllables match, an interval when
    /// it holds still, and a beginning or an end for a voice on the same notes.
    pub fn apart(&self, s: &settings::Voice) -> (&'static str, f64) {
        let felt = self.level < FELT_DB;
        let size = |counts: bool, v: f64| if counts && v.is_finite() && !felt { v.abs() } else { 0. };
        let double = self.interval % 12 == 0;
        [
            ("timing", size(self.agreement > 0.35, self.lag_ms / s.double_ms)),
            ("pitch", size(self.shared > 0.3 && self.steady < 30., self.cents / s.double_cents)),
            ("beginning", size(double, self.start_gap_ms / ENTRANCE_MS)),
            ("ending", size(double, self.end_gap_ms / ENDING_MS)),
        ]
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap()
    }
}
/// Phrases of a dense voice run into each other, because breaths are filled by
/// doubles and restoration. Divide long ones at their quietest moments.
fn split(v: &Voice) -> Vec<Phrase> {
    const LONGEST: usize = 700;
    const SHORTEST: usize = 150;
    let calm = dsp::smooth(v.track.get("level"), 4);
    let mut out = Vec::new();
    for p in &v.phrases {
        let r = v.track.range(p.start, p.end);
        let mut list = vec![(r.start, r.end)];
        while let Some((a, b)) = list.pop() {
            let usual = median(&calm[a..b]);
            let low = (a + SHORTEST..b.saturating_sub(SHORTEST).max(a + SHORTEST)).min_by(|i, j| calm[*i].total_cmp(&calm[*j]));
            match low.filter(|k| b - a > LONGEST && usual - calm[*k] as f64 > 6.) {
                Some(k) => list.extend([(k, b), (a, k)]),
                None => out.push(Phrase {
                    start: if a == r.start { p.start } else { v.track.time(a) },
                    end: if b == r.end { p.end } else { v.track.time(b) },
                    level: p.level,
                }),
            }
        }
    }
    out
}
/// The moment a voice falls silent after a phrase, or rises before it. Every
/// recording has its own noise, so a voice is judged at a fixed depth below
/// its own level in the phrase and not at its own gate.
fn silence(t: &Table, calm: &[f32], near: f64, own: f64, ending: bool) -> f64 {
    const DEPTH: f64 = 18.;
    const REST: usize = 12;
    let r = if ending { t.range(near - 0.8, near) } else { t.range(near, near + 0.8) };
    let on = |k: usize| calm[k] as f64 > own - DEPTH;
    let Some(top) = r.max_by(|a, b| calm[*a].total_cmp(&calm[*b])).filter(|k| on(*k)) else { return f64::NAN };
    let (mut last, mut quiet, mut k) = (top, 0, top);
    while quiet < REST {
        k = match k.checked_add_signed(if ending { 1 } else { -1 }) {
            Some(k) if k < calm.len() => k,
            _ => break,
        };
        (last, quiet) = if on(k) { (k, 0) } else { (last, quiet + 1) };
    }
    t.time(last) + if ending { t.step } else { 0. }
}
/// Compare each backing voice with the lead, phrase by phrase.
pub fn layers(lead: &Voice, others: &[(String, &Voice, Option<f64>)], s: &settings::Voice) -> Vec<Layer> {
    let mut out = Vec::new();
    let parts = split(lead);
    // Only a real beginning or ending can be early or late.
    let edge = |t: f64, of: fn(&Phrase) -> f64| lead.phrases.iter().any(|p| (of(p) - t).abs() < 1e-6);
    let own = dsp::smooth(lead.track.get("level"), 2);
    for (name, v, blend) in others {
        let calm = dsp::smooth(v.track.get("level"), 2);
        for (i, p) in parts.iter().enumerate() {
            let (a, b) = (p.start, p.end);
            let rows = lead.track.range(a, b);
            let other = |t: f64| (t >= v.track.start && t < v.track.time(v.track.rows())).then(|| v.track.row_at(t + 0.005));
            let (hz, sung) = (lead.track.get("pitch"), v.track.get("pitch"));
            let both: Vec<(f32, f32)> = rows
                .clone()
                .filter_map(|k| {
                    let j = other(lead.track.time(k))?;
                    (hz[k].is_finite() && sung[j].is_finite()).then_some((hz[k], sung[j]))
                })
                .collect();
            if both.len() < 20 {
                continue;
            }
            // Syllable timing from the rise and fall of level, 10 ms rows.
            let level = |t: &Table, k: Option<usize>| k.map_or(-80., |k| t.get("level")[k].max(-80.));
            let reach = 25i64;
            let x: Vec<f32> = rows.clone().map(|k| level(&lead.track, Some(k))).collect();
            let shape = |v: &[f32]| -> Vec<f32> { (2..v.len()).map(|i| (v[i] - v[i - 2]).clamp(-12., 12.)).collect() };
            let dx = shape(&x);
            let fit: Vec<f32> = (-reach..=reach)
                .map(|l| {
                    let y: Vec<f32> = rows.clone().map(|k| level(&v.track, other(lead.track.time(k) + l as f64 * 0.01))).collect();
                    let c = dsp::correlation(&dx, &shape(&y));
                    if c.is_finite() { c as f32 } else { 0. }
                })
                .collect();
            // Syllables repeat, so a match far away needs to be clearly better
            // than one close by.
            let likely = |k: usize| fit[k] * (1. - 0.4 * (k as f32 - reach as f32).abs() / reach as f32);
            let top = (0..fit.len()).max_by(|a, b| likely(*a).total_cmp(&likely(*b))).unwrap();
            let near = |k: usize| fit.get(k).copied().unwrap_or(0.);
            let (d, height) = vertex(near(top.wrapping_sub(1)), near(top), near(top + 1));
            let apart: Vec<f32> = both.iter().map(|v| 1200. * (v.1 / v.0).log2()).collect();
            let cents = median(&apart);
            let sound = |t: &Table| {
                let v = &t.get("level")[t.range(a, b)];
                db(v.iter().map(|x| dsp::power(*x as f64)).sum::<f64>() / v.len().max(1) as f64)
            };
            let gap = |near: f64, ending: bool| {
                let [x, y] = [(&lead.track, &own), (&v.track, &calm)].map(|(t, c)| silence(t, c, near, sound(t), ending));
                Some((y - x) * 1000.).filter(|g| g.abs() < 800.).unwrap_or(f64::NAN)
            };
            let interval = (cents / 100.).round();
            out.push(Layer {
                voice: name.clone(),
                phrase: i,
                start: a,
                end: b,
                lag_ms: if height > 0.25 { (top as f64 + d - reach as f64) * 10. } else { f64::NAN },
                agreement: height,
                start_gap_ms: if edge(a, |q| q.start) { gap(a, false) } else { f64::NAN },
                end_gap_ms: if edge(b, |q| q.end) { gap(b, true) } else { f64::NAN },
                interval: interval as i32,
                cents: cents - interval * 100.,
                steady: dsp::spread(&apart),
                level: blend.map_or(f64::NAN, |g| sound(&v.track) + g - sound(&lead.track)),
                shared: both.len() as f64 / rows.len().max(1) as f64,
            });
        }
    }
    // Largest disagreement first.
    out.sort_by(|a, b| b.apart(s).1.total_cmp(&a.apart(s).1));
    out
}

/// Consonants per second and their usual height, a rough guide to how much
/// articulation a version keeps.
pub fn articulation(v: &Voice, sections: &[Section]) -> Value {
    json!(
        sections
            .iter()
            .map(|s| {
                let e: Vec<_> = v.events.iter().filter(|e| e.kind == Sound::Sibilant && (s.start..s.end).contains(&e.start)).collect();
                json!({"start": r(s.start, 1), "end": r(s.end, 1), "sibilants": e.len(), "heightDb": r(median(&e.iter().map(|e| e.size as f32).collect::<Vec<_>>()), 1)})
            })
            .collect::<Vec<_>>()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::{dsp::Biquad, fixture, fixture::*, voice};
    const V: [(f64, f64); 3] = [(600., 90.), (1400., 110.), (2700., 170.)];
    /// Syllables at four per second with a hiss at the start of every other.
    fn words(seconds: f64, formants: [(f64, f64); 3], cents: f64) -> Vec<f32> {
        let k = 2f64.powf(cents / 1200.);
        let mut x = crate::audition::fixture::voice(|t| 190. * k * (1. + 0.05 * (t * 2.3).sin()), seconds, formants, 0.35);
        for (i, v) in x.iter_mut().enumerate() {
            let t = i as f64 / RATE as f64 * 4.;
            *v *= (0.12 + 0.88 * (std::f64::consts::PI * t.fract()).sin().powi(2)) as f32;
        }
        let mut f = [Biquad::high_pass(48000., 4800., 0.8), Biquad::high_pass(48000., 4800., 0.8), Biquad::low_pass(48000., 9000., 0.8)];
        let hiss: Vec<f32> = noise(0.07, 0.3, 4).iter().map(|v| f.iter_mut().fold(*v as f64, |y, b| b.step(y)) as f32).collect();
        for i in 0..(seconds * 2.) as usize {
            add(&mut x, &hiss, i * 24000 + 400);
        }
        x
    }
    fn stage<'a>(name: &str, x: &'a [f32], v: Option<&'a Voice>) -> Stage<'a> {
        Stage {
            name: name.into(),
            read: Box::new(move |a, n| Ok((0..n as i64).map(|i| usize::try_from(a + i).ok().and_then(|k| x.get(k)).copied().unwrap_or(0.)).collect())),
            voice: v,
            mixed: false,
        }
    }
    fn phrases() -> Vec<Phrase> {
        (0..4).map(|i| Phrase { start: 0.2 + i as f64 * 2., end: 2. + i as f64 * 2., level: -20. }).collect()
    }
    fn track(x: &[f32]) -> Voice {
        voice::measure(&both(x), 0., 440., &Default::default()).unwrap()
    }
    fn top(t: &Trace) -> Vec<&'static str> {
        t.causes.iter().map(|c| c.name).collect()
    }

    #[test]
    fn a_clean_copy_raises_no_cause() {
        let x = words(8.4, V, 0.);
        let y: Vec<f32> = std::iter::repeat_n(0., 96).chain(x.iter().map(|v| v * 0.5)).collect();
        let (a, b) = (track(&x), track(&y));
        let t = measure(&stage("dry", &x, Some(&a)), &[stage("copy", &y, Some(&b))], &phrases(), RATE).unwrap();
        assert!(t.causes.is_empty(), "{}", t.summary);
        let c = &t.stages[0].changes[1];
        assert!((c.lag_ms - 2.).abs() < 0.05 && c.score > 0.99 && c.coherence > 0.97, "{c:?}");
    }

    #[test]
    fn each_kind_of_damage_is_named() {
        let x = words(8.4, V, 0.);
        let a = track(&x);
        let run = |y: &[f32]| {
            let b = track(y);
            measure(&stage("dry", &x, Some(&a)), &[stage("wet", y, Some(&b))], &phrases(), RATE).unwrap()
        };
        // Dull: consonants filtered away.
        let mut f = [Biquad::low_pass(48000., 3500., 0.7), Biquad::low_pass(48000., 3500., 0.7)];
        let dull: Vec<f32> = x.iter().map(|v| f.iter_mut().fold(*v as f64, |y, b| b.step(y)) as f32).collect();
        assert_eq!(top(&run(&dull))[0], "consonants lost against vowels", "{}", run(&dull).summary);
        // Doubled: a copy 30 ms late.
        let mut twice = x.clone();
        let copy: Vec<f32> = x.iter().map(|v| v * 0.8).collect();
        add(&mut twice, &copy, 1440);
        let t = run(&twice);
        assert!(top(&t).contains(&"a second copy arriving 8 to 80 ms away"), "{}", t.summary);
        let e = t.stages[0].changes[1].echo.unwrap();
        assert!((e.0.abs() - 30.).abs() < 0.3, "{e:?}");
        // Throat reshaped by a formant shift of nine percent.
        let moved = words(8.4, V.map(|(hz, w)| (hz * 1.09, w)), 0.);
        let t = run(&moved);
        assert_eq!(top(&t)[0], "vocal resonances moved", "{}", t.summary);
        // Sung 40 cents sharp.
        let t = run(&words(8.4, V, 40.));
        assert!(top(&t).contains(&"pitch altered") && (t.stages[0].pitch_cents - 40.).abs() < 4., "{}", t.summary);
    }

    #[test]
    fn layers_report_timing_and_tuning() {
        let x = words(8.4, V, 0.);
        let y = words(8.4, V, 22.);
        let late: Vec<f32> = std::iter::repeat_n(0., 2880).chain(y).collect();
        let (a, b) = (track(&x), track(&late));
        let l = layers(&a, &[("double".into(), &b, Some(0.))], &Default::default());
        assert!(!l.is_empty());
        assert!((l[0].lag_ms - 60.).abs() < 6., "{:?}", l[0]);
        assert!(l[0].interval == 0 && (l[0].cents - 22.).abs() < 10., "{:?}", l[0]);
        assert!(l[0].steady < 15. && l[0].level.abs() < 1., "{:?}", l[0]);
    }
    #[test]
    fn a_noisy_take_is_not_a_longer_one() {
        // Two phrases with a rest. The second take hums in the rest, and may
        // hold its last vowel.
        let sung = |hang: f64, hum: f32| {
            let mut x = words(4., V, 0.);
            x.extend(fixture::voice(|_| 190., hang, V, 0.2));
            x.resize(RATE as usize * 11 / 2, 0.);
            x.extend(words(3., V, 0.));
            x.resize(RATE as usize * 9, 0.);
            x.iter_mut().zip(noise(9., hum, 9)).for_each(|(a, b)| *a += b);
            track(&x)
        };
        let lead = sung(0., 0.);
        let end =
            |v: &Voice| layers(&lead, &[("take".into(), v, Some(-6.))], &Default::default()).iter().find(|l| (l.end - 4.).abs() < 0.15).map(|l| l.end_gap_ms).unwrap();
        assert!(end(&sung(0., 0.012)).abs() < 40., "{}", end(&sung(0., 0.012)));
        let held = end(&sung(0.3, 0.012));
        assert!((held - 300.).abs() < 40., "{held}");
        // The phrase after the rest begins with a pick-up in the second take.
        let mut early: Vec<f32> = words(4., V, 0.);
        early.resize(RATE as usize * 11 / 2 - RATE as usize / 5, 0.);
        early.extend(fixture::voice(|_| 170., 0.2, V, 0.2));
        early.extend(words(3., V, 0.));
        early.resize(RATE as usize * 9, 0.);
        let v = track(&early);
        let l = layers(&lead, &[("take".into(), &v, Some(-6.))], &Default::default());
        let l = l.iter().find(|l| (l.start - 5.5).abs() < 0.15).unwrap();
        assert!((l.start_gap_ms + 200.).abs() < 40. && l.lag_ms.abs() < 15., "{l:?}");
        let found = crate::audition::findings::layered("lead", std::slice::from_ref(l), &Default::default());
        assert!(found.len() == 1 && found[0].category == "ragged-entrance" && found[0].summary == "Take comes in 200 ms before the lead", "{found:?}");
    }
}
