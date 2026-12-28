//! Review sheets drawn from a stored audition. The same lanes draw the whole
//! song and the two seconds around one finding, so a reader learns them once.
use super::{
    dsp::{self, Stft, db, median, percentile},
    engine::Analysis,
    issues::{Class, Domain, Issue, Severity},
    media::Pcm,
    paint::{self, Align, Canvas, Color, DIM, EDGE, INK, LABEL, PANEL, Plot, SERIES, Sheet, diverging, sequential},
    query::{self, table},
    spectrum::{REGIONS, figures},
    store::Table,
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde_json::Value;

/// What a sheet may draw from.
pub struct Ctx<'a> {
    pub a: &'a Analysis,
    pub pcm: Option<&'a Pcm>,
    /// Further recordings on the same clock: name, samples and start time.
    pub extra: Vec<(String, &'a Pcm, f64)>,
    pub mark: Option<(f64, f64)>,
    /// Fixed top of the wave and of the spectrogram, so that neighbouring
    /// strips of one long drawing match.
    pub top: Option<(f32, f32)>,
}
impl<'a> Ctx<'a> {
    pub fn new(a: &'a Analysis, pcm: Option<&'a Pcm>) -> Self {
        Self { a, pcm, extra: Vec::new(), mark: None, top: None }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum Lane {
    Wave,
    /// One of the further recordings.
    Extra(usize),
    Loudness,
    /// Lowest and highest frequency, Hz.
    Spectrogram(f64, f64),
    ExtraSpectrogram(usize, f64, f64),
    Tone,
    Crest,
    Mono,
    Width,
    Phase,
    Findings,
    PartShare,
    PartHidden,
    LeadHeard,
    LeadCover,
    /// Level of named parts.
    Levels(Vec<String>),
    /// Level of named voices, each against its own loud singing.
    VoiceLevels(Vec<String>),
    Pitch,
    PitchError,
    VoiceTiming,
    Versions,
    Attacks,
    Tempo,
    BeatError,
    Kick,
}

#[derive(Clone, Copy, PartialEq)]
pub enum How {
    Mean,
    Max,
    Min,
    Median,
    Energy,
}
/// One value per pixel column. A column narrower than a row repeats the row,
/// and a column without a row near it stays empty.
pub fn columns(t: &Table, name: &str, from: f64, to: f64, n: usize, how: How) -> Vec<f32> {
    let Some(v) = t.find(name) else { return vec![f32::NAN; n] };
    let step = if t.step > 0. {
        t.step
    } else {
        let gaps: Vec<f32> = (1..t.rows().min(400)).map(|i| (t.time(i) - t.time(i - 1)) as f32).collect();
        median(&gaps).max(0.001)
    };
    (0..n)
        .map(|i| {
            let (a, b) = (from + (to - from) * i as f64 / n as f64, from + (to - from) * (i + 1) as f64 / n as f64);
            let rows = t.range(a, b);
            if rows.is_empty() {
                let c = 0.5 * (a + b);
                if t.rows() == 0 || c < t.time(0) - step {
                    return f32::NAN;
                }
                let k = t.row_at(c);
                return if (c - t.time(k)).abs() <= 1.6 * step { v[k] } else { f32::NAN };
            }
            let x: Vec<f32> = v[rows].iter().copied().filter(|x| x.is_finite()).collect();
            if x.is_empty() {
                return f32::NAN;
            }
            match how {
                How::Mean => dsp::mean(&x) as f32,
                How::Max => x.iter().copied().fold(f32::MIN, f32::max),
                How::Min => x.iter().copied().fold(f32::MAX, f32::min),
                How::Median => median(&x) as f32,
                How::Energy => query::energy(&x) as f32,
            }
        })
        .collect()
}

/// Levels in dBFS, `h` rows from the bottom up with `w` columns each. Low notes
/// need long windows and attacks need short ones, so three sizes are joined.
pub fn spectrogram(pcm: &Pcm, begin: f64, from: f64, to: f64, w: usize, h: usize, lo: f64, hi: f64) -> Result<Vec<f32>> {
    let rate = pcm.rate as f64;
    let each = (to - from) / w as f64;
    let small = if to - from < 1.5 { 0.5 } else { 1. };
    let sizes: Vec<(Stft, f64)> =
        [(0.17, 500.), (0.085, 2500.), (0.043, f64::MAX)].iter().map(|(s, top)| (Stft::new(super::spectrum::length(pcm.rate, s * small)), *top)).collect();
    let list = (0..w)
        .into_par_iter()
        .map(|i| -> Result<Vec<f32>> {
            let centre = from + (i as f64 + 0.5) * each - begin;
            let mut out = vec![0f64; h];
            let mut last = 0.;
            for (f, top) in &sizes {
                let frames = (each / (f.n as f64 / rate)).ceil().clamp(1., 4.) as usize;
                let mut sum = vec![0f64; f.half()];
                let mut z = f.work();
                let mut p = vec![[0f32; 3]; f.half()];
                for k in 0..frames {
                    let t = centre + each * ((k as f64 + 0.5) / frames as f64 - 0.5);
                    let x = pcm.read((t * rate).round() as isize - (f.n / 2) as isize, f.n)?;
                    f.run(&x, &mut z);
                    f.powers(&z, &mut p);
                    for (s, v) in sum.iter_mut().zip(&p) {
                        *s += 0.5 * (v[0] + v[1]) as f64 / frames as f64;
                    }
                }
                let bin = rate / f.n as f64;
                for (r, v) in out.iter_mut().enumerate() {
                    let (a, b) = (lo * (hi / lo).powf(r as f64 / h as f64), lo * (hi / lo).powf((r + 1) as f64 / h as f64));
                    let c = (a * b).sqrt();
                    if c < last || c >= *top {
                        continue;
                    }
                    let (x, y) = ((a / bin).ceil() as usize, (b / bin).floor() as usize);
                    *v = if y > x && y < sum.len() {
                        sum[x..=y].iter().copied().fold(0., f64::max)
                    } else {
                        let k = (c / bin).min(sum.len() as f64 - 2.);
                        let d = k.fract();
                        sum[k as usize] * (1. - d) + sum[k as usize + 1] * d
                    };
                }
                last = *top;
            }
            Ok(out.iter().map(|v| db(*v) as f32).collect())
        })
        .collect::<Result<Vec<_>>>()?;
    let mut grid = vec![0f32; w * h];
    for (i, col) in list.iter().enumerate() {
        for (r, v) in col.iter().enumerate() {
            grid[r * w + i] = *v;
        }
    }
    Ok(grid)
}
/// A name inside a sentence.
fn lower(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_lowercase().collect::<String>() + c.as_str())
}
fn hertz(v: f64) -> String {
    if v >= 1000. { format!("{} kHz", (v / 100.).round() / 10.) } else { format!("{v:.0} Hz") }
}
fn spectrum_lane(s: &mut Sheet, title: &str, h: i32, pcm: &Pcm, begin: f64, lo: f64, hi: f64, top: Option<f32>) -> Result<()> {
    let hi = hi.min(pcm.rate as f64 * 0.46);
    let p = s.lane(title, "Level of each frequency", h, lo.log2(), hi.log2());
    let g = spectrogram(pcm, begin, p.from, p.to, p.w as usize, h as usize, lo, hi)?;
    // The scale reaches 75 dB down from the loudest place.
    let top = top.unwrap_or_else(|| percentile(&g, 0.9999) as f32);
    s.heat(&p, h as usize, |r, c| sequential((g[r * p.w as usize + c] - top + 75.) / 75.), p.w as usize);
    for v in [50., 100., 200., 500., 1000., 2000., 5000., 10000., 15000.] {
        if v > lo * 1.05 && v < hi * 0.97 {
            let y = p.py(f64::log2(v));
            s.c.line((p.x as f32 - 5., y), (p.x as f32, y), EDGE, 1.);
            s.c.text(p.x - 8, y as i32 + 5, &hertz(v), 13., false, DIM, Align::Right);
        }
    }
    let (a, b) = (format!("{top:.0} dBFS"), format!("{:.0} dBFS", top - 75.));
    s.key(&p, sequential, 0., [&b, &a]);
    Ok(())
}
fn wave_lane(s: &mut Sheet, title: &str, note: &str, pcm: &Pcm, begin: f64, top: Option<f32>) -> Result<()> {
    let rate = pcm.rate as f64;
    let two = pcm.channels > 1;
    let lanes: &[usize] = if two { &[0, 1] } else { &[0] };
    let full = s.lane(title, note, if two { 124 } else { 84 }, -1., 1.);
    let peak = if let Some(v) = top {
        v
    } else {
        let (a, b) = (((full.from - begin) * rate) as isize, ((full.to - full.from) * rate) as usize);
        let mut top = 0f32;
        for at in (0..b).step_by(1 << 20) {
            top = pcm.read(a + at as isize, (b - at).min(1 << 20))?.iter().flatten().fold(top, |m, v| m.max(v.abs()));
        }
        top.max(1e-4)
    };
    for (k, &ch) in lanes.iter().enumerate() {
        let h = full.h / lanes.len() as i32;
        let p = Plot { y: full.y + k as i32 * h, h, lo: -1.05 * peak as f64, hi: 1.05 * peak as f64, ..full };
        let mid = p.py(0.);
        let per = (p.to - p.from) * rate / p.w as f64;
        if per < 3. {
            // Few enough samples to show every one of them.
            let (a, n) = (((p.from - begin) * rate).floor() as isize, (per * p.w as f64) as usize + 2);
            let x = pcm.read(a, n)?;
            let points: Vec<(f32, f32)> = x
                .iter()
                .enumerate()
                .map(|(i, v)| (p.px(begin + (a + i as isize) as f64 / rate), p.py(v[ch] as f64)))
                .filter(|q| q.0 >= p.x as f32 && q.0 <= (p.x + p.w) as f32)
                .collect();
            s.c.path(&points, SERIES[0], 1.6);
        } else {
            let list = (0..p.w)
                .into_par_iter()
                .map(|i| -> Result<[f32; 3]> {
                    let a = ((p.time(i) - begin) * rate) as isize;
                    let x = pcm.read(a, per.ceil() as usize)?;
                    let (mut lo, mut hi, mut e) = (0f32, 0f32, 0f64);
                    for v in x.iter() {
                        lo = lo.min(v[ch]);
                        hi = hi.max(v[ch]);
                        e += (v[ch] as f64).powi(2);
                    }
                    Ok([lo, hi, (e / x.len().max(1) as f64).sqrt() as f32])
                })
                .collect::<Result<Vec<_>>>()?;
            for (i, [lo, hi, rms]) in list.into_iter().enumerate() {
                let x = p.x + i as i32;
                let (a, b) = (p.py(hi as f64), p.py(lo as f64));
                s.c.rect(x, a.round() as i32, 1, ((b - a).round() as i32).max(1), [35, 86, 143]);
                let (a, b) = (p.py(rms.min(hi) as f64), p.py((-rms).max(lo) as f64));
                s.c.rect(x, a.round() as i32, 1, (b - a).round() as i32, SERIES[0]);
            }
        }
        s.c.line((p.x as f32, mid), ((p.x + p.w) as f32, mid), EDGE, 0.6);
        if two {
            s.c.text(p.x - 8, mid as i32 + 5, ["left", "right"][ch], 13., false, DIM, Align::Right);
        }
    }
    let t = format!("peak {:.1} dBFS", db((peak as f64).powi(2)));
    s.c.text(full.x + full.w + 10, full.y + 18, &t, 13., false, LABEL, Align::Left);
    Ok(())
}

pub fn severity_color(s: Severity) -> Color {
    match s {
        Severity::Critical => paint::CRITICAL,
        Severity::High => paint::SERIOUS,
        Severity::Medium => paint::WARNING,
        Severity::Low => DIM,
    }
}
/// Findings a reader should look at, in order of attention.
pub fn open(a: &Analysis) -> Vec<&Issue> {
    a.issues.iter().filter(|i| !matches!(i.class, Class::IntentionalEffect | Class::InsufficientEvidence)).collect()
}
const DOMAINS: [(Domain, &str); 3] = [(Domain::Voice, "voice"), (Domain::Balance, "balance"), (Domain::Sound, "sound")];

/// One row per part with its name at the left edge.
pub(super) fn rows_lane(
    s: &mut Sheet,
    title: &str,
    note: &str,
    names: &[String],
    each: i32,
    value: impl Fn(usize) -> Vec<f32>,
    color: fn(f32) -> Color,
    from: f32,
    ends: [&str; 2],
) {
    let n = names.len();
    let p = s.lane(title, note, n as i32 * each, 0., n as f64);
    // First name on top.
    let list: Vec<Vec<f32>> = (0..n).rev().map(value).collect();
    s.heat(&p, n, |r, c| color(list[r][c]), p.w as usize);
    for (i, name) in names.iter().enumerate() {
        let y = p.y + i as i32 * each;
        if i > 0 {
            s.c.rect(p.x, y - 1, p.w, 1, PANEL);
        }
        let t = s.c.fit(name, 13., false, 112.);
        s.c.text(p.x - 8, y + each / 2 + 5, &t, 13., false, LABEL, Align::Right);
    }
    s.key(&p, color, from, ends);
}
fn voices(a: &Analysis) -> Vec<(String, std::sync::Arc<Table>)> {
    a.data("voice")["voices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["name"].as_str())
        .filter_map(|n| Some((n.to_string(), table(a, "voice", &format!("voice-{}", crate::files::slug(n)))?)))
        .collect()
}
fn list<'v>(v: &'v Value, key: &str) -> impl Iterator<Item = &'v Value> {
    v[key].as_array().into_iter().flatten()
}

impl Lane {
    /// False when the audition holds nothing to draw here.
    fn known(&self, x: &Ctx) -> bool {
        let has = |stage: &str, t: &str| table(x.a, stage, t).is_some();
        match self {
            Lane::Wave | Lane::Spectrogram(..) => x.pcm.is_some(),
            Lane::Extra(i) | Lane::ExtraSpectrogram(i, ..) => x.extra.len() > *i,
            Lane::Loudness | Lane::Tone | Lane::Crest | Lane::Mono | Lane::Width | Lane::Phase | Lane::Attacks | Lane::Tempo | Lane::BeatError => has("sound", "levels"),
            Lane::Findings => true,
            Lane::PartShare | Lane::PartHidden | Lane::Levels(_) => has("stems", "partLevel"),
            Lane::LeadHeard | Lane::LeadCover => query::singing(x.a).is_some(),
            Lane::Kick => table(x.a, "stems", "kicks").is_some_and(|t| t.rows() > 0),
            Lane::Pitch | Lane::PitchError => !voices(x.a).is_empty(),
            Lane::VoiceLevels(names) => voices(x.a).iter().any(|v| names.contains(&v.0)),
            Lane::VoiceTiming => list(x.a.data("voice"), "layers").next().is_some(),
            Lane::Versions => list(x.a.data("voice"), "traces").next().is_some(),
        }
    }
    fn height(&self, x: &Ctx) -> i32 {
        let parts = || x.a.data("stems")["names"].as_array().map_or(0, Vec::len) as i32;
        match self {
            Lane::Wave => {
                if x.pcm.is_some_and(|p| p.channels > 1) {
                    124
                } else {
                    84
                }
            }
            Lane::Extra(i) => {
                if x.extra[*i].1.channels > 1 {
                    124
                } else {
                    84
                }
            }
            Lane::Spectrogram(..) | Lane::ExtraSpectrogram(..) => 230,
            Lane::Tone => 9 * 24,
            Lane::Findings => 3 * 30,
            Lane::PartShare | Lane::PartHidden => parts() * 20,
            Lane::LeadCover => covering(x.a).len() as i32 * 22,
            Lane::Pitch => 260,
            Lane::Versions => versions(x.a).len() as i32 * 24,
            Lane::Attacks => 3 * 30,
            Lane::Loudness | Lane::Levels(_) | Lane::VoiceLevels(_) => 130,
            _ => 92,
        }
    }
    fn draw(&self, s: &mut Sheet, x: &Ctx) -> Result<()> {
        let a = x.a;
        let h = self.height(x);
        let (from, to) = (s.from, s.to);
        let begin = a.clock.audio_start;
        let n = (s.c.size().0 - paint::LEFT - paint::RIGHT) as usize;
        let read = |t: &Table, c: &str, how: How| columns(t, c, from, to, n, how);
        let get = |stage: &str, name: &str| table(a, stage, name);
        let set = a.settings();
        match self {
            Lane::Wave => wave_lane(s, "Waveform", "Peaks dark, average level bright", x.pcm.unwrap(), begin, x.top.map(|t| t.0))?,
            Lane::Extra(i) => {
                let (name, pcm, at) = &x.extra[*i];
                wave_lane(s, name, "Peaks dark, average level bright", pcm, *at, None)?;
            }
            Lane::Spectrogram(lo, hi) => spectrum_lane(s, "Spectrogram", h, x.pcm.unwrap(), begin, *lo, *hi, x.top.map(|t| t.1))?,
            Lane::ExtraSpectrogram(i, lo, hi) => {
                let (name, pcm, at) = &x.extra[*i];
                spectrum_lane(s, &format!("Spectrogram of {}", lower(name)), h, pcm, *at, *lo, *hi, None)?;
            }
            Lane::Loudness => {
                let t = get("sound", "loudness").unwrap();
                let whole = a.data("sound")["levels"]["integratedLufs"].as_f64().unwrap_or(-14.);
                let p = s.lane("Loudness", "LUFS, K-weighted. Momentary 0.4 s, short-term 3 s", h, (whole - 20.).floor(), (whole + 6.).ceil());
                s.scale(&p, 5, |v| format!("{v:.0}"));
                let v = read(&t, "momentary", How::Mean);
                s.curve(&p, &v, [98, 116, 137], 1.2);
                let v = read(&t, "shortTerm", How::Mean);
                s.curve(&p, &v, SERIES[0], 2.);
                s.legend(&p, &[("short-term", SERIES[0]), ("momentary", [98, 116, 137])]);
                s.limit(&p, whole, &format!("whole song {whole:.1}"));
            }
            Lane::Tone => {
                let t = get("sound", "regions").unwrap();
                let bands = &REGIONS[1..];
                let names: Vec<String> = bands.iter().rev().map(figures).collect();
                let value = |i: usize| {
                    let b = bands[bands.len() - 1 - i].0;
                    // Against the usual level in the active part of the song.
                    let all = t.get(b);
                    let loud = percentile(all, 0.9);
                    let usual = median(&all.iter().copied().filter(|v| *v as f64 > loud - 25.).collect::<Vec<_>>());
                    columns(&t, b, from, to, n, How::Energy).iter().map(|v| (v - usual as f32) / 12.).collect()
                };
                rows_lane(
                    s,
                    "Frequency heat map",
                    "Level of each band against its own usual level in this song",
                    &names,
                    h / names.len() as i32,
                    value,
                    diverging,
                    -1.,
                    ["12 dB less", "12 dB more"],
                );
            }
            Lane::Crest => {
                let t = get("sound", "loudness").unwrap();
                let v = read(&t, "crest", How::Median);
                let p = s.lane("Dynamics", "dB of peak above average. Low is dense or limited", h, 0., 24.);
                s.scale(&p, 4, |v| format!("{v:.0}"));
                s.curve(&p, &v, SERIES[0], 2.);
            }
            Lane::Mono => {
                let t = get("sound", "levels").unwrap();
                let v: Vec<f32> = (0..n)
                    .map(|i| {
                        let (p, q) = (from + (to - from) * i as f64 / n as f64, from + (to - from) * (i + 1) as f64 / n as f64);
                        let c = 0.5 * (p + q);
                        let r = (0.5 * (q - p)).max(0.05);
                        if query::loudness(&t, c - r, c + r) < -50. { f32::NAN } else { query::mono_loss(&t, c - r, c + r) as f32 }
                    })
                    .collect();
                let p = s.lane("Loss in mono", "dB lost when both channels play from one speaker", h, 0., 6.);
                s.scale(&p, 3, |v| format!("{v:.0}"));
                s.curve(&p, &v, SERIES[0], 2.);
                s.limit(&p, set.audio.mono_loss_db, &format!("listed above {} for {} s", set.audio.mono_loss_db, set.audio.mono_seconds));
            }
            Lane::Width => {
                let t = get("sound", "image").unwrap();
                let v = read(&t, "sideShare", How::Median);
                let p = s.lane("Stereo width", "Share of energy that differs between the channels", h, 0., 0.6);
                s.scale(&p, 3, |v| format!("{v:.1}"));
                s.curve(&p, &v, SERIES[0], 2.);
            }
            Lane::Phase => {
                let t = get("sound", "levels").unwrap();
                let (v, low) = (read(&t, "correlation", How::Median), read(&t, "correlation", How::Min));
                let p = s.lane("Stereo phase", "Correlation of left and right. 1 is mono, below 0 cancels", h, -1., 1.);
                s.scale(&p, 4, |v| format!("{v:.1}"));
                s.curve(&p, &low, [98, 116, 137], 1.2);
                s.curve(&p, &v, SERIES[0], 2.);
                s.legend(&p, &[("typical", SERIES[0]), ("lowest 10 ms", [98, 116, 137])]);
            }
            Lane::Findings => {
                let p = s.lane("Findings", "Dot at the worst moment, line over the whole range. Numbers give the order of attention", h, 0., 3.);
                let each = h / 3;
                for (r, d) in DOMAINS.iter().rev().enumerate() {
                    let y = p.y + r as i32 * each;
                    if r > 0 {
                        s.c.rect(p.x, y, p.w, 1, GRID_LINE);
                    }
                    s.c.text(p.x - 8, y + each / 2 + 5, d.1, 13., false, DIM, Align::Right);
                }
                let all = open(a);
                let long = 0.6 * query::end(a);
                for (rank, i) in all.iter().enumerate().rev().filter(|(_, i)| i.overlaps(from, to)) {
                    let r = DOMAINS.iter().rev().position(|d| d.0 == i.domain).unwrap() as i32;
                    let y = (p.y + r * each + each / 2) as f32;
                    let c = severity_color(i.severity);
                    let spots = std::iter::once([i.start_seconds, i.end_seconds]).chain(i.occurrences.iter().copied());
                    for o in spots.filter(|o| o[1] - o[0] < long && o[0] < to && o[1] >= from) {
                        s.c.line((p.px(o[0].max(from)), y), (p.px(o[1].min(to)), y), c, 2.);
                    }
                    if i.peak_seconds >= from && i.peak_seconds <= to && i.end_seconds - i.start_seconds < long {
                        s.c.dot(p.px(i.peak_seconds), y, c, if rank < 9 { 11. } else { 7. });
                    }
                }
                s.list = all
                    .iter()
                    .enumerate()
                    .take(9)
                    .filter(|(_, i)| i.overlaps(from, to))
                    .map(|(rank, i)| (rank + 1, format!("{}   {}", query::when(i.start_seconds, i.end_seconds), i.summary)))
                    .collect();
                for (rank, i) in all.iter().enumerate().take(9).filter(|(_, i)| i.peak_seconds >= from && i.peak_seconds <= to && i.end_seconds - i.start_seconds < long)
                {
                    let r = DOMAINS.iter().rev().position(|d| d.0 == i.domain).unwrap() as i32;
                    s.c.text(p.px(i.peak_seconds) as i32 + 9, p.y + r * each + each / 2 - 1, &format!("{}", rank + 1), 13., true, INK, Align::Left);
                }
                s.legend(&p, &[("critical", paint::CRITICAL), ("high", paint::SERIOUS), ("medium", paint::WARNING), ("low", DIM)]);
            }
            Lane::PartShare => {
                let t = get("stems", "partShare").unwrap();
                let names: Vec<String> = t.columns.iter().map(|c| c.name.clone()).collect();
                rows_lane(
                    s,
                    "Instrument activity",
                    "Share of the total loudness each part holds",
                    &names,
                    20,
                    |i| read(&t, &names[i], How::Mean).iter().map(|v| (v / 0.5).sqrt()).collect(),
                    sequential,
                    0.,
                    ["none", "half"],
                );
            }
            Lane::PartHidden => {
                let t = get("stems", "partClarity").unwrap();
                let names: Vec<String> = t.columns.iter().map(|c| c.name.clone()).collect();
                rows_lane(
                    s,
                    "Masking map",
                    "Share of each part that stands clear of all others. Dark is hidden or silent",
                    &names,
                    20,
                    |i| read(&t, &names[i], How::Mean),
                    sequential,
                    0.,
                    ["hidden", "clear"],
                );
            }
            Lane::LeadHeard => {
                let t = get("stems", "partClarity").unwrap();
                let Some((name, on)) = query::singing(a) else { return Ok(()) };
                let mut own = Table::new("lead", t.start, t.step);
                own.push("heard", "share", t.get(&name).iter().zip(&on).map(|(v, k)| if *k { *v } else { f32::NAN }).collect());
                let v = columns(&own, "heard", from, to, n, How::Median);
                let p = s.lane("Lead heard clearly", "Share of the voice's word range that stands clear of the other parts", h, 0., 1.);
                s.scale(&p, 4, |v| format!("{v:.2}"));
                s.curve(&p, &v, SERIES[0], 2.);
                s.limit(&p, set.balance.lead_audibility, &format!("clear above {}", set.balance.lead_audibility));
            }
            Lane::LeadCover => {
                let t = get("stems", "leadCover").unwrap();
                let Some((_, on)) = query::singing(a) else { return Ok(()) };
                let names = covering(a);
                let mut own = Table::new("cover", t.start, t.step);
                for name in &names {
                    own.push(name.clone(), "share", t.get(name).iter().zip(&on).map(|(v, k)| if *k { *v } else { f32::NAN }).collect());
                }
                rows_lane(
                    s,
                    "What covers the lead",
                    "Share of the voice's word range hidden by each part while the lead sings",
                    &names,
                    22,
                    |i| columns(&own, &names[i], from, to, n, How::Mean).iter().map(|v| v / 0.5).collect(),
                    sequential,
                    0.,
                    ["none", "half"],
                );
            }
            Lane::Levels(names) => {
                let t = get("stems", "partLevel").unwrap();
                let curves: Vec<(&String, Vec<f32>)> = names.iter().take(4).filter(|n| t.find(n).is_some()).map(|n| (n, read(&t, n, How::Energy))).collect();
                let top = curves.iter().flat_map(|c| &c.1).copied().filter(|v| v.is_finite()).fold(-60f32, f32::max) as f64;
                let p = s.lane("Level of the parts", "dBFS in the mix", h, (top - 42.).floor(), (top + 3.).ceil());
                s.scale(&p, 4, |v| format!("{v:.0}"));
                for (k, (_, v)) in curves.iter().enumerate().rev() {
                    s.curve(&p, v, SERIES[k], 2.);
                }
                let names: Vec<(&str, Color)> = curves.iter().enumerate().map(|(k, c)| (c.0.as_str(), SERIES[k])).collect();
                s.legend(&p, &names);
            }
            Lane::VoiceLevels(names) => {
                let list: Vec<_> = names.iter().filter_map(|n| voices(a).into_iter().find(|v| v.0 == *n)).take(4).collect();
                let p = s.lane("Level of the voices", "dB, each against its own loud singing", h, -48., 4.);
                s.scale(&p, 4, |v| format!("{v:.0}"));
                for (k, (_, t)) in list.iter().enumerate().rev() {
                    let loud = percentile(t.get("level"), 0.9) as f32;
                    let v: Vec<f32> = read(t, "level", How::Energy).iter().map(|v| (v - loud).max(-48.)).collect();
                    s.curve(&p, &v, SERIES[k], 2.);
                }
                let names: Vec<(&str, Color)> = list.iter().enumerate().map(|(k, v)| (v.0.as_str(), SERIES[k])).collect();
                s.legend(&p, &names);
            }
            Lane::Pitch => {
                let list: Vec<_> = voices(a).into_iter().filter(|v| shown(a, &v.0)).take(4).collect();
                let a4 = a.data("voice")["tuningA4"].as_f64().unwrap_or(440.);
                let semis = |t: &Table| -> Vec<f32> { t.get("pitch").iter().map(|v| (12. * (*v as f64 / a4).log2() + 69.) as f32).collect() };
                let mut all: Vec<f32> = Vec::new();
                let tables: Vec<(String, Table)> = list
                    .iter()
                    .map(|(name, t)| {
                        let v = semis(t);
                        all.extend(v[query::rows(t, from, to)].iter().filter(|x| x.is_finite()));
                        (name.clone(), Table::new("semis", t.start, t.step).with("m", "", v))
                    })
                    .collect();
                let (lo, hi) = (percentile(&all, 0.01), percentile(&all, 0.99));
                let (lo, hi) = if lo.is_finite() { (lo.floor() - 2., hi.ceil() + 2.) } else { (48., 72.) };
                let p = s.lane("Sung pitch", &format!("Notes at the song's tuning, A4 = {a4:.1} Hz"), h, lo, hi);
                let every = if hi - lo > 30. {
                    12
                } else if hi - lo > 14. {
                    3
                } else {
                    1
                };
                for m in (lo as i32..=hi as i32).filter(|m| m % every == 0) {
                    let y = p.py(m as f64);
                    s.c.line((p.x as f32, y), ((p.x + p.w) as f32, y), GRID_LINE, 0.6);
                    s.c.text(p.x - 8, y as i32 + 5, &dsp::note_name(m), 13., false, DIM, Align::Right);
                }
                let wide = to - from > 20.;
                for (k, (_, t)) in tables.iter().enumerate().rev() {
                    let mut v = columns(t, "m", from, to, n, How::Median);
                    // A leap within one column is a new note or a wrong octave.
                    for i in (1..v.len()).rev() {
                        if (v[i] - v[i - 1]).abs() > 4. {
                            v[i] = f32::NAN;
                        }
                    }
                    s.curve(&p, &v, SERIES[k], if wide { 1.6 } else { 2.4 });
                }
                let names: Vec<(&str, Color)> = tables.iter().enumerate().map(|(k, t)| (t.0.as_str(), SERIES[k])).collect();
                s.legend(&p, &names);
            }
            Lane::PitchError => {
                let p = s.lane("Held notes", "Cents from the nearest note, for notes longer than 0.15 s", h, -50., 50.);
                s.scale(&p, 4, |v| format!("{v:+.0}"));
                for m in list(&a.data("voice")["voices"][0], "notes") {
                    let at = |k: &str| m[k].as_f64().unwrap_or(f64::NAN);
                    let (b, e, c) = (at("start"), at("end"), at("cents"));
                    if e - b > 0.15 && b < to && e > from {
                        let y = p.py(c);
                        s.c.line((p.px(b.max(from)), y), (p.px(e.min(to)), y), if c.abs() > 35. { paint::SERIOUS } else { SERIES[0] }, 3.5);
                    }
                }
                s.legend(&p, &[("within 35", SERIES[0]), ("beyond 35", paint::SERIOUS)]);
            }
            Lane::VoiceTiming => {
                let d = a.data("voice");
                let mut names: Vec<&str> = list(d, "layers").filter_map(|l| l["voice"].as_str()).collect();
                names.sort_unstable();
                names.dedup();
                names.truncate(3);
                let p = s.lane("Timing of layered voices", "ms after the lead, phrase by phrase where both sing the same rhythm", h, -150., 150.);
                s.scale(&p, 4, |v| format!("{v:+.0}"));
                for l in list(d, "layers") {
                    let Some(k) = names.iter().position(|n| l["voice"] == **n) else { continue };
                    let at = |k: &str| l[k].as_f64().unwrap_or(f64::NAN);
                    if at("agreement") > 0.22 && at("lagMs").is_finite() && at("start") < to && at("end") > from {
                        let y = p.py(at("lagMs"));
                        s.c.line((p.px(at("start").max(from)), y), (p.px(at("end").min(to)), y), if at("agreement") > 0.35 { SERIES[k] } else { DIM }, 3.5);
                    }
                }
                let names: Vec<(&str, Color)> = names.iter().enumerate().map(|(k, n)| (*n, SERIES[k])).chain([("uncertain", DIM)]).collect();
                s.legend(&p, &names);
            }
            Lane::Versions => {
                let rows = versions(a);
                let names: Vec<String> = rows.iter().map(|v| v["name"].as_str().unwrap_or("").to_string()).collect();
                let value = |i: usize| {
                    let mut out = vec![f32::NAN; n];
                    for q in list(rows[i], "phrases") {
                        let (b, e) = (q["start"].as_f64().unwrap_or(0.), q["end"].as_f64().unwrap_or(0.));
                        for (k, v) in out.iter_mut().enumerate() {
                            let t = from + (to - from) * (k as f64 + 0.5) / n as f64;
                            if t >= b && t < e {
                                *v = q["score"].as_f64().map_or(f32::NAN, |x| 1. - x as f32);
                            }
                        }
                    }
                    out
                };
                rows_lane(
                    s,
                    "Voice through its versions",
                    "Lost movement of the words against the original recording, phrase by phrase",
                    &names,
                    24,
                    value,
                    sequential,
                    0.,
                    ["none lost", "all lost"],
                );
            }
            Lane::Attacks => {
                let t = get("sound", "attacks").unwrap();
                let names = ["high", "mid", "low"].map(String::from);
                let top: Vec<f32> = names.iter().map(|c| percentile(t.get(c), 0.995).max(1e-9) as f32).collect();
                rows_lane(
                    s,
                    "Transient map",
                    "Attacks below 200 Hz, up to 2 kHz and above",
                    &names,
                    30,
                    |i| read(&t, &names[i], How::Max).iter().map(|v| (v / top[i]).sqrt()).collect(),
                    sequential,
                    0.,
                    ["quiet", "strong"],
                );
            }
            Lane::Tempo => {
                let t = get("sound", "beats").unwrap();
                let v = read(&t, "bpm", How::Median);
                let m = median(&v);
                let p = s.lane("Tempo", "Beats per minute", h, (m - 12.).floor(), (m + 12.).ceil());
                s.scale(&p, 4, |v| format!("{v:.0}"));
                s.curve(&p, &v, SERIES[0], 2.);
            }
            Lane::BeatError => {
                let t = get("sound", "beats").unwrap();
                let p = s.lane("Beat evenness", "ms from a smooth tempo", h, -60., 60.);
                s.scale(&p, 4, |v| format!("{v:+.0}"));
                let v = t.get("deviation");
                for i in t.range(from, to) {
                    if v[i].is_finite() {
                        s.c.dot(p.px(t.time(i)), p.py(v[i] as f64), SERIES[0], 4.);
                    }
                }
            }
            Lane::Kick => {
                let t = get("stems", "kicks").unwrap();
                let p = s.lane("Bass drum against bass", "dB of the drum over the bass at each hit", h, -18., 18.);
                s.scale(&p, 4, |v| format!("{v:+.0}"));
                let v = t.get("margin");
                for i in t.range(from, to) {
                    if v[i].is_finite() {
                        s.c.dot(p.px(t.time(i)), p.py(v[i] as f64), SERIES[0], 5.);
                    }
                }
            }
        }
        Ok(())
    }
}
const GRID_LINE: Color = paint::GRID;
/// Parts that hide a noticeable share of the lead, strongest first.
fn covering(a: &Analysis) -> Vec<String> {
    let (Some(t), Some((name, on))) = (table(a, "stems", "leadCover"), query::singing(a)) else { return Vec::new() };
    let mut v: Vec<(f64, String)> = t
        .columns
        .iter()
        .filter(|c| c.name != name)
        .map(|c| (dsp::mean(&c.values.iter().zip(&on).filter(|x| *x.1).map(|x| *x.0).collect::<Vec<_>>()), c.name.clone()))
        .filter(|v| v.0 > 0.01)
        .collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0));
    v.into_iter().take(9).map(|v| v.1).collect()
}
fn versions(a: &Analysis) -> Vec<&Value> {
    a.data("voice")["traces"].as_array().and_then(|t| t.first()).map(|t| list(t, "versions").collect()).unwrap_or_default()
}
/// Voices worth a curve: those in the mix.
fn shown(a: &Analysis, name: &str) -> bool {
    a.layout.as_ref().is_none_or(|l| l.stem(name).map_or(true, |s| s.in_mix))
}

/// Draw lanes for a stretch of the production. Lanes without data are left out.
pub fn sheet(x: &Ctx, lanes: &[Lane], title: &str, about: &str, from: f64, to: f64) -> Result<Canvas> {
    wide(x, lanes, title, about, from, to, 1920)
}
/// Height of a sheet with these lanes, and those of them that hold data.
pub fn plan<'l>(x: &Ctx, lanes: &'l [Lane]) -> (i32, Vec<&'l Lane>) {
    let lanes: Vec<&Lane> = lanes.iter().filter(|l| l.known(x)).collect();
    (paint::HEAD + lanes.iter().map(|l| l.height(x) + paint::GAP).sum::<i32>() + 46, lanes)
}
/// The same at any width.
pub fn wide(x: &Ctx, lanes: &[Lane], title: &str, about: &str, from: f64, to: f64, width: u32) -> Result<Canvas> {
    ensure!(to > from, "Nothing to draw between {from} and {to}");
    let lanes: Vec<&Lane> = lanes.iter().filter(|l| l.known(x)).collect();
    ensure!(!lanes.is_empty(), "This audition holds nothing for that sheet");
    let heights: Vec<i32> = lanes.iter().map(|l| l.height(x)).collect();
    let mut s = Sheet::new(width, &heights, title, about, from, to)?;
    s.marks(x.a.sections().into_iter().map(|v| (v.start, v.name)).collect());
    let top = heights.iter().map(|h| h + 16).sum::<i32>();
    for l in lanes {
        l.draw(&mut s, x)?;
    }
    if let Some((a, b)) = x.mark {
        s.highlight(a, b, top);
    }
    Ok(s.finish())
}

/// How much every part hides every other part, for one stretch.
pub fn matrix(a: &Analysis, from: f64, to: f64, title: &str) -> Result<Option<Canvas>> {
    let Some((names, grid)) = query::matrix(a, from, to) else { return Ok(None) };
    let n = names.len();
    let cell = 44;
    let (left, top) = (250, 250);
    let mut c = Canvas::new((left + n as i32 * cell + 190) as u32, (top + n as i32 * cell + 70) as u32)?;
    c.text(40, 44, title, 30., true, INK, Align::Left);
    c.text(40, 72, "Share of the part on the left that the part on top hides while the left one plays. Percent", 17., false, DIM, Align::Left);
    for (i, name) in names.iter().enumerate() {
        let y = top + i as i32 * cell;
        let t = c.fit(name, 15., false, 190.);
        c.text(left - 12, y + cell / 2 + 5, &t, 15., false, LABEL, Align::Right);
        // Column names run upwards so long ones stay readable.
        let mut strip = Canvas::new(150, 22)?;
        let t = strip.fit(name, 15., false, 146.);
        strip.text(2, 16, &t, 15., false, LABEL, Align::Left);
        let turned = image::imageops::rotate270(&strip.img);
        image::imageops::replace(&mut c.img, &turned, (left + i as i32 * cell + cell / 2 - 11) as i64, (top - 156) as i64);
        for (j, v) in grid[i].iter().enumerate() {
            let x = left + j as i32 * cell;
            let color = if i == j || !v.is_finite() { BG_CELL } else { sequential((*v / 0.6) as f32) };
            c.rect(x + 1, y + 1, cell - 2, cell - 2, color);
            if i != j && *v >= 0.05 {
                let ink = if *v > 0.33 { [13, 19, 27] } else { INK };
                c.text(x + cell / 2, y + cell / 2 + 5, &format!("{:.0}", v * 100.), 14., false, ink, Align::Middle);
            }
        }
    }
    Ok(Some(c))
}
const BG_CELL: Color = [17, 24, 34];

pub const NAMES: [&str; 6] = ["song-map", "tone-and-stereo", "parts-and-masking", "masking-matrix", "voice", "rhythm"];
/// One named sheet for a stretch of the production.
pub fn draw(a: &Analysis, name: &str, from: f64, to: f64) -> Result<Canvas> {
    let file = a.head["file"]["name"].as_str().unwrap_or("");
    let about = format!("{file}    {} to {}", super::clock::timecode(from), super::clock::timecode(to));
    if name == "masking-matrix" {
        return matrix(a, from, to, "Who hides whom")?.context("This audition has no placed stems");
    }
    let (_, title, lanes) = standard().into_iter().find(|s| s.0 == name).with_context(|| format!("This audition has no {name} sheet"))?;
    let pcm = if lanes.contains(&Lane::Wave) { super::media::open(&a.path(), None).ok().map(|v| v.1) } else { None };
    sheet(&Ctx::new(a, pcm.as_ref()), &lanes, title, &about, from, to)
}

/// The standard sheets of a whole song.
pub fn standard() -> Vec<(&'static str, &'static str, Vec<Lane>)> {
    vec![
        ("song-map", "Song map", vec![Lane::Wave, Lane::Loudness, Lane::Spectrogram(35., 16000.), Lane::Mono, Lane::LeadHeard, Lane::Findings]),
        ("tone-and-stereo", "Tone, dynamics and stereo", vec![Lane::Tone, Lane::Crest, Lane::Mono, Lane::Width, Lane::Phase]),
        ("parts-and-masking", "Parts and masking", vec![Lane::PartShare, Lane::PartHidden, Lane::LeadHeard, Lane::LeadCover]),
        ("voice", "Voice", vec![Lane::Pitch, Lane::PitchError, Lane::VoiceTiming, Lane::Versions]),
        ("rhythm", "Rhythm and attacks", vec![Lane::Attacks, Lane::Tempo, Lane::BeatError, Lane::Kick]),
    ]
}
