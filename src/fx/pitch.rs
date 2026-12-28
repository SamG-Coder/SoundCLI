//! Pitch: shifting, correction, harmonies and the vocoder.
use super::{Effect, Job, no_tail};
use crate::{
    audio,
    dsp::{self, Frame},
    filter::{Dice, Follow, Shape, Slope, Svf},
    music::{
        notation,
        theory::{self, Scale},
    },
    param::{Values, choice, curve, data, flag, key, num, text},
    problem,
    stretch::{self, Source},
    track::{self, Row},
};
use anyhow::{Result, ensure};
use rayon::prelude::*;
use serde_json::{Value, json};

pub const LIST: &[Effect] = &[
    Effect {
        name: "pitch",
        group: "pitch",
        about: "Shift the pitch and keep the length",
        params: &[
            curve("semitones", "semitones", -36., 36., 0., "Distance. Decimals are cents. May glide along points"),
            flag("keep-voice", true, "Leave the resonances of a voice in place, so it does not sound like a giant or a dwarf"),
            choice("source", &["music", "voice"], "Finer time steps for a single voice, finer tones for music"),
        ],
        tail: no_tail,
        run: |j, v, x| {
            let c = v.curve("semitones");
            let hop = (track::STEP * j.hz()) as usize;
            let ratio: Vec<f32> = (0..=x.len() / hop + 1).map(|i| 2f64.powf(c.at(i as f64 * track::STEP) / 12.) as f32).collect();
            let tones: Vec<f32> = if v.word("source") == "voice" { track::follow(x, j.rate, 62., 1100.).iter().map(|r| r.hz).collect() } else { Vec::new() };
            *x = stretch::repitch(x, j.rate, &ratio, hop, v.flag("keep-voice"), if tones.is_empty() { Source::Music } else { Source::Voice(&tones) });
            Ok(Value::Null)
        },
    },
    Effect {
        name: "tune",
        group: "pitch",
        about: "Bring a single voice or instrument onto the notes of a key. Vibrato and slides stay unless the speed is very low",
        params: &[
            key("key", "Notes to aim for. Usually the key of the session, otherwise every semitone"),
            num("amount", "", 0., 1., 0.85, "Share of the error to correct"),
            num("speed", "ms", 0., 600., 90., "Time to reach the note. 0 gives the hard effect, 200 is very gentle"),
            num("limit", "semitones", 0.1, 12., 1.5, "Leave anything further away than this"),
        ],
        tail: no_tail,
        run: tune,
    },
    Effect {
        name: "harmonize",
        group: "pitch",
        about: "Add voices that sing along in the key",
        params: &[
            key("key", "Key to stay in. Usually the key of the session"),
            data("steps", "Scale steps from the sung note, one per voice. 2 is a third above, -3 a fourth below, 7 an octave above. Usually [2, 4]"),
            num("level", "dB", -40., 6., -7., "Level of each new voice against the lead"),
            num("spread", "", 0., 1., 0.6, "How far the voices stand to the sides"),
            num("loose", "", 0., 1., 0.4, "Small differences in time and pitch, as between people"),
            flag("only", false, "Return the new voices without the lead"),
        ],
        tail: |_| 0.1,
        run: harmonize,
    },
    Effect {
        name: "vocoder",
        group: "pitch",
        about: "Make an instrument speak: the voice shapes chords or another track",
        params: &[
            text("by", "Track or file that carries the words. Without it the chords below are used"),
            text("notes", "Notes to hold when no track is named, such as \"A2 C3 E3\""),
            num("bands", "", 8., 40., 24., "Fineness"),
            num("hiss", "", 0., 1., 0.4, "Share of noise for clear consonants"),
        ],
        tail: no_tail,
        run: vocoder,
    },
];

fn scale(v: &Values, j: &Job) -> Result<Option<Scale>> {
    v.text("key").map(Scale::parse).transpose().map(|s| s.or_else(|| j.scale.cloned()))
}
/// The note aimed at in every row. A new one needs to be clearly closer.
fn aims(rows: &[Row], scale: &Scale) -> Vec<Option<i32>> {
    let mut out = vec![None; rows.len()];
    for n in track::notes(rows) {
        let aim = scale.nearest(n.pitch);
        out[n.from..n.to].fill(Some(aim));
    }
    out
}
fn cents(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.;
    }
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}
fn tune(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let scale = scale(v, j)?.unwrap_or_else(|| Scale::parse("chromatic").unwrap());
    let rows = track::follow(x, j.rate, 62., 1100.);
    let aim = aims(&rows, &scale);
    let (amount, limit) = (v.num("amount"), v.num("limit"));
    // Only the slow part of the pitch is moved, so vibrato survives.
    let width = v.num("speed") / 1000. / track::STEP;
    let mut change = vec![0f64; rows.len()];
    let (mut before, mut after) = (Vec::new(), Vec::new());
    let mut touched = 0;
    for (a, b) in spans(&aim) {
        let want = aim[a].unwrap() as f64;
        let line: Vec<f64> = (a..b).map(|i| rows[i].midi()).collect();
        let mut moved = false;
        for i in a..b {
            let calm = if width < 0.5 {
                line[i - a]
            } else {
                let (mut s, mut w) = (0., 0.);
                let r = (2.5 * width) as usize + 1;
                for k in i.saturating_sub(r).max(a)..(i + r + 1).min(b) {
                    let g = (-0.5 * ((k as f64 - i as f64) / width).powi(2)).exp();
                    if line[k - a].is_finite() {
                        s += g * line[k - a];
                        w += g;
                    }
                }
                if w > 0. { s / w } else { want }
            };
            let off = want - calm;
            if off.abs() <= limit {
                change[i] = amount * off;
                moved |= off.abs() * amount > 0.04;
                before.push(100. * off.abs());
                after.push(100. * (off - change[i]).abs());
            }
        }
        touched += usize::from(moved);
    }
    // Round the corners between notes.
    let soft = if width < 0.5 { 1 } else { 3 };
    let line: Vec<f32> = change.iter().map(|c| *c as f32).collect();
    let line = dsp::smooth(&line, soft);
    let ratio: Vec<f32> = line.iter().map(|c| 2f32.powf(c / 12.)).collect();
    let tones: Vec<f32> = rows.iter().map(|r| r.hz).collect();
    *x = stretch::repitch(x, j.rate, &ratio, (track::STEP * j.hz()) as usize, true, Source::Voice(&tones));
    Ok(
        json!({"key": scale.name, "notes": spans(&aim).len(), "corrected": touched, "usualErrorCents": {"before": dsp::r(cents(&mut before), 0), "after": dsp::r(cents(&mut after), 0)}}),
    )
}
/// Runs of rows with the same aim.
fn spans(aim: &[Option<i32>]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut a = 0;
    while a < aim.len() {
        let mut b = a + 1;
        while b < aim.len() && aim[b] == aim[a] {
            b += 1;
        }
        if aim[a].is_some() {
            out.push((a, b));
        }
        a = b;
    }
    out
}
/// Scale steps of the voices that `harmonize` adds.
fn voices(v: &Values) -> Result<Vec<i32>> {
    let list: Vec<i32> = match v.data("steps") {
        Value::Null => vec![2, 4],
        Value::Number(n) => vec![n.as_i64().unwrap_or(0) as i32],
        l => l.as_array().map(|l| l.iter().filter_map(|s| Some(s.as_i64()? as i32)).collect()).unwrap_or_default(),
    };
    ensure!(
        !list.is_empty() && list.len() <= 8 && list.iter().all(|s| (-14..=14).contains(s)),
        problem("bad-value", format!("harmonize steps cannot be {}", v.data("steps")), "Use one to eight whole numbers from -14 to 14, such as [2, 4]")
    );
    Ok(list)
}
/// Find mistakes before any work starts.
pub fn check(v: &Values) -> Result<()> {
    if v.owner() == "harmonize" {
        return voices(v).map(|_| ());
    }
    v.text("notes").map_or(Ok(()), |n| notation::melody(n, 4., 1.).map(|_| ()))
}
fn harmonize(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let scale = scale(v, j)?.ok_or_else(|| problem("missing-setting", "harmonize needs a key", "Give the key of the song, such as \"A minor\""))?;
    let list = voices(v)?;
    let rows = track::follow(x, j.rate, 62., 1100.);
    let aim = aims(&rows, &scale);
    let (loose, spread) = (v.num("loose"), v.num("spread"));
    let level = dsp::gain(v.num("level")) as f32;
    let tones: Vec<f32> = rows.iter().map(|r| r.hz).collect();
    let made: Vec<(Vec<Frame>, isize)> = list
        .par_iter()
        .enumerate()
        .map(|(k, s)| {
            let mut dice = Dice::new(400 + k as u64);
            let drift = loose * 7. * dice.both();
            // Between notes the voice keeps the last distance.
            let mut last = scale.shift(60, *s) - scale.nearest(60.);
            let line: Vec<f32> = aim
                .iter()
                .map(|a| {
                    if let Some(n) = a {
                        last = scale.shift(*n, *s) - n;
                    }
                    last as f32 + drift as f32 / 100.
                })
                .collect();
            let ratio: Vec<f32> = dsp::smooth(&line, 3).iter().map(|c| 2f32.powf(c / 12.)).collect();
            let mut y = stretch::repitch(x, j.rate, &ratio, (track::STEP * j.hz()) as usize, true, Source::Voice(&tones));
            // Hisses line up badly between voices, so the new ones hold back.
            Svf::new(Shape::HighShelf, j.hz(), 6000., 0.7, -5.).run(&mut y);
            let side = if list.len() == 1 { 0.5 } else { (k / 2 + 1) as f64 / list.len().div_ceil(2) as f64 };
            super::stereo::pan(&mut y, spread * side * if k % 2 == 0 { -1. } else { 1. });
            (y, (loose * (0.008 + 0.016 * dice.unit()) * j.hz()) as isize)
        })
        .collect();
    if v.flag("only") {
        x.fill([0.; 2]);
    }
    for (y, late) in &made {
        audio::add(x, y, *late, level);
    }
    let names: Vec<String> = track::notes(&rows).iter().take(8).map(|n| theory::name(scale.nearest(n.pitch))).collect();
    Ok(json!({"key": scale.name, "voices": list.len(), "firstNotes": names}))
}
fn vocoder(j: &Job, v: &Values, x: &mut Vec<Frame>) -> Result<Value> {
    let n = x.len();
    let carrier: Vec<Frame> = match v.text("by") {
        Some(t) => {
            let mut c = (*(j.other)(t)?).clone();
            c.resize(n, [0.; 2]);
            c
        }
        None => {
            let (notes, ..) = notation::melody(v.text("notes").unwrap_or("A2 E3 A3 C4 E4"), 4., 1.)?;
            let mut c = vec![[0f32; 2]; n];
            for (k, note) in notes.iter().enumerate() {
                for (d, side) in [(0.997, 0), (1.003, 1)] {
                    let step = theory::hz(note.pitch) * d / j.hz();
                    let mut p = k as f64 * 0.37;
                    for s in c.iter_mut() {
                        p = (p + step).fract();
                        // A saw with its corner rounded over one step.
                        let edge = if p < step {
                            let t = p / step;
                            2. * t - t * t - 1.
                        } else if p > 1. - step {
                            let t = (p - 1.) / step;
                            t * t + 2. * t + 1.
                        } else {
                            0.
                        };
                        s[side] += (2. * p - 1. - edge) as f32 * 0.2;
                    }
                }
            }
            c
        }
    };
    let before = super::loudness(x, j.rate);
    let bands = v.num("bands") as usize;
    let mono: Vec<Frame> = x.iter().map(|s| [0.5 * (s[0] + s[1]); 2]).collect();
    let parts: Vec<Vec<Frame>> = (0..bands)
        .into_par_iter()
        .map(|b| {
            let width = (9000f64 / 90.).powf(1. / bands as f64);
            let hz = 90. * width.powf(b as f64 + 0.5);
            let q = 1. / (width.sqrt() - 1. / width.sqrt());
            let pass = |s: &[Frame]| {
                let mut y = s.to_vec();
                (0..2).for_each(|_| Svf::new(Shape::BandPass, j.hz(), hz, q * 0.75, 0.).run(&mut y));
                y
            };
            let (voice, mut own) = (pass(&mono), pass(&carrier));
            let mut e = Follow::new(j.hz(), 4., 22., 0.);
            // A flat carrier in every band keeps the words clear.
            let usual = audio::power(&own).sqrt().max(1e-6) as f32;
            for (o, s) in own.iter_mut().zip(&voice) {
                let g = e.step(s[0].abs() as f64) as f32 / usual;
                *o = [o[0] * g, o[1] * g];
            }
            own
        })
        .collect();
    let mut high = mono.clone();
    Slope::new(true, j.hz(), 5000., 24.).run(&mut high);
    let k = v.num("hiss") as f32 * 1.4;
    x.par_iter_mut().enumerate().for_each(|(i, s)| *s = parts.iter().fold([k * high[i][0]; 2], |a, p| [a[0] + p[i][0], a[1] + p[i][1]]));
    super::restore(x, j.rate, before);
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{RATE, level, play};
    use super::*;
    use std::f64::consts::TAU;
    /// Overtones of a voice with fixed resonances at 600 and 1400 Hz.
    fn sing(midi: impl Fn(f64) -> f64, seconds: f64) -> Vec<Frame> {
        let mut p = 0.;
        (0..(seconds * RATE as f64) as usize)
            .map(|i| {
                let hz = theory::hz(midi(i as f64 / RATE as f64));
                p += hz / RATE as f64;
                let y: f64 = (1..30)
                    .map(|k| {
                        let f = hz * k as f64;
                        let g = 0.03 + (-((f - 600.) / 150.).powi(2)).exp() + 0.7 * (-((f - 1400.) / 200.).powi(2)).exp();
                        (TAU * k as f64 * p).sin() * g * 0.15
                    })
                    .sum();
                [y as f32; 2]
            })
            .collect()
    }
    fn middle(x: &[Frame], from: f64, to: f64) -> f64 {
        let rows = track::follow(x, RATE, 62., 1100.);
        let mut v: Vec<f64> = rows[(from / track::STEP) as usize..(to / track::STEP) as usize].iter().map(Row::midi).filter(|m| m.is_finite()).collect();
        assert!(!v.is_empty());
        cents(&mut v)
    }
    #[test]
    fn tuning_corrects_the_note_and_keeps_vibrato() {
        let x = sing(|t| 57.3 + 0.25 * (TAU * 5.5 * t).sin(), 2.);
        let (y, n) = play("tune amount=1 key=\"A minor\"", &x);
        let m = middle(&y, 0.4, 1.6);
        assert!((m - 57.).abs() < 0.04, "{m} {n:?}");
        let rows = track::follow(&y, RATE, 62., 1100.);
        let top = rows[100..300].iter().map(Row::midi).fold(0f64, f64::max);
        assert!(top - m > 0.17, "vibrato {}", top - m);
        let (y, _) = play("tune amount=1 speed=0", &x);
        let rows = track::follow(&y, RATE, 62., 1100.);
        let top = rows[100..300].iter().map(Row::midi).fold(0f64, f64::max);
        assert!(top < 57.08, "hard tuning leaves {top}");
        // A note outside the key moves to the nearest one inside.
        let (y, _) = play("tune amount=1 key=\"C major\"", &sing(|_| 61.2, 1.5));
        assert!((middle(&y, 0.4, 1.1) - 62.).abs() < 0.05);
        // Close enough to be right already, so little is changed.
        let clean = sing(|_| 57., 1.5);
        let (y, n) = play("tune", &clean);
        assert!(n[0]["corrected"] == 0 && (level(&y) - level(&clean)).abs() < 0.2, "{n:?}");
    }
    #[test]
    fn a_shifted_voice_keeps_its_resonances() {
        let band = |x: &[Frame], hz: f64| {
            let mut y = x.to_vec();
            (0..2).for_each(|_| Svf::new(Shape::BandPass, RATE as f64, hz, 5., 0.).run(&mut y));
            level(&y)
        };
        let x = sing(|_| 48., 2.);
        let kept = play("pitch semitones=5 source=voice", &x).0;
        let moved = play("pitch semitones=5 source=voice keep-voice=false", &x).0;
        assert!((middle(&kept, 0.4, 1.6) - 53.).abs() < 0.03 && (middle(&moved, 0.4, 1.6) - 53.).abs() < 0.03);
        // The resonance at 600 Hz stays, or goes up to 800 Hz.
        let lean = |x: &[Frame]| band(x, 600.) - band(x, 850.);
        assert!(lean(&kept) > 3. && lean(&moved) < -3., "{} {}", lean(&kept), lean(&moved));
    }
    #[test]
    fn harmonies_follow_the_key() {
        let x = sing(|t| if t < 1. { 60. } else { 62. }, 2.);
        let (y, n) = play("harmonize key=\"C major\" steps=[2] only=true loose=0", &x);
        // A third above C is E, above D it is F.
        assert!((middle(&y, 0.3, 0.8) - 64.).abs() < 0.06 && (middle(&y, 1.3, 1.8) - 65.).abs() < 0.06, "{n:?} {} {}", middle(&y, 0.3, 0.8), middle(&y, 1.3, 1.8));
    }
}
