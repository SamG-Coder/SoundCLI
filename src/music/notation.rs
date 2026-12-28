//! Notes, chord progressions and drum rhythms written as text.
//!
//! Notes: `"C4:1/4 E4 G4:1/8@0.6 R:1/8 [C4 E4 G4]:2"`. A length is a note value
//! such as 1/8, 1/4. or 1/8t, or a plain number of beats. Without one the last
//! length stays. `@` sets how hard the note is played, from 0 to 1. `R` rests,
//! `|` is a bar line, `~` joins the note to the one before.
//!
//! Rhythms: `"x...x...x...x.x."`, with x for a hit, X for a strong one, o for
//! a soft one, digits 1 to 9 for exact strength, r for a roll and . for a rest.
//! `E(5,16)` spreads five hits evenly over sixteen steps.
use super::theory::{self, Chord, Scale, need_note};
use crate::{clock::note_value, problem};
use anyhow::{Result, ensure};

/// Times in quarter notes from the start of the part.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub at: f64,
    pub length: f64,
    pub pitch: f64,
    /// How hard it is played, 0 to 1.
    pub force: f64,
}
/// A length in quarter notes: a note value or a number of beats.
pub fn length(text: &str, beat: f64) -> Option<f64> {
    note_value(text).or_else(|| text.trim().parse::<f64>().ok().map(|n| n * beat)).filter(|n| *n > 0. && n.is_finite())
}
/// Read a melody. Returns the notes, its length in quarter notes and remarks
/// about bars that do not add up.
pub fn melody(text: &str, bar: f64, beat: f64) -> Result<(Vec<Note>, f64, Vec<String>)> {
    let mut out: Vec<Note> = Vec::new();
    let (mut at, mut last, mut force) = (0f64, beat, 0.8f64);
    let mut remarks = Vec::new();
    let mut lines = 0;
    let mut start = 0.;
    // Chords in brackets may hold spaces.
    let mut items = Vec::new();
    let mut open = false;
    let mut item = String::new();
    for c in text.chars() {
        match c {
            '[' => open = true,
            ']' => open = false,
            _ => {}
        }
        if (c.is_whitespace() || c == '|') && !open {
            if !item.is_empty() {
                items.push(std::mem::take(&mut item));
            }
            if c == '|' {
                items.push("|".into());
            }
        } else {
            item.push(c);
        }
    }
    ensure!(!open, problem("bad-notes", "A bracket [ is not closed", "Write chords as [C4 E4 G4]:1/4"));
    if !item.is_empty() {
        items.push(item);
    }
    for w in &items {
        if w == "|" {
            if at > start + 1e-6 {
                lines += 1;
                if (at - start - bar).abs() > 1e-3 {
                    remarks.push(format!("Bar {lines} of the notes holds {} beats instead of {}", round((at - start) / beat), round(bar / beat)));
                }
            }
            start = at;
            continue;
        }
        let bad =
            |why: &str| problem("bad-notes", format!("{w:?} cannot be read: {why}"), "Write notes as C4:1/4, rests as R:1/8, chords as [C4 E4 G4]:2, strength as @0.7");
        let (body, f) = match w.rsplit_once('@') {
            Some((b, f)) => (b, Some(f.parse::<f64>().ok().filter(|f| (0. ..=1.).contains(f)).ok_or_else(|| bad("strength goes from 0 to 1"))?)),
            None => (w.as_str(), None),
        };
        let (head, len) = match body.rsplit_once(':') {
            Some((h, l)) => (h, length(l, beat).ok_or_else(|| bad("unknown length"))?),
            None => (body, last),
        };
        last = len;
        let tied = head.starts_with('~');
        let head = head.trim_start_matches('~');
        if let Some(f) = f {
            force = f;
        }
        if !matches!(head, "R" | "r" | "-" | "_") {
            let names: Vec<&str> =
                if let Some(l) = head.strip_prefix('[') { l.trim_end_matches(']').split([' ', ',']).filter(|n| !n.is_empty()).collect() } else { vec![head] };
            ensure!(!names.is_empty(), bad("no notes in the brackets"));
            for n in names {
                let pitch = need_note(n)? as f64;
                let join = tied.then(|| out.iter_mut().rev().find(|p| p.pitch == pitch && (p.at + p.length - at).abs() < 1e-6)).flatten();
                match join {
                    Some(p) => p.length += len,
                    None => out.push(Note { at, length: len, pitch, force }),
                }
            }
        }
        // A strength belongs to its own note only.
        force = 0.8;
        at += len;
    }
    Ok((out, at, remarks))
}
fn round(v: f64) -> f64 {
    (v * 100.).round() / 100.
}
/// Note values that together make a length in quarter notes, longest first.
fn values(mut q: f64) -> Vec<&'static str> {
    const LIST: [(f64, &str); 11] = [
        (6., "1/1."),
        (4., "1/1"),
        (3., "1/2."),
        (2., "1/2"),
        (1.5, "1/4."),
        (1., "1/4"),
        (0.75, "1/8."),
        (0.5, "1/8"),
        (0.25, "1/16"),
        (0.125, "1/32"),
        (0.0625, "1/64"),
    ];
    if let Some(t) = [(1.3333, "1/2t"), (0.6667, "1/4t"), (0.3333, "1/8t"), (0.1667, "1/16t")].iter().find(|t| (t.0 - q).abs() < 0.001) {
        return vec![t.1];
    }
    let mut out = Vec::new();
    while let Some((v, name)) = LIST.iter().find(|v| v.0 <= q + 1e-6) {
        out.push(*name);
        q -= v;
    }
    out
}
/// Write the notes of one voice as text, the reverse of [`melody`]. They do not
/// overlap and lie on a grid.
pub fn write(notes: &[Note], bar: f64) -> String {
    let mut out: Vec<String> = Vec::new();
    let (mut at, mut last) = (0f64, "");
    let mut put = |name: &str, from: f64, to: f64| {
        let mut a = from;
        while to - a > 1e-6 {
            if a > 1e-6 && (a / bar - (a / bar).round()).abs() < 1e-6 && out.last().is_some_and(|w| w != "|") {
                out.push("|".into());
            }
            let b = to.min(((a / bar + 1e-6).floor() + 1.) * bar);
            for v in values(b - a) {
                let tie = if name != "R" && a > from + 1e-6 { "~" } else { "" };
                out.push(if v == last { format!("{tie}{name}") } else { format!("{tie}{name}:{v}") });
                last = v;
                // Only the first piece starts the note.
                a += 1e-5;
            }
            a = b;
        }
    };
    for n in notes {
        if n.at > at + 1e-6 {
            put("R", at, n.at);
        }
        put(&theory::name(n.pitch.round() as i32), n.at, n.at + n.length);
        at = n.at + n.length;
    }
    out.join(" ")
}
/// One chord of a progression. None is a rest.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub at: f64,
    pub length: f64,
    pub chord: Option<Chord>,
}
/// "Am7 | Dm7 G7 | C:3 G/B:1 | %". Bars are divided evenly unless lengths in
/// beats are given. % repeats the bar before, N.C. or - is a rest.
pub fn progression(text: &str, key: Option<&Scale>, bar: f64, beat: f64) -> Result<(Vec<Span>, f64)> {
    let mut out: Vec<Span> = Vec::new();
    let mut before: Vec<Span> = Vec::new();
    let mut at = 0.;
    let bars: Vec<&str> = text.split('|').map(str::trim).filter(|b| !b.is_empty()).collect();
    ensure!(!bars.is_empty(), problem("bad-chord", "The progression is empty", "Write chords as \"Am7 | Dm7 G7 | C\""));
    for b in bars {
        let words: Vec<&str> = b.split_whitespace().collect();
        let mut now: Vec<Span> = Vec::new();
        if words == ["%"] {
            ensure!(!before.is_empty(), problem("bad-chord", "% repeats a bar, but there is none before it", ""));
            now = before.clone();
        } else {
            let given: Vec<(&str, Option<f64>)> =
                words.iter().map(|w| w.rsplit_once(':').and_then(|(c, l)| Some((c, Some(length(l, beat)?)))).unwrap_or((w, None))).collect();
            let fixed: f64 = given.iter().filter_map(|g| g.1).sum();
            let free = given.iter().filter(|g| g.1.is_none()).count();
            let share = if free > 0 { (bar - fixed) / free as f64 } else { 0. };
            ensure!(free == 0 || share > 0., problem("bad-chord", format!("The bar {b:?} is too full"), "Lengths after a colon are beats and must fit into the bar"));
            let mut t = 0.;
            for (c, l) in given {
                let l = l.unwrap_or(share);
                let chord = if matches!(c, "-" | "R" | "N.C." | "NC") { None } else { Some(Chord::parse(c, key)?) };
                now.push(Span { at: t, length: l, chord });
                t += l;
            }
        }
        let long = now.last().map_or(bar, |s| s.at + s.length);
        out.extend(now.iter().map(|s| Span { at: at + s.at, ..s.clone() }));
        at += long;
        before = now;
    }
    Ok((out, at))
}
/// Hits spread as evenly as possible over a number of steps.
pub fn euclid(hits: usize, steps: usize, turn: usize) -> Vec<bool> {
    (0..steps).map(|i| ((i + turn) * hits) % steps.max(1) < hits).collect()
}
/// Strength of each step, 0 for a rest. The second value is a roll.
pub fn rhythm(text: &str) -> Result<Vec<(f64, bool)>> {
    let t = text.trim();
    if let Some(inner) = t.strip_prefix("E(").and_then(|r| r.strip_suffix(')')) {
        let n: Option<Vec<usize>> = inner.split(',').map(|v| v.trim().parse().ok()).collect();
        let n = n
            .filter(|n| (2..=3).contains(&n.len()) && n[0] <= n[1] && (1..=128).contains(&n[1]))
            .ok_or_else(|| problem("bad-rhythm", format!("{text:?} cannot be read"), "Write E(hits,steps) or E(hits,steps,shift)"))?;
        return Ok(euclid(n[0], n[1], n.get(2).copied().unwrap_or(0)).into_iter().map(|h| (if h { 0.8 } else { 0. }, false)).collect());
    }
    let mut out = Vec::new();
    for c in t.chars().filter(|c| !c.is_whitespace() && *c != '|') {
        out.push(match c {
            '.' | '-' | '_' => (0., false),
            'x' => (0.78, false),
            'X' => (1., false),
            'o' | 'g' => (0.42, false),
            'r' => (0.7, true),
            '1'..='9' => ((c as u8 - b'0') as f64 / 9., false),
            _ => {
                return Err(problem(
                    "bad-rhythm",
                    format!("{c:?} in {text:?} is not a step"),
                    "Use x for a hit, X strong, o soft, 1 to 9 for strength, r for a roll and . for a rest",
                ));
            }
        });
    }
    ensure!(!out.is_empty(), problem("bad-rhythm", "The rhythm is empty", "Write steps such as \"x...x...\""));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn written_notes_read_back_the_same() -> Result<()> {
        let text = "R:1/4 C4:1/8 E4 G4:1/2 | ~G4:1/4 F#4:1/8. R:1/16 Bb3:1/2 | C5:1/1. D5:1/4t E5 F5 G5:1/4";
        let (a, ..) = melody(text, 4., 1.)?;
        let written = write(&a, 4.);
        let (b, _, remarks) = melody(&written, 4., 1.)?;
        assert_eq!(b.len(), a.len(), "{written}");
        for (x, y) in a.iter().zip(&b) {
            assert!(x.pitch == y.pitch && (x.at - y.at).abs() < 1e-3 && (x.length - y.length).abs() < 1e-3, "{x:?} {y:?} {written}");
        }
        assert!(remarks.is_empty() && written.starts_with("R:1/4 C4:1/8 E4 G4:1/2 | ~G4:1/4 F#4:1/8. R:1/16 Bb3:1/2 |"), "{remarks:?} {written}");
        Ok(())
    }
    #[test]
    fn melodies_are_read() -> Result<()> {
        let (n, len, r) = melody("C4:1/4 E4 G4:1/8@0.6 R [C4 E4]:2 | ~C4:1 D4:1/8t", 4., 1.)?;
        assert_eq!(n.len(), 6);
        assert_eq!((n[1].at, n[1].length, n[2].force, n[2].length), (1., 1., 0.6, 0.5));
        assert_eq!((n[3].at, n[3].length, n[4].pitch), (3., 3., 64.));
        assert_eq!((n[5].at, n[5].force), (6., 0.8));
        assert!((len - 6. - 1. / 3.).abs() < 1e-9);
        assert!(r.len() == 1 && r[0].contains("5 beats instead of 4"), "{r:?}");
        for bad in ["C4:x", "Q4", "[C4 E4", "C4@3"] {
            assert!(melody(bad, 4., 1.).is_err(), "{bad}");
        }
        Ok(())
    }
    #[test]
    fn progressions_fill_their_bars() -> Result<()> {
        let k = Scale::parse("C major")?;
        let (s, len) = progression("Am7 | Dm7 G7 | C:3 G/B | % | - V7", Some(&k), 4., 1.)?;
        assert_eq!(len, 20.);
        assert_eq!(
            s.iter().map(|s| (s.at, s.length)).collect::<Vec<_>>(),
            [(0., 4.), (4., 2.), (6., 2.), (8., 3.), (11., 1.), (12., 3.), (15., 1.), (16., 2.), (18., 2.)]
        );
        assert!(s[7].chord.is_none() && s[8].chord.as_ref().unwrap().root == 7);
        Ok(())
    }
    #[test]
    fn rhythms_are_read() -> Result<()> {
        assert_eq!(rhythm("x.Xo 9r")?.iter().map(|s| (s.0 * 100.) as i32).collect::<Vec<_>>(), [78, 0, 100, 42, 100, 70]);
        let e: String = rhythm("E(3,8)")?.iter().map(|s| if s.0 > 0. { 'x' } else { '.' }).collect();
        assert_eq!(e.matches('x').count(), 3);
        assert!(["x..x..x.", "x.x..x..", "x..x.x.."].contains(&e.as_str()), "{e}");
        assert!(rhythm("x?").is_err() && rhythm("").is_err());
        Ok(())
    }
}
