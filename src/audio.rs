//! Sound in memory: opening, saving, resampling and the small operations every
//! part of the program needs.
use crate::{
    dsp::{self, Frame},
    files,
    media::{self, Info},
    problem, wav,
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use std::{io::Write, path::Path, process::Stdio};

#[derive(Clone, Default)]
pub struct Sound {
    pub rate: u32,
    /// One when both sides hold the same mono signal.
    pub channels: usize,
    pub frames: Vec<Frame>,
}
impl Sound {
    pub fn new(frames: Vec<Frame>, rate: u32) -> Self {
        Self { rate, channels: 2, frames }
    }
    /// Read a whole file, at its own rate unless another one is asked for.
    pub fn open(path: &Path, rate: Option<u32>) -> Result<(Info, Sound)> {
        let info = media::probe(path)?;
        let pcm = media::decode(path, info.audio.as_ref().context("No sound")?, &media::Decode { any_rate: true, ..Default::default() })?;
        let mut s = Sound { rate: pcm.rate, channels: pcm.channels, frames: pcm.into_frames()? };
        if let Some(r) = rate.filter(|r| *r != s.rate) {
            s = s.at(r);
        }
        Ok((info, s))
    }
    pub fn seconds(&self) -> f64 {
        self.frames.len() as f64 / self.rate.max(1) as f64
    }
    pub fn at(&self, rate: u32) -> Sound {
        Sound { rate, channels: self.channels, frames: resample(&self.frames, self.rate, rate) }
    }
    /// Frame index of a time, inside the sound.
    pub fn index(&self, seconds: f64) -> usize {
        ((seconds * self.rate as f64).round().max(0.) as usize).min(self.frames.len())
    }
}

/// Raised-cosine fades at both ends, in frames.
pub fn fade(x: &mut [Frame], into: usize, out: usize) {
    let n = x.len();
    for i in 0..into.min(n) {
        let g = dsp::ease((i as f64 + 0.5) / into as f64) as f32;
        x[i] = x[i].map(|v| v * g);
    }
    for i in 0..out.min(n) {
        let g = dsp::ease((i as f64 + 0.5) / out as f64) as f32;
        x[n - 1 - i] = x[n - 1 - i].map(|v| v * g);
    }
}
pub fn scale(x: &mut [Frame], gain: f32) {
    x.par_chunks_mut(1 << 16).for_each(|c| c.iter_mut().for_each(|v| *v = [v[0] * gain, v[1] * gain]));
}
/// Add `y` into `x` from frame `at`. What lies outside is left out.
pub fn add(x: &mut [Frame], y: &[Frame], at: isize, gain: f32) {
    let skip = (-at).max(0) as usize;
    let from = at.max(0) as usize;
    if skip >= y.len() || from >= x.len() {
        return;
    }
    for (a, b) in x[from..].iter_mut().zip(&y[skip..]) {
        a[0] += b[0] * gain;
        a[1] += b[1] * gain;
    }
}
pub fn peak(x: &[Frame]) -> f64 {
    x.par_chunks(1 << 16).map(|c| c.iter().fold(0f32, |m, v| m.max(v[0].abs()).max(v[1].abs()))).reduce(|| 0., f32::max) as f64
}
/// Mean square over both channels.
pub fn power(x: &[Frame]) -> f64 {
    let sum: f64 = x.par_chunks(1 << 16).map(|c| c.iter().map(|v| (v[0] * v[0] + v[1] * v[1]) as f64).sum::<f64>()).sum();
    sum / (2 * x.len()).max(1) as f64
}
pub fn mono(x: &[Frame]) -> Vec<f32> {
    x.iter().map(|v| 0.5 * (v[0] + v[1])).collect()
}

/// Windowed sinc between samples. The table holds one filter per phase.
struct Kernel {
    half: usize,
    phases: usize,
    taps: Vec<f32>,
}
impl Kernel {
    /// `cut` is the pass band as a share of the input's.
    fn new(cut: f64, phases: usize) -> Self {
        // The window needs this many zero crossings to pass 20 kHz at 44.1 kHz
        // and still reject what would fold back by more than 90 dB.
        let half = (80. / cut).ceil() as usize;
        let edge = cut * 0.965;
        let mut taps = vec![0f32; (phases + 1) * 2 * half];
        taps.par_chunks_mut(2 * half).enumerate().for_each(|(p, row)| {
            let d = p as f64 / phases as f64;
            let h: Vec<f64> = (0..2 * half)
                .map(|i| {
                    let t = i as f64 - (half as f64 - 1.) - d;
                    let a = std::f64::consts::PI * t * edge;
                    let s = if a.abs() < 1e-9 { 1. } else { a.sin() / a };
                    s * dsp::kaiser(t / half as f64, 9.2)
                })
                .collect();
            let sum: f64 = h.iter().sum();
            row.iter_mut().zip(h).for_each(|(o, v)| *o = (v / sum) as f32);
        });
        Self { half, phases, taps }
    }
    fn row(&self, p: usize) -> &[f32] {
        &self.taps[p * 2 * self.half..(p + 1) * 2 * self.half]
    }
}
fn dot(h: &[f32], x: &[Frame]) -> Frame {
    let mut acc = [0f32; 8];
    let ((hc, hr), (xc, xr)) = (h.as_chunks::<4>(), x.as_chunks::<4>());
    for (h, x) in hc.iter().zip(xc) {
        for k in 0..4 {
            acc[2 * k] += h[k] * x[k][0];
            acc[2 * k + 1] += h[k] * x[k][1];
        }
    }
    let mut out = [acc[0] + acc[2] + acc[4] + acc[6], acc[1] + acc[3] + acc[5] + acc[7]];
    for (h, x) in hr.iter().zip(xr) {
        out[0] += h * x[0];
        out[1] += h * x[1];
    }
    out
}
fn greatest(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { greatest(b, a % b) }
}
/// Change the sample rate. Times stay where they are.
pub fn resample(x: &[Frame], from: u32, to: u32) -> Vec<Frame> {
    if from == to || x.is_empty() {
        return x.to_vec();
    }
    let g = greatest(from as u64, to as u64);
    let (up, down) = (to as u64 / g, from as u64 / g);
    let n = (x.len() as u64 * up).div_ceil(down) as usize;
    if up > 2048 {
        return read_at_speed(x, from as f64 / to as f64, n);
    }
    let k = Kernel::new((to as f64 / from as f64).min(1.), up as usize);
    let padded = pad(x, k.half);
    let mut out = vec![[0f32; 2]; n];
    out.par_chunks_mut(8192).enumerate().for_each(|(c, part)| {
        for (j, o) in part.iter_mut().enumerate() {
            let pos = (c * 8192 + j) as u64 * down;
            let i = (pos / up) as usize;
            *o = dot(k.row((pos % up) as usize), &padded[i + 1..i + 1 + 2 * k.half]);
        }
    });
    out
}
fn pad(x: &[Frame], half: usize) -> Vec<Frame> {
    let mut p = vec![[0f32; 2]; x.len() + 2 * half + 2];
    p[half..half + x.len()].copy_from_slice(x);
    p
}
/// Read `n` frames, `step` input frames apart, like a tape at another speed.
pub fn read_at_speed(x: &[Frame], step: f64, n: usize) -> Vec<Frame> {
    read_at(x, n, step, &|i| i * step)
}
/// Read a frame for every position `place(0)`, `place(1)` and so on. `fastest`
/// is the highest speed that occurs and sets how much treble must go.
pub fn read_at(x: &[Frame], n: usize, fastest: f64, place: &(dyn Fn(f64) -> f64 + Sync)) -> Vec<Frame> {
    let k = Kernel::new((1. / fastest).min(1.), 1024);
    let padded = pad(x, k.half);
    let mut out = vec![[0f32; 2]; n];
    out.par_chunks_mut(8192).enumerate().for_each(|(c, part)| {
        for (j, o) in part.iter_mut().enumerate() {
            let pos = place((c * 8192 + j) as f64);
            if pos < 0. || pos as usize >= x.len() {
                continue;
            }
            let i = pos as usize;
            let p = pos.fract() * k.phases as f64;
            let (a, f) = (p as usize, p.fract() as f32);
            let w = &padded[i + 1..i + 1 + 2 * k.half];
            let (u, v) = (dot(k.row(a), w), dot(k.row(a + 1), w));
            *o = [u[0] + f * (v[0] - u[0]), u[1] + f * (v[1] - u[1])];
        }
    });
    out
}

/// A file format to save in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    Wav(wav::Width),
    Flac,
    /// Kilobits per second.
    Mp3(u32),
    M4a(u32),
    Opus(u32),
    Ogg(u32),
}
pub const FORMATS: [&str; 6] = ["wav", "flac", "mp3", "m4a", "opus", "ogg"];
impl Format {
    pub fn parse(name: &str, bits: Option<u64>, kbps: Option<u64>) -> Result<Self> {
        let width = match bits {
            None | Some(24) => wav::Width::Bits24,
            Some(16) => wav::Width::Bits16,
            Some(32) => wav::Width::Float,
            Some(b) => return Err(problem("bad-value", format!("{b} bits is not a width this program writes"), "Use 16, 24 or 32")),
        };
        let rate = |usual: u32| kbps.map_or(usual, |k| k.clamp(16, 512) as u32);
        Ok(match name {
            "wav" => Format::Wav(width),
            "flac" => Format::Flac,
            "mp3" => Format::Mp3(rate(320).min(320)),
            "m4a" | "aac" => Format::M4a(rate(256)),
            "opus" => Format::Opus(rate(160)),
            "ogg" => Format::Ogg(rate(256)),
            _ => return Err(problem("bad-value", format!("{name} is not a format this program writes"), format!("Use one of {}", FORMATS.join(", ")))),
        })
    }
    pub fn extension(self) -> &'static str {
        match self {
            Format::Wav(_) => "wav",
            Format::Flac => "flac",
            Format::Mp3(_) => "mp3",
            Format::M4a(_) => "m4a",
            Format::Opus(_) => "opus",
            Format::Ogg(_) => "ogg",
        }
    }
    pub fn lossy(self) -> bool {
        !matches!(self, Format::Wav(_) | Format::Flac)
    }
}
/// Save to a new file. `tags` are pairs such as ("title", "Night drive").
pub fn save(path: &Path, s: &Sound, format: Format, tags: &[(String, String)]) -> Result<()> {
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d)?;
    }
    // Half a file never appears under the final name.
    let part = path.with_file_name(format!("{}.part-{}.{}", path.file_stem().unwrap_or_default().to_string_lossy(), std::process::id(), format.extension()));
    let done = encode(&part, s, format, tags).and_then(|_| Ok(std::fs::rename(&part, path)?));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done.with_context(|| format!("{} could not be written", files::show(path)))
}
fn encode(path: &Path, s: &Sound, format: Format, tags: &[(String, String)]) -> Result<()> {
    if let Format::Wav(w) = format {
        return wav::write(path, &s.frames, s.rate, s.channels, w);
    }
    let kbps = |k: u32| format!("{k}k");
    let coder: Vec<String> = match format {
        Format::Flac => vec!["-c:a".into(), "flac".into(), "-sample_fmt".into(), "s32".into(), "-bits_per_raw_sample".into(), "24".into()],
        Format::Mp3(k) => vec!["-c:a".into(), "libmp3lame".into(), "-b:a".into(), kbps(k)],
        Format::M4a(k) => vec!["-c:a".into(), "aac".into(), "-b:a".into(), kbps(k), "-movflags".into(), "+faststart".into()],
        Format::Opus(k) => vec!["-c:a".into(), "libopus".into(), "-b:a".into(), kbps(k)],
        Format::Ogg(k) => vec!["-c:a".into(), "libvorbis".into(), "-b:a".into(), kbps(k)],
        Format::Wav(_) => unreachable!(),
    };
    let mut cmd = media::ffmpeg();
    cmd.args(["-f", "f32le", "-ar", &s.rate.to_string(), "-ac", &s.channels.to_string(), "-i", "pipe:0"]).args(coder);
    // Opus always runs at 48 kHz.
    if matches!(format, Format::Opus(_)) && s.rate != 48000 {
        cmd.args(["-ar", "48000"]);
    }
    for (k, v) in tags {
        cmd.args(["-metadata", &format!("{k}={v}")]);
    }
    let mut child = cmd
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| problem("no-ffmpeg", "FFmpeg is needed for this format and was not found", "Install FFmpeg and put it on PATH, or save as wav"))?;
    let mut pipe = child.stdin.take().context("Missing encoder pipe")?;
    let mut block = Vec::with_capacity(1 << 19);
    let mut broken = false;
    for part in s.frames.chunks(1 << 16) {
        block.clear();
        for v in part {
            v[..s.channels].iter().for_each(|x| block.extend(x.to_le_bytes()));
        }
        if pipe.write_all(&block).is_err() {
            broken = true;
            break;
        }
    }
    drop(pipe);
    let out = child.wait_with_output()?;
    let log = String::from_utf8_lossy(&out.stderr);
    ensure!(
        out.status.success() && !broken,
        problem("not-written", "FFmpeg reported a mistake", log.trim().lines().last().unwrap_or("The encoder stopped early").to_owned())
    );
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::f64::consts::TAU;
    pub fn sine(hz: f64, rate: u32, seconds: f64, level: f64) -> Vec<Frame> {
        (0..(seconds * rate as f64) as usize).map(|i| [(level * (TAU * hz * i as f64 / rate as f64).sin()) as f32; 2]).collect()
    }
    /// Level of what is left after the ideal signal is taken away, in dB.
    fn error(y: &[Frame], ideal: impl Fn(usize) -> f64) -> f64 {
        let (a, b) = (2000, y.len() - 2000);
        dsp::db((a..b).map(|i| (y[i][0] as f64 - ideal(i)).powi(2)).sum::<f64>() / (b - a) as f64)
    }
    #[test]
    fn resampling_keeps_the_wave_and_rejects_what_would_fold() {
        for (from, to) in [(44100, 48000), (48000, 44100), (96000, 48000), (22050, 48000)] {
            for hz in [997., 9000.] {
                let y = resample(&sine(hz, from, 0.5, 0.5), from, to);
                assert_eq!(y.len(), to as usize / 2);
                let e = error(&y, |i| 0.5 * (TAU * hz * i as f64 / to as f64).sin());
                assert!(e < -95., "{from} to {to} at {hz}: {e}");
            }
        }
        let y = resample(&sine(23500., 48000, 0.5, 0.5), 48000, 44100);
        assert!(dsp::db(power(&y[2000..20000])) < -90., "{}", dsp::db(power(&y[2000..20000])));
        let y = resample(&sine(19500., 48000, 0.5, 0.5), 48000, 44100);
        assert!((dsp::db(power(&y[2000..20000])) + 9.03).abs() < 0.1);
    }
    #[test]
    fn a_faster_tape_plays_higher() {
        let y = read_at_speed(&sine(1000., 48000, 0.5, 0.5), 1.5, 16000);
        let e = error(&y, |i| 0.5 * (TAU * 1500. * i as f64 / 48000.).sin());
        assert!(e < -90., "{e}");
    }
    #[test]
    fn adding_outside_the_range_is_harmless() {
        let mut x = vec![[0f32; 2]; 4];
        add(&mut x, &[[1., 1.]; 3], -2, 1.);
        add(&mut x, &[[1., 1.]; 3], 3, 0.5);
        add(&mut x, &[[1., 1.]; 3], 9, 1.);
        assert_eq!(x, [[1.; 2], [0.; 2], [0.; 2], [0.5; 2]]);
    }
}
