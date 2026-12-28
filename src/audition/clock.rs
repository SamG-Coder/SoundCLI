//! Where things are. Every result is given in seconds from the start of the
//! audited file, and a sample index counts from its first decoded sample, so
//! both survive a file whose sound starts late.
use super::{
    dsp::{Frame, correlate, decimate, r, vertex},
    media::{self, Decode, Pcm},
};
use crate::files;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default)]
pub struct Clock {
    pub rate: u32,
    /// Time of decoded sample zero.
    pub audio_start: f64,
    pub samples: usize,
}
impl Clock {
    pub fn sample(&self, seconds: f64) -> i64 {
        ((seconds - self.audio_start) * self.rate as f64).round() as i64
    }
    pub fn seconds(&self, sample: i64) -> f64 {
        self.audio_start + sample as f64 / self.rate.max(1) as f64
    }
    pub fn end(&self) -> f64 {
        self.seconds(self.samples as i64)
    }
    pub fn locate(&self, seconds: f64) -> Value {
        json!({"seconds": r(seconds, 6), "clock": timecode(seconds), "sample": self.sample(seconds).clamp(0, self.samples as i64)})
    }
}
/// Minutes, seconds and milliseconds.
pub fn timecode(seconds: f64) -> String {
    let ms = (seconds.max(0.) * 1000.).round() as u64;
    format!("{}:{:02}.{:03}", ms / 60000, ms / 1000 % 60, ms % 1000)
}

/// One part of the mix as a file of its own.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Stem {
    pub name: String,
    /// What the part is, for example `lead-vocal`, `bass` or `percussion`.
    pub role: String,
    pub file: String,
    /// Where the file begins in the mix, in seconds.
    #[serde(default)]
    pub at: f64,
    /// True for effect returns, which carry no direct sound.
    #[serde(default)]
    pub wet: bool,
    /// False keeps a reference or alternate version out of the balance.
    #[serde(default = "yes")]
    pub in_mix: bool,
    /// Parts this one was made from, such as the dry parts that feed a reverb.
    #[serde(default)]
    pub from: Vec<String>,
}
fn yes() -> bool {
    true
}
/// A stem decoded at the rate of the mix, with its place in the mix.
pub struct Placed {
    pub stem: Stem,
    /// Sample of the mix at which the file's first sample sounds.
    pub offset: i64,
    pub pcm: Pcm,
}
impl Placed {
    pub fn open(stem: &Stem, rate: u32) -> Result<Self> {
        let path = files::input(&stem.file)?;
        let audio = media::probe(&path)?.audio.with_context(|| format!("{} has no sound", stem.file))?;
        let pcm = media::decode(&path, &audio, &Decode { rate: Some(rate), ..Default::default() })?;
        Ok(Self { stem: stem.clone(), offset: (stem.at * rate as f64).round() as i64, pcm })
    }
    /// Samples addressed on the time line of the mix.
    pub fn read(&self, start: i64, len: usize) -> Result<std::borrow::Cow<'_, [Frame]>> {
        self.pcm.read((start - self.offset) as isize, len)
    }
    pub fn mono(&self, start: i64, len: usize) -> Result<Vec<f32>> {
        self.pcm.mono((start - self.offset) as isize, len)
    }
}

/// Measured agreement between where a stem was placed and where it sounds.
#[derive(Clone, Debug)]
pub struct Alignment {
    /// Positive when the stem sounds later in the mix than its placement says.
    pub lag_ms: f64,
    /// Share of independent windows within 1 ms of that lag, or of the line it
    /// follows when the two run at different speeds.
    pub agreement: f64,
    pub windows: usize,
    /// Median height of the correlation peak above its surroundings.
    pub prominence: f64,
    pub drift_ms_per_minute: f64,
}
/// Find a stem inside the mix by phase correlation in windows spread over the
/// programme. Each window votes, so a stem that is masked for most of the song
/// still aligns wherever it is heard, and disagreement lowers confidence.
pub fn align(mix: &Pcm, stem: &Placed, reach: f64) -> Result<Option<Alignment>> {
    const WINDOWS: usize = 24;
    let factor = (mix.rate / 16000).max(1) as usize;
    let rate = mix.rate as f64 / factor as f64;
    let len = (4. * mix.rate as f64) as usize;
    let max = (reach * rate).ceil() as usize;
    let mut votes: Vec<(f64, f64, f64)> = Vec::new();
    for w in 0..WINDOWS {
        let at = mix.frames.saturating_sub(len) * w / (WINDOWS - 1);
        let b = decimate(&mix.mono(at as isize, len)?, factor);
        let a = decimate(&stem.mono(at as i64, len)?, factor);
        let loud = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32;
        if loud(&a) < 1e-8 || loud(&b) < 1e-8 {
            continue;
        }
        let c = correlate(&a, &b, max, true);
        let top = (0..c.len()).max_by(|i, j| c[*i].abs().total_cmp(&c[*j].abs())).unwrap();
        let rms = (c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).sqrt() as f64;
        let side = |i: usize| c.get(i).copied().unwrap_or(0.).abs();
        let (dx, height) = vertex(side(top.wrapping_sub(1)), side(top), side(top + 1));
        let lag = (top as f64 + dx - max as f64) / rate * 1000.;
        votes.push((at as f64 / mix.rate as f64, lag, height / rms.max(1e-9)));
    }
    let strong: Vec<_> = votes.iter().filter(|v| v.2 >= 8.).copied().collect();
    let used = if strong.len() >= 3 { strong } else { votes };
    if used.len() < 2 {
        return Ok(None);
    }
    let of = |f: fn(&(f64, f64, f64)) -> f64| super::dsp::median(&used.iter().map(|v| f(v) as f32).collect::<Vec<_>>());
    let lag = of(|v| v.1);
    let mut near: Vec<_> = used.iter().filter(|v| (v.1 - lag).abs() <= 1.).collect();
    // Clocks that run at different speeds pull the windows apart. The median
    // slope over all pairs finds that line in spite of wrong votes.
    let slopes: Vec<f32> = used.iter().enumerate().flat_map(|(i, a)| used[i + 1..].iter().map(move |b| ((b.1 - a.1) / (b.0 - a.0)) as f32)).collect();
    let slope = super::dsp::median(&slopes);
    let base = super::dsp::median(&used.iter().map(|v| (v.1 - slope * v.0) as f32).collect::<Vec<_>>());
    let line: Vec<_> = used.iter().filter(|v| (v.1 - base - slope * v.0).abs() <= 1.).collect();
    if line.len() > near.len() + 1 && 2 * line.len() >= used.len() {
        near = line;
    }
    let drift = super::dsp::line(&near.iter().map(|v| (v.0 / 60., v.1)).collect::<Vec<_>>());
    Ok(Some(Alignment {
        lag_ms: lag,
        agreement: near.len() as f64 / used.len() as f64,
        windows: used.len(),
        prominence: of(|v| v.2),
        drift_ms_per_minute: drift.map_or(0., |d| d.0),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    pub fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                (s >> 8) as f32 / 8388608. - 1.
            })
            .collect()
    }

    #[test]
    fn samples_and_seconds_agree() -> Result<()> {
        // The sound starts 21 ms into the file.
        let c = Clock { rate: 48000, audio_start: 0.021, samples: 96000 };
        assert!(c.sample(0.021) == 0 && c.sample(1.021) == 48000);
        assert!((c.seconds(48000) - 1.021).abs() < 1e-12 && (c.end() - 2.021).abs() < 1e-9);
        assert_eq!(timecode(83.0416), "1:23.042");
        let stem: Stem = serde_json::from_value(json!({"name": "x", "role": "bass", "file": "x.wav", "at": 2.5}))?;
        assert!(stem.in_mix && !stem.wet && stem.from.is_empty());
        Ok(())
    }

    #[test]
    fn a_recorder_with_a_slow_clock_is_measured() -> Result<()> {
        let rate = 48000;
        let n = rate as usize * 60;
        // Smooth noise, so values between samples can be read off a line.
        let raw = noise(n, 5);
        let part: Vec<f32> = (0..n).map(|i| raw[i.saturating_sub(5)..=i].iter().sum::<f32>() / 6.).collect();
        let mix: Vec<Frame> = (0..n)
            .map(|i| {
                let p = i as f64 / 1.0003;
                let k = p as usize;
                let f = p.fract() as f32;
                [0.3 * (part[k] * (1. - f) + part[(k + 1).min(n - 1)] * f); 2]
            })
            .collect();
        let placed = Placed {
            stem: serde_json::from_value(json!({"name":"p","role":"part","file":"p.wav"}))?,
            offset: 0,
            pcm: Pcm::from_frames(part.iter().map(|x| [*x; 2]).collect(), rate, 2),
        };
        let a = align(&Pcm::from_frames(mix, rate, 2), &placed, 0.12)?.unwrap();
        assert!((a.drift_ms_per_minute - 18.).abs() < 0.3 && a.agreement > 0.9, "{a:?}");
        Ok(())
    }

    #[test]
    fn alignment_finds_a_buried_stem_and_reports_the_lag() -> Result<()> {
        let rate = 48000;
        let n = rate as usize * 12;
        let part = noise(n, 5);
        let other = noise(n, 77);
        // The stem is 12 dB under the other material and 240 samples late.
        let mix: Vec<Frame> = (0..n)
            .map(|i| {
                let p = if i >= 240 { part[i - 240] } else { 0. };
                [0.05 * p + 0.2 * other[i]; 2]
            })
            .collect();
        let placed = Placed {
            stem: serde_json::from_value(json!({"name":"p","role":"part","file":"p.wav"}))?,
            offset: 0,
            pcm: Pcm::from_frames(part.iter().map(|x| [*x; 2]).collect(), rate, 2),
        };
        let a = align(&Pcm::from_frames(mix, rate, 2), &placed, 0.05)?.unwrap();
        assert!((a.lag_ms - 5.).abs() < 0.05, "{a:?}");
        assert!(a.agreement > 0.9, "{a:?}");
        assert!(a.drift_ms_per_minute.abs() < 0.05, "{a:?}");
        Ok(())
    }
}
