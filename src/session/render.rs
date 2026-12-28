//! Rendering: every track by itself and at the same time as others, then buses
//! and the master. A track is only calculated again when something before its
//! fader has changed.
use super::{Song, Strip, Track, clips::Store, parts};
use crate::{
    audio, cache,
    curve::Curve,
    dsp::{self, Frame},
    files, fx, master, meter, problem, progress, wav,
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Settings of a track that act after the stored sound.
const FADER: [&str; 9] = ["role", "about", "gain", "pan", "mute", "solo", "sends", "to", "from"];

#[derive(Clone, Default)]
pub struct Options {
    /// Folder for one file per track and bus. Together they are the mix before
    /// the master.
    pub stems: Option<PathBuf>,
    /// Hear only these tracks and buses.
    pub only: Vec<String>,
    /// Beside the stems, write recorded voices as they were before any effect.
    pub raw: bool,
}
pub struct Stem {
    pub name: String,
    pub role: String,
    pub file: PathBuf,
    /// An effect return without direct sound.
    pub wet: bool,
    /// Tracks that feed it.
    pub from: Vec<String>,
}
pub struct Rendered {
    pub mix: Vec<Frame>,
    pub rate: u32,
    /// Level and effects of every track and bus.
    pub strips: Vec<Value>,
    pub master: Value,
    pub stems: Vec<Stem>,
    /// Tracks with a voice, and the file that holds it without effects.
    pub raw: Vec<(String, PathBuf)>,
    pub warnings: Vec<String>,
    /// Tracks calculated now, and tracks taken from earlier renders.
    pub made: usize,
    pub kept: usize,
}

/// Tracks and buses in groups that can be made at the same time. Numbers count
/// tracks first, then buses.
pub fn order(song: &Song) -> Result<Vec<Vec<usize>>> {
    let strips: Vec<&Strip> = song.strips().collect();
    let tracks = song.tracks.len();
    let find = |n: &str| strips.iter().position(|s| s.name == n);
    let mut needs: Vec<Vec<usize>> = strips.iter().map(|s| fx::listens(&s.fx).iter().filter_map(|n| find(n)).collect()).collect();
    for (i, s) in strips.iter().enumerate() {
        for b in s.sends.iter().map(|x| x.0.as_str()).chain(s.to.as_deref()).filter_map(find).filter(|b| *b >= tracks) {
            needs[b].push(i);
        }
    }
    let mut done = vec![false; strips.len()];
    let mut out = Vec::new();
    while done.iter().any(|d| !d) {
        let now: Vec<usize> = (0..strips.len()).filter(|i| !done[*i] && needs[*i].iter().all(|n| done[*n])).collect();
        if now.is_empty() {
            let stuck: Vec<&str> = (0..strips.len()).filter(|i| !done[*i]).map(|i| strips[i].name.as_str()).collect();
            return Err(problem(
                "loop",
                format!("{} wait for each other", stuck.join(", ")),
                "Remove a send, a destination or a by setting so the sound does not run in a circle",
            ));
        }
        now.iter().for_each(|i| done[*i] = true);
        out.push(now);
    }
    Ok(out)
}

fn grow(out: &mut Vec<Frame>, y: &[Frame]) {
    if out.len() < y.len() {
        out.resize(y.len(), [0.; 2]);
    }
    out.par_chunks_mut(1 << 15).zip(y.par_chunks(1 << 15)).for_each(|(a, b)| audio::add(a, b, 0, 1.));
}
/// Turn by a level in dB that may move.
fn turn(x: &mut [Frame], gain: &Curve, rate: u32) {
    let g = |d: f64| if d <= -100. { 0. } else { dsp::gain(d) as f32 };
    if let Some(d) = gain.constant() {
        if d != 0. {
            audio::scale(x, g(d));
        }
        return;
    }
    x.par_chunks_mut(4096).enumerate().for_each(|(k, part)| {
        for (i, s) in part.chunks_mut(32).enumerate() {
            let t = |n: usize| (k * 4096 + i * 32 + n) as f64 / rate as f64;
            let (a, b, n) = (g(gain.at(t(0))), g(gain.at(t(s.len()))), s.len() as f32);
            s.iter_mut().enumerate().for_each(|(m, v)| {
                let f = a + (b - a) * m as f32 / n;
                *v = [v[0] * f, v[1] * f];
            });
        }
    });
}
fn fader(x: &mut [Frame], s: &Strip, rate: u32) {
    turn(x, &s.gain, rate);
    match s.pan.constant() {
        Some(p) => x.par_chunks_mut(1 << 14).for_each(|c| fx::pan(c, p)),
        None => x
            .par_chunks_mut(4096)
            .enumerate()
            .for_each(|(k, part)| part.chunks_mut(32).enumerate().for_each(|(i, c)| fx::pan(c, s.pan.at((k * 4096 + i * 32) as f64 / rate as f64)))),
    }
}
/// Frames up to the last one that can be heard.
fn used(x: &[Frame], floor: f32) -> usize {
    x.iter().rposition(|s| s[0].abs().max(s[1].abs()) > floor).map_or(0, |i| i + 1)
}

/// Numbers that show what a strip adds to the mix.
fn reading(name: &str, x: &[Frame], rate: u32, effects: &[Value]) -> Value {
    let mut o = json!({"name": name});
    let peak = 2. * dsp::db(audio::peak(x));
    if peak <= -100. {
        o["note"] = json!("silent");
        return o;
    }
    o["loudness"] = dsp::r(meter::loudness(x, rate, 2), 1);
    o["peak"] = dsp::r(peak, 1);
    let first = x.iter().position(|s| s[0].abs().max(s[1].abs()) > 1e-3).unwrap_or(0);
    o["sounds"] = json!([dsp::r(first as f64 / rate as f64, 2), dsp::r(used(x, 1e-3) as f64 / rate as f64, 2)]);
    if !effects.is_empty() {
        o["fx"] = json!(effects);
    }
    o
}

struct Made {
    sound: Arc<Vec<Frame>>,
    effects: Vec<Value>,
    kept: bool,
}
pub fn render(song: &Song, opt: &Options) -> Result<Rendered> {
    let rate = song.rate;
    let strips: Vec<&Strip> = song.strips().collect();
    let tracks = song.tracks.len();
    let find = |n: &str| strips.iter().position(|s| s.name == n);
    for n in &opt.only {
        ensure!(
            find(n).is_some(),
            problem(
                "unknown-track",
                format!("There is no track {n}"),
                files::nearest(n, strips.iter().map(|s| s.name.as_str())).map_or_else(String::new, |n| format!("Did you mean {n}?"))
            )
        );
    }
    // A wish to hear some tracks alone counts for tracks. Buses stay open.
    let alone = song.tracks.iter().any(|t| t.strip.solo) || !opt.only.is_empty();
    let heard = |i: usize| -> bool {
        let s = strips[i];
        if s.mute {
            return false;
        }
        if !alone || i >= tracks {
            return true;
        }
        let bus = |n: &Option<String>| n.as_ref().is_some_and(|b| opt.only.contains(b));
        if opt.only.is_empty() { s.solo } else { opt.only.contains(&s.name) || bus(&s.to) }
    };
    let levels = order(song)?;
    let listened: Vec<String> = strips.iter().flat_map(|s| fx::listens(&s.fx)).collect();
    let needed = |i: usize| heard(i) || listened.contains(&strips[i].name);

    let store = Store::default();
    let mut ready: HashMap<String, Arc<Vec<Frame>>> = HashMap::new();
    let mut keys: HashMap<usize, String> = HashMap::new();
    let mut inputs: HashMap<usize, Vec<Frame>> = HashMap::new();
    let mut sum: Vec<Frame> = Vec::new();
    let mut readings: Vec<(usize, Value)> = Vec::new();
    let mut stems: Vec<(usize, Stem)> = Vec::new();
    let mut bare = Vec::new();
    let (mut made, mut kept, mut count) = (0, 0, 0);
    let file = fx::from_file(rate);
    for level in &levels {
        // A few at a time, so long sessions fit into memory.
        for group in level.chunks(12) {
            progress::check()?;
            let work: Vec<(usize, Option<String>, Vec<Frame>)> = group
                .iter()
                .filter(|i| needed(**i))
                .map(|i| {
                    let own = (*i < tracks).then(|| key(song, &song.tracks[*i], &keys, &find)).flatten();
                    (*i, own, inputs.remove(i).unwrap_or_default())
                })
                .collect();
            let other = |name: &str| -> Result<Arc<Vec<Frame>>> { ready.get(name).cloned().map_or_else(|| file(name), Ok) };
            let results: Vec<(usize, Option<String>, Made)> = work
                .into_par_iter()
                .map(|(i, own, input)| {
                    let s = strips[i];
                    let what = if i < tracks { "Track" } else { "Bus" };
                    let m = if i < tracks {
                        one(song, &song.tracks[i], own.as_deref(), &store, &other)
                    } else {
                        run(song, &s.fx, input, &other).map(|(x, effects)| Made { sound: Arc::new(x), effects, kept: false })
                    };
                    Ok((i, own, m.with_context(|| format!("{what} {}", s.name))?))
                })
                .collect::<Result<_>>()?;
            for (i, own, m) in results {
                let s = strips[i];
                count += 1;
                progress::say(0.85 * count as f64 / strips.len() as f64, &s.name);
                if i < tracks {
                    if m.kept { kept += 1 } else { made += 1 }
                }
                if let Some(k) = own {
                    keys.insert(i, k);
                }
                if listened.contains(&s.name) {
                    ready.insert(s.name.clone(), m.sound.clone());
                }
                if !heard(i) {
                    continue;
                }
                let mut y = Arc::unwrap_or_clone(m.sound);
                fader(&mut y, s, rate);
                readings.push((i, reading(&s.name, &y, rate, &m.effects)));
                if let Some(folder) = &opt.stems {
                    stems.extend(stem(song, &strips, i, &y, folder)?.map(|s| (i, s)));
                    if opt.raw && i < tracks && s.role.contains("vocal") && !s.fx.is_empty() && !song.tracks[i].clips.is_empty() {
                        let file = folder.join(format!("{:02}-{}-raw.wav", i + 1, files::slug(&s.name)));
                        wav::write(&file, &source(song, &song.tracks[i], &store)?, rate, 2, wav::Width::Float)?;
                        bare.push((s.name.clone(), file));
                    }
                }
                for (name, gain) in &s.sends {
                    let mut z = y.clone();
                    turn(&mut z, gain, rate);
                    grow(inputs.entry(find(name).unwrap()).or_default(), &z);
                }
                match &s.to {
                    Some(b) => grow(inputs.entry(find(b).unwrap()).or_default(), &y),
                    None => grow(&mut sum, &y),
                }
            }
        }
    }
    progress::say(0.9, "Master");
    let end = (song.end() * rate as f64) as usize;
    let mut mix = sum;
    let mut effects = Vec::new();
    turn(&mut mix, &song.master_gain, rate);
    let other = |name: &str| -> Result<Arc<Vec<Frame>>> { ready.get(name).cloned().map_or_else(|| file(name), Ok) };
    let fixed = song.length.map(|l| (l * rate as f64).round() as usize);
    if song.looped {
        let n = fixed.unwrap();
        // What rings on past the end belongs to the start of the next round.
        let rest = if mix.len() > n { mix.split_off(n) } else { Vec::new() };
        mix.resize(n, [0.; 2]);
        rest.chunks(n).for_each(|r| audio::add(&mut mix, r, 0, 1.));
        // The second of two rounds is what a listener hears in the loop.
        mix.extend_from_within(..);
        effects = fx::run(&song.master, &job(song, &other), &mut mix).context("Master")?;
    } else {
        mix.resize(fixed.unwrap_or(mix.len().max(end)), [0.; 2]);
        if fixed.is_none() {
            mix.resize(mix.len() + (fx::tail(&song.master) * rate as f64) as usize, [0.; 2]);
        }
        effects.extend(fx::run(&song.master, &job(song, &other), &mut mix).context("Master")?);
        if fixed.is_none() {
            mix.truncate(used(&mix, 1e-4).max(end.min(mix.len())));
        }
        let n = mix.len().min(rate as usize / 50);
        audio::fade(&mut mix, 0, n);
    }
    let raw = meter::loudness(&mix, rate, 2);
    let mut last = master::finish(&mut mix, rate, &song.goal);
    if song.looped {
        mix.drain(..mix.len() / 2);
    }
    last["loudnessBefore"] = dsp::r(raw, 1);
    if !effects.is_empty() {
        last["fx"] = json!(effects);
    }
    let mut warnings = song.warnings.clone();
    if song.goal.loudness.is_none() && last["limiter"]["mostDb"].as_f64().unwrap_or(0.) > 1. {
        warnings.push(format!(
            "Peaks were lowered by up to {} dB to stay below {} dBTP. Turn tracks down, or set master.loudness",
            last["limiter"]["mostDb"], song.goal.ceiling
        ));
    }
    readings.sort_by_key(|r| r.0);
    for (_, r) in readings.iter().filter(|r| r.1["note"] == "silent") {
        warnings.push(format!("{} is silent", r["name"].as_str().unwrap_or_default()));
    }
    stems.sort_by_key(|s| s.0);
    if opt.stems.is_some() {
        level_out(&mut stems, mix.len(), rate)?;
    }
    cache::trim();
    progress::say(1., "Done");
    Ok(Rendered {
        mix,
        rate,
        strips: readings.into_iter().map(|r| r.1).collect(),
        master: last,
        stems: stems.into_iter().map(|s| s.1).collect(),
        raw: bare,
        warnings,
        made,
        kept,
    })
}
fn job<'a>(song: &'a Song, other: &'a (dyn Fn(&str) -> Result<Arc<Vec<Frame>>> + Sync)) -> fx::Job<'a> {
    fx::Job { rate: song.rate, clock: &song.clock, scale: song.key.as_ref(), other }
}
/// Effects with room for what rings on.
fn run(song: &Song, steps: &[fx::Step], mut x: Vec<Frame>, other: &(dyn Fn(&str) -> Result<Arc<Vec<Frame>>> + Sync)) -> Result<(Vec<Frame>, Vec<Value>)> {
    if x.is_empty() {
        return Ok((x, Vec::new()));
    }
    let tail = fx::tail(steps);
    if tail > 0. {
        x.resize(x.len() + (tail * song.rate as f64) as usize, [0.; 2]);
    }
    let notes = fx::run(steps, &job(song, other), &mut x)?;
    if tail > 0. {
        x.truncate(used(&x, 1e-5));
    }
    Ok((x, notes))
}
/// Everything the sound of a track depends on, up to its fader.
fn key(song: &Song, t: &Track, keys: &HashMap<usize, String>, find: &dyn Fn(&str) -> Option<usize>) -> Option<String> {
    let mut raw = t.raw.clone();
    let o = raw.as_object_mut()?;
    FADER.iter().for_each(|k| {
        o.shift_remove(*k);
    });
    if t.loose <= 0. {
        o.shift_remove("name");
    }
    let mut others = Vec::new();
    for n in fx::listens(&t.strip.fx) {
        // A bus has no name for its state, so such a track is always made.
        others.push(match find(&n) {
            Some(i) => json!(keys.get(&i)?),
            None => json!(n),
        });
    }
    let mut stamps = Vec::new();
    cache::stamps(&raw, &mut stamps);
    Some(cache::key(&json!([song.base, raw, t.loose, t.swing.amount, t.swing.note, others, stamps])))
}
fn one(song: &Song, t: &Track, key: Option<&str>, store: &Store, other: &(dyn Fn(&str) -> Result<Arc<Vec<Frame>>> + Sync)) -> Result<Made> {
    if let Some((x, notes)) = key.and_then(cache::get) {
        return Ok(Made { sound: Arc::new(x), effects: notes.as_array().cloned().unwrap_or_default(), kept: true });
    }
    let (x, effects) = run(song, &t.strip.fx, source(song, t, store)?, other)?;
    if let Some(k) = key {
        cache::put(k, &x, song.rate, &json!(effects))?;
    }
    Ok(Made { sound: Arc::new(x), effects, kept: false })
}
/// Notes and clips of a track without its effects.
fn source(song: &Song, t: &Track, store: &Store) -> Result<Vec<Frame>> {
    let mut x = Vec::new();
    if let Some(p) = &t.patch {
        let seed = t.strip.name.bytes().fold(17u64, |h, b| h.wrapping_mul(131).wrapping_add(b as u64));
        x = p.render(&parts::events(&t.lines, &song.clock, t.swing, t.loose, seed), song.rate)?;
    }
    for c in &t.clips {
        c.place(song.rate, store, &mut x)?;
    }
    Ok(x)
}

/// Buses without effects let their tracks pass, so the tracks stay separate.
fn open(b: &Strip) -> bool {
    b.fx.is_empty() && b.pan.constant() == Some(0.) && !b.mute
}
/// Write a track or bus as it reaches the master, or nothing when it only
/// feeds a bus with effects of its own.
fn stem(song: &Song, strips: &[&Strip], i: usize, y: &[Frame], folder: &Path) -> Result<Option<Stem>> {
    let tracks = song.tracks.len();
    let s = strips[i];
    if i >= tracks && open(s) {
        return Ok(None);
    }
    let mut x = std::borrow::Cow::Borrowed(y);
    let mut to = s.to.as_ref();
    while let Some(b) = to.and_then(|n| strips.iter().find(|b| &b.name == n)) {
        if !open(b) {
            return Ok(None);
        }
        turn(x.to_mut(), &b.gain, song.rate);
        to = b.to.as_ref();
    }
    turn(x.to_mut(), &song.master_gain, song.rate);
    let direct: Vec<String> = strips.iter().filter(|t| t.to.as_deref() == Some(&s.name)).map(|t| t.name.clone()).collect();
    let sent: Vec<String> = strips.iter().filter(|t| t.sends.iter().any(|x| x.0 == s.name)).map(|t| t.name.clone()).collect();
    let wet = i >= tracks && direct.is_empty();
    let role = if !s.role.is_empty() {
        s.role.clone()
    } else if wet {
        "effect".into()
    } else {
        super::guess(&s.name, None, &[])
    };
    files::folder(folder)?;
    let file = folder.join(format!("{:02}-{}.wav", i + 1, files::slug(&s.name)));
    wav::write(&file, &x, song.rate, 2, wav::Width::Float)?;
    Ok(Some(Stem { name: s.name.clone(), role, file, wet, from: if wet { sent } else { direct } }))
}
/// Bring all stems to the length of the mix.
fn level_out(stems: &mut [(usize, Stem)], n: usize, rate: u32) -> Result<()> {
    stems.par_iter().try_for_each(|(_, s)| -> Result<()> {
        let h = wav::header(&s.file)?.context("A stem just written cannot be read")?;
        if h.frames as usize != n {
            let mut x = wav::frames(&s.file, &h, 0, h.frames)?;
            x.resize(n, [0.; 2]);
            std::fs::remove_file(&s.file)?;
            wav::write(&s.file, &x, rate, 2, wav::Width::Float)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn song(v: Value) -> Result<Song> {
        let mut o = json!({"soundcli": "session/1", "tempo": 120});
        o.as_object_mut().unwrap().extend(v.as_object().unwrap().clone());
        Song::read(&o)
    }
    #[test]
    fn strips_wait_for_what_they_need() -> Result<()> {
        let s = song(json!({
            "tracks": [
                {"name": "Pad", "instrument": "pad", "fx": "duck by=Kick", "sends": {"Room": -9}},
                {"name": "Kick", "instrument": "drums", "to": "Drums"}],
            "buses": [{"name": "Room", "fx": "reverb mix=1"}, {"name": "Drums", "fx": "compressor", "sends": {"Room": -20}}]}))?;
        assert_eq!(order(&s)?, [vec![1], vec![0, 3], vec![2]]);
        let e = song(json!({"tracks": [], "buses": [{"name": "A", "to": "B"}, {"name": "B", "to": "A"}]})).err().unwrap();
        assert!(format!("{e:#}").contains("A, B wait for each other"), "{e:#}");
        for (bad, say) in [
            (json!({"tracks": [{"name": "A", "to": "Drms"}], "buses": [{"name": "Drums"}]}), "Did you mean Drums"),
            (json!({"tracks": [{"name": "A", "gian": 3}]}), "Did you mean gain"),
            (json!({"tracks": [{"name": "A"}, {"name": "a"}]}), "used twice"),
            (json!({"tracks": [{"name": "A", "fx": "duck by=Kik"}, {"name": "Kick"}]}), "Did you mean Kick"),
            (json!({"tracks": [{"name": "A", "parts": [{"notes": "C4"}]}]}), "no instrument"),
        ] {
            let e = song(bad).err().unwrap();
            assert!(format!("{e:#}").contains(say), "{e:#}");
        }
        Ok(())
    }
    #[test]
    fn levels_move_between_their_points() {
        let mut x = vec![[1f32; 2]; 48000];
        let p = |t, v| crate::curve::Point { t, v, hold: false };
        turn(&mut x, &Curve::new(vec![p(0., -120.), p(0.5, -120.), p(0.5001, 0.), p(1., -6.)], false), 48000);
        assert!(x[1000][0] == 0. && x[24100][0] > 0.95 && (x[47999][0] - 0.501).abs() < 0.01);
    }
}
