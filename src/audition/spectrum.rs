//! Frequency content at three resolutions from one packed stereo transform.
//!
//! * 10 ms rows with a 43 ms window for tone colour and change
//! * 50 ms rows of third octaves and named regions. Bands under 250 Hz use a
//!   171 ms window and third octaves under 90 Hz a 341 ms window, because a
//!   short one cannot separate sub-bass from bass
//! * a 0.7 s window for narrow tones, resonances and the long-term spectrum
//!
//! Region names are only labels for frequency ranges. A high reading is a
//! measurement, not proof of a fault.
use super::{
    dsp::{self, Bands, FLOOR, Stft, Work, db, nearest_note, note_name, quantile, r, sorted, thirds},
    levels::{fold, grid, rows},
    media::Pcm,
    settings,
    store::Table,
};
use anyhow::Result;
use rayon::prelude::*;
use serde_json::{Value, json};
use std::collections::HashMap;

pub const REGIONS: [(&str, f64, f64); 10] = [
    ("subsonic", 0., 20.),
    ("subBass", 20., 60.),
    ("bass", 60., 120.),
    ("upperBass", 120., 250.),
    ("lowMids", 250., 500.),
    ("mids", 500., 2000.),
    ("upperMids", 2000., 4000.),
    ("presence", 4000., 6000.),
    ("brilliance", 6000., 12000.),
    ("air", 12000., 20000.),
];
/// A region in figures, such as 0.5 to 2 kHz.
pub fn figures(b: &(&str, f64, f64)) -> String {
    if b.2 >= 1000. { format!("{} to {} kHz", b.1 / 1000., b.2 / 1000.) } else { format!("{} to {} Hz", b.1, b.2) }
}
/// Sibilants of adult voices sit here. Overlaps presence and brilliance.
pub const SIBILANCE: (f64, f64) = (5000., 9000.);
const SPLIT: f64 = 250.;
const DEEP: f64 = 90.;

/// Transform length holding at least this much time, as a power of two.
pub fn length(rate: u32, seconds: f64) -> usize {
    let n = (rate as f64 * seconds) as usize;
    n.next_power_of_two()
}

/// Mean power of one frequency between two times, from evenly spaced windows of
/// a quarter of a second.
/// Also says how far, in dB, the tone moves while it is at its strongest: a
/// whistle stays where it is, an overtone follows the playing.
pub fn tone(pcm: &Pcm, hz: f64, from: f64, to: f64) -> Result<(f64, f64)> {
    let n = pcm.rate as usize / 4;
    let (a, b) = ((from * pcm.rate as f64).max(0.) as usize, ((to * pcm.rate as f64).max(0.) as usize).min(pcm.frames));
    let count = (b.saturating_sub(a) / n).clamp(1, 120);
    let hop = b.saturating_sub(a + n) as f64 / count.max(2).saturating_sub(1) as f64;
    let turn = std::f64::consts::TAU * hz / pcm.rate as f64;
    let mut all = Vec::with_capacity(count);
    for k in 0..count {
        let x = pcm.mono((a as f64 + k as f64 * hop) as isize, n)?;
        let (mut re, mut im) = (0., 0.);
        for (i, v) in x.iter().enumerate() {
            let w = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos();
            let (s, c) = (turn * i as f64).sin_cos();
            re += *v as f64 * w * c;
            im += *v as f64 * w * s;
        }
        all.push(((re * re + im * im) * 8. / (n * n) as f64) as f32);
    }
    let at = |p: f64| db(dsp::percentile(&all, p));
    Ok((all.iter().map(|v| *v as f64).sum::<f64>() / count as f64, at(0.95) - at(0.45)))
}
/// Usual level of released popular music in third octaves, dB against 1 kHz. It
/// follows the average of sixty years of number one singles, which falls by
/// about 5 dB per octave and hertz between 100 Hz and 4 kHz, faster above, and
/// steeply below 60 Hz (Pestana, Ma, Reiss, Barbosa, Black, AES 135, 2013). A
/// place to look from, not a rule: songs differ by several dB.
const RELEASED: [(f64, f64); 14] = [
    (25., -10.),
    (31.5, -4.),
    (40., 1.),
    (50., 4.5),
    (63., 6.5),
    (100., 6.6),
    (250., 4.),
    (1000., 0.),
    (4000., -4.),
    (6300., -6.5),
    (8000., -8.5),
    (10000., -11.),
    (12500., -14.5),
    (16000., -20.),
];
/// Ranges whose level is compared with released music.
pub const RANGES: [(&str, f64, f64); 7] = [
    ("lowBass", 30., 60.),
    ("bass", 60., 120.),
    ("upperBass", 120., 250.),
    ("lowMids", 250., 500.),
    ("mids", 500., 2000.),
    ("upperMids", 2000., 6000.),
    ("top", 6000., 14000.),
];
/// How far each range lies from released music, dB, after the level between
/// 200 Hz and 4 kHz is made equal.
fn against_released(average: &[(f64, f64)]) -> Vec<(&'static str, f64)> {
    let usual = |hz: f64| {
        let k = RELEASED.partition_point(|p| p.0 <= hz).clamp(1, RELEASED.len() - 1);
        let ((a, x), (b, y)) = (RELEASED[k - 1], RELEASED[k]);
        x + (y - x) * ((hz / a).log2() / (b / a).log2()).clamp(0., 1.)
    };
    let mean = |lo: f64, hi: f64| {
        let inside: Vec<&(f64, f64)> = average.iter().filter(|v| v.0 >= lo && v.0 < hi).collect();
        let of = |f: &dyn Fn(&(f64, f64)) -> f64| db(inside.iter().map(|v| dsp::power(f(v))).sum::<f64>() / inside.len().max(1) as f64);
        of(&|v| v.1) - of(&|v| usual(v.0))
    };
    let same = mean(200., 4000.);
    RANGES.iter().filter(|g| average.last().is_some_and(|l| l.0 > g.2 * 0.8)).map(|g| (g.0, mean(g.1, g.2) - same)).collect()
}
#[derive(Clone, Debug)]
pub struct Tone {
    pub hz: f64,
    /// Share of active time the tone stands above its surroundings.
    pub share: f64,
    pub prominence: f64,
    /// Level against the whole programme, dB.
    pub relative: f64,
    pub note: String,
    pub cents: f64,
}
/// A steady tone that comes and goes by itself, such as feedback or a whistle.
#[derive(Clone, Debug)]
pub struct Passing {
    pub start: f64,
    pub end: f64,
    pub hz: f64,
    pub prominence: f64,
    /// Level against everything else at that time, dB.
    pub relative: f64,
}
#[derive(Clone, Debug)]
pub struct Hum {
    pub mains: f64,
    /// Harmonic number and prominence in dB.
    pub lines: Vec<(usize, f64)>,
    pub present: bool,
    pub level: f64,
}
pub struct Spectrum {
    pub tone: Table,
    pub thirds: Table,
    pub regions: Table,
    /// Long-term average on a 1/24 octave grid.
    pub average: Vec<(f64, f64)>,
    /// Every range against released music, dB.
    pub against: Vec<(&'static str, f64)>,
    pub tones: Vec<Tone>,
    pub passing: Vec<Passing>,
    pub bumps: Vec<(f64, f64)>,
    pub hum: Vec<Hum>,
    pub slope: f64,
    pub summary: Value,
}

struct Fine {
    centroid: f32,
    roll85: f32,
    roll95: f32,
    flatness: f32,
    flux: f32,
    contrast: f32,
    sibilance: f32,
}
struct Coarse {
    thirds: Vec<f32>,
    regions: Vec<[f32; 4]>,
}

pub fn measure(pcm: &Pcm, start: f64, s: &settings::Audio) -> Result<Spectrum> {
    let rate = pcm.rate;
    let (hop, count) = grid(pcm);
    let short = Stft::new(length(rate, 0.03));
    let long = Stft::new(length(rate, 0.12));
    let deep = Stft::new(length(rate, 0.3));
    let nyquist = rate as f64 / 2.;
    let cap = |v: Vec<(f64, f64)>| -> Vec<(f64, f64)> { v.into_iter().map(|(a, b)| (a.min(nyquist), b.min(nyquist))).collect() };
    let third = cap(thirds());
    let region: Vec<_> = cap(REGIONS.iter().map(|x| (x.1, x.2)).collect());
    let bank = |n| (Bands::new(third.clone(), n, rate), Bands::new(region.clone(), n, rate));
    let (short_bank, long_bank) = (bank(short.n), bank(long.n));
    let deep_bank = Bands::new(third.clone(), deep.n, rate);
    let step = rate as f64 / short.n as f64;
    let bin = |hz: f64| ((hz / step) as usize).min(short.n / 2);
    let octaves: Vec<(usize, usize)> = (0..7).map(|k| (bin(100. * 2f64.powi(k)), bin(200. * 2f64.powi(k)))).collect();
    let coarse_rows = count.div_ceil(5);
    let work = rows(coarse_rows, 200, |range| {
        let mut w = short.work();
        let mut lw = long.work();
        let mut p = vec![[0f32; 3]; short.half()];
        let mut lp = vec![[0f32; 3]; long.half()];
        let mut dw = deep.work();
        let mut dp = vec![[0f32; 3]; deep.half()];
        let mut mag = vec![0f32; short.half()];
        let mut last = vec![0f32; short.half()];
        let first = range.start * 5;
        let from = (first as isize - 1) * hop as isize - deep.n as isize;
        let len = range.len() * 5 * hop + 2 * deep.n + 2 * hop;
        let x = pcm.read(from, len)?;
        let at = |row: isize, n: usize| (row * hop as isize + hop as isize / 2 - n as isize / 2 - from) as usize;
        if first > 0 {
            let a = at(first as isize - 1, short.n);
            magnitudes(&short, &mut w, &x[a..a + short.n], &mut p, &mut last);
        }
        let mut out = Vec::with_capacity(range.len());
        for c in range.clone() {
            let mut sum = vec![[0f64; 3]; short.half()];
            let mut fine = Vec::with_capacity(5);
            let fives = 5.min(count - c * 5);
            for k in 0..fives {
                let a = at((c * 5 + k) as isize, short.n);
                magnitudes(&short, &mut w, &x[a..a + short.n], &mut p, &mut mag);
                fine.push(colour(&p, &mag, &last, step, &octaves));
                std::mem::swap(&mut mag, &mut last);
                for (s, v) in sum.iter_mut().zip(&p) {
                    for j in 0..3 {
                        s[j] += v[j] as f64 / fives as f64;
                    }
                }
            }
            let centre = (c * 5) as isize * hop as isize + (fives * hop) as isize / 2 - from;
            let a = (centre - long.n as isize / 2) as usize;
            long.run(&x[a..a + long.n], &mut lw);
            long.powers(&lw, &mut lp);
            let a = (centre - deep.n as isize / 2) as usize;
            deep.run(&x[a..a + deep.n], &mut dw);
            deep.powers(&dw, &mut dp);
            let read = |b: &Bands, lb: &Bands, i: usize, j: usize| {
                if b.edges[i].1 <= SPLIT * 1.13 { lb.sum(i, |k| lp[k][j]) } else { b.sum(i, |k| sum[k][j] as f32) }
            };
            let thirds = (0..third.len())
                .map(|i| {
                    let side = |j: usize| {
                        if third[i].1 <= DEEP { deep_bank.sum(i, |k| dp[k][j]) } else { read(&short_bank.0, &long_bank.0, i, j) }
                    };
                    db(0.5 * (side(0) + side(1))) as f32
                })
                .collect();
            let regions = (0..region.len())
                .map(|i| {
                    let [l, r, x] = std::array::from_fn(|j| read(&short_bank.1, &long_bank.1, i, j));
                    let level = db(0.5 * (l + r));
                    if level < -100. {
                        return [level as f32, f32::NAN, f32::NAN, f32::NAN];
                    }
                    let e = (l * r).sqrt();
                    let corr = if e > 1e-12 { (x / e).clamp(-1., 1.) as f32 } else { f32::NAN };
                    [level as f32, corr, fold(l, r, x) as f32, (db(r) - db(l)) as f32]
                })
                .collect();
            out.push((fine, Coarse { thirds, regions }));
        }
        Ok(out)
    })?;
    let mut fine = Vec::with_capacity(count);
    let mut coarse = Vec::with_capacity(coarse_rows);
    for (f, c) in work {
        fine.extend(f);
        coarse.push(c);
    }
    let col = |f: fn(&Fine) -> f32| fine.iter().map(f).collect::<Vec<_>>();
    let tone = Table::new("tone", start, 0.01)
        .with("centroid", "Hz", col(|v| v.centroid))
        .with("rolloff85", "Hz", col(|v| v.roll85))
        .with("rolloff95", "Hz", col(|v| v.roll95))
        .with("flatness", "dB", col(|v| v.flatness))
        .with("flux", "", col(|v| v.flux))
        .with("contrast", "dB", col(|v| v.contrast))
        .with("sibilance", "dBFS", col(|v| v.sibilance));
    let mut thirds_table = Table::new("thirds", start, 0.05);
    for (i, name) in dsp::THIRD_NAMES.iter().enumerate() {
        thirds_table.push(format!("{name} Hz"), "dBFS", coarse.iter().map(|c| c.thirds[i]).collect());
    }
    let mut region_table = Table::new("regions", start, 0.05);
    for (i, (name, ..)) in REGIONS.iter().enumerate() {
        for (j, (part, unit)) in [("", "dBFS"), (".correlation", ""), (".monoDelta", "dB"), (".balance", "dB right")].iter().enumerate() {
            region_table.push(format!("{name}{part}"), unit, coarse.iter().map(|c| c.regions[i][j]).collect());
        }
    }
    let narrow = narrow(pcm, s)?;
    let against = against_released(&narrow.average);
    let mean_db = |v: &[f32]| db(v.iter().map(|x| dsp::power(*x as f64)).sum::<f64>() / v.len().max(1) as f64);
    let levels: Vec<f64> = REGIONS.iter().map(|x| mean_db(region_table.get(x.0))).collect();
    let total = db(levels.iter().map(|v| dsp::power(*v)).sum());
    let slope = slope(&thirds_table, 0, thirds_table.rows());
    let typical = |t: &Table, name: &str| dsp::median(t.get(name));
    let summary = json!({
        "regions": REGIONS.iter().zip(&levels).map(|((name, lo, hi), v)| json!({
            "name": name, "fromHz": lo, "toHz": hi, "dbfs": r(*v, 1), "shareDb": r(v - total, 1),
            "correlation": r(typical(&region_table, &format!("{name}.correlation")), 2),
            "monoDeltaDb": r(typical(&region_table, &format!("{name}.monoDelta")), 2),
        })).collect::<Vec<_>>(),
        "tiltDbPerOctave": r(slope, 2),
        "againstReleasedMusicDb": against.iter().map(|(n, d)| (n.to_string(), json!(r(*d, 1)))).collect::<serde_json::Map<_, _>>(),
        "medianCentroidHz": r(typical(&tone, "centroid"), 0),
        "medianRolloff95Hz": r(typical(&tone, "rolloff95"), 0),
        "persistentTones": narrow.tones.iter().map(|t| json!({"hz": r(t.hz, 1), "share": r(t.share, 2),
            "prominenceDb": r(t.prominence, 1), "belowProgrammeDb": r(-t.relative, 1), "nearestNote": t.note, "cents": r(t.cents, 0)})).collect::<Vec<_>>(),
        "passingTones": narrow.passing.iter().map(|t| json!({"start": r(start + t.start, 2), "end": r(start + t.end, 2), "hz": r(t.hz, 1), "prominenceDb": r(t.prominence, 1), "againstProgrammeDb": r(t.relative, 1)})).collect::<Vec<_>>(),
        "broadResonances": narrow.bumps.iter().map(|(hz, h)| json!({"hz": r(*hz, 0), "aboveTrendDb": r(*h, 1)})).collect::<Vec<_>>(),
        "mainsHum": narrow.hum.iter().map(|h| json!({"mainsHz": h.mains, "present": h.present,
            "strongestLineDbfs": r(h.level, 1),
            "harmonics": h.lines.iter().map(|(n, p)| json!({"harmonic": n, "prominenceDb": r(*p, 1)})).collect::<Vec<_>>()})).collect::<Vec<_>>(),
    });
    Ok(Spectrum {
        tone,
        thirds: thirds_table,
        regions: region_table,
        average: narrow.average,
        against,
        tones: narrow.tones,
        passing: narrow.passing.into_iter().map(|t| Passing { start: start + t.start, end: start + t.end, ..t }).collect(),
        bumps: narrow.bumps,
        hum: narrow.hum,
        slope,
        summary,
    })
}
fn magnitudes(f: &Stft, w: &mut Work, x: &[dsp::Frame], p: &mut [[f32; 3]], mag: &mut [f32]) {
    f.run(x, w);
    f.powers(w, p);
    for (m, v) in mag.iter_mut().zip(p.iter()) {
        *m = (0.5 * (v[0] + v[1])).sqrt();
    }
}
fn colour(p: &[[f32; 3]], mag: &[f32], last: &[f32], step: f64, octaves: &[(usize, usize)]) -> Fine {
    let power = |k: usize| 0.5 * (p[k][0] + p[k][1]) as f64;
    let total: f64 = (1..p.len()).map(power).sum();
    let band = |a: f64, b: f64| ((a / step) as usize)..((b / step) as usize).min(p.len());
    let sibilance = db(band(SIBILANCE.0, SIBILANCE.1).map(power).sum()) as f32;
    if total < 1e-9 {
        let n = f32::NAN;
        return Fine { centroid: n, roll85: n, roll95: n, flatness: n, flux: n, contrast: n, sibilance };
    }
    let centroid = (1..p.len()).map(|k| k as f64 * step * power(k)).sum::<f64>() / total;
    let roll = |share: f64| {
        let mut sum = 0.;
        for k in 1..p.len() {
            sum += power(k);
            if sum >= share * total {
                return (k as f64 * step) as f32;
            }
        }
        f32::NAN
    };
    let range = band(100., 16000.);
    let n = range.len().max(1) as f64;
    let (log, sum) = range.fold((0., 0.), |(l, s), k| (l + (power(k) + 1e-14).ln(), s + power(k) + 1e-14));
    let flatness = 10. * ((log / n) - (sum / n).ln()) / std::f64::consts::LN_10;
    let (up, all) = mag.iter().zip(last).fold((0f64, 0f64), |(u, a), (m, l)| (u + (m - l).max(0.) as f64, a + m.max(*l) as f64));
    let mut contrast = 0.;
    let mut used = 0.;
    for &(a, b) in octaves {
        if b < a + 8 {
            continue;
        }
        let mut v: Vec<f32> = (a..b).map(|k| db(power(k)) as f32).collect();
        let m = v.len();
        let fifth = (m / 5).max(1);
        v.sort_unstable_by(f32::total_cmp);
        contrast += (v[m - fifth..].iter().sum::<f32>() - v[..fifth].iter().sum::<f32>()) as f64 / fifth as f64;
        used += 1.;
    }
    Fine {
        centroid: centroid as f32,
        roll85: roll(0.85),
        roll95: roll(0.95),
        flatness: flatness as f32,
        flux: (up / all.max(1e-12)) as f32,
        contrast: (contrast / f64::max(used, 1.)) as f32,
        sibilance,
    }
}
/// Spectral tilt from 63 Hz to 12.5 kHz over a range of 50 ms rows. Pink noise
/// reads 0 because every third octave then holds equal power.
pub fn slope(thirds: &Table, a: usize, b: usize) -> f64 {
    let points: Vec<(f64, f64)> = (5..29)
        .filter_map(|i| {
            let v = &thirds.columns[i].values[a..b];
            let level = db(v.iter().map(|x| dsp::power(*x as f64)).sum::<f64>() / v.len().max(1) as f64);
            (level > FLOOR + 1.).then_some(((i as f64 - 17.) / 3., level))
        })
        .collect();
    dsp::line(&points).map_or(f64::NAN, |l| l.0)
}

struct Narrow {
    average: Vec<(f64, f64)>,
    tones: Vec<Tone>,
    passing: Vec<Passing>,
    bumps: Vec<(f64, f64)>,
    hum: Vec<Hum>,
}
/// One peak in one spectrum.
#[derive(Clone, Copy)]
struct Peak {
    bin: usize,
    hz: f64,
    /// Height above its surroundings, dB.
    up: f64,
    /// Level of the line, absolute and against the whole spectrum, dB.
    line: f64,
    relative: f64,
}
struct Track {
    first: usize,
    last: usize,
    peaks: Vec<Peak>,
}
fn cents(a: f64, b: f64) -> f64 {
    1200. * (a / b).log2()
}
/// Follow peaks from spectrum to spectrum and keep those that no instrument
/// explains: pitch and level stand still, no other tone starts and stops
/// together with them, and they are not the overtone of a sounding note.
fn passing(frames: &[&[Peak]], hop: f64, window: f64) -> Vec<Passing> {
    let mut tracks: Vec<Track> = Vec::new();
    let mut open: HashMap<usize, usize> = HashMap::new();
    for (i, list) in frames.iter().enumerate() {
        let mut next = HashMap::new();
        for p in list.iter() {
            let found = (p.bin - 1..=p.bin + 1)
                .filter_map(|k| open.get(&k).copied())
                .map(|t| (cents(p.hz, tracks[t].peaks.last().unwrap().hz).abs(), t))
                .filter(|c| c.0 < 8.)
                .min_by(|a, b| a.0.total_cmp(&b.0));
            let t = match found {
                Some((_, t)) => {
                    tracks[t].last = i;
                    tracks[t].peaks.push(*p);
                    t
                }
                None => {
                    tracks.push(Track { first: i, last: i, peaks: vec![*p] });
                    tracks.len() - 1
                }
            };
            next.insert(p.bin, t);
        }
        // One missing spectrum does not end a tone.
        for (k, t) in open {
            if tracks[t].last + 1 == i {
                next.entry(k).or_insert(t);
            }
        }
        open = next;
    }
    tracks.retain(|t| t.peaks.len() >= 4);
    let mut out = Vec::new();
    for (n, t) in tracks.iter().enumerate() {
        let of = |f: fn(&Peak) -> f64, q: f64| dsp::percentile(&t.peaks.iter().map(|p| f(p) as f32).collect::<Vec<_>>(), q);
        let hz = of(|p| p.hz, 0.5);
        let span = t.last - t.first + 1;
        if hz < 800. || t.peaks.len() < 5 || t.peaks.len() * 5 < span * 4 || cents(of(|p| p.hz, 0.95), of(|p| p.hz, 0.05)) > 4. {
            continue;
        }
        // The first and last windows hold only a part of the tone.
        let inner: Vec<f32> = t.peaks[1..t.peaks.len() - 1].iter().map(|p| p.line as f32).collect();
        if dsp::percentile(&inner, 0.9) - dsp::percentile(&inner, 0.1) > 3. {
            continue;
        }
        let company = tracks.iter().enumerate().any(|(m, o)| m != n && o.first.abs_diff(t.first) <= 1 && o.last.abs_diff(t.last) <= 1);
        let sounding = |list: &[Peak], hz: f64| list.iter().any(|p| cents(p.hz, hz).abs() < 10.);
        let overtone = (2..=10).any(|k| {
            let base = hz / k as f64;
            let hits =
                (t.first..=t.last).filter(|i| sounding(frames[*i], base) && [k - 1, k + 1].iter().any(|j| *j > 1 && sounding(frames[*i], base * *j as f64))).count();
            base > 50. && 2 * hits >= span
        });
        if company || overtone {
            continue;
        }
        // Half the level means half the window, so the edge lies at its centre.
        let full = dsp::median(&inner);
        let strong: Vec<usize> = (0..t.peaks.len()).filter(|i| t.peaks[*i].line > full - 6.).collect();
        let (a, b) = (t.first + strong[0], t.last - (t.peaks.len() - 1 - strong[strong.len() - 1]));
        let at = |i: usize, side: f64| i as f64 * hop + 0.5 * window + side * 0.5 * hop;
        out.push(Passing { start: at(a, -1.), end: at(b, 1.), hz, prominence: of(|p| p.up, 0.5), relative: of(|p| p.relative, 0.5) });
    }
    out.sort_by(|a, b| b.prominence.total_cmp(&a.prominence));
    out
}
/// Grid of 1/24 octave from 30 Hz.
const CELLS: usize = 24 * 9;
fn cell(i: f64) -> f64 {
    30. * 2f64.powf(i / 24.)
}
fn narrow(pcm: &Pcm, s: &settings::Audio) -> Result<Narrow> {
    let rate = pcm.rate;
    let f = Stft::new(length(rate, 0.6));
    let half = f.half();
    let step = rate as f64 / f.n as f64;
    let hop = f.n / 2;
    let count = (pcm.frames.saturating_sub(f.n) / hop + 1).max(1);
    // Local floor: median over a third of an octave at 1/12 octave points.
    let nodes: Vec<(usize, usize, usize)> = (0..)
        .map(|i| 30. * 2f64.powf(i as f64 / 12.))
        .take_while(|hz| *hz < rate as f64 * 0.45)
        .map(|hz| {
            let k = |x: f64| ((x / step).round() as usize).clamp(1, half - 1);
            let (a, b) = (k(hz * 0.89).min(k(hz).saturating_sub(6)).max(1), k(hz * 1.122).max(k(hz) + 6).min(half - 1));
            (k(hz), a, b)
        })
        .collect();
    struct Part {
        sum: Vec<f64>,
        active: usize,
        cells: Vec<Peak>,
    }
    let parts = (0..count)
        .into_par_iter()
        .map(|i| -> Result<Part> {
            let x = pcm.read((i * hop) as isize, f.n)?;
            let mut w = f.work();
            f.run(&x, &mut w);
            let mut p = vec![[0f32; 3]; half];
            f.powers(&w, &mut p);
            let power: Vec<f64> = p.iter().map(|v| 0.5 * (v[0] + v[1]) as f64).collect();
            let total: f64 = power.iter().sum();
            let mut cells = Vec::new();
            let active = db(total) > s.silence_dbfs;
            if active {
                let floor: Vec<f64> = nodes
                    .iter()
                    .map(|&(_, a, b)| {
                        let v: Vec<f32> = power[a..=b].iter().map(|x| db(*x) as f32).collect();
                        dsp::median(&v)
                    })
                    .collect();
                for k in 2..half - 2 {
                    let hz = k as f64 * step;
                    if hz < 32. || hz > rate as f64 * 0.42 {
                        continue;
                    }
                    if power[k] < power[k - 1] || power[k] <= power[k + 1] {
                        continue;
                    }
                    let g = 12. * (hz / 30.).log2();
                    let j = (g as usize).min(nodes.len() - 2);
                    let base = floor[j] + (g - j as f64).clamp(0., 1.) * (floor[j + 1] - floor[j]);
                    let level = db(power[k]);
                    if level - base >= s.tone_db {
                        let (dx, _) = dsp::vertex(db(power[k - 1]) as f32, level as f32, db(power[k + 1]) as f32);
                        // The energy of a Hann line spreads over three bins.
                        let line = db(power[k - 1] + power[k] + power[k + 1]);
                        cells.push(Peak { bin: k, hz: (k as f64 + dx) * step, up: level - base, line, relative: line - db(total) });
                    }
                }
            }
            Ok(Part { sum: power, active: active as usize, cells })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut sum = vec![0f64; half];
    let active: usize = parts.iter().map(|p| p.active).sum();
    for p in &parts {
        sum.iter_mut().zip(&p.sum).for_each(|(a, b)| *a += b / count as f64);
    }
    // Group sightings within 25 cents of each other into one tone.
    let mut seen: Vec<(f64, usize, f64, f64)> = parts.iter().enumerate().flat_map(|(i, p)| p.cells.iter().map(move |c| (c.hz, i, c.up, c.relative))).collect();
    seen.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut tones = Vec::new();
    let mut a = 0;
    while a < seen.len() {
        let mut b = a;
        while b < seen.len() && seen[b].0 < seen[a].0 * 2f64.powf(25. / 1200.) {
            b += 1;
        }
        let mut frames: Vec<usize> = seen[a..b].iter().map(|v| v.1).collect();
        frames.sort_unstable();
        frames.dedup();
        let share = frames.len() as f64 / active.max(1) as f64;
        if share >= s.tone_share && active >= 4 {
            let mid = |f: fn(&(f64, usize, f64, f64)) -> f64| dsp::median(&seen[a..b].iter().map(|v| f(v) as f32).collect::<Vec<_>>());
            let hz = mid(|v| v.0);
            let (note, cents) = nearest_note(hz, 440.);
            tones.push(Tone { hz, share, prominence: mid(|v| v.2), relative: mid(|v| v.3), note: note_name(note), cents });
            a = b;
        } else {
            a += 1;
        }
    }
    tones.dedup_by(|b, a| {
        (b.hz / a.hz).log2().abs() < 35. / 1200. && {
            if b.share > a.share {
                std::mem::swap(a, b);
            }
            true
        }
    });
    let mut passing = passing(&parts.iter().map(|p| p.cells.as_slice()).collect::<Vec<_>>(), hop as f64 / rate as f64, f.n as f64 / rate as f64);
    // Partials of sung and played notes that ring in a hall reach 12 to 18 dB.
    passing.retain(|p| p.prominence >= s.tone_db + 8. && !tones.iter().any(|t| cents(p.hz, t.hz).abs() < 35.));
    let power_in = |lo: f64, hi: f64| {
        let (a, b) = ((lo / step).ceil() as usize, (hi / step).floor() as usize);
        if b < a || b - a < 1 {
            let k = ((lo * hi).sqrt() / step).round() as usize;
            return sum[k.min(half - 1)];
        }
        sum[a.min(half - 1)..=b.min(half - 1)].iter().sum::<f64>() / (b - a + 1) as f64
    };
    // Power per hertz times frequency, so pink noise draws a level line.
    let average: Vec<(f64, f64)> = (0..CELLS)
        .map(|i| cell(i as f64))
        .take_while(|hz| *hz < rate as f64 * 0.46)
        .map(|hz| {
            let w = 2f64.powf(1. / 48.);
            (hz, db(power_in(hz / w, hz * w) * hz / step))
        })
        .collect();
    // Bumps a sixth of an octave wide that rise above the octave around them.
    let level: Vec<f32> = average.iter().map(|v| v.1 as f32).collect();
    let (fine, wide) = (dsp::smooth(&level, 2), dsp::smooth(&level, 16));
    let loudest = fine.iter().fold(f32::MIN, |m, v| m.max(*v));
    let mut bumps = Vec::new();
    for i in 8..average.len().saturating_sub(8) {
        let d = fine[i] - wide[i];
        // What lies far below the loudest range is not heard as a colour.
        if d >= 4. && (i - 6..=i + 6).all(|j| fine[j] - wide[j] <= d) && average[i].0 < 14000. && fine[i] > loudest - 36. {
            bumps.push((average[i].0, d as f64));
        }
    }
    Ok(Narrow { average, tones, passing, bumps, hum: hum(pcm, s)? })
}
/// Mains lines, looked for in three ways: in the quietest moments, in the
/// quietest tenth, where music hides least, and at the level each line never
/// falls below. That last one tells hum, which stays, from notes, which come
/// and go, when a recording has no quiet passage.
pub fn hum(pcm: &Pcm, s: &settings::Audio) -> Result<Vec<Hum>> {
    const LINES: usize = 8;
    let rate = pcm.rate;
    let f = Stft::new(length(rate, 1.2));
    if pcm.frames < f.n {
        return Ok(Vec::new());
    }
    let step = rate as f64 / f.n as f64;
    let hop = f.n / 4;
    let highest = s.mains_hz.iter().copied().fold(0., f64::max) * LINES as f64;
    let kept = ((highest + 20.) / step) as usize;
    let rows = (0..(pcm.frames - f.n) / hop + 1)
        .into_par_iter()
        .map(|i| -> Result<Option<(f64, Vec<f32>)>> {
            let x = pcm.read((i * hop) as isize, f.n)?;
            // The quietest part rules out windows touching digital silence.
            let mean = |c: &[dsp::Frame]| c.iter().map(|v| (v[0] * v[0] + v[1] * v[1]) as f64).sum::<f64>() / (2 * c.len()) as f64;
            if x.chunks(f.n / 8).any(|c| db(mean(c)) < -100.) {
                return Ok(None);
            }
            let mut w = f.work();
            f.run(&x, &mut w);
            let mut p = vec![[0f32; 3]; f.half()];
            f.powers(&w, &mut p);
            Ok(Some((mean(&x), p[..kept.min(p.len())].iter().map(|v| 0.5 * (v[0] + v[1])).collect())))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut rows: Vec<_> = rows.into_iter().flatten().collect();
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    let bins = rows[0].1.len();
    let tenth = (rows.len() / 10).clamp(1, 60);
    let pause = rows[..tenth].partition_point(|r| r.0 <= 4. * rows[0].0);
    let mut views: Vec<Vec<f64>> = [tenth, pause].map(|n| (0..bins).map(|k| rows[..n].iter().map(|r| r.1[k] as f64).sum::<f64>() / n as f64).collect()).into();
    if rows.len() >= 12 {
        views.push((0..bins).map(|k| dsp::percentile(&rows.iter().map(|r| r.1[k]).collect::<Vec<_>>(), 0.1)).collect());
    }
    let look = |sum: &[f64], mains: f64| {
        let mut level = FLOOR;
        let at = |i: usize| sum[i.min(sum.len() - 1)];
        let lines: Vec<(usize, f64)> = (1..=LINES)
            .map(|h| {
                let hz = mains * h as f64;
                let k = (hz / step).round() as usize;
                // The line itself must peak on the harmonic. The skirt of a
                // nearby bass note does not count.
                let top = (k - 2..=k + 2).max_by(|a, b| at(*a).total_cmp(&at(*b))).unwrap();
                let line = at(top);
                let (dx, _) = dsp::vertex(db(at(top - 1)) as f32, db(line) as f32, db(at(top + 1)) as f32);
                let peaked = line >= at(top - 1) && line >= at(top + 1);
                if !peaked || ((top as f64 + dx) * step - hz).abs() > 0.3 + 0.1 * h as f64 {
                    return (h, 0.);
                }
                let reach = (12. / step) as usize;
                let gap = (2.5 / step) as usize;
                let around: Vec<f32> = (k - reach..=k - gap).chain(k + gap..=k + reach).map(|i| db(at(i)) as f32).collect();
                let rise = db(line) - quantile(&sorted(&around), 0.7);
                if rise > 10. {
                    level = level.max(db(line));
                }
                (h, rise)
            })
            .collect();
        let strong = lines.iter().filter(|l| l.1 >= 10.).count();
        (strong, Hum { mains, present: strong >= 3 && level > -90., lines, level })
    };
    Ok(s.mains_hz.iter().map(|&mains| views.iter().map(|v| look(v, mains)).max_by(|a, b| a.0.cmp(&b.0).then(b.1.level.total_cmp(&a.1.level))).unwrap().1).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::fixture::*;
    fn run(p: &Pcm) -> Spectrum {
        measure(p, 0., &settings::Audio::default()).unwrap()
    }

    #[test]
    fn bands_hold_the_power_of_known_tones() {
        let mut x = sine(40., 6., 0.2);
        add(&mut x, &sine(1000., 6., 0.1), 0);
        let s = run(&both(&x));
        let row = 60;
        // A sine of amplitude a has power a*a/2.
        assert!((s.regions.get("subBass")[row] as f64 - db(0.02)).abs() < 0.3);
        assert!((s.regions.get("mids")[row] as f64 - db(0.005)).abs() < 0.3);
        assert!(s.regions.get("bass")[row] < -55., "{}", s.regions.get("bass")[row]);
        assert!((s.thirds.get("40 Hz")[row] as f64 - db(0.02)).abs() < 0.4);
        assert!((s.thirds.get("1k Hz")[row] as f64 - db(0.005)).abs() < 0.3);
        assert!((s.regions.get("mids.correlation")[row] - 1.).abs() < 1e-3);
    }

    #[test]
    fn a_sweep_moves_the_centroid_through_the_right_places() {
        let rate = RATE as f64;
        let (a, b, t) = (100f64, 10000f64, 10f64);
        let k = (b / a).ln() / t;
        let x: Vec<f32> = (0..(t * rate) as usize).map(|i| (0.3 * (std::f64::consts::TAU * a * ((k * i as f64 / rate).exp() - 1.) / k).sin()) as f32).collect();
        let s = run(&both(&x));
        for at in [2., 5., 8.] {
            let expected = a * (k * at).exp();
            let got = s.tone.get("centroid")[(at * 100.) as usize] as f64;
            assert!((got / expected).log2().abs() < 0.08, "{at}: {got} {expected}");
        }
    }

    #[test]
    fn stereo_regions_separate_opposite_polarity_highs_from_mono_bass() {
        let bass = sine(50., 5., 0.3);
        let high = sine(5000., 5., 0.1);
        let l: Vec<f32> = bass.iter().zip(&high).map(|(a, b)| a + b).collect();
        let r: Vec<f32> = bass.iter().zip(&high).map(|(a, b)| a - b).collect();
        let s = run(&stereo(&l, &r));
        assert!(s.regions.get("subBass.correlation")[50] > 0.999);
        assert!(s.regions.get("presence.correlation")[50] < -0.999);
        assert!(s.regions.get("presence.monoDelta")[50] < -30.);
        assert!(s.regions.get("subBass.monoDelta")[50].abs() < 0.05);
    }

    #[test]
    fn a_whistle_is_persistent_and_a_melody_is_not() {
        let mut x = noise(20., 0.05, 4);
        for (i, hz) in [220., 262., 294., 330., 349., 392., 440., 494., 523., 587.].iter().enumerate() {
            add(&mut x, &sine(*hz, 2., 0.2), i * 96000);
        }
        assert!(run(&both(&x)).tones.is_empty() && run(&both(&x)).passing.is_empty());
        // The same whistle for five seconds only. A chord on top changes
        // nothing, and a held chord with overtones is music.
        let mut y = x.clone();
        add(&mut y, &sine(3137., 5., 0.02), 8 * 48000);
        for hz in [220., 440., 660., 880., 1100., 1320., 277., 554., 831., 1108.] {
            add(&mut y, &sine(hz, 4., 0.02), 48000);
        }
        let p = run(&both(&y)).passing;
        assert!(p.len() == 1 && (p[0].hz - 3137.).abs() < 1., "{p:?}");
        assert!((p[0].start - 8.).abs() < 0.3 && (p[0].end - 13.).abs() < 0.3, "{p:?}");
        add(&mut x, &sine(3137., 20., 0.02), 0);
        let s = run(&both(&x));
        assert_eq!(s.tones.len(), 1, "{:?}", s.tones);
        assert!((s.tones[0].hz - 3137.).abs() < 1. && s.tones[0].share > 0.95);
    }

    #[test]
    fn hum_needs_the_mains_family() {
        let mut x = noise(20., 0.0008, 8);
        assert!(run(&both(&x)).hum.iter().all(|h| !h.present));
        // A sustained G1 and its octaves sit near 50 Hz but are not mains.
        let mut g = x.clone();
        for k in 1..5 {
            add(&mut g, &sine(48.9994 * k as f64, 20., 0.004), 0);
        }
        assert!(run(&both(&g)).hum.iter().all(|h| !h.present));
        for (k, level) in [(1, 0.003), (2, 0.002), (3, 0.0015), (5, 0.001)] {
            add(&mut x, &sine(50. * k as f64, 20., level), 0);
        }
        let s = run(&both(&x));
        assert!(s.hum[0].present && !s.hum[1].present, "{:?}", s.hum);
        // Louder notes all the way through, each near a different line. The
        // quietest moments hold them too, but only the hum never stops.
        for (i, hz) in [49., 98., 147., 247., 104., 155., 52., 262., 196., 58.].iter().cycle().take(20).enumerate() {
            add(&mut x, &sine(*hz, 1., 0.05), i * 48000);
        }
        let s = run(&both(&x));
        assert!(s.hum[0].present && !s.hum[1].present, "{:?}", s.hum);
    }

    #[test]
    fn pink_noise_is_level_and_white_noise_rises() {
        let white = run(&both(&noise(12., 0.2, 2)));
        assert!((white.slope - 3.).abs() < 0.2, "{}", white.slope);
        assert!(white.bumps.is_empty(), "{:?}", white.bumps);
        // A resonant filter leaves a broad bump at its centre.
        let mut f = dsp::Biquad::peak(48000., 700., 5., 12.);
        let y: Vec<f32> = noise(12., 0.1, 2).iter().map(|v| f.step(*v as f64) as f32).collect();
        let s = run(&both(&y));
        assert_eq!(s.bumps.len(), 1, "{:?}", s.bumps);
        assert!((s.bumps[0].0 / 700.).log2().abs() < 0.05);
    }
}
