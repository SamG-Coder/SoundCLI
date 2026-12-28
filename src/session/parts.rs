//! Parts: what an instrument plays, written as notes, chords, a rhythm grid or
//! a MIDI file, and turned into single notes.
use crate::{
    clock::Clock,
    curve::Curve,
    files,
    filter::Dice,
    music::{
        midi,
        notation::{self, Span},
        theory::{self, Chord, Scale},
    },
    param::{self, Param, Values, choice, num, text},
    problem,
    synth::{Event, Patch},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};

/// One note, in quarter notes from the start of the session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub at: f64,
    pub length: f64,
    pub pitch: f64,
    pub force: f64,
    /// Seconds after its place, for the strings of a strum.
    pub late: f64,
}
fn line(at: f64, length: f64, pitch: f64, force: f64) -> Line {
    Line { at, length, pitch, force, late: 0. }
}
/// What the parts of one track need to know.
pub struct Setting<'a> {
    pub clock: &'a Clock,
    pub key: Option<&'a Scale>,
    pub patch: &'a Patch,
}

const KEYS: [&str; 15] = ["at", "times", "until", "length", "notes", "chords", "play", "pattern", "steps", "midi", "track", "transpose", "force", "gate", "about"];
const PLAY: &[Param] = &[
    choice(
        "style",
        &["hold", "strum", "pick", "arp", "stabs", "bass"],
        "Hold whole chords, strum or pick them like a guitar, break them up, hit them in a rhythm, or play their bass notes",
    ),
    text("pattern", "Rhythm. Strums use D for down, U for up, X for a damped stroke and . for a rest. Stabs, arps and bass use x, X, o and ."),
    text("line", "Notes by number. For bass 1 is the root, 3 and 5 chord tones, 8 the octave. For pick 1 to 6 are strings and b the bass string. - holds, . rests"),
    text("steps", "Length of one step, such as 1/8 or 1/16"),
    choice("order", &["up", "down", "up-down", "random"], "Order of an arpeggio"),
    num("octaves", "", 1., 4., 1., "Octaves an arpeggio runs through"),
    text("centre", "Middle of the chords, such as C4. Usually chosen for the instrument"),
    param::flag("low", false, "Add the bass note one or two octaves below, like a left hand"),
    num("gate", "", 0.05, 4., 1., "Length of the notes as a share of their place"),
    num("spread", "ms", 0., 200., 11., "Time between the strings of a strum"),
];
/// Description for the guide.
pub fn play_settings() -> Value {
    param::describe_all(PLAY)
}

/// All parts of a track, in order of time. Remarks are added to `warn`.
pub fn read(v: &Value, s: &Setting, warn: &mut Vec<String>) -> Result<Vec<Line>> {
    let mut out = Vec::new();
    let single = v.is_object();
    let list = if single {
        std::slice::from_ref(v)
    } else {
        v.as_array().ok_or_else(|| problem("bad-part", format!("{v} is not a list of parts"), "Write parts as [{\"at\": \"1\", \"notes\": \"C4:1/4 E4 G4:1/2\"}]"))?
    };
    for (i, p) in list.iter().enumerate() {
        one(p, s, warn, &mut out).with_context(|| format!("Part {i}"))?;
    }
    out.sort_by(|a, b| a.at.total_cmp(&b.at).then(a.pitch.total_cmp(&b.pitch)));
    let far: Vec<&Line> = out.iter().filter(|l| !s.patch.drums() && (l.pitch < s.patch.range.0 as f64 || l.pitch > s.patch.range.1 as f64)).collect();
    if let Some(f) = far.first() {
        warn.push(format!(
            "{} of {} notes lie outside the natural range of {} ({} to {}), such as {}",
            far.len(),
            out.len(),
            s.patch.name,
            theory::name(s.patch.range.0),
            theory::name(s.patch.range.1),
            theory::name(f.pitch as i32)
        ));
    }
    Ok(out)
}
fn one(p: &Value, s: &Setting, warn: &mut Vec<String>, out: &mut Vec<Line>) -> Result<()> {
    let o = p.as_object().ok_or_else(|| problem("bad-part", format!("{p} is not a part"), "Write {\"at\": \"1\", \"notes\": \"C4:1/4 E4\"}"))?;
    super::known("a part", o, &KEYS)?;
    let at = match &p["at"] {
        Value::Null => 0.,
        v => s.clock.quarters(v)?,
    };
    ensure!(at >= -1e-9, problem("bad-time", format!("The part starts before the session, at {}", p["at"]), "Bars count from 1"));
    let (bar, beat) = (s.clock.bar_length(at), s.clock.beat_length(at));
    let kinds: Vec<&str> = ["notes", "chords", "pattern", "midi"].into_iter().filter(|k| !p[*k].is_null()).collect();
    ensure!(
        kinds.len() == 1,
        problem(
            "bad-part",
            if kinds.is_empty() { "The part holds nothing to play".into() } else { format!("The part holds {} at once", kinds.join(" and ")) },
            "Give each part one of notes, chords, pattern or midi"
        )
    );
    let step = |usual: &str| -> Result<f64> {
        let text = p["steps"].as_str().unwrap_or(usual);
        notation::length(text, beat).ok_or_else(|| problem("bad-part", format!("steps cannot be {text:?}"), "Use a note value such as 1/16 or 1/8t"))
    };
    let (mut lines, natural) = match kinds[0] {
        "notes" => notes(&p["notes"], bar, beat, warn)?,
        "chords" => {
            let text = p["chords"].as_str().ok_or_else(|| problem("bad-chord", format!("chords cannot be {}", p["chords"]), "Write \"Am7 | Dm7 G7 | C\""))?;
            let (spans, length) = notation::progression(text, s.key, bar, beat)?;
            (chords(&spans, length, &p["play"], s, beat, bar)?, length)
        }
        "pattern" => grid(&p["pattern"], step("1/16")?, bar, s, warn)?,
        _ => from_midi(p)?,
    };
    if kinds[0] != "chords" {
        ensure!(p["play"].is_null(), problem("bad-part", "play belongs to chords", "Give chords, or leave play out"));
    }
    let number = |k: &str, usual: f64, lo: f64, hi: f64| match &p[k] {
        Value::Null => Ok(usual),
        v => v.as_f64().filter(|v| (lo..=hi).contains(v)).ok_or_else(|| problem("bad-value", format!("{k} cannot be {v}"), format!("Use {lo} to {hi}"))),
    };
    let (up, force, gate) = (number("transpose", 0., -60., 60.)?, number("force", 1., 0., 2.)?, number("gate", 1., 0.05, 4.)?);
    for l in &mut lines {
        l.pitch += up;
        l.force = (l.force * force).clamp(0., 1.);
        l.length *= gate;
    }
    let whole = (natural / bar - 1e-6).ceil().max(1.) * bar;
    let length = match &p["length"] {
        Value::Null => whole,
        v => s.clock.length_quarters(v, at)?,
    };
    ensure!(length > 0., problem("bad-value", "The part has no length", ""));
    let times = match (&p["times"], &p["until"]) {
        (Value::Null, Value::Null) => 1.,
        (Value::Null, u) => {
            let end = s.clock.quarters(u)?;
            ensure!(end > at, problem("bad-time", format!("until {u} lies before the start of the part"), ""));
            (end - at) / length
        }
        (t, Value::Null) => {
            t.as_f64().filter(|t| (1.0..=10000.).contains(t)).ok_or_else(|| problem("bad-value", format!("times cannot be {t}"), "Use a whole number from 1"))?
        }
        _ => return Err(problem("bad-part", "The part has both times and until", "Use one of them")),
    };
    let end = at + times * length;
    for k in 0..times.ceil() as usize {
        let from = at + k as f64 * length;
        for l in &lines {
            let start = from + l.at;
            // What lies after the length belongs to the next repeat.
            if l.at < length - 1e-9 && start < end - 1e-9 {
                out.push(Line { at: start, length: if times > 1. || !p["length"].is_null() { l.length.min(end - start) } else { l.length }, ..*l });
            }
        }
    }
    Ok(())
}
fn notes(v: &Value, bar: f64, beat: f64, warn: &mut Vec<String>) -> Result<(Vec<Line>, f64)> {
    if let Some(t) = v.as_str() {
        let (list, length, remarks) = notation::melody(t, bar, beat)?;
        warn.extend(remarks);
        return Ok((list.iter().map(|n| line(n.at, n.length, n.pitch, n.force)).collect(), length));
    }
    let bad = |v: &Value| {
        problem("bad-notes", format!("{v} is not a note"), "Write [beat, note, length, force], such as [0, \"C4\", 1, 0.8]. Beats count from 0 at the start of the part")
    };
    let mut out = Vec::new();
    for n in v.as_array().ok_or_else(|| bad(v))? {
        let at = n[0].as_f64().filter(|a| *a >= 0.).ok_or_else(|| bad(n))? * beat;
        let length = match &n[2] {
            Value::Null => beat,
            Value::Number(l) => l.as_f64().unwrap_or(1.) * beat,
            Value::String(l) => notation::length(l, beat).ok_or_else(|| bad(n))?,
            _ => return Err(bad(n)),
        };
        let force = if n[3].is_null() { 0.8 } else { n[3].as_f64().filter(|f| (0.0..=1.).contains(f)).ok_or_else(|| bad(n))? };
        let pitches = n[1].as_array().map_or(std::slice::from_ref(&n[1]), Vec::as_slice);
        for p in pitches {
            let pitch = match p {
                Value::Number(x) => x.as_f64().filter(|x| (0.0..=127.).contains(x)).ok_or_else(|| bad(n))?,
                Value::String(t) => theory::need_note(t)? as f64,
                _ => return Err(bad(n)),
            };
            out.push(line(at, length, pitch, force));
        }
    }
    let end = out.iter().map(|l| l.at + l.length).fold(0., f64::max);
    Ok((out, end))
}
/// Rows of steps: `{"kick": "x...x...", "hat": "x.x.x.x."}`. Short rows repeat.
fn grid(v: &Value, step: f64, bar: f64, s: &Setting, warn: &mut Vec<String>) -> Result<(Vec<Line>, f64)> {
    let o = v
        .as_object()
        .filter(|o| !o.is_empty())
        .ok_or_else(|| problem("bad-rhythm", format!("{v} is not a pattern"), "Write {\"kick\": \"x...x...\", \"snare\": \"....x...\"}"))?;
    let mut rows = Vec::new();
    for (name, text) in o {
        let text = text.as_str().ok_or_else(|| problem("bad-rhythm", format!("The row {name} cannot be {text}"), "Write steps such as \"x...x...\""))?;
        let steps = notation::rhythm(text).with_context(|| format!("Row {name}"))?;
        rows.push((name, s.patch.row(name)?, steps));
    }
    let longest = rows.iter().map(|r| r.2.len()).max().unwrap_or(0);
    let mut out = Vec::new();
    for (name, pitch, steps) in &rows {
        if longest % steps.len() != 0 {
            warn.push(format!("The row {name} has {} steps, which does not divide {longest}", steps.len()));
        }
        for i in 0..longest {
            let (force, roll) = steps[i % steps.len()];
            if force <= 0. {
                continue;
            }
            let at = i as f64 * step;
            if roll {
                // A roll of short hits that grows towards its end.
                for k in 0..4 {
                    out.push(line(at + k as f64 * step / 4., step / 4., *pitch, force * (0.55 + 0.15 * k as f64)));
                }
            } else {
                // A tuned note lasts until the next step of its row.
                let next = if s.patch.drums() { 1 } else { (1..=steps.len()).find(|k| steps[(i + k) % steps.len()].0 > 0.).unwrap_or(1) };
                out.push(line(at, step * next as f64, *pitch, force));
            }
        }
    }
    let length = longest as f64 * step;
    if (length / bar).fract() > 1e-6 && (1. - (length / bar).fract()) > 1e-6 {
        warn.push(format!("The pattern has {longest} steps, but a bar holds {}", bar / step));
    }
    Ok((out, length))
}
fn from_midi(p: &Value) -> Result<(Vec<Line>, f64)> {
    let name = files::text(p, "midi")?;
    let song = midi::read(&files::input(name)?)?;
    let names = || {
        song.parts
            .iter()
            .enumerate()
            .map(|(i, p)| format!("{i} {}", if p.name.is_empty() { format!("channel {}", p.channel) } else { p.name.clone() }))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let part = match &p["track"] {
        Value::Null if song.parts.len() == 1 => 0,
        Value::Null => return Err(problem("missing-setting", format!("{name} holds {} tracks", song.parts.len()), format!("Name one with track: {}", names()))),
        Value::Number(n) => n.as_u64().unwrap_or(u64::MAX) as usize,
        v => song.parts.iter().position(|p| Some(p.name.as_str()) == v.as_str()).unwrap_or(usize::MAX),
    };
    let part = song.parts.get(part).ok_or_else(|| problem("bad-value", format!("{name} has no track {}", p["track"]), format!("It holds {}", names())))?;
    let end = part.notes.iter().map(|n| n.at + n.length).fold(0., f64::max);
    Ok((part.notes.iter().map(|n| line(n.at, n.length, n.pitch, n.force)).collect(), end))
}

/// Words of a line of numbers.
fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| c.is_whitespace() || c == '|').filter(|w| !w.is_empty()).collect()
}
fn chords(spans: &[Span], length: f64, play: &Value, s: &Setting, beat: f64, bar: f64) -> Result<Vec<Line>> {
    let low = s.patch.group() == "bass";
    let given = match play {
        Value::Null => Map::new(),
        Value::String(t) => Map::from_iter([("style".to_owned(), json!(t))]),
        Value::Object(o) => o.clone(),
        _ => return Err(problem("bad-value", format!("play cannot be {play}"), "Use a word such as \"strum\", or {\"style\": \"arp\", \"steps\": \"1/16\"}")),
    };
    let v = Values::read("play", PLAY, &given, &[], s.clock)?;
    let style = if v.given("style") {
        v.word("style")
    } else if low {
        "bass"
    } else {
        "hold"
    };
    let gate = v.num("gate");
    let guitar = s.patch.group() == "guitars" && !matches!(s.patch.name.as_str(), "harp" | "koto");
    let centre = match v.text("centre") {
        Some(t) => theory::need_note(t)?,
        None => 62.clamp(s.patch.range.0 + 8, (s.patch.range.1 - 8).max(s.patch.range.0 + 8)),
    };
    // Lay every chord under the hand, near the one before.
    let mut last: Option<Vec<i32>> = None;
    let hands: Vec<Option<(Chord, Vec<Option<i32>>)>> = spans
        .iter()
        .map(|p| {
            let c = p.chord.clone()?;
            let notes = if guitar || matches!(style, "strum" | "pick") {
                c.guitar().to_vec()
            } else {
                let n = c.close(centre, last.as_deref());
                last = Some(n.clone());
                n.into_iter().map(Some).collect()
            };
            Some((c, notes))
        })
        .collect();
    let find = |t: f64| spans.iter().position(|p| t >= p.at - 1e-6 && t < p.at + p.length - 1e-6);
    let steps = |usual: &str| -> Result<f64> {
        let t = v.text("steps").unwrap_or(usual);
        notation::length(t, beat).ok_or_else(|| problem("bad-value", format!("play steps cannot be {t:?}"), "Use a note value such as 1/8 or 1/16"))
    };
    let mut out = Vec::new();
    match style {
        "hold" => {
            for (p, h) in spans.iter().zip(&hands) {
                for n in h.iter().flat_map(|h| h.1.iter().flatten()) {
                    out.push(line(p.at, p.length * 0.99 * gate, *n as f64, 0.75));
                }
            }
        }
        "strum" => {
            let step = steps("1/8")?;
            let whole = (bar / step).round() as usize;
            let usual: String = if whole == 8 { "D.DU.UDU".into() } else { "D".to_owned() + &".DU".repeat(whole)[..whole.saturating_sub(1)] };
            let text: Vec<char> = v.text("pattern").unwrap_or(&usual).chars().filter(|c| !c.is_whitespace() && *c != '|').collect();
            if let Some(c) = text.iter().find(|c| !"DUXduxy.-_".contains(**c)) {
                return Err(problem("bad-rhythm", format!("{c:?} is not a stroke"), "Use D or d for down, U or u for up, X for a damped stroke and . for a rest"));
            }
            ensure!(!text.is_empty(), problem("bad-rhythm", "The strum pattern is empty", ""));
            let count = (length / step).round() as usize;
            for i in 0..count {
                let (t, c) = (i as f64 * step, text[i % text.len()]);
                let Some(((_, hand), span)) = find(t).and_then(|k| Some((hands[k].as_ref()?, &spans[k]))) else { continue };
                if ".-_".contains(c) {
                    continue;
                }
                let next = (i + 1..count).find(|k| !".-_".contains(text[k % text.len()])).map_or(length, |k| k as f64 * step);
                let ring = if c.eq_ignore_ascii_case(&'x') { 0.12 * step } else { (next.min(span.at + span.length) - t) * gate };
                let up = c.eq_ignore_ascii_case(&'u');
                let strings: Vec<i32> = hand.iter().flatten().copied().collect();
                // Up strokes catch the thin strings only.
                let strings: Vec<i32> = if up { strings.iter().rev().take(4).copied().collect() } else { strings };
                let on = (t / beat).fract() < 1e-6;
                let force = (if on { 0.82 } else { 0.7 }) * if c.is_lowercase() { 0.72 } else { 1. } * if up { 0.86 } else { 1. };
                for (k, n) in strings.iter().enumerate() {
                    out.push(Line { late: k as f64 * v.num("spread") / 1000. * if up { 0.7 } else { 1. }, ..line(t, ring, *n as f64, force * (1. - 0.03 * k as f64)) });
                }
            }
        }
        "pick" => {
            let step = steps("1/8")?;
            let text = v.text("line").unwrap_or(if (bar / step - 6.).abs() < 1e-6 { "b 3 2 1 2 3" } else { "b 3 2 3 1 3 2 3" });
            let tokens = words(text);
            ensure!(!tokens.is_empty(), problem("bad-rhythm", "The line is empty", ""));
            for i in 0..(length / step).round() as usize {
                let (t, w) = (i as f64 * step, tokens[i % tokens.len()]);
                let Some(((_, hand), span)) = find(t).and_then(|k| Some((hands[k].as_ref()?, &spans[k]))) else { continue };
                for c in w.chars().filter(|c| !matches!(c, '.' | '-')) {
                    let n = match c {
                        'b' | 'B' => hand.iter().flatten().next().copied(),
                        // Strings count from the thinnest. A silent one gives way to its neighbour.
                        '1'..='6' => {
                            let k = 6 - (c as usize - '0' as usize);
                            hand.get(k).copied().flatten().or_else(|| hand.iter().skip(k).flatten().next().copied())
                        }
                        _ => return Err(problem("bad-rhythm", format!("{w:?} is not a string"), "Use 1 to 6, b for the bass string, and . for a rest")),
                    };
                    if let Some(n) = n {
                        out.push(line(t, (span.at + span.length - t).max(step) * gate, n as f64, if c == 'b' { 0.8 } else { 0.66 }));
                    }
                }
            }
        }
        "arp" | "stabs" => {
            let step = steps(if style == "arp" { "1/16" } else { "1/8" })?;
            let beats = notation::rhythm(v.text("pattern").unwrap_or(if style == "arp" { "x" } else { "x..x..x." }))?;
            let mut dice = Dice::new(11);
            let (mut k, mut inside) = (0usize, usize::MAX);
            for i in 0..(length / step).round() as usize {
                let (t, (force, _)) = (i as f64 * step, beats[i % beats.len()]);
                let Some(at) = find(t) else { continue };
                let Some((_, hand)) = &hands[at] else { continue };
                if force <= 0. {
                    continue;
                }
                let notes: Vec<i32> = hand.iter().flatten().copied().collect();
                let next = (1..=beats.len()).find(|n| beats[(i + n) % beats.len()].0 > 0.).unwrap_or(1) as f64 * step;
                if style == "stabs" {
                    notes.iter().for_each(|n| out.push(line(t, step.min(next) * 0.9 * gate, *n as f64, force)));
                    continue;
                }
                // Every chord starts its figure again.
                if inside != at {
                    (k, inside) = (0, at);
                }
                let mut ladder: Vec<i32> = (0..v.num("octaves") as i32).flat_map(|o| notes.iter().map(move |n| n + 12 * o)).collect();
                match v.word("order") {
                    "down" => ladder.reverse(),
                    "up-down" => {
                        let back: Vec<i32> = ladder.iter().rev().skip(1).take(ladder.len().saturating_sub(2)).copied().collect();
                        ladder.extend(back);
                    }
                    _ => {}
                }
                let n = if v.word("order") == "random" { ladder[(dice.unit() * ladder.len() as f64) as usize] } else { ladder[k % ladder.len()] };
                out.push(line(t, next.min(step) * 0.95 * gate, n as f64, force));
                k += 1;
            }
        }
        _ => {
            let step = steps("1/8")?;
            let floor = s.patch.range.0.clamp(28, 40);
            let text = v.text("line").map(str::to_owned);
            let beats = match (&text, v.text("pattern")) {
                (None, Some(p)) => Some(notation::rhythm(p)?),
                _ => None,
            };
            let count = (length / step).round() as usize;
            let tokens: Vec<&str> = text.as_deref().map_or(vec!["1"], words);
            ensure!(!tokens.is_empty(), problem("bad-rhythm", "The line is empty", ""));
            let mut i = 0;
            while i < count {
                let t = i as f64 * step;
                let Some(at) = find(t) else { break };
                let (span, hand) = (&spans[at], &hands[at]);
                let first = (t - span.at).abs() < step * 0.5;
                let (word, force) = match (&text, &beats) {
                    (Some(_), _) => (tokens[i % tokens.len()], 0.8),
                    (None, Some(b)) => {
                        if b[i % b.len()].0 > 0. {
                            ("1", b[i % b.len()].0)
                        } else {
                            (".", 0.)
                        }
                    }
                    // Without a rhythm the root sounds once per chord.
                    (None, None) => (if first { "1" } else { "." }, 0.8),
                };
                i += 1;
                let Some((c, _)) = hand else { continue };
                if matches!(word, "." | "-") {
                    continue;
                }
                let root = c.low(floor);
                let shift = 12 * (word.matches('\'').count() as i32 - word.matches(',').count() as i32);
                let n = match word.trim_end_matches(['\'', ',']) {
                    "1" => root,
                    "8" => root + 12,
                    d => {
                        // The chord tone that belongs to this number.
                        let near = match d {
                            "2" | "9" => 2,
                            "3" | "10" => 4,
                            "4" | "11" => 5,
                            "5" => 7,
                            "6" | "13" => 9,
                            "7" => 10,
                            _ => {
                                return Err(problem(
                                    "bad-rhythm",
                                    format!("{word:?} is not a step of a bass line"),
                                    "Use 1, 3, 5, 7 or 8, with ' for an octave up, , for one down, - to hold and . to rest",
                                ));
                            }
                        };
                        let base = floor + (c.root - floor).rem_euclid(12);
                        base + c.tones.iter().copied().map(|t| t % 12).min_by_key(|t| (t - near).abs()).filter(|t| (t - near).abs() <= 1).unwrap_or(near)
                    }
                };
                // Hold through dashes, or to the next note.
                let held = match (&text, &beats) {
                    (Some(_), _) => 1 + (i..count).take_while(|k| tokens[k % tokens.len()] == "-").count(),
                    (None, Some(b)) => (1..=b.len()).find(|k| b[(i - 1 + k) % b.len()].0 > 0.).unwrap_or(1),
                    _ => count,
                } as f64;
                out.push(line(t, (held * step).min(span.at + span.length - t) * 0.96 * gate, (n + shift) as f64, force));
            }
        }
    }
    if v.flag("low") {
        for (p, h) in spans.iter().zip(&hands) {
            if let Some((c, notes)) = h {
                let top = notes.iter().flatten().min().copied().unwrap_or(48);
                let n = c.low((top - 21).clamp(s.patch.range.0, 45));
                out.push(line(p.at, p.length * 0.99, n as f64, 0.78));
            }
        }
    }
    Ok(out)
}

/// How far off-beat notes are moved: share of a triplet and the note that swings.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Swing {
    pub amount: f64,
    /// Quarter notes.
    pub note: f64,
}
impl Swing {
    pub fn read(v: &Value) -> Result<Self> {
        let bad = || problem("bad-value", format!("swing cannot be {v}"), "Use 0 (straight) to 1 (triplets), or {\"amount\": 0.6, \"note\": \"1/16\"}");
        let share = |v: &Value| v.as_f64().filter(|a| (0.0..=1.).contains(a)).ok_or_else(bad);
        Ok(match v {
            Value::Null => Self { amount: 0., note: 0.5 },
            Value::Object(_) => Self {
                amount: share(&v["amount"])?,
                note: if v["note"].is_null() { 0.5 } else { v["note"].as_str().and_then(crate::clock::note_value).ok_or_else(bad)? },
            },
            v => Self { amount: share(v)?, note: 0.5 },
        })
    }
    fn at(self, q: f64) -> f64 {
        if self.amount <= 0. {
            return q;
        }
        let pair = 2. * self.note;
        let whole = (q / pair + 1e-9).floor();
        let x = (q / pair - whole).max(0.);
        let m = 0.5 + self.amount / 6.;
        (whole + if x < 0.5 - 1e-9 { x * 2. * m } else { m + (x - 0.5) * 2. * (1. - m) }) * pair
    }
}
/// Notes in seconds. `loose` adds the small errors of a person.
pub fn events(lines: &[Line], clock: &Clock, swing: Swing, loose: f64, seed: u64) -> Vec<Event> {
    let mut dice = Dice::new(seed);
    lines
        .iter()
        .map(|l| {
            let (a, b) = (clock.seconds(swing.at(l.at)), clock.seconds(swing.at(l.at + l.length)));
            let (late, force) = if loose > 0. { (loose * 0.011 * dice.normal().clamp(-2.5, 2.5), loose * 0.1 * dice.normal()) } else { (0., 0.) };
            Event { at: (a + l.late + late).max(0.), seconds: (b - a - l.late).max(0.01), pitch: l.pitch, force: (l.force + force).clamp(0.02, 1.) }
        })
        .collect()
}
/// Level points that follow the session, or a plain number.
pub fn level(v: &Value, name: &str, unit: &str, lo: f64, hi: f64, usual: f64, clock: &Clock) -> Result<Curve> {
    let wrong = || problem("bad-value", format!("{name} cannot be {v}"), format!("Use {lo} to {hi} {unit}, or points such as [[\"1\", {lo}], [\"9\", {usual}]]"));
    let c = match v {
        Value::Null => Curve::fixed(usual),
        v => match param::quantity(v, unit) {
            Some(n) => Curve::fixed(n),
            None => param::points(v, unit, clock, false)?.ok_or_else(wrong)?,
        },
    };
    ensure!(c.lowest() >= lo && c.highest() <= hi, wrong());
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn play(instrument: &str, part: Value) -> (Vec<Line>, Vec<String>) {
        let clock = Clock::steady(120.);
        let patch = Patch::read(&json!(instrument), &clock).unwrap();
        let key = Scale::parse("A minor").unwrap();
        let mut warn = Vec::new();
        let l = read(&part, &Setting { clock: &clock, key: Some(&key), patch: &patch }, &mut warn).unwrap();
        (l, warn)
    }
    fn starts(l: &[Line]) -> Vec<f64> {
        l.iter().map(|l| l.at).collect()
    }
    #[test]
    fn parts_repeat_and_are_cut() {
        let (l, w) = play("piano", json!({"at": "2", "notes": "C4:1/4 E4 G4 C5", "times": 2}));
        assert_eq!(starts(&l), [4., 5., 6., 7., 8., 9., 10., 11.]);
        assert!(w.is_empty());
        let (l, _) = play("piano", json!([{"notes": [[0, "C4", 1], [2, ["E4", "G4"], "1/8", 0.5]], "until": "3"}]));
        assert_eq!(starts(&l), [0., 2., 2., 4., 6., 6.]);
        assert_eq!((l[1].length, l[1].force), (0.5, 0.5));
        let (l, w) = play("bass-guitar", json!({"notes": "C6"}));
        assert!(l.len() == 1 && w[0].contains("natural range"), "{w:?}");
    }
    #[test]
    fn grids_repeat_short_rows_and_name_their_drums() {
        let (l, w) = play("drums", json!({"pattern": {"kick": "x...x...x...x...", "hat": "x.o.", "snare": "....X.......X..r"}}));
        assert_eq!(l.iter().filter(|l| l.pitch == 36.).count(), 4);
        assert_eq!(l.iter().filter(|l| l.pitch == 42.).count(), 8);
        assert_eq!(l.iter().filter(|l| l.pitch == 38.).count(), 6);
        assert!(w.is_empty(), "{w:?}");
        let (_, w) = play("drums", json!({"pattern": {"kick": "x...x..x...x..."}}));
        assert!(w[0].contains("a bar holds 16"), "{w:?}");
        let (l, _) = play("marimba", json!({"pattern": {"C4": "x...x..."}, "steps": "1/8"}));
        assert_eq!((l[0].length, l[1].at), (2., 2.));
    }
    #[test]
    fn chords_are_played_in_every_style() {
        let text = "Am7 | Dm7 G7";
        let (l, _) = play("piano", json!({"chords": text}));
        assert!(l.len() == 12 && l[0].length > 3.9);
        // Voices move to the nearest place.
        assert!(l.iter().all(|l| (50.0..=74.).contains(&l.pitch)));
        let (l, _) = play("acoustic-guitar", json!({"chords": text, "play": "strum"}));
        assert!(l.iter().any(|l| l.late > 0.03) && l.iter().filter(|l| l.at == 0.).count() == 5, "{}", l.iter().filter(|l| l.at == 0.).count());
        let (l, _) = play("nylon-guitar", json!({"chords": text, "play": "pick"}));
        assert!(l[0].pitch == 45. && l.len() == 16);
        let (l, _) = play("synth-pluck", json!({"chords": text, "play": {"style": "arp", "steps": "1/8", "order": "up-down", "octaves": 2}}));
        assert!(l.len() == 16 && l[1].pitch > l[0].pitch);
        let (l, _) = play("bass-guitar", json!({"chords": text}));
        assert_eq!(l.iter().map(|l| (l.at, l.pitch as i32 % 12)).collect::<Vec<_>>(), [(0., 9), (4., 2), (6., 7)]);
        let (l, _) = play("bass-guitar", json!({"chords": "Am | F", "play": {"line": "1 - 5 8 . 3 1 -"}}));
        let steps: Vec<(f64, i32)> = l.iter().take(5).map(|n| (n.at, (n.pitch - l[0].pitch) as i32)).collect();
        assert_eq!(steps, [(0., 0), (1., 7), (1.5, 12), (2.5, 3), (3., 0)]);
    }
    #[test]
    fn swing_and_time() {
        let clock = Clock::steady(60.);
        let l = [line(0., 0.5, 60., 0.8), line(0.5, 0.5, 60., 0.8), line(1., 0.5, 60., 0.8)];
        let e = events(&l, &clock, Swing { amount: 1., note: 0.5 }, 0., 1);
        assert!((e[1].at - 2. / 3.).abs() < 1e-9 && (e[2].at - 1.).abs() < 1e-9 && (e[0].seconds - 2. / 3.).abs() < 1e-9);
        let a = events(&l, &clock, Swing::default(), 1., 5);
        assert!(a != events(&l, &clock, Swing::default(), 0., 5) && a == events(&l, &clock, Swing::default(), 1., 5));
    }
}
