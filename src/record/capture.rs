//! The microphone and the headphones. The callbacks of the sound system only
//! copy numbers: they never wait, write files or ask for memory.
use super::{Cue, Playback, Source, Wish};
use crate::{
    audio::Sound,
    dsp::{self, Frame},
    problem,
};
use anyhow::{Context, Result, bail, ensure};
use cpal::{
    Device, FromSample, Sample, SampleFormat, SizedSample, StreamInstant, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use crossbeam_queue::ArrayQueue;
use serde_json::{Value, json};
use std::{
    f32::consts::{PI, TAU},
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{
            AtomicBool, AtomicU64, AtomicUsize,
            Ordering::{Acquire, Release},
        },
    },
    time::{Duration, Instant},
};

/// Run a function for whatever sample format a device wants.
macro_rules! for_format {
    ($format:expr, $f:ident($($a:expr),*)) => {
        match $format {
            SampleFormat::F32 => $f::<f32>($($a),*),
            SampleFormat::F64 => $f::<f64>($($a),*),
            SampleFormat::I8 => $f::<i8>($($a),*),
            SampleFormat::I16 => $f::<i16>($($a),*),
            SampleFormat::I24 => $f::<cpal::I24>($($a),*),
            SampleFormat::I32 => $f::<i32>($($a),*),
            SampleFormat::I64 => $f::<i64>($($a),*),
            SampleFormat::U8 => $f::<u8>($($a),*),
            SampleFormat::U16 => $f::<u16>($($a),*),
            SampleFormat::U24 => $f::<cpal::U24>($($a),*),
            SampleFormat::U32 => $f::<u32>($($a),*),
            SampleFormat::U64 => $f::<u64>($($a),*),
            other => Err(problem("no-device", format!("The device uses the unknown format {other}"), "Choose another device")),
        }
    };
}

fn id(d: &Device) -> String {
    d.id().map(|i| i.to_string()).unwrap_or_default()
}
/// The full name, because several inputs are often all called "Microphone".
fn name(d: &Device) -> String {
    let Ok(n) = d.description() else { return id(d) };
    let short = n.name().trim();
    let long = n.extended().iter().map(|e| e.trim()).find(|e| e.starts_with(short) && e.len() > short.len());
    let maker = n.driver().or(n.manufacturer()).filter(|m| !short.contains(m));
    long.map(str::to_owned).or(maker.map(|m| format!("{short} ({m})"))).unwrap_or_else(|| short.to_owned())
}
/// All inputs. Asking for them does not switch any of them on.
pub fn devices() -> Result<Value> {
    let host = cpal::default_host();
    let usual = host.default_input_device().map(|d| id(&d));
    let mut list = Vec::new();
    for d in host.input_devices().context("The sound system does not answer")? {
        let mut o = json!({"name": name(&d), "id": id(&d)});
        if usual.as_deref() == o["id"].as_str() {
            o["usual"] = json!(true);
        }
        match d.default_input_config() {
            Ok(c) => (o["sampleRate"], o["channels"]) = (json!(c.sample_rate()), json!(c.channels())),
            Err(e) => o["problem"] = json!(e.to_string()),
        }
        list.push(o);
    }
    list.sort_by_key(|o| o["usual"] != true);
    Ok(json!({"inputs": list, "headphones": host.default_output_device().map(|d| name(&d))}))
}
/// The input with this name, a unique part of it, or its id.
fn find(wanted: Option<&str>) -> Result<Device> {
    let host = cpal::default_host();
    let Some(w) = wanted.filter(|w| !w.is_empty()) else {
        return host.default_input_device().ok_or_else(|| problem("no-device", "There is no microphone", "Connect one and look at record_devices"));
    };
    let mut all: Vec<Device> = host.input_devices()?.collect();
    let low = w.to_lowercase();
    let tests: [&dyn Fn(&Device) -> bool; 3] = [&|d| id(d) == w, &|d| name(d).to_lowercase() == low, &|d| name(d).to_lowercase().contains(&low)];
    for t in tests {
        let hits: Vec<usize> = (0..all.len()).filter(|i| t(&all[*i])).collect();
        match hits[..] {
            [] => {}
            [i] => return Ok(all.swap_remove(i)),
            _ => return Err(problem("no-device", format!("Several inputs are called {w}"), "Use the id from record_devices")),
        }
    }
    let names: Vec<String> = all.iter().map(name).collect();
    Err(problem(
        "no-device",
        format!("There is no input called {w}"),
        if names.is_empty() { "No microphone is connected".into() } else { format!("There are {}", names.join(", ")) },
    ))
}

/// Between the callback and the writer. When it runs full the take ends there,
/// because a hidden gap would be worse than a short take.
struct Pipe {
    values: ArrayQueue<f32>,
    full: AtomicBool,
    /// Buffers whose time stamps do not follow each other.
    jumps: AtomicUsize,
    failure: OnceLock<String>,
    first: OnceLock<StreamInstant>,
}
impl Pipe {
    fn new(size: usize) -> Self {
        Self { values: ArrayQueue::new(size), full: AtomicBool::new(false), jumps: AtomicUsize::new(0), failure: OnceLock::new(), first: OnceLock::new() }
    }
    fn push<T: Sample>(&self, data: &[T])
    where
        f32: FromSample<T>,
    {
        if self.full.load(Acquire) {
            return;
        }
        if data.len() > self.values.capacity() - self.values.len() {
            self.full.store(true, Release);
            return;
        }
        for v in data {
            // Nobody else adds values, so there is still room.
            let _ = self.values.push(v.to_sample::<f32>());
        }
    }
}
fn input<T: SizedSample>(d: &Device, c: &SupportedStreamConfig, pipe: &Arc<Pipe>) -> Result<cpal::Stream>
where
    f32: FromSample<T>,
{
    let (pipe, failed) = (pipe.clone(), pipe.clone());
    let per_second = c.sample_rate() as f64 * c.channels() as f64;
    let mut last: Option<(StreamInstant, usize)> = None;
    let heard = move |data: &[T], info: &cpal::InputCallbackInfo| {
        let now = info.timestamp().capture;
        let _ = pipe.first.set(now);
        if last.is_some_and(|(t, n)| (between(&t, &now) - n as f64 / per_second).abs() > 0.005) {
            pipe.jumps.fetch_add(1, Release);
        }
        last = Some((now, data.len()));
        pipe.push(data);
    };
    Ok(d.build_input_stream::<T, _, _>(&c.config(), heard, move |e| drop(failed.failure.set(e.to_string())), None)?)
}
/// Seconds from one moment to another, negative when the second is earlier.
fn between(a: &StreamInstant, b: &StreamInstant) -> f64 {
    match b.duration_since(a) {
        Some(d) => d.as_secs_f64(),
        None => -a.duration_since(b).unwrap_or_default().as_secs_f64(),
    }
}

/// What the player tells the writer.
#[derive(Default)]
struct Heard {
    /// Frames sent to the headphones so far.
    at: AtomicU64,
    /// When the first frame after the count-in is heard.
    begins: OnceLock<StreamInstant>,
    failure: OnceLock<String>,
}
struct Player {
    _stream: cpal::Stream,
    heard: Arc<Heard>,
    rate: f64,
    /// Frames of the count-in.
    lead: usize,
    /// Beats of the count-in in frames.
    counts: Vec<usize>,
    name: String,
}
/// Short tones for the beats, higher on the first of a bar.
fn clicks(rate: f32) -> [Vec<f32>; 2] {
    [880., 1320.].map(|hz| (0..(rate * 0.06) as usize).map(|i| i as f32 / rate).map(|t| 0.2 * (TAU * hz * t).sin() * (PI * t / 0.06).sin().powi(2)).collect())
}
fn output<T: SizedSample + FromSample<f32>>(
    d: &Device,
    c: &SupportedStreamConfig,
    sound: Vec<Frame>,
    beats: Vec<(usize, bool)>,
    lead: usize,
    heard: &Arc<Heard>,
) -> Result<cpal::Stream> {
    let (tell, failed) = (heard.clone(), heard.clone());
    let (channels, rate) = (c.channels() as usize, c.sample_rate());
    let tones = clicks(rate as f32);
    let (mut at, mut next) = (0usize, 0usize);
    let play = move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
        let n = out.len() / channels;
        if at <= lead
            && lead < at + n
            && let Some(t) = info.timestamp().playback.add(Duration::from_secs_f64((lead - at) as f64 / rate as f64))
        {
            let _ = tell.begins.set(t);
        }
        for f in out.chunks_exact_mut(channels) {
            let mut v = if at >= lead { sound.get(at - lead).copied().unwrap_or([0.; 2]) } else { [0.; 2] };
            while beats.get(next).is_some_and(|b| b.0 + tones[0].len() <= at) {
                next += 1;
            }
            if let Some((start, strong)) = beats.get(next)
                && at >= *start
            {
                let t = tones[*strong as usize][at - start];
                v = [v[0] + t, v[1] + t];
            }
            for (k, o) in f.iter_mut().enumerate() {
                *o = T::from_sample(match (channels, k) {
                    (1, _) => 0.5 * (v[0] + v[1]),
                    (_, 0 | 1) => v[k],
                    _ => 0.,
                });
            }
            at += 1;
        }
        tell.at.store(at as u64, Release);
    };
    Ok(d.build_output_stream::<T, _, _>(&c.config(), play, move |e| drop(failed.failure.set(e.to_string())), None)?)
}
impl Player {
    fn new(p: &Playback) -> Result<Self> {
        let d = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| problem("no-device", "There are no headphones or loudspeakers for the backing", "Connect some, or record without a backing and a click"))?;
        let c = d.default_output_config().context("The headphones do not answer")?;
        let rate = c.sample_rate();
        let place = |s: f64| (s * rate as f64).round() as usize;
        let mut sound = match &p.file {
            Some(f) => Sound::open(Path::new(f), Some(rate))?.1.frames,
            None => Vec::new(),
        };
        sound.drain(..place(p.from).min(sound.len()));
        let g = dsp::gain(p.gain) as f32;
        let ramp = place(0.005).max(1);
        sound.iter_mut().enumerate().for_each(|(i, v)| *v = v.map(|x| x * g * (i as f32 / ramp as f32).min(1.)));
        let lead = place(p.lead);
        let beats: Vec<(usize, bool)> = p.beats.iter().map(|(t, strong)| (place(t + p.lead), *strong)).collect();
        let counts = beats.iter().map(|b| b.0).filter(|b| *b < lead).collect();
        let heard = Arc::new(Heard::default());
        let stream = for_format!(c.sample_format(), output(&d, &c, sound, beats, lead, &heard))?;
        Ok(Self { _stream: stream, heard, rate: rate as f64, lead, counts, name: name(&d) })
    }
}

/// A microphone that is switched on, together with the backing.
pub struct Live {
    stream: Option<cpal::Stream>,
    pipe: Arc<Pipe>,
    config: SupportedStreamConfig,
    name: String,
    player: Option<Player>,
    last: Instant,
}
impl Live {
    pub fn open(w: &Wish) -> Result<Self> {
        let d = find(w.device.as_deref())?;
        let config = d.default_input_config().map_err(|e| {
            problem(
                "no-device",
                format!("{} does not answer: {e}", name(&d)),
                "Check that it is connected and that programs may use the microphone in the privacy settings of the system",
            )
        })?;
        // Load everything slow before anything runs.
        let player = w.playback.as_ref().map(Player::new).transpose()?;
        let pipe = Arc::new(Pipe::new(config.sample_rate() as usize * config.channels() as usize * 5));
        let stream = for_format!(config.sample_format(), input(&d, &config, &pipe))?;
        stream.play().context("The microphone cannot be switched on")?;
        if let Some(p) = &player {
            p._stream.play().context("The headphones cannot be switched on")?;
        }
        Ok(Self { stream: Some(stream), pipe, config, name: name(&d), player, last: Instant::now() })
    }
}
impl Source for Live {
    fn rate(&self) -> u32 {
        self.config.sample_rate()
    }
    fn channels(&self) -> usize {
        self.config.channels() as usize
    }
    fn about(&self) -> Value {
        let mut o = json!({"name": self.name, "sampleRate": self.rate(), "channels": self.channels()});
        if let Some(p) = &self.player {
            o["headphones"] = json!(p.name);
        }
        o
    }
    fn read(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        while let Some(v) = self.pipe.values.pop() {
            out.push(v);
        }
        if !out.is_empty() {
            self.last = Instant::now();
        }
        if let Some(e) = self.pipe.failure.get().or(self.player.as_ref().and_then(|p| p.heard.failure.get())) {
            bail!("The sound system reports: {e}");
        }
        ensure!(!self.pipe.full.load(Acquire), "The computer was too busy to keep up");
        ensure!(self.last.elapsed() < Duration::from_secs(5), "The microphone sent nothing for five seconds");
        Ok(self.stream.is_some())
    }
    fn close(&mut self) {
        self.stream = None;
    }
    fn cue(&self) -> Cue {
        let Some(p) = &self.player else { return Cue::default() };
        let at = p.heard.at.load(Acquire) as usize;
        let begins = self.pipe.first.get().zip(p.heard.begins.get()).map(|(a, b)| between(a, b));
        Cue { count: p.counts.iter().filter(|c| **c < at).count(), waits: at < p.lead, begins, played: at.saturating_sub(p.lead) as f64 / p.rate }
    }
    fn jumps(&self) -> usize {
        self.pipe.jumps.load(Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_full_pipe_keeps_what_came_before() {
        let p = Pipe::new(3);
        p.push(&[-32768_i16, 0]);
        p.push(&[0.5_f32, 0.6]);
        assert!(p.full.load(Acquire));
        p.push(&[0.2_f32]);
        assert_eq!([p.values.pop(), p.values.pop(), p.values.pop()], [Some(-1.), Some(0.), None]);
    }
    #[test]
    fn moments_have_a_direction() {
        let (a, b) = (StreamInstant::new(10, 900_000_000), StreamInstant::new(12, 150_000_000));
        assert!((between(&a, &b) - 1.25).abs() < 1e-9 && (between(&b, &a) + 1.25).abs() < 1e-9);
    }
    #[test]
    fn an_unknown_microphone_is_never_replaced_by_another() {
        assert!(find(Some("no such microphone, surely")).is_err());
    }
}
