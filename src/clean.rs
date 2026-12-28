//! Finds what is wrong with a recording, repairs only that, and checks whether
//! each repair helped and left the sound itself whole.
use crate::{
    audio,
    audition::{
        defects, levels,
        settings::{Audio, Voice},
        spectrum, voice,
    },
    clock::Clock,
    dsp::{self, Frame, r},
    filter::Slope,
    fx, listen,
    media::Pcm,
    meter, progress, times,
};
use anyhow::Result;
use serde_json::{Value, json};

/// Everything that is looked for, in the order of repair.
pub const KINDS: [&str; 8] = ["offset", "clipping", "clicks", "hum", "rumble", "bursts", "noise", "sibilance"];

/// What a recording holds: sound and pauses, and whether one voice makes it.
struct Shape {
    phrases: Vec<(f64, f64)>,
    pauses: Vec<(f64, f64)>,
    voice: bool,
    /// Nothing the sound needs lies below this.
    lowest: f64,
}
impl Shape {
    fn new(x: &[Frame], rate: u32, voice: Option<bool>) -> Self {
        // Rumble and an offset must not hide the pauses.
        let phrases: Vec<(f64, f64)> = listen::stretches(&passed(true, x, rate, 80., 24.), rate, 0.25).iter().map(|p| (p.from + 0.02, p.to - 0.08)).collect();
        let end = x.len() as f64 / rate as f64;
        // Notes ring on for a moment, so a pause begins later than it seems.
        let edges = std::iter::once(0.).chain(phrases.iter().map(|p| p.1 + 0.2)).zip(phrases.iter().map(|p| p.0 - 0.05).chain([end]));
        let pauses = edges.filter(|(a, b)| b - a >= 0.12).collect();
        let (clear, lowest) = listen::clear_pitch(x, rate);
        let voice = voice.unwrap_or(clear > 0.35);
        Self { phrases, pauses, voice, lowest: if voice && clear > 0.2 { (0.7 * lowest).clamp(45., 140.) } else { 22. } }
    }
}
/// Level of every 10 ms, dBFS.
fn course(x: &[Frame], rate: u32) -> Vec<f32> {
    x.chunks((rate as usize / 100).max(1)).map(|c| dsp::db(audio::power(c)) as f32).collect()
}
/// The rows of a course that lie in some stretches, without digital silence.
fn inside(list: &[(f64, f64)], rows: &[f32]) -> Vec<f32> {
    let at = |t: f64| ((t * 100.).round() as usize).min(rows.len());
    list.iter().flat_map(|(a, b)| &rows[at(*a)..at(*b).max(at(*a))]).copied().filter(|v| *v > -100.).collect()
}
fn mean(rows: &[f32]) -> f64 {
    dsp::db(rows.iter().map(|v| dsp::power(*v as f64)).sum::<f64>() / rows.len().max(1) as f64)
}
fn passed(high: bool, x: &[Frame], rate: u32, hz: f64, slope: f64) -> Vec<Frame> {
    let mut y = x.to_vec();
    Slope::new(high, rate as f64, hz, slope).run(&mut y);
    y
}

/// One kind of fault, measured whether or not it is bad.
#[derive(Clone, Debug)]
pub struct Reading {
    /// Less is better.
    pub size: f64,
    pub unit: &'static str,
    pub bad: bool,
    pub what: String,
    /// Where it happens, for faults that come and go.
    pub at: Vec<f64>,
    /// Effects that answer it. When the first does not help, the next is tried.
    pub fix: Vec<String>,
}
struct Desk {
    rate: u32,
    channels: usize,
    shape: Shape,
    /// Most noise reduction, dB.
    amount: f64,
}
impl Desk {
    /// Measure one kind of fault. None where it cannot be told.
    fn measure(&self, kind: &str, x: &[Frame]) -> Result<Option<Reading>> {
        let s = Audio::default();
        let rate = self.rate;
        let pcm = || Pcm::from_frames(x.to_vec(), rate, self.channels);
        let time = |sample: usize| sample as f64 / rate as f64;
        let new =
            |size: f64, unit: &'static str, bad: bool, what: String, at: Vec<f64>, fix: &[String]| Ok(Some(Reading { size, unit, bad, what, at, fix: fix.to_vec() }));
        let sound = mean(&inside(&self.shape.phrases, &course(x, rate)));
        match kind {
            "offset" => {
                let n = x.len().max(1) as f64;
                let worst = [0, 1].map(|c| (x.iter().map(|v| v[c] as f64).sum::<f64>() / n).abs()).into_iter().fold(0., f64::max);
                let size = 2. * dsp::db(worst);
                new(size, "dBFS", size > s.dc_dbfs, format!("The wave sits {size:.0} dBFS off its centre"), Vec::new(), &["dc".into()])
            }
            "clipping" => {
                let l = levels::measure(&pcm(), 0., &s)?;
                let at: Vec<f64> = l.flats.iter().map(|f| time(f.sample)).collect();
                new(
                    at.len() as f64,
                    "cut peaks",
                    at.len() >= 4,
                    format!("{} peaks are cut off flat, because the recording level was too high", at.len()),
                    at,
                    &["declip".into()],
                )
            }
            "clicks" => {
                let pcm = pcm();
                let l = levels::measure(&pcm, 0., &s)?;
                let at: Vec<f64> = defects::measure(&pcm, 0., &l.fine, &s)?.clicks.iter().map(|c| time(c.sample)).collect();
                new(at.len() as f64, "clicks", !at.is_empty(), format!("{} clicks or bad joints break the wave", at.len()), at, &["declick".into()])
            }
            "hum" => {
                let list = spectrum::hum(&pcm(), &s)?;
                let Some(h) = list.iter().filter(|h| h.present).max_by(|a, b| a.level.total_cmp(&b.level)) else {
                    return if list.is_empty() { Ok(None) } else { new(dsp::FLOOR, "dBFS", false, String::new(), Vec::new(), &[]) };
                };
                new(
                    h.level,
                    "dBFS",
                    true,
                    format!("Mains hum at {:.0} Hz with overtones, the strongest at {:.0} dBFS", h.mains, h.level),
                    Vec::new(),
                    &[format!("dehum freq={:.0}", h.mains)],
                )
            }
            "rumble" => {
                let hz = self.shape.lowest;
                let size = dsp::db(audio::power(&passed(false, x, rate, 0.75 * hz, 48.))) - sound;
                new(
                    size,
                    "dB against the sound",
                    size > if self.shape.voice { -36. } else { -26. },
                    format!("Rumble below {hz:.0} Hz lies {:.0} dB under the sound and belongs to nothing in it", -size),
                    Vec::new(),
                    &[format!("high-pass freq={hz:.0} slope=24")],
                )
            }
            "noise" => {
                let y = passed(true, x, rate, 100., 24.);
                let calm = inside(&self.shape.pauses, &course(&y, rate));
                if calm.len() < 40 {
                    return Ok(None);
                }
                let level = dsp::median(&calm);
                let size = level - sound;
                // Quiet talk or a ringing room moves up and down, noise stays.
                let steady = dsp::percentile(&calm, 0.75) - dsp::percentile(&calm, 0.25) < 8.;
                let amount = (52. + size).clamp(4., self.amount);
                new(
                    size,
                    "dB against the sound",
                    steady && size > -46. && level > -80.,
                    format!("Steady noise at {level:.0} dBFS, only {:.0} dB under the sound", -size),
                    Vec::new(),
                    &[format!("denoise amount={amount:.0}"), format!("denoise amount={:.0}", amount / 2.)],
                )
            }
            _ if !self.shape.voice => Ok(None),
            _ => {
                let v = voice::measure(&pcm(), 0., 440., &Voice::default())?;
                if kind == "bursts" {
                    let pops: Vec<&voice::Event> = v.events.iter().filter(|e| e.kind == voice::Sound::Pop).collect();
                    let size = pops.iter().map(|e| e.size).fold(-60., f64::max);
                    let places: Vec<String> = pops.iter().take(60).map(|e| format!("[{:.2},{:.2}]", (e.start - 0.03).max(0.), e.end + 0.05)).collect();
                    let cut = format!("high-pass freq={:.0} slope=24 during=[{}]", self.shape.lowest.clamp(70., 120.), places.join(","));
                    return new(
                        size,
                        "dB against the voice",
                        !pops.is_empty(),
                        format!("Bursts of air from P or B sounds hit the microphone {}", times(pops.len())),
                        pops.iter().map(|e| e.start).collect(),
                        &["deplosive".into(), cut],
                    );
                }
                let (sharp, level, pitch) = (v.track.get("sibilance"), v.track.get("level"), v.track.get("pitch"));
                let sung: Vec<f32> = level.iter().zip(pitch).filter(|(_, p)| p.is_finite()).map(|(l, _)| *l).collect();
                let hits: Vec<(f64, f32)> = v
                    .events
                    .iter()
                    .filter(|e| e.kind == voice::Sound::Sibilant)
                    .map(|e| (e.start, sharp[v.track.range(e.start, e.end)].iter().copied().fold(-120f32, f32::max)))
                    .collect();
                if sung.len() < 50 || hits.len() < 3 {
                    return Ok(None);
                }
                let usual = dsp::percentile(&sung, 0.7);
                let size = dsp::percentile(&hits.iter().map(|h| h.1).collect::<Vec<_>>(), 0.8) - usual;
                let at = hits.iter().filter(|h| h.1 as f64 - usual > -7.).map(|h| h.0).collect();
                new(
                    size,
                    "dB against the voice",
                    size > -7.,
                    format!("Sharp S and T sounds reach {:.0} dB {} the voice", size.abs(), if size < 0. { "under" } else { "over" }),
                    at,
                    &["de-esser".into(), "de-esser threshold=-19".into()],
                )
            }
        }
    }
    /// How a repair changed the sound itself, in dB: the level of its middle
    /// range while it sounds.
    fn harm(&self, x: &[Frame], y: &[Frame]) -> f64 {
        let middle = |x: &[Frame]| mean(&inside(&self.shape.phrases, &course(&passed(false, &passed(true, x, self.rate, 300., 12.), self.rate, 4000., 12.), self.rate)));
        middle(y) - middle(x)
    }
}

pub struct Wish<'a> {
    /// Treat only these kinds. Empty means all.
    pub only: &'a [String],
    pub skip: &'a [String],
    /// Most noise reduction, dB.
    pub amount: f64,
    /// Say what the recording holds instead of finding out.
    pub voice: Option<bool>,
    /// Measure and name the repairs, but change nothing.
    pub propose: bool,
}
pub struct Cleaned {
    pub frames: Vec<Frame>,
    /// Effects that did it, as text.
    pub chain: String,
    pub report: Value,
}
pub fn run(x: &[Frame], rate: u32, channels: usize, w: &Wish) -> Result<Cleaned> {
    let shape = Shape::new(x, rate, w.voice);
    // What was recorded does not change when a fault goes.
    let voice = Some(shape.voice);
    let mut d = Desk { rate, channels, shape, amount: w.amount };
    let clock = Clock::plain();
    let load = fx::from_file(rate);
    let play = |text: &str, x: &[Frame]| -> Result<Vec<Frame>> {
        let mut y = x.to_vec();
        fx::run(&fx::parse(&json!(text), &clock)?, &fx::Job { rate, clock: &clock, scale: None, other: &load }, &mut y)?;
        Ok(y)
    };
    let mut now = x.to_vec();
    let mut chain: Vec<String> = Vec::new();
    let (mut done, mut left, mut fine, mut unknown) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let wanted: Vec<&str> = KINDS.into_iter().filter(|k| (w.only.is_empty() || w.only.iter().any(|o| o == k)) && !w.skip.iter().any(|o| o == k)).collect();
    for (i, kind) in wanted.iter().enumerate() {
        progress::check()?;
        progress::say(i as f64 / wanted.len() as f64, &format!("looking for {kind}"));
        let Some(a) = d.measure(kind, &now)? else {
            unknown.push(*kind);
            continue;
        };
        if !a.bad {
            fine.push(*kind);
            continue;
        }
        let mut o = json!({"kind": kind, "what": a.what});
        if !a.at.is_empty() {
            o["at"] = json!(a.at.iter().take(12).map(|t| r(*t, 2)).collect::<Vec<_>>());
        }
        if w.propose {
            chain.push(a.fix[0].clone());
            o["fix"] = json!(a.fix[0]);
            done.push(o);
            continue;
        }
        o["unit"] = json!(a.unit);
        o["before"] = r(a.size, 1);
        let mut undone = Vec::new();
        for fix in &a.fix {
            let mut y = play(fix, &now)?;
            let mut fix = fix.clone();
            if *kind == "clipping" {
                // Redrawn peaks are higher than the format allows.
                let peak = meter::true_peak(&y);
                if peak > -1. {
                    let down = format!("gain db={:.1}", -1.05 - peak);
                    y = play(&down, &y)?;
                    fix = format!("{fix} | {down}");
                }
            }
            let b = d.measure(kind, &y)?;
            let after = b.as_ref().map_or(dsp::FLOOR, |b| b.size);
            let harm = if *kind == "clipping" { 0. } else { d.harm(&now, &y) };
            let helped = b.is_none_or(|b| !b.bad) || after < a.size - 0.1 * a.size.abs().max(5.);
            if !helped || harm.abs() > 1. {
                undone.push(json!({"fix": fix, "after": r(after, 1), "why": if helped { format!("It changed the sound itself by {harm:.1} dB") } else { "It did not help".into() }}));
                continue;
            }
            let part = course(&now.iter().zip(&y).map(|(p, q)| [p[0] - q[0], p[1] - q[1]]).collect::<Vec<_>>(), rate);
            o["fix"] = json!(fix);
            o["after"] = r(after, 1);
            for (name, list) in [("inSound", &d.shape.phrases), ("inPauses", &d.shape.pauses)] {
                let part = inside(list, &part);
                if part.len() >= 20 {
                    o["removedDb"][name] = r(mean(&part), 1);
                }
            }
            o["soundChangedDb"] = r(harm, 2);
            now = y;
            d.shape = Shape::new(&now, rate, voice);
            chain.push(fix);
            break;
        }
        if o["fix"].is_null() {
            o["undone"] = json!(undone);
            left.push(o);
        } else {
            done.push(o);
        }
    }
    let mut report = json!({"holds": if d.shape.voice { "one voice" } else { "music or several sounds" }, "repaired": done, "fine": fine});
    if !left.is_empty() {
        report["notRepaired"] = json!(left);
    }
    if !unknown.is_empty() {
        report["cannotTell"] = json!(unknown);
    }
    Ok(Cleaned { frames: now, chain: chain.join(" | "), report })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        filter::Dice,
        session::{Options, Song, render},
        track::tests::voice,
    };
    const RATE: u32 = 48000;
    const ALL: Wish = Wish { only: &[], skip: &[], amount: 12., voice: None, propose: false };
    /// Five phrases with pauses between them.
    fn sung() -> Vec<Frame> {
        let mut x = vec![[0f32; 2]; 48000];
        for hz in [220., 262., 196., 247., 220.] {
            let mut p = voice(|t| hz * (1. + 0.004 * (33. * t).sin()), 1.4, RATE);
            audio::fade(&mut p, 2400, 4800);
            x.extend(p);
            x.extend(vec![[0.; 2]; 28800]);
        }
        x
    }
    fn kinds(o: &Value, list: &str) -> Vec<String> {
        o[list].as_array().into_iter().flatten().map(|r| r["kind"].as_str().or(r.as_str()).unwrap().to_owned()).collect()
    }
    #[test]
    fn planted_faults_are_found_and_repaired() -> Result<()> {
        let x = sung();
        let (mut d, mut r) = (Dice::new(4), Dice::new(9));
        let mut low = 0f64;
        let mut y: Vec<Frame> = x
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let t = i as f64 / RATE as f64;
                low += (r.normal() - low) * 0.002;
                let hum: f64 = (1..8).map(|k| (std::f64::consts::TAU * 50.02 * k as f64 * t).sin() * 0.004 / k as f64).sum();
                [v[0] + (hum + 0.0016 * d.normal() + 0.3 * low * (std::f64::consts::TAU * 24. * t).sin() + 0.01) as f32; 2]
            })
            .collect();
        for k in 0..6 {
            (0..4).for_each(|i| y[60000 + k * 70000 + i] = [y[60000 + k * 70000 + i][0] + [0.4, -0.3, 0.2, -0.1][i]; 2]);
        }
        let c = run(&y, RATE, 1, &ALL)?;
        assert_eq!(kinds(&c.report, "repaired"), ["offset", "clicks", "hum", "rumble", "noise"], "{:#}", c.report);
        assert!(c.chain.starts_with("dc | declick | dehum freq=50 | high-pass freq=") && c.report["holds"] == "one voice", "{}", c.chain);
        assert!(c.report["repaired"].as_array().unwrap().iter().all(|r| r["soundChangedDb"].as_f64().unwrap().abs() < 0.3), "{:#}", c.report);
        // Behind the same high-pass the voice is what it was.
        let clock = Clock::plain();
        let part = c.chain.split(" | ").find(|p| p.starts_with("high-pass")).unwrap();
        let through = |a: &[Frame]| -> Result<Vec<Frame>> {
            let mut a = a.to_vec();
            fx::run(&fx::parse(&json!(part), &clock)?, &fx::Job { rate: RATE, clock: &clock, scale: None, other: &fx::from_file(RATE) }, &mut a)?;
            Ok(a)
        };
        let clean = through(&x)?;
        let off = |a: &[Frame]| dsp::db(audio::power(&a.iter().zip(&clean).map(|(a, b)| [a[0] - b[0]; 2]).collect::<Vec<_>>()));
        let (was, now) = (off(&through(&y)?), off(&c.frames));
        assert!(now < was - 7., "{was} {now}");
        // The chain does the same again as an effect chain, for example on a track.
        assert!(fx::parse(&json!(c.chain), &Clock::plain())?.len() == 5);
        Ok(())
    }
    #[test]
    fn a_clean_recording_is_left_alone() -> Result<()> {
        let x = sung();
        let c = run(&x, RATE, 1, &ALL)?;
        assert!(c.frames == x && c.chain.is_empty() && kinds(&c.report, "repaired").is_empty(), "{:#}", c.report);
        let band = json!({"soundcli": "session/1", "tempo": 110, "tracks": [
            {"name": "Drums", "instrument": "drums", "parts": [{"at": "1", "pattern": {"kick": "x...x...x...x...", "snare": "....x.......x...", "hat": "x.x.x.x.x.x.x.x."}, "times": 4}]},
            {"name": "Bass", "instrument": "bass-guitar", "parts": [{"at": "1", "chords": "Am | F | C | G", "play": {"pattern": "x...x...", "low": true}}]},
            {"name": "Piano", "instrument": "piano", "parts": [{"at": "1", "chords": "Am7 | Fmaj7 | C | G7"}]}]});
        let y = render(&Song::read(&band)?, &Options::default())?.mix;
        let c = run(&y, RATE, 2, &ALL)?;
        assert!(c.chain.is_empty() && c.report["holds"] != "one voice", "{:#}", c.report);
        Ok(())
    }
    #[test]
    fn cut_peaks_are_redrawn_below_full_scale() -> Result<()> {
        let x: Vec<Frame> = sung().iter().map(|v| v.map(|s| (s * 2.6).clamp(-1., 1.))).collect();
        let c = run(&x, RATE, 1, &Wish { only: &["clipping".into()], ..ALL })?;
        assert!(c.chain.starts_with("declip | gain db=-") && meter::true_peak(&c.frames) <= -0.9, "{} {:#}", c.chain, c.report);
        let p = run(&x, RATE, 1, &Wish { only: &["clipping".into()], propose: true, ..ALL })?;
        assert!(p.frames == x && p.report["repaired"][0]["fix"] == "declip");
        Ok(())
    }
}
