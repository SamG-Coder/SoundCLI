//! Instruments made from files: a sampler and SoundFonts.
use super::{Event, drums};
use crate::{
    audio,
    dsp::Frame,
    files,
    music::theory,
    param::{Param, Values, auto, data, file, flag, num, text},
    problem, stretch, track,
};
use anyhow::{Context, Result, ensure};
use rustysynth::{SoundFont, Synthesizer, SynthesizerSettings};
use serde_json::{Value, json};
use std::{fs::File, io::BufReader, sync::Arc};

pub const SAMPLER: &[Param] = &[
    file("file", "Sound to play. Use map for several"),
    data("map", "A sound for each note or name, such as {\"C2\": \"kick.wav\", \"vox\": \"hey.wav\"}. Names are rows of a pattern"),
    text("root", "Note at which the file sounds unchanged. Usually found from its pitch"),
    flag("pitched", true, "Other notes change the pitch. Without it every note plays the file as it is"),
    flag("keep-length", false, "Change the pitch without changing the speed"),
    flag("one-shot", false, "Play to the end even when the note is shorter"),
    auto("from", "s", 0., 36000., "Start inside the file"),
    auto("to", "s", 0., 36000., "End inside the file"),
    flag("reverse", false, "Play backwards"),
    auto("loop-from", "s", 0., 36000., "Repeat from here while the note is held"),
    auto("loop-to", "s", 0., 36000., "Repeat up to here"),
    num("attack", "ms", 0., 10000., 1., "Time to full level"),
    num("release", "ms", 1., 30000., 40., "Time to silence after the note"),
];
pub const FONT: &[Param] = &[
    file("file", "SoundFont file ending in .sf2"),
    text("preset", "Name of the sound inside the file. Run listen on the file to see the names"),
    num("program", "", 0., 127., 0., "Number of the sound, when no name is given"),
    num("bank", "", 0., 16383., 0., "Bank of the sound"),
    flag("drums", false, "Use the drum kit of the file"),
];

/// Rows of the setting `map`: note, name and file.
fn rows(v: &Value) -> Result<Vec<(f64, String, String)>> {
    let Some(o) = v.as_object() else {
        ensure!(v.is_null(), problem("bad-value", format!("sampler map cannot be {v}"), "Use an object such as {\"C2\": \"kick.wav\"}"));
        return Ok(Vec::new());
    };
    o.iter()
        .enumerate()
        .map(|(i, (k, f))| {
            let f = f.as_str().ok_or_else(|| problem("bad-value", format!("sampler map {k} cannot be {f}"), "Give the name of a sound file"))?;
            // Free names get numbers above all notes.
            let n = theory::note(k).or_else(|| drums::note(k).map(i32::from)).unwrap_or(200 + i as i32);
            Ok((n as f64, k.clone(), f.to_owned()))
        })
        .collect()
}
pub fn check_sampler(v: &Values) -> Result<()> {
    let list = rows(v.data("map"))?;
    ensure!(!list.is_empty() || v.text("file").is_some(), problem("missing-setting", "sampler needs a file", "Give file, or map for several files"));
    for f in list.iter().map(|r| r.2.as_str()).chain(v.text("file")) {
        files::input(f)?;
    }
    v.text("root").map_or(Ok(()), |r| theory::need_note(r).map(|_| ()))
}
/// Note of a named row.
pub fn row(v: &Values, name: &str) -> Option<f64> {
    rows(v.data("map")).ok()?.into_iter().find(|r| r.1.eq_ignore_ascii_case(name)).map(|r| r.0)
}
pub fn row_names(v: &Values) -> Vec<String> {
    rows(v.data("map")).unwrap_or_default().into_iter().map(|r| r.1).collect()
}

struct Sample {
    /// Note where it sounds unchanged.
    root: f64,
    /// Exact match only, for sounds without a pitch.
    fixed: bool,
    x: Vec<Frame>,
}
pub struct Sampler {
    list: Vec<Sample>,
    rate: f64,
}
impl Sampler {
    pub fn load(v: &Values, rate: u32) -> Result<Self> {
        let mut list = Vec::new();
        let (from, to) = (v.maybe("from"), v.maybe("to"));
        let read = |name: &str| -> Result<Vec<Frame>> {
            let (_, s) = audio::Sound::open(&files::input(name)?, Some(rate))?;
            let (a, b) = (s.index(from.unwrap_or(0.)), to.map_or(s.frames.len(), |t| s.index(t)));
            ensure!(b > a, problem("bad-value", format!("Nothing is left of {name} between from and to"), format!("It lasts {:.2} s", s.seconds())));
            let mut x = s.frames[a..b].to_vec();
            if v.flag("reverse") {
                x.reverse();
            }
            audio::fade(&mut x, if a > 0 || v.flag("reverse") { 48 } else { 0 }, 96);
            Ok(x)
        };
        for (n, name, f) in rows(v.data("map"))? {
            list.push(Sample { root: n, fixed: theory::note(&name).is_none() || !v.flag("pitched"), x: read(&f)? });
        }
        if let Some(f) = v.text("file") {
            let x = read(f)?;
            let root = match v.text("root") {
                Some(r) => theory::need_note(r)? as f64,
                None => pitch_of(&x, rate).unwrap_or(60.),
            };
            list.push(Sample { root, fixed: false, x });
        }
        Ok(Self { list, rate: rate as f64 })
    }
    pub fn play(&self, v: &Values, pitch: f64, seconds: f64) -> Vec<Frame> {
        let exact = self.list.iter().find(|s| s.root == pitch);
        let near = || self.list.iter().filter(|s| !s.fixed).min_by(|a, b| (a.root - pitch).abs().total_cmp(&(b.root - pitch).abs()));
        let Some(s) = exact.or_else(near) else { return Vec::new() };
        let shift = if v.flag("pitched") { pitch - s.root } else { 0. };
        let speed = 2f64.powf(shift / 12.);
        let held = (seconds * self.rate) as usize;
        let release = (v.num("release") / 1000. * self.rate) as usize;
        let mut source = std::borrow::Cow::Borrowed(&s.x);
        if let (Some(a), Some(b)) = (v.maybe("loop-from"), v.maybe("loop-to")) {
            let from = v.maybe("from").unwrap_or(0.);
            let (a, b) = (((a - from) * self.rate).max(0.) as usize, (((b - from) * self.rate) as usize).min(s.x.len()));
            if b > a + 200 {
                source = std::borrow::Cow::Owned(repeat(&s.x, a, b, ((held + release) as f64 * speed) as usize + 1));
            }
        }
        let mut out = if shift.abs() < 1e-6 {
            source.into_owned()
        } else if v.flag("keep-length") {
            stretch::repitch(&source, self.rate as u32, &[speed as f32; 2], source.len().max(1), true, stretch::Source::Music)
        } else {
            let n = (source.len() as f64 / speed) as usize;
            let n = if v.flag("one-shot") { n } else { n.min(held + release) };
            audio::read_at_speed(&source, speed, n)
        };
        if !v.flag("one-shot") && out.len() > held {
            out.truncate(held + release);
            let n = out.len();
            audio::fade(&mut out, 0, n - held);
        }
        audio::fade(&mut out, (v.num("attack") / 1000. * self.rate) as usize, 0);
        out
    }
}
/// The stretch from `a` to `b` again and again, joined with short fades.
fn repeat(x: &[Frame], a: usize, b: usize, n: usize) -> Vec<Frame> {
    let mut out = x[..b].to_vec();
    let fade = ((b - a) / 4).min(1200).min(a);
    while out.len() < n {
        let at = out.len() - fade;
        for i in 0..fade {
            // Equal power, because the two sides are rarely in step.
            let t = (i as f32 + 0.5) / fade as f32 * std::f32::consts::FRAC_PI_2;
            let y = x[a - fade + i];
            out[at + i] = [out[at + i][0] * t.cos() + y[0] * t.sin(), out[at + i][1] * t.cos() + y[1] * t.sin()];
        }
        out.extend_from_slice(&x[a..b]);
    }
    out.truncate(n);
    out
}
/// The note a sound sits on, when it has one.
pub fn pitch_of(x: &[Frame], rate: u32) -> Option<f64> {
    let part = &x[..x.len().min(3 * rate as usize)];
    let rows = track::follow(part, rate, 32., 2000.);
    let mut m: Vec<f64> = rows.iter().filter(|r| r.sure > 0.6).map(|r| r.midi()).filter(|m| m.is_finite()).collect();
    if m.len() < 12 {
        return None;
    }
    m.sort_by(f64::total_cmp);
    Some((m[m.len() / 2] * 100.).round() / 100.)
}

/// Names of the sounds in a SoundFont.
pub fn font_presets(path: &std::path::Path) -> Result<Value> {
    let font = open_font(path)?;
    let mut list: Vec<(i32, i32, String)> = font.get_presets().iter().map(|p| (p.get_bank_number(), p.get_patch_number(), p.get_name().trim().to_owned())).collect();
    list.sort();
    Ok(json!(list.iter().map(|(b, p, n)| json!({"preset": n, "program": p, "bank": b})).collect::<Vec<_>>()))
}
fn open_font(path: &std::path::Path) -> Result<Arc<SoundFont>> {
    let mut f = BufReader::new(File::open(path).with_context(|| format!("Cannot read {}", path.display()))?);
    Ok(Arc::new(SoundFont::new(&mut f).map_err(|e| problem("bad-soundfont", format!("{} is not a SoundFont this program can read", files::show(path)), e.to_string()))?))
}
pub fn check_font(v: &Values) -> Result<()> {
    files::input(v.need("file")?).map(|_| ())
}
/// Play all notes of a track through one SoundFont sound.
pub fn play_font(v: &Values, events: &[Event], rate: u32) -> Result<Vec<Frame>> {
    let font = open_font(&files::input(v.need("file")?)?)?;
    let (mut bank, mut program) = (v.num("bank") as i32, v.num("program") as i32);
    if let Some(name) = v.text("preset") {
        let all = font.get_presets();
        let same = |p: &&rustysynth::Preset| p.get_name().trim().eq_ignore_ascii_case(name);
        let holds = |p: &&rustysynth::Preset| p.get_name().to_lowercase().contains(&name.to_lowercase());
        let p = all.iter().find(same).or_else(|| all.iter().find(holds)).ok_or_else(|| {
            problem(
                "unknown-preset",
                format!("The SoundFont has no sound called {name}"),
                files::nearest(name, all.iter().map(|p| p.get_name())).map_or_else(|| "Run listen on the file to see the names".into(), |n| format!("Did you mean {n}?")),
            )
        })?;
        (bank, program) = (p.get_bank_number(), p.get_patch_number());
    }
    let drums = v.flag("drums") || bank == 128;
    let channel = if drums { 9 } else { 0 };
    let play = |events: &[Event], n: usize| -> Result<Vec<Frame>> {
        let mut set = SynthesizerSettings::new(rate as i32);
        // Notes begin on block borders, so blocks are short.
        (set.block_size, set.maximum_polyphony, set.enable_reverb_and_chorus) = (16, 256, false);
        let mut s = Synthesizer::new(&font, &set).map_err(|e| problem("bad-soundfont", "The SoundFont cannot be played", e.to_string()))?;
        s.process_midi_message(channel, 0xB0, 0, if drums { 0 } else { bank });
        s.process_midi_message(channel, 0xC0, program, 0);
        let mut todo: Vec<(usize, u8, i32, i32)> = Vec::new();
        for e in events {
            let (a, b) = ((e.at * rate as f64) as usize, ((e.at + e.seconds) * rate as f64) as usize);
            let key = e.pitch.round().clamp(0., 127.) as i32;
            todo.push((a, 1, key, (e.force * 127.).round().clamp(1., 127.) as i32));
            todo.push((b.max(a + 1), 0, key, 0));
        }
        todo.sort_unstable();
        let (mut l, mut r) = (vec![0f32; n], vec![0f32; n]);
        let mut at = 0;
        for (t, on, key, force) in todo {
            let t = t.min(n);
            if t > at {
                s.render(&mut l[at..t], &mut r[at..t]);
                at = t;
            }
            if on == 1 { s.note_on(channel, key, force) } else { s.note_off(channel, key) }
        }
        s.render(&mut l[at..], &mut r[at..]);
        Ok(l.iter().zip(&r).map(|(a, b)| [*a, *b]).collect())
    };
    let trial: &[f64] = if drums { &[36., 38.] } else { &[60.] };
    let trial: Vec<Event> = trial.iter().enumerate().map(|(i, p)| Event { at: 0.5 * i as f64, seconds: 0.8, pitch: *p, force: 0.8 }).collect();
    let g = super::to_level(super::loudest(&play(&trial, 3 * rate as usize / 2)?, rate));
    let end = events.iter().map(|e| e.at + e.seconds).fold(0., f64::max);
    let mut out = play(events, ((end + 8.) * rate as f64) as usize)?;
    let used = out.iter().rposition(|s| s[0].abs().max(s[1].abs()) > 1e-5).map_or(0, |i| i + 1);
    out.truncate(used);
    audio::scale(&mut out, g);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{audio::tests::sine, dsp};
    fn sampler(x: Vec<Frame>, root: f64) -> Sampler {
        Sampler { list: vec![Sample { root, fixed: false, x }], rate: 48000. }
    }
    fn set(v: Value) -> Values {
        Values::read("sampler", SAMPLER, v.as_object().unwrap(), &[], &crate::clock::Clock::plain()).unwrap()
    }
    #[test]
    fn files_become_notes() {
        let s = sampler(sine(440., 48000, 1., 0.5), 69.);
        for v in [json!({}), json!({"keep-length": true})] {
            let y = s.play(&set(v), 72., 0.4);
            let hz = theory::hz(pitch_of(&y, 48000).unwrap());
            assert!((hz - 523.25).abs() < 1.5 && y.len() < 48000 / 2, "{hz} {}", y.len());
        }
        let whole = s.play(&set(json!({"one-shot": true, "pitched": false})), 40., 0.1);
        assert_eq!(whole.len(), 48000);
        // A short loop holds as long as the note.
        let y = s.play(&set(json!({"loop-from": 0.3, "loop-to": 0.5})), 69., 3.);
        assert!(y.len() > 3 * 48000 && dsp::db(audio::power(&y[120000..140000])) > -13.);
        assert!((pitch_of(&sine(261.63, 48000, 0.5, 0.3), 48000).unwrap() - 60.).abs() < 0.05);
    }
}
