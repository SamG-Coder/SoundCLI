//! Faults in the samples themselves: clicks, splices, dropouts, stuttered
//! buffers and gaps. Musical attacks are the usual cause of false alarms, so
//! each test asks for something an instrument cannot do.
use super::{
    clock::Placed,
    dsp::{self, Frame, db, r},
    levels::Sums,
    media::Pcm,
    settings,
    store::Table,
};
use anyhow::Result;
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{collections::HashMap, ops::Range, sync::Arc};

#[derive(Clone, Debug)]
pub struct Click {
    pub sample: usize,
    pub channel: usize,
    /// Height of the discontinuity, dBFS.
    pub level: f64,
    /// Height against the local residual spread.
    pub ratio: f64,
    /// True when the wave carries on from a new value, as at a bad splice.
    pub step: bool,
}
#[derive(Clone, Debug)]
pub struct Gap {
    pub start: usize,
    pub end: usize,
    /// Fall below the surrounding sound, dB.
    pub depth: f64,
    /// True when every sample inside is exactly zero.
    pub digital: bool,
}
#[derive(Clone, Debug)]
pub struct Repeat {
    pub sample: usize,
    pub lag: usize,
    pub length: usize,
}
/// A file or passage that begins or ends in the middle of the sound.
#[derive(Clone, Debug)]
pub struct Cut {
    pub sample: usize,
    pub ending: bool,
    /// Level right at the edge, dBFS.
    pub level: f64,
}
pub struct Defects {
    pub cuts: Vec<Cut>,
    pub clicks: Vec<Click>,
    pub dropouts: Vec<Gap>,
    pub silences: Vec<Gap>,
    pub repeats: Vec<Repeat>,
    pub summary: Value,
}

pub fn measure(pcm: &Pcm, start: f64, levels: &Table, s: &settings::Audio) -> Result<Defects> {
    let span = pcm.rate as usize * 2;
    let blocks = pcm.frames.div_ceil(span);
    let parts = (0..blocks)
        .into_par_iter()
        .map(|b| -> Result<_> {
            let a = b * span;
            let n = span.min(pcm.frames - a);
            Ok((clicks(pcm, a, n, s)?, dropouts(pcm, a, n)?, repeats(pcm, a, n)?))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut out = (Vec::new(), Vec::new(), Vec::new());
    for (c, d, p) in parts {
        out.0.extend(c);
        out.1.extend(d);
        out.2.extend(p);
    }
    let (mut clicks, dropouts, mut repeats) = out;
    // One fault often marks both channels and a few neighbouring samples.
    clicks.sort_by_key(|c| c.sample);
    let near = pcm.rate as usize / 500;
    clicks.dedup_by(|b, a| {
        b.sample - a.sample < near && {
            if b.ratio > a.ratio {
                std::mem::swap(a, b);
            }
            true
        }
    });
    repeats.dedup_by(|b, a| b.sample < a.sample + a.length + a.lag);
    // Both edges of a dropout are steps, but they are the same fault.
    clicks.retain(|c| !dropouts.iter().any(|g| [g.start, g.end].iter().any(|e| c.sample.abs_diff(*e) < 2 * near)));
    let cuts = cuts(pcm, levels, &mut clicks)?;
    let silences = silences(pcm, levels, s);
    let at = |sample: usize| r(start + sample as f64 / pcm.rate as f64, 4);
    let summary = json!({
        "cutEdges": cuts.iter().map(|c| json!({"atSeconds": at(c.sample), "ending": c.ending, "dbfs": r(c.level, 1)})).collect::<Vec<_>>(),
        "clicks": clicks.len(), "dropouts": dropouts.len(), "repeatedBlocks": repeats.len(),
        "worstClick": clicks.iter().max_by(|a, b| a.ratio.total_cmp(&b.ratio)).map(|c| json!({"atSeconds": at(c.sample), "dbfs": r(c.level, 1), "ratio": r(c.ratio, 1)})),
        "silences": silences.iter().map(|g| json!({"start": at(g.start), "end": at(g.end), "digital": g.digital})).collect::<Vec<_>>(),
        "places": clicks.iter().take(300).map(|c| json!({"atSeconds": at(c.sample), "sample": c.sample, "channel": c.channel, "step": c.step, "dbfs": r(c.level, 1), "ratio": r(c.ratio, 1)})).collect::<Vec<_>>(),
    });
    Ok(Defects { cuts, clicks, dropouts, silences, repeats, summary })
}

/// Sound that starts or stops at full level. The jump at such an edge is not a
/// click inside the music, so it leaves that list.
fn cuts(pcm: &Pcm, levels: &Table, clicks: &mut Vec<Click>) -> Result<Vec<Cut>> {
    let (hop, ms) = (pcm.rate as usize / 100, pcm.rate as usize / 1000);
    let (l, rr) = (levels.get("rmsL"), levels.get("rmsR"));
    let loud = |i: &usize| l[*i].max(rr[*i]) > -60.;
    let (Some(first), Some(last)) = ((0..l.len()).find(loud), (0..l.len()).rfind(loud)) else { return Ok(Vec::new()) };
    let size = |a: usize, b: usize| -> Result<f64> {
        Ok(db(pcm.read(a as isize, b - a)?.iter().map(|v| (v[0] * v[0] + v[1] * v[1]) as f64).sum::<f64>() / (2 * (b - a).max(1)) as f64))
    };
    let heard = |v: &Frame| v[0].abs().max(v[1].abs()) > 0.001;
    let mut out = Vec::new();
    // A drum may start in a millisecond, so a start only counts with a jump.
    let from = first.saturating_sub(1) * hop;
    let start = match clicks.iter().find(|c| c.sample + 2 * ms >= from && c.sample <= (first + 1) * hop) {
        Some(c) => Some(c.sample),
        None => (first == 0 && pcm.read(0, 1)?[0].iter().any(|v| v.abs() > 0.01)).then_some(0),
    };
    if let Some(a) = start {
        let level = size(a, (a + ms).min(pcm.frames))?;
        if level > -45. {
            clicks.retain(|c| c.sample > a + 2 * ms);
            out.push(Cut { sample: a, ending: false, level });
        }
    }
    // A fade of only 3 ms leaves the last millisecond far below the sound before
    // it. At a cut both are alike.
    let from = last.saturating_sub(1) * hop;
    let tail = pcm.read(from as isize, ((last + 2) * hop).min(pcm.frames) - from)?;
    if let Some(b) = tail.iter().rposition(heard).map(|i| from + i + 1) {
        let level = size(b.saturating_sub(5 * ms), b)?;
        let (edge, before) = (size(b.saturating_sub(ms), b)?, size(b.saturating_sub(20 * ms), b.saturating_sub(5 * ms))?);
        if level > -45. && edge > before - 13. {
            clicks.retain(|c| c.sample + 2 * ms < b);
            out.push(Cut { sample: b, ending: true, level });
        }
    }
    Ok(out)
}

/// Where a break in a mix comes from.
#[derive(Clone, Debug, Default)]
pub struct Origin {
    /// Index of the part that explains it.
    pub part: Option<usize>,
    /// True when that part's own file holds the break.
    pub own: bool,
    /// Gain of the part just before and just after.
    pub gain: [f64; 2],
    /// Share of the jump this accounts for, 0 to 1.
    pub explained: f64,
    /// First sample after the jump.
    pub sample: usize,
    /// Change of gain that alone closes the jump in each channel. Mastering
    /// can lift the sharp edge above the change of level itself.
    pub close: [f64; 2],
}
/// A break is either present in one of the parts or was made while mixing. A
/// gain that changes within one sample moves the wave by exactly that change
/// times the part's value at the moment, in both channels, and the part keeps
/// the new gain afterwards.
pub fn origin(mix: &Pcm, parts: &[Arc<Placed>], lags: &[f64], gains: &[f64], at: usize) -> Result<Origin> {
    let half = mix.rate as usize / 100;
    let from = at as i64 - half as i64;
    let x = mix.read(from as isize, 2 * half)?;
    let audio = parts.iter().zip(lags).map(|(p, lag)| Ok(p.read(from - lag.round() as i64, 2 * half)?.into_owned())).collect::<Result<Vec<Vec<Frame>>>>()?;
    // Difference between neighbours beyond the slope on either side.
    let jump = |v: &[Frame], b: usize| -> [f64; 2] {
        std::array::from_fn(|c| (v[b][c] - v[b - 1][c]) as f64 - 0.5 * ((v[b - 1][c] - v[b - 2][c]) + (v[b + 1][c] - v[b][c])) as f64)
    };
    let size = |v: [f64; 2]| v[0].hypot(v[1]);
    let b = (half - 1..=half + 2).max_by(|i, j| size(jump(&x, *i)).total_cmp(&size(jump(&x, *j)))).unwrap();
    let seen = jump(&x, b);
    let usual: Vec<f32> = (2..2 * half - 1).step_by(7).map(|i| size(jump(&x, i)) as f32).collect();
    if size(seen) < 4. * dsp::median(&usual) {
        return Ok(Origin::default());
    }
    let explained = |v: [f64; 2]| 1. - (size([seen[0] - v[0], seen[1] - v[1]]) / size(seen).max(1e-12)).powi(2);
    let mut best = Origin::default();
    for (k, a) in audio.iter().enumerate() {
        for i in b - 1..=b + 1 {
            let e = explained(jump(a, i).map(|v| v * gains[k]));
            if e > 0.6 && e > best.explained {
                best = Origin { part: Some(k), own: true, gain: [gains[k]; 2], explained: e, sample: (from + b as i64) as usize, close: [0.; 2] };
            }
        }
    }
    if best.part.is_some() {
        return Ok(best);
    }
    let rest: Vec<[f64; 2]> =
        (0..2 * half).map(|t| std::array::from_fn(|c| x[t][c] as f64 - audio.iter().zip(gains).map(|(a, g)| a[t][c] as f64 * g).sum::<f64>())).collect();
    let all: f64 = rest.iter().flatten().map(|v| v * v).sum::<f64>().max(1e-12);
    let mut top = 0.;
    for (k, a) in audio.iter().enumerate() {
        // Gain of this part on each side while the others stay where they are.
        let side = |range: Range<usize>| {
            let (mut xy, mut yy) = (0., 1e-12);
            for t in range {
                for c in 0..2 {
                    let y = a[t][c] as f64;
                    xy += (rest[t][c] + gains[k] * y) * y;
                    yy += y * y;
                }
            }
            (xy / yy, yy)
        };
        let ((before, p), (after, q)) = (side(0..b), side(b..2 * half));
        let y = a[b].map(f64::from);
        let own = y[0] * y[0] + y[1] * y[1];
        if own < 1e-7 {
            continue;
        }
        let change = (seen[0] * y[0] + seen[1] * y[1]) / own;
        let e = explained(y.map(|v| v * change));
        let agree = (after - before) / change;
        // How much better two gains describe the window than one.
        let better = p * q / (p + q) * (after - before).powi(2) / all;
        if e > 0.8 && change.abs() > 0.04 && (0.4..2.5).contains(&agree) && (-0.1..4.).contains(&before) && (-0.1..4.).contains(&after) && e * better > top {
            top = e * better;
            let close = std::array::from_fn(|c| Some(seen[c] / y[c]).filter(|v| (0.3..3.).contains(&(v / change))).unwrap_or(change));
            best = Origin { part: Some(k), own: false, gain: [before, after], explained: e, sample: (from + b as i64) as usize, close };
        }
    }
    Ok(best)
}

/// The second difference is small for any band-limited sound and large where
/// the wave breaks. A break stands alone; an attack keeps the residual high for
/// several milliseconds afterwards.
fn clicks(pcm: &Pcm, start: usize, n: usize, s: &settings::Audio) -> Result<Vec<Click>> {
    let rate = pcm.rate as usize;
    let ms = rate / 1000;
    let pad = 12 * ms;
    let x = pcm.read(start as isize - pad as isize, n + 2 * pad)?;
    let mut out = Vec::new();
    for c in 0..pcm.channels {
        let e: Vec<f32> = (0..x.len())
            .map(|i| {
                if i < 2 || i + 2 >= x.len() {
                    return 0.;
                }
                // Fourth-order difference rejects loud but smooth low content.
                (x[i - 2][c] - 4. * x[i - 1][c] + 6. * x[i][c] - 4. * x[i + 1][c] + x[i + 2][c]).abs()
            })
            .collect();
        for block in (pad..pad + n).step_by(5 * ms) {
            let end = (block + 5 * ms).min(pad + n);
            let top = (block..end).max_by(|a, b| e[*a].total_cmp(&e[*b])).unwrap();
            // A unit impulse gives six in this difference, a unit step three.
            let height = e[top] as f64 / 6.;
            if db(height * height) < s.click_dbfs {
                continue;
            }
            let max = |a: usize, b: usize| e[a.min(e.len())..b.min(e.len())].iter().fold(0f32, |m, v| m.max(*v));
            if max(top - ms / 2, top + ms / 2) > e[top] {
                continue;
            }
            let window: Vec<f32> = e[top - 10 * ms..top - ms / 2].iter().chain(&e[top + ms / 2..top + 10 * ms]).copied().collect();
            let typical = dsp::median(&window).max(1e-7) * 1.4826;
            let ratio = e[top] as f64 / typical;
            let rest = max(top - 8 * ms, top - ms / 2).max(max(top + ms / 2, top + 8 * ms));
            // A bright attack also starts suddenly, but its wave keeps moving
            // fast right next to the first jump.
            let close = max(top - 24, top - 4).max(max(top + 5, top + 25));
            if ratio < s.click_ratio || rest > 0.4 * e[top] || close > 0.3 * e[top] {
                continue;
            }
            // A splice resumes away from where the wave was heading. An impulse
            // returns to that path.
            let side = |a: usize| x[a][c] as f64;
            let heading = side(top - 3) + 2. * (side(top - 3) - side(top - 6));
            let miss = (side(top + 3) - heading).abs();
            out.push(Click { sample: start + top - pad, channel: c, level: db(height * height), ratio, step: miss > height });
        }
    }
    Ok(out)
}

/// Sound that stops and resumes within half a second, with both edges faster
/// than two milliseconds. Notes and rooms take longer than that to die away.
fn dropouts(pcm: &Pcm, start: usize, n: usize) -> Result<Vec<Gap>> {
    let ms = pcm.rate as usize / 1000;
    let pad = 600;
    let x = pcm.read(start as isize - (pad * ms) as isize, n + 2 * pad * ms)?;
    let level: Vec<f32> = x.chunks_exact(ms).map(|c| db(c.iter().map(|v| (v[0] * v[0] + v[1] * v[1]) as f64).sum::<f64>() / (2 * ms) as f64) as f32).collect();
    let mut out = Vec::new();
    let max = |a: usize, b: usize| level[a.min(level.len())..b.min(level.len())].iter().fold(-200f32, |m, v| m.max(*v));
    let mut i = pad.min(level.len());
    let last = pad + n / ms;
    while i < last.min(level.len()) {
        let before = max(i - 20, i - 1);
        // The edge may share one millisecond between sound and gap.
        if before < -45. || level[i] > before - 40. || max(i - 3, i) < before - 12. {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < level.len() && level[j] < before - 40. && j - i < 500 {
            j += 1;
        }
        let after = max(j, j + 4);
        if j - i >= 2 && j - i < 500 && j + 20 < level.len() && after > before - 15. {
            let (a, b) = (i * ms, j * ms);
            let inside = max(i, j);
            out.push(Gap { start: start + a - pad * ms, end: start + b - pad * ms, depth: (before - inside) as f64, digital: x[a..b].iter().all(|v| *v == [0.; 2]) });
        }
        i = j + 1;
    }
    Ok(out)
}

/// A buffer played twice is identical to the last bit, which never happens to
/// recorded sound by itself.
fn repeats(pcm: &Pcm, start: usize, n: usize) -> Result<Vec<Repeat>> {
    const W: usize = 64;
    let rate = pcm.rate as usize;
    let reach = rate / 10;
    let least = rate / 200;
    let x = pcm.read(start as isize - reach as isize, reach + n + W)?;
    let key: Vec<u64> = x.iter().map(|v| (v[0].to_bits() as u64) << 32 | v[1].to_bits() as u64).collect();
    let mut last: HashMap<u64, usize> = HashMap::with_capacity(x.len());
    const K: u64 = 0x9E3779B97F4A7C15;
    let mut high = 1u64;
    for _ in 0..W - 1 {
        high = high.wrapping_mul(K);
    }
    let mut hash = key[..W].iter().fold(0u64, |h, k| h.wrapping_mul(K).wrapping_add(*k));
    let mut out: Vec<Repeat> = Vec::new();
    let mut skip = 0;
    for i in 0..x.len() - W {
        if i > 0 {
            hash = hash.wrapping_sub(key[i - 1].wrapping_mul(high)).wrapping_mul(K).wrapping_add(key[i + W - 1]);
        }
        let seen = last.insert(hash, i);
        let Some(j) = seen else { continue };
        let lag = i - j;
        if i < skip || lag > reach || i < reach || key[i..i + W] != key[j..j + W] {
            continue;
        }
        let mut length = W;
        while i + length < x.len() && key[i + length] == key[j + length] {
            length += 1;
        }
        skip = i + length;
        let part = &x[i..i + length.min(lag)];
        let level = part.iter().map(|v| (v[0] * v[0] + v[1] * v[1]) as f64).sum::<f64>() / (2 * part.len()) as f64;
        let crossings = part.windows(2).filter(|w| (w[0][0] < 0.) != (w[1][0] < 0.)).count();
        // A generated tone whose period is a whole number of samples repeats
        // as well, but many times and with only a couple of zero crossings. A
        // drum sample played twice begins with its own attack.
        let energy = |a: usize, b: usize| x[a..b].iter().map(|v| (v[0] * v[0] + v[1] * v[1]) as f64).sum::<f64>();
        let attack = energy(i, i + W) > 16. * energy(i - W, i);
        let once = 2 * length < 3 * lag;
        if lag >= least && length >= least.max(lag / 2) && db(level) > -60. && !attack && (once || crossings > 6) {
            out.push(Repeat { sample: start + i - reach, lag, length });
        }
    }
    Ok(out)
}

fn silences(pcm: &Pcm, levels: &Table, s: &settings::Audio) -> Vec<Gap> {
    let hop = pcm.rate as usize / 100;
    let (l, rr) = (levels.get("rmsL"), levels.get("rmsR"));
    let level: Vec<f64> = l.iter().zip(rr).map(|(a, b)| db(0.5 * (dsp::power(*a as f64) + dsp::power(*b as f64)))).collect();
    let around = Sums::new(level.iter().map(|v| dsp::power(*v)));
    let runs = dsp::join(dsp::runs(level.iter().map(|v| *v < s.silence_dbfs)), 2, (s.silence_seconds * 100.) as usize);
    runs.into_iter()
        .map(|(a, b)| Gap {
            start: a * hop,
            end: (b * hop).min(pcm.frames),
            depth: db(around.mean(a.saturating_sub(100), a)) - db(around.mean(a, b)),
            digital: level[a..b].iter().all(|v| *v <= -119.),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::{fixture::*, levels, settings};
    fn run(p: &Pcm) -> Defects {
        let s = settings::Audio::default();
        let l = levels::measure(p, 0., &s).unwrap();
        measure(p, 0., &l.fine, &s).unwrap()
    }
    fn music(seconds: f64) -> Vec<f32> {
        let mut x = noise(seconds, 0.002, 6);
        let beats = (seconds / 0.5) as usize;
        for i in 0..beats {
            let hit = [strike(65., 0.12, 0.6, i as u32 + 1), strike(1900., 0.03, 0.4, i as u32 + 50)][i % 2].clone();
            add(&mut x, &hit, i * 24000 + 700);
        }
        add(&mut x, &voice(|t| 196. + 8. * (t * 30.).sin(), seconds, [(500., 80.), (1500., 100.), (2500., 150.)], 0.2), 0);
        x
    }

    #[test]
    fn percussion_and_voice_are_clean() {
        let d = run(&both(&music(10.)));
        assert!(d.clicks.is_empty(), "{:?}", d.clicks);
        assert!(d.dropouts.is_empty() && d.repeats.is_empty() && d.silences.is_empty(), "{}", d.summary);
    }

    #[test]
    fn clicks_and_splices_are_located() {
        let mut x = music(6.);
        x[100_000] += 0.25;
        // A splice: jump forward 777 samples inside a sustained tone.
        let y = sine(220., 6., 0.4);
        let mut z = y[..150_000].to_vec();
        z.extend(&y[150_777..]);
        z.resize(y.len(), 0.);
        let d = run(&both(&x));
        assert_eq!(d.clicks.len(), 1, "{:?}", d.clicks);
        assert!(d.clicks[0].sample.abs_diff(100_000) <= 1 && !d.clicks[0].step);
        let d = run(&both(&z));
        let c: Vec<_> = d.clicks.iter().filter(|c| c.sample < 280_000).collect();
        assert_eq!(c.len(), 1, "{:?}", d.clicks);
        assert!(c[0].sample.abs_diff(150_000) <= 2 && c[0].step, "{c:?}");
    }

    #[test]
    fn a_hard_edge_is_not_a_click_in_the_music() {
        let x = sine(220., 3., 0.4);
        let mut late = vec![0f32; 48_000];
        late.extend(&x[60..]);
        // Cut at the end of the file, and cut before a silent rest.
        let d = run(&both(&late));
        assert!(d.clicks.is_empty() && d.cuts.len() == 2, "{:?} {:?}", d.clicks, d.cuts);
        assert!(!d.cuts[0].ending && d.cuts[0].sample.abs_diff(48_000) <= 2 && d.cuts[1].ending && d.cuts[1].sample.abs_diff(late.len()) <= 2, "{:?}", d.cuts);
        late.extend(vec![0f32; 24_000]);
        let d = run(&both(&late));
        assert!(d.clicks.is_empty() && d.cuts.len() == 2 && d.cuts[1].sample.abs_diff(late.len() - 24_000) <= 2, "{:?} {:?}", d.clicks, d.cuts);
        // A drum on the first sample is a normal start, and it dies away.
        assert!(run(&both(&strike(180., 0.1, 0.6, 3))).cuts.is_empty());
        // A soft start and a natural end have no edges.
        let mut y = x.clone();
        let n = y.len();
        for i in 0..n {
            y[i] *= (i as f32 / 4800.).min((n - i) as f32 / 4800.).min(1.);
        }
        assert!(run(&both(&y)).cuts.is_empty());
    }

    #[test]
    fn a_break_is_traced_to_its_part() {
        use crate::audition::clock::Stem;
        let part = |name: &str, l: Vec<f32>, r: Vec<f32>| {
            let stem: Stem = serde_json::from_value(json!({"name": name, "role": "guitar", "file": "x.wav"})).unwrap();
            Arc::new(Placed { stem, offset: 0, pcm: stereo(&l, &r) })
        };
        // A drum that rings without noise, so the break is the only sharp thing.
        let drum: Vec<f32> =
            (0..20_000).map(|i| i as f64 / 48000.).map(|t| (0.6 * (std::f64::consts::TAU * 180. * t).sin() * (-t / 0.1).exp() * (t / 0.0008).min(1.)) as f32).collect();
        let mut hits = vec![0f32; 96_000];
        add(&mut hits, &drum, 47_950);
        let left: Vec<f32> = hits.iter().map(|v| v * 0.7).collect();
        let tone = voice(|_| 196., 2., [(500., 80.), (1500., 100.), (2500., 150.)], 0.3);
        let bass = sine(55., 2., 0.3);
        let mut cut = tone.clone();
        // One recording that was itself cut.
        cut.copy_within(30_333..90_000, 30_000);
        let parts = [
            part("drum", left.clone(), hits.clone()),
            part("voice", tone.clone(), tone.clone()),
            part("bass", bass.clone(), bass.clone()),
            part("cut", cut.clone(), cut.clone()),
        ];
        let run = |gain: &dyn Fn(usize) -> f32, at: usize| {
            let sum = |d: &[f32]| (0..96_000).map(|i| d[i] * gain(i) + tone[i] * 0.8 + bass[i] * 0.9 + cut[i] * 0.5).collect::<Vec<f32>>();
            origin(&stereo(&sum(&left), &sum(&hits)), &parts, &[0.; 4], &[0.8, 0.8, 0.9, 0.5], at).unwrap()
        };
        // The drum's level moves from 0.66 to 0.95 fifty samples into a hit.
        let o = run(&|i| if i < 48_010 { 0.66 } else { 0.95 }, 48_010);
        assert!(o.part == Some(0) && !o.own && (o.gain[1] - o.gain[0] - 0.29).abs() < 0.12 && o.explained > 0.9, "{o:?}");
        assert!(o.sample == 48_010 && o.close.iter().all(|v| (v - 0.29).abs() < 0.05), "{o:?}");
        let o = run(&|_| 0.8, 30_000);
        assert!(o.part == Some(3) && o.own, "{o:?}");
        // A steady mix has nothing to explain.
        assert_eq!(run(&|_| 0.8, 70_000).part, None);
    }

    #[test]
    fn a_dropout_is_not_a_rest() {
        let mut x = music(6.);
        x[120_000..120_960].fill(0.);
        let d = run(&both(&x));
        assert_eq!(d.dropouts.len(), 1, "{:?}", d.dropouts);
        let g = &d.dropouts[0];
        assert!(g.start.abs_diff(120_000) <= 48 && g.end.abs_diff(120_960) <= 48 && g.digital);
        // A short staccato note followed by a rest decays instead of vanishing.
        let mut y = noise(4., 0.0001, 2);
        for i in 0..8 {
            add(&mut y, &strike(300., 0.02, 0.7, i), 10_000 + i as usize * 22_000);
        }
        assert!(run(&both(&y)).dropouts.is_empty());
    }

    #[test]
    fn a_stuttered_buffer_is_found() {
        let mut x = music(6.);
        let block = x[130_000..130_512].to_vec();
        x[130_512..131_024].copy_from_slice(&block);
        let d = run(&both(&x));
        assert_eq!(d.repeats.len(), 1, "{:?}", d.repeats);
        assert!(d.repeats[0].lag == 512 && d.repeats[0].sample.abs_diff(130_512) <= 2, "{:?}", d.repeats);
        // An exact 100 Hz tone repeats every 480 samples and is no fault.
        assert!(run(&both(&sine(100., 4., 0.3))).repeats.is_empty());
    }

    #[test]
    fn silence_inside_the_programme_is_listed() {
        let mut x = music(6.);
        x[96_000..144_000].fill(0.);
        let d = run(&both(&x));
        assert_eq!(d.silences.len(), 1);
        assert!(d.silences[0].digital && d.silences[0].start.abs_diff(96_000) < 960);
    }
}
