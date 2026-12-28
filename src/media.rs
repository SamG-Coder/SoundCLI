//! Probe and decode media without altering it. FFmpeg does the reading, may
//! only open local files, and hands over samples through a pipe.
use crate::{audio, command, dsp::Frame, files, problem, wav};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fs::File,
    io::{Read, Write},
    path::Path,
    process::Stdio,
};

/// Keep decoded audio in memory up to this many bytes, then use a scratch file.
const MEMORY: usize = 640 << 20;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioInfo {
    pub index: u64,
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub layout: Option<String>,
    pub start: f64,
    pub duration: Option<f64>,
    pub bit_rate: Option<f64>,
    pub bits: Option<u32>,
    pub lossy: bool,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoInfo {
    #[serde(default)]
    pub index: u64,
    #[serde(default)]
    pub rotation: f64,
    #[serde(default)]
    pub pixel_aspect: Option<String>,
    #[serde(default)]
    pub nominal_rate: f64,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
    pub start: f64,
    pub duration: Option<f64>,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub container: String,
    pub duration: Option<f64>,
    pub audio: Option<AudioInfo>,
    pub video: Option<VideoInfo>,
    /// Title, artist and other words stored in the file.
    #[serde(skip_serializing_if = "Value::is_null")]
    pub tags: Value,
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok()).filter(|n| n.is_finite())
}
fn ratio(v: &Value) -> Option<f64> {
    let (a, b) = v.as_str()?.split_once('/')?;
    let r = a.parse::<f64>().ok()? / b.parse::<f64>().ok()?;
    (r.is_finite() && r > 0.).then_some(r)
}
fn word(v: &Value) -> Option<String> {
    v.as_str().filter(|s| *s != "unknown").map(str::to_owned)
}
pub fn missing(e: std::io::Error, name: &str) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        return problem("no-ffmpeg", format!("{name} was not found"), "Install FFmpeg and put it on PATH. Plain WAV files work without it");
    }
    anyhow::Error::new(e).context(format!("Start {name}"))
}
/// What a plain WAV header says, so such files need no other program.
fn plain(path: &Path) -> Result<Option<Info>> {
    let Some(h) = wav::header(path)?.filter(|h| h.channels <= 2 && h.frames > 0) else { return Ok(None) };
    let seconds = h.frames as f64 / h.rate as f64;
    let audio = AudioInfo {
        index: 0,
        codec: format!("pcm_{}{}le", if h.float { "f" } else { "s" }, h.bits),
        sample_rate: h.rate,
        channels: h.channels as u32,
        layout: Some(if h.channels == 1 { "mono" } else { "stereo" }.into()),
        start: 0.,
        duration: Some(seconds),
        bit_rate: Some(h.rate as f64 * h.channels as f64 * h.bits as f64),
        bits: Some(h.bits as u32),
        lossy: false,
    };
    Ok(Some(Info { container: "wav".into(), duration: Some(seconds), audio: Some(audio), video: None, tags: Value::Null }))
}
/// Apply to each input separately. FFmpeg resets input options at each -i.
pub(crate) const LOCAL: [&str; 2] = ["-protocol_whitelist", "file,pipe"];
pub(crate) fn ffmpeg() -> std::process::Command {
    let mut ff = command("ffmpeg");
    ff.args(["-nostdin", "-v", "error", "-n"]).args(LOCAL);
    ff
}
/// Read what a file with sound holds.
pub fn probe(path: &Path) -> Result<Info> {
    let info = look(path)?;
    ensure!(info.audio.is_some(), problem("no-sound", format!("{} holds no sound", files::show(path)), "Choose a file with an audio stream"));
    Ok(info)
}
/// Read what a file holds, sound or not.
pub fn look(path: &Path) -> Result<Info> {
    files::check_input(path)?;
    if let Some(info) = plain(path)? {
        return Ok(info);
    }
    let out = command("ffprobe")
        .args(LOCAL)
        .args(["-v", "error", "-show_streams", "-show_format", "-of", "json", "-i"])
        .arg(path)
        .output()
        .map_err(|e| missing(e, "ffprobe"))?;
    ensure!(
        out.status.success(),
        problem(
            "unreadable",
            format!("{} cannot be read as sound", files::show(path)),
            String::from_utf8_lossy(&out.stderr).trim().lines().last().unwrap_or("The file may be damaged").to_owned()
        )
    );
    let doc: Value = serde_json::from_slice(&out.stdout)?;
    let streams = doc["streams"].as_array().context("No media streams")?;
    let audio = streams
        .iter()
        .find(|s| s["codec_type"] == "audio")
        .map(|s| -> Result<_> {
            let codec = word(&s["codec_name"]).context("Unknown audio codec")?;
            Ok(AudioInfo {
                index: s["index"].as_u64().unwrap_or(0),
                lossy: !(codec.starts_with("pcm") || matches!(codec.as_str(), "flac" | "alac")),
                bits: number(&s["bits_per_raw_sample"]).or_else(|| number(&s["bits_per_sample"])).filter(|b| *b > 0.).map(|b| b as u32),
                codec,
                sample_rate: number(&s["sample_rate"]).context("Unknown sample rate")? as u32,
                channels: s["channels"].as_u64().context("Unknown channel count")? as u32,
                layout: word(&s["channel_layout"]),
                start: number(&s["start_time"]).unwrap_or(0.),
                duration: number(&s["duration"]),
                bit_rate: number(&s["bit_rate"]),
            })
        })
        .transpose()?;
    let video = streams.iter().find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1).map(|s| VideoInfo {
        index: s["index"].as_u64().unwrap_or(0),
        nominal_rate: ratio(&s["r_frame_rate"]).unwrap_or(0.),
        rotation: s["side_data_list"]
            .as_array()
            .and_then(|items| items.iter().find_map(|x| number(&x["rotation"])))
            .or_else(|| number(&s["tags"]["rotate"]))
            .unwrap_or(0.),
        pixel_aspect: word(&s["sample_aspect_ratio"]),
        codec: word(&s["codec_name"]).unwrap_or_default(),
        width: s["width"].as_u64().unwrap_or(0) as u32,
        height: s["height"].as_u64().unwrap_or(0) as u32,
        frame_rate: ratio(&s["avg_frame_rate"]).or_else(|| ratio(&s["r_frame_rate"])).unwrap_or(0.),
        start: number(&s["start_time"]).unwrap_or(0.),
        duration: number(&s["duration"]),
    });
    Ok(Info {
        container: word(&doc["format"]["format_name"]).unwrap_or_default(),
        duration: number(&doc["format"]["duration"]),
        audio,
        video,
        tags: doc["format"]["tags"].clone(),
    })
}

enum Store {
    Memory(Vec<f32>),
    Disk(File, #[allow(dead_code)] tempfile::TempPath),
}
/// Decoded samples as stereo pairs. A mono source repeats its only channel and
/// keeps `channels` at one so loudness and stereo tests treat it correctly.
pub struct Pcm {
    store: Store,
    pub rate: u32,
    pub channels: usize,
    pub frames: usize,
    pub note: Option<String>,
}
impl Pcm {
    pub fn from_frames(v: Vec<Frame>, rate: u32, channels: usize) -> Self {
        let frames = v.len();
        Self { store: Store::Memory(v.into_flattened()), rate, channels, frames, note: None }
    }
    pub fn seconds(&self) -> f64 {
        self.frames as f64 / self.rate as f64
    }
    /// Samples start..start+len. Anything outside the recording reads as zero.
    pub fn read(&self, start: isize, len: usize) -> Result<Cow<'_, [Frame]>> {
        let a = start.max(0) as usize;
        let b = (start + len as isize).clamp(0, self.frames as isize) as usize;
        if let Store::Memory(v) = &self.store
            && start >= 0
            && start as usize + len <= self.frames
        {
            return Ok(Cow::Borrowed(&v.as_chunks::<2>().0[a..a + len]));
        }
        let mut out = vec![[0f32; 2]; len];
        if b <= a {
            return Ok(Cow::Owned(out));
        }
        let at = (a as isize - start) as usize;
        match &self.store {
            Store::Memory(v) => {
                out[at..at + b - a].copy_from_slice(&v.as_chunks::<2>().0[a..b]);
            }
            Store::Disk(file, _) => {
                let mut raw = vec![0u8; (b - a) * 8];
                read_at(file, &mut raw, a as u64 * 8)?;
                for (s, d) in raw.chunks_exact(8).zip(&mut out[at..]) {
                    *d = [f32::from_le_bytes([s[0], s[1], s[2], s[3]]), f32::from_le_bytes([s[4], s[5], s[6], s[7]])];
                }
            }
        }
        Ok(Cow::Owned(out))
    }
    pub fn mono(&self, start: isize, len: usize) -> Result<Vec<f32>> {
        Ok(self.read(start, len)?.iter().map(|s| 0.5 * (s[0] + s[1])).collect())
    }
    /// Everything as frames, without a copy when it is already in memory.
    pub fn into_frames(self) -> Result<Vec<Frame>> {
        let n = self.frames;
        Ok(self.read(0, n)?.into_owned())
    }
}
#[cfg(windows)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> Result<()> {
    use std::os::windows::fs::FileExt;
    let mut done = 0;
    while done < buf.len() {
        let n = file.seek_read(&mut buf[done..], offset + done as u64)?;
        ensure!(n > 0, "Scratch audio ended early");
        done += n;
    }
    Ok(())
}
#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> Result<()> {
    use std::os::unix::fs::FileExt;
    Ok(file.read_exact_at(buf, offset)?)
}

#[derive(Clone, Default)]
pub struct Decode {
    /// Resample to this rate. None keeps the native clock and exact samples.
    pub rate: Option<u32>,
    /// First sample and sample count at the output rate.
    pub range: Option<(u64, u64)>,
    /// Allow rates that do not hold whole 10 ms frames, for editing.
    pub any_rate: bool,
}
/// Decode the first audio stream to float PCM. WAV files are read directly,
/// anything else comes through a pipe from FFmpeg.
pub fn decode(path: &Path, info: &AudioInfo, opt: &Decode) -> Result<Pcm> {
    if let Some(h) = wav::header(path)?.filter(|h| h.channels <= 2 && h.frames * 8 <= MEMORY as u64) {
        let rate = opt.rate.unwrap_or(if opt.any_rate || h.rate.is_multiple_of(100) { h.rate } else { 48000 });
        let mut x = wav::frames(path, &h, 0, u64::MAX)?;
        ensure!(!x.is_empty(), problem("unreadable", format!("{} is empty", files::show(path)), "Choose a file with sound in it"));
        let mut note = None;
        if rate != h.rate {
            x = audio::resample(&x, h.rate, rate);
            note = opt.rate.is_none().then(|| format!("Resampled from {} Hz so each 10 ms frame holds whole samples", h.rate));
        }
        if let Some((a, n)) = opt.range {
            let a = (a as usize).min(x.len());
            x = x[a..(a + n as usize).min(x.len())].to_vec();
        }
        let mut pcm = Pcm::from_frames(x, rate, h.channels as usize);
        pcm.note = note;
        return Ok(pcm);
    }
    let mut note = None;
    // The analysis works in frames of 10 ms, which need whole samples.
    let rate = opt.rate.unwrap_or_else(|| {
        if opt.any_rate || info.sample_rate.is_multiple_of(100) {
            info.sample_rate
        } else {
            note = Some(format!("Resampled from {} Hz so each 10 ms frame holds whole samples", info.sample_rate));
            48000
        }
    });
    let channels = info.channels.min(2) as usize;
    if info.channels > 2 {
        note = Some(format!("{} channels folded to stereo by FFmpeg", info.channels));
    }
    let mut filters = Vec::new();
    if rate != info.sample_rate {
        filters.push(format!("aresample={rate}"));
    }
    if let Some((a, n)) = opt.range {
        filters.push(format!("atrim=start_sample={a}:end_sample={}", a + n));
    }
    let mut cmd = ffmpeg();
    cmd.arg("-i").arg(path).args(["-map", &format!("0:{}", info.index), "-vn"]);
    if !filters.is_empty() {
        cmd.args(["-af", &filters.join(",")]);
    }
    cmd.args(["-ac", &channels.to_string(), "-c:a", "pcm_f32le"]).args(["-f", "f32le", "pipe:1"]).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| missing(e, "ffmpeg"))?;
    let mut pipe = child.stdout.take().context("Missing PCM pipe")?;
    let mut errors = child.stderr.take().context("Missing decoder log")?;
    let log = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = errors.read_to_string(&mut s);
        s
    });
    let mut memory: Vec<f32> = Vec::new();
    let mut disk: Option<tempfile::NamedTempFile> = None;
    let mut written = 0usize;
    let mut block = vec![0u8; 1 << 20];
    let mut fill = 0;
    loop {
        let n = pipe.read(&mut block[fill..])?;
        fill += n;
        let whole = fill - fill % (4 * channels);
        if n > 0 && whole == 0 {
            continue;
        }
        let samples = block[..whole].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let mut part: Vec<f32> = if channels == 1 { samples.flat_map(|x| [x, x]).collect() } else { samples.collect() };
        if let Some(bad) = part.iter().position(|v| !v.is_finite()) {
            bail!("Non-finite sample at {:.3} s", (written + bad / 2) as f64 / rate as f64);
        }
        written += part.len() / 2;
        if disk.is_none() && (memory.len() + part.len()) * 4 > MEMORY {
            let mut f = tempfile::Builder::new().prefix(".pcm-").tempfile_in(files::folder(files::CACHE)?)?;
            f.write_all(&bytes(&memory))?;
            memory = Vec::new();
            disk = Some(f);
        }
        match &mut disk {
            Some(f) => f.write_all(&bytes(&part))?,
            None => memory.append(&mut part),
        }
        block.copy_within(whole..fill, 0);
        fill -= whole;
        if n == 0 {
            break;
        }
    }
    let status = child.wait()?;
    let log = log.join().unwrap_or_default();
    ensure!(
        status.success() && written > 0,
        problem("unreadable", format!("The sound in {} cannot be decoded", files::show(path)), log.trim().lines().last().unwrap_or("The file may be damaged").to_owned())
    );
    if !log.trim().is_empty() {
        note = Some(format!("The decoder reported: {}", log.trim().lines().next().unwrap_or_default()));
    }
    let store = match disk {
        Some(f) => {
            let (file, path) = f.into_parts();
            Store::Disk(file, path)
        }
        None => Store::Memory(memory),
    };
    Ok(Pcm { store, rate, channels, frames: written, note })
}
fn bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

pub fn open(path: &Path, rate: Option<u32>) -> Result<(Info, Pcm)> {
    let info = probe(path)?;
    let audio = info.audio.as_ref().context("No audio stream")?;
    let pcm = decode(path, audio, &Decode { rate, ..Default::default() })?;
    Ok((info, pcm))
}
pub fn save_wav(path: &Path, v: &[Frame], rate: u32) -> Result<()> {
    wav::write(path, v, rate, 2, wav::Width::Bits24)
}
pub fn describe(path: &Path) -> Value {
    json!({"file": path.file_name().map(|n| n.to_string_lossy().into_owned()), "path": files::show(path)})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_outside_the_recording_are_silent() -> Result<()> {
        let v: Vec<Frame> = (0..100).map(|i| [i as f32, -(i as f32)]).collect();
        let p = Pcm::from_frames(v, 48000, 2);
        assert_eq!(p.read(-2, 4)?[..], [[0., 0.], [0., 0.], [0., 0.], [1., -1.]]);
        assert_eq!(p.read(98, 4)?[1], [99., -99.]);
        assert_eq!(p.read(98, 4)?[2], [0., 0.]);
        assert_eq!(p.read(500, 3)?.len(), 3);
        assert_eq!(p.read(10, 2)?[0], [10., -10.]);
        Ok(())
    }

    #[test]
    fn decoding_keeps_exact_samples_and_marks_mono() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("mono.wav");
        let x: Vec<Frame> = (0..44100).map(|i| [(i as f32 * 0.01).sin() * 0.3; 2]).collect();
        wav::write(&file, &x, 44100, 1, wav::Width::Float)?;
        let (info, pcm) = open(&file, None)?;
        assert_eq!((pcm.rate, pcm.channels, pcm.frames), (44100, 1, 44100));
        assert!(!info.audio.unwrap().lossy);
        assert_eq!(pcm.read(1234, 1)?[0], [(1234f32 * 0.01).sin() * 0.3; 2]);
        Ok(())
    }
}
