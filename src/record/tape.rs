//! The part of a recording that knows nothing about devices: it writes what
//! comes in, watches the level and notices when the sound is over.
use crate::{
    audio,
    dsp::{self, Frame},
    meter, times, track, wav,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::path::Path;

/// Values from here on count as full scale. Converters rarely reach 1 exactly.
const FULL: f32 = 0.998;
/// Seconds behind one level in the history.
const SLICE: f64 = 0.05;

/// Decibels of an amplitude.
fn level(v: f64) -> f64 {
    dsp::db(v * v)
}

pub struct Tape {
    file: wav::Growing,
    rate: u32,
    /// Channels of the device, and the ones to keep.
    device: usize,
    keep: Vec<usize>,
    /// Values that do not fill a whole frame yet.
    rest: Vec<f32>,
    block: Vec<f32>,
    /// The latest fifth of a second, for the pitch.
    recent: Vec<Frame>,
    /// Highest value since the last look, and of the whole take.
    peak: f32,
    top: f32,
    /// Times the input stayed at full scale, and for how many values it does so now.
    clipped: usize,
    full: Vec<usize>,
    /// Level of every slice in dB, and the one being filled.
    levels: Vec<f32>,
    slice: (f64, usize),
    settled: u64,
}
impl Tape {
    pub fn new(path: &Path, rate: u32, device: usize, keep: Vec<usize>) -> Result<Self> {
        let file = wav::Growing::create(path, rate, keep.len())?;
        let full = vec![0; keep.len()];
        Ok(Self {
            file,
            rate,
            device,
            keep,
            rest: Vec::new(),
            block: Vec::new(),
            recent: Vec::new(),
            peak: 0.,
            top: 0.,
            clipped: 0,
            full,
            levels: Vec::new(),
            slice: (0., 0),
            settled: 0,
        })
    }
    /// Take the values of all device channels, one after the other.
    pub fn push(&mut self, values: &[f32]) -> Result<()> {
        self.rest.extend(values);
        let whole = self.rest.len() / self.device * self.device;
        let long = (SLICE * self.rate as f64) as usize;
        self.block.clear();
        for f in self.rest[..whole].chunks_exact(self.device) {
            let mut power = 0f64;
            for (i, c) in self.keep.iter().enumerate() {
                // A device may deliver nonsense, a file must not contain it.
                let v = if f[*c].is_finite() { f[*c] } else { 0. };
                self.block.push(v);
                self.peak = self.peak.max(v.abs());
                power += (v as f64).powi(2);
                self.full[i] = if v.abs() >= FULL { self.full[i] + 1 } else { 0 };
                self.clipped += usize::from(self.full[i] == 3);
            }
            self.slice.0 += power / self.keep.len() as f64;
            self.slice.1 += 1;
            if self.slice.1 == long {
                self.levels.push(dsp::db(self.slice.0 / long as f64) as f32);
                self.slice = (0., 0);
            }
        }
        self.rest.drain(..whole);
        self.top = self.top.max(self.peak);
        self.file.push(&self.block)?;
        let n = self.keep.len();
        self.recent.extend(self.block.chunks_exact(n).map(|v| [v[0], v[n.min(2) - 1]]));
        let extra = self.recent.len().saturating_sub(self.rate as usize / 5);
        self.recent.drain(..extra);
        if self.file.frames() - self.settled > self.rate as u64 {
            self.settled = self.file.frames();
            self.file.settle()?;
        }
        Ok(())
    }
    pub fn seconds(&self) -> f64 {
        self.file.frames() as f64 / self.rate as f64
    }
    /// What a meter shows now. Starts the next look.
    pub fn look(&mut self) -> Value {
        let rows = if self.peak > 0.003 { track::follow(&self.recent, self.rate, 60., 1200.) } else { Vec::new() };
        let sung: Vec<f32> = rows.iter().filter(|r| r.sure > 0.8).map(|r| r.midi() as f32).filter(|m| m.is_finite()).collect();
        let mut o = json!({"seconds": dsp::r(self.seconds(), 2), "peak": dsp::r(level(self.peak as f64), 1), "highest": dsp::r(level(self.top as f64), 1)});
        self.peak = 0.;
        if self.clipped > 0 {
            o["clipped"] = json!(self.clipped);
        }
        if sung.len() * 2 > rows.len() && sung.len() > 8 {
            o["pitch"] = json!(dsp::note_name(dsp::median(&sung).round() as i32));
        }
        o
    }
    /// Whether something was played or sung and nothing followed for a while.
    pub fn over(&self, silence: f64) -> bool {
        let last = (silence / SLICE).round() as usize;
        if self.levels.len() < last + 10 {
            return false;
        }
        let floor = dsp::percentile(&self.levels, 0.1) as f32;
        let loudest = self.levels.iter().copied().fold(-120f32, f32::max);
        let limit = (floor + 12.).max(loudest - 35.).max(-60.);
        let heard = |v: &[f32]| v.iter().filter(|l| **l > limit).count();
        let (before, after) = self.levels.split_at(self.levels.len() - last);
        // A click or a creaking chair is not a performance, nor is it the next line.
        heard(before) >= 10 && heard(after) <= 1
    }
    /// Close the file. Tells how often the input was at its limit.
    pub fn finish(self) -> Result<usize> {
        self.file.finish()?;
        Ok(self.clipped)
    }
}

/// Numbers and advice about a finished take. `short` fits into one line.
pub fn judge(path: &Path, clipped: usize) -> Result<Value> {
    let (_, s) = audio::Sound::open(path, None)?;
    let mut o = json!({"levels": meter::summary(&s.frames, s.rate, s.channels)});
    let slices: Vec<f32> = s.frames.chunks((SLICE * s.rate as f64) as usize).map(|c| dsp::db(audio::power(c)) as f32).collect();
    let peak = level(audio::peak(&s.frames));
    o["levels"]["peak"] = dsp::r(peak, 1);
    // The quietest tenth of a take with pauses is the noise of the room.
    o["levels"]["quietest"] = dsp::r(dsp::percentile(&slices, 0.1), 1);
    let up = (-10. - peak).round();
    let (short, long) = if peak < -65. {
        ("no sound came in", "Nothing was heard. Check that the microphone is connected, not muted, and the one that was chosen".to_owned())
    } else if clipped > 0 || peak > -0.05 {
        (
            "too loud, turn the input down",
            format!("The input was at its limit {} and is distorted there. Turn it down by about 10 dB and record again", times(clipped.max(1))),
        )
    } else if peak > -3. {
        ("loud, but not distorted", "Very loud, but not distorted. Turn the input down by a few dB for the next take".to_owned())
    } else if peak < -30. {
        (
            "very quiet, come closer",
            format!("Very quiet. Come closer or turn the input up by about {up:.0} dB. It can still be raised afterwards, together with its noise"),
        )
    } else {
        ("good level", "Good level".to_owned())
    };
    (o["short"], o["advice"]) = (json!(short), json!(long));
    if clipped > 0 {
        o["clipped"] = json!(clipped);
    }
    if s.channels == 2 {
        let side = |c: usize| dsp::db(s.frames.iter().map(|v| (v[c] as f64).powi(2)).sum::<f64>() / s.frames.len().max(1) as f64);
        let (l, r) = (side(0), side(1));
        if (l - r).abs() > 40. && l.max(r) > -65. {
            let n = if l > r { 1 } else { 2 };
            o["warnings"] = json!([format!("Only input {n} carries sound. Record it alone with inputs={n}, or use the effect gain channel=... to fill both sides")]);
        }
    }
    Ok(o)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn sine(hz: f64, seconds: f64, level: f64) -> Vec<f32> {
        (0..(seconds * 48000.) as usize).map(|i| (level * (std::f64::consts::TAU * hz * i as f64 / 48000.).sin()) as f32).collect()
    }
    #[test]
    fn chosen_inputs_are_kept_and_measured() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("t.wav");
        // Four inputs, of which the third carries a tone.
        let tone = sine(220., 1., 0.5);
        let mut t = Tape::new(&p, 48000, 4, vec![2])?;
        let all: Vec<f32> = tone.iter().flat_map(|v| [0.9, -0.9, *v, f32::NAN]).collect();
        // Parts of any length, even broken frames.
        for part in all.chunks(1777) {
            t.push(part)?;
        }
        let o = t.look();
        assert!(o["pitch"] == "A3" && (o["peak"].as_f64().unwrap() + 6.).abs() < 0.1 && o["seconds"] == 1., "{o}");
        assert_eq!(t.look()["peak"], -120.);
        t.finish()?;
        let (_, s) = audio::Sound::open(&p, None)?;
        assert!(s.channels == 1 && s.frames.len() == 48000 && s.frames.iter().zip(&tone).all(|(a, b)| a[0] == *b));
        assert_eq!(judge(&p, 0)?["short"], "good level");
        Ok(())
    }
    #[test]
    fn a_pause_ends_a_take_only_after_a_performance() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut t = Tape::new(&dir.path().join("t.wav"), 48000, 1, vec![0])?;
        let mut d = crate::filter::Dice::new(5);
        let mut room = |s: f64, v: Vec<f32>| -> Vec<f32> { (0..(s * 48000.) as usize).map(|i| v.get(i).copied().unwrap_or(0.) + d.normal() as f32 * 0.001).collect() };
        t.push(&room(6., vec![]))?;
        assert!(!t.over(2.));
        t.push(&room(3., sine(300., 3., 0.2)))?;
        assert!(!t.over(2.));
        t.push(&room(1.5, vec![]))?;
        assert!(!t.over(2.));
        t.push(&room(1., sine(300., 1., 0.05)))?;
        t.push(&room(1.9, vec![]))?;
        assert!(!t.over(2.));
        t.push(&room(0.2, vec![]))?;
        assert!(t.over(2.));
        Ok(())
    }
    #[test]
    fn a_take_that_is_too_loud_or_empty_is_named() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let make = |name: &str, x: Vec<f32>| -> Result<Value> {
            let p = dir.path().join(name);
            let mut t = Tape::new(&p, 48000, 2, vec![0, 1])?;
            t.push(&x)?;
            judge(&p, t.finish()?)
        };
        let both = |x: Vec<f32>, l: f32, r: f32| -> Vec<f32> { x.iter().flat_map(|v| [(v * l).clamp(-1., 1.), (v * r).clamp(-1., 1.)]).collect() };
        let o = make("loud.wav", both(sine(100., 0.5, 1.), 1.5, 1.5))?;
        assert!(o["clipped"] == 200 && o["short"].as_str().unwrap().starts_with("too loud"), "{o}");
        assert_eq!(make("none.wav", vec![0.; 48000])?["short"], "no sound came in");
        assert!(make("quiet.wav", both(sine(100., 0.5, 0.01), 1., 1.))?["advice"].as_str().unwrap().contains("by about 30 dB"));
        let o = make("left.wav", both(sine(100., 0.5, 0.3), 1., 0.))?;
        assert!(o["warnings"][0].as_str().unwrap().contains("Only input 1"), "{o}");
        Ok(())
    }
}
