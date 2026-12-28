//! Note names, scales, chords and how to lay chords out under a hand.
use crate::{files, problem};
use anyhow::{Result, ensure};
use serde_json::Value;

const LETTERS: [(char, i32); 7] = [('C', 0), ('D', 2), ('E', 4), ('F', 5), ('G', 7), ('A', 9), ('B', 11)];
const NAMES: [&str; 12] = ["C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B"];

/// Pitch class at the start of a text and what follows it.
fn class(text: &str) -> Option<(i32, &str)> {
    let first = text.chars().next()?;
    let mut n = LETTERS.iter().find(|l| l.0 == first.to_ascii_uppercase())?.1;
    let mut rest = &text[1..];
    loop {
        if let Some(r) = rest.strip_prefix('#').or_else(|| rest.strip_prefix('♯')) {
            n += 1;
            rest = r;
        } else if let Some(r) = rest.strip_prefix('b').or_else(|| rest.strip_prefix('♭')) {
            n -= 1;
            rest = r;
        } else {
            return Some((n.rem_euclid(12), rest));
        }
    }
}
/// MIDI number of a name such as C4 (60), F#3 or Bb-1, or of a number.
pub fn note(text: &str) -> Option<i32> {
    let t = text.trim();
    if let Ok(n) = t.parse::<i32>() {
        return (0..=127).contains(&n).then_some(n);
    }
    let first = t.chars().next()?;
    let base = LETTERS.iter().find(|l| l.0 == first.to_ascii_uppercase())?.1;
    let marks = t[1..].chars().take_while(|c| "#b♯♭".contains(*c)).map(|c| if "#♯".contains(c) { 1 } else { -1 }).sum::<i32>();
    let octave: i32 = t[1..].trim_start_matches(['#', 'b', '♯', '♭']).parse().ok()?;
    let n = 12 * (octave + 1) + base + marks;
    (0..=127).contains(&n).then_some(n)
}
pub fn need_note(text: &str) -> Result<i32> {
    note(text).ok_or_else(|| {
        problem("bad-note", format!("{text:?} is not a note"), "Write a letter, an optional # or b, and an octave, such as C4, F#3 or Bb2. C4 is middle C")
    })
}
pub fn name(midi: i32) -> String {
    format!("{}{}", NAMES[midi.rem_euclid(12) as usize], midi.div_euclid(12) - 1)
}
pub fn class_name(n: i32) -> &'static str {
    NAMES[n.rem_euclid(12) as usize]
}
pub fn hz(midi: f64) -> f64 {
    440. * 2f64.powf((midi - 69.) / 12.)
}
pub fn midi_of(hz: f64) -> f64 {
    69. + 12. * (hz / 440.).log2()
}

pub const SCALES: [(&str, &[i32]); 18] = [
    ("major", &[0, 2, 4, 5, 7, 9, 11]),
    ("minor", &[0, 2, 3, 5, 7, 8, 10]),
    ("harmonic minor", &[0, 2, 3, 5, 7, 8, 11]),
    ("melodic minor", &[0, 2, 3, 5, 7, 9, 11]),
    ("dorian", &[0, 2, 3, 5, 7, 9, 10]),
    ("phrygian", &[0, 1, 3, 5, 7, 8, 10]),
    ("lydian", &[0, 2, 4, 6, 7, 9, 11]),
    ("mixolydian", &[0, 2, 4, 5, 7, 9, 10]),
    ("locrian", &[0, 1, 3, 5, 6, 8, 10]),
    ("major pentatonic", &[0, 2, 4, 7, 9]),
    ("minor pentatonic", &[0, 3, 5, 7, 10]),
    ("blues", &[0, 3, 5, 6, 7, 10]),
    ("whole tone", &[0, 2, 4, 6, 8, 10]),
    ("diminished", &[0, 2, 3, 5, 6, 8, 9, 11]),
    ("phrygian dominant", &[0, 1, 4, 5, 7, 8, 10]),
    ("hungarian minor", &[0, 2, 3, 6, 7, 8, 11]),
    ("japanese", &[0, 1, 5, 7, 8]),
    ("chromatic", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
];
#[derive(Clone, Debug, PartialEq)]
pub struct Scale {
    pub root: i32,
    pub steps: Vec<i32>,
    pub name: String,
}
impl Scale {
    /// "A minor", "F# dorian", "Bb" (major), "chromatic" or notes "C D E G A".
    pub fn parse(text: &str) -> Result<Self> {
        let t = text.trim();
        let bad = |hint: String| problem("bad-key", format!("{text:?} is not a key"), hint);
        if t.eq_ignore_ascii_case("chromatic") {
            return Ok(Self { root: 0, steps: (0..12).collect(), name: "chromatic".into() });
        }
        let parts: Vec<&str> = t.split_whitespace().collect();
        let classes: Option<Vec<i32>> = parts.iter().map(|p| class(p).filter(|c| c.1.is_empty()).map(|c| c.0)).collect();
        if let Some(list) = classes.filter(|l| l.len() > 1) {
            let mut steps: Vec<i32> = list.iter().map(|n| (n - list[0]).rem_euclid(12)).collect();
            steps.sort_unstable();
            steps.dedup();
            return Ok(Self { root: list[0], steps, name: t.into() });
        }
        let (root, rest) = class(t).ok_or_else(|| bad("Write \"A minor\", \"F# dorian\" or \"chromatic\"".into()))?;
        let word = rest.trim().to_lowercase();
        let word = match word.as_str() {
            "" | "maj" | "ionian" => "major",
            "m" | "min" | "aeolian" | "natural minor" => "minor",
            "pentatonic" => "major pentatonic",
            w => w,
        };
        let (n, steps) = SCALES.iter().find(|s| s.0 == word).ok_or_else(|| {
            bad(files::nearest(word, SCALES.iter().map(|s| s.0))
                .map_or_else(|| format!("Scales are {}", SCALES.map(|s| s.0).join(", ")), |n| format!("Did you mean {} {n}?", class_name(root))))
        })?;
        Ok(Self { root, steps: steps.to_vec(), name: format!("{} {n}", class_name(root)) })
    }
    pub fn holds(&self, midi: i32) -> bool {
        self.steps.contains(&(midi - self.root).rem_euclid(12))
    }
    /// Closest note of the scale. Ties go down.
    pub fn nearest(&self, midi: f64) -> i32 {
        let n = midi.floor() as i32;
        (n - 7..=n + 8).filter(|k| self.holds(*k)).min_by(|a, b| (*a as f64 - midi).abs().total_cmp(&(*b as f64 - midi).abs())).unwrap_or(n)
    }
    /// The note this many scale steps away from a note of the scale.
    pub fn shift(&self, midi: i32, steps: i32) -> i32 {
        let from = self.nearest(midi as f64);
        let rel = from - self.root;
        let i = self.steps.iter().position(|s| *s == rel.rem_euclid(12)).unwrap_or(0) as i32;
        let n = self.steps.len() as i32;
        let k = i + steps;
        self.root + 12 * (rel.div_euclid(12) + k.div_euclid(n)) + self.steps[k.rem_euclid(n) as usize]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chord {
    pub root: i32,
    /// Semitones above the root, rising.
    pub tones: Vec<i32>,
    /// Another note in the bass.
    pub bass: Option<i32>,
    pub name: String,
}
fn quality(text: &str) -> Option<Vec<i32>> {
    let (mut third, mut fifth, mut major, mut dim) = (Some(4), Some(7), false, false);
    let mut more: Vec<i32> = Vec::new();
    let mut t = text.replace(['(', ')', ',', ' '], "");
    let mut take = |options: &[&str]| -> bool {
        for o in options {
            if let Some(r) = t.strip_prefix(o) {
                t = r.to_owned();
                return true;
            }
        }
        false
    };
    let seventh = |major: bool, dim: bool| {
        if major {
            11
        } else if dim {
            9
        } else {
            10
        }
    };
    loop {
        if take(&["maj", "Maj", "M", "Δ"]) {
            major = true;
            if !["7", "9", "11", "13", "6"].iter().any(|n| {
                take(&[n]) && {
                    more.extend(match *n {
                        "7" => vec![11],
                        "9" => vec![11, 14],
                        "11" => vec![11, 14, 17],
                        "13" => vec![11, 14, 21],
                        _ => vec![9],
                    });
                    true
                }
            }) && text.contains('Δ')
            {
                more.push(11);
            }
        } else if take(&["min", "m", "-"]) {
            third = Some(3);
        } else if take(&["ø7", "ø"]) {
            (third, fifth) = (Some(3), Some(6));
            more.push(10);
        } else if take(&["dim", "°", "o"]) {
            (third, fifth, dim) = (Some(3), Some(6), true);
        } else if take(&["aug", "+"]) {
            fifth = Some(8);
        } else if take(&["sus2"]) {
            third = Some(2);
        } else if take(&["sus4", "sus"]) {
            third = Some(5);
        } else if take(&["add9", "add2"]) {
            more.push(14);
        } else if take(&["add11", "add4"]) {
            more.push(17);
        } else if take(&["add13", "add6"]) {
            more.push(21);
        } else if take(&["no3", "omit3"]) {
            third = None;
        } else if take(&["no5", "omit5"]) {
            fifth = None;
        } else if take(&["b5"]) {
            fifth = Some(6);
        } else if take(&["#5"]) {
            fifth = Some(8);
        } else if take(&["b9"]) {
            more.push(13);
        } else if take(&["#9"]) {
            more.push(15);
        } else if take(&["#11", "b12"]) {
            more.push(18);
        } else if take(&["b13"]) {
            more.push(20);
        } else if take(&["alt"]) {
            fifth = None;
            more.extend([10, 13, 15, 20]);
        } else if take(&["69", "6/9"]) {
            more.extend([9, 14]);
        } else if take(&["13"]) {
            more.extend([seventh(major, dim), 14, 21]);
        } else if take(&["11"]) {
            more.extend([seventh(major, dim), 14, 17]);
        } else if take(&["9"]) {
            more.extend([seventh(major, dim), 14]);
        } else if take(&["7"]) {
            more.push(seventh(major, dim));
        } else if take(&["6"]) {
            more.push(9);
        } else if take(&["5"]) {
            third = None;
        } else {
            break;
        }
    }
    if !t.is_empty() {
        return None;
    }
    let mut out = vec![0];
    out.extend(third);
    out.extend(fifth);
    out.extend(more);
    out.sort_unstable();
    out.dedup();
    Some(out)
}
impl Chord {
    /// "Am7", "F#maj7/C#", "Bb9", or with a key also "ii7", "bVII", "V/V".
    pub fn parse(text: &str, key: Option<&Scale>) -> Result<Self> {
        let t = text.trim();
        let bad = || {
            problem(
                "bad-chord",
                format!("{text:?} is not a chord"),
                "Write a root and a kind, such as C, Am7, F#maj7, Bdim, Gsus4, E7b9 or D/F#. With a key, Roman numerals such as ii7 and bVII work too",
            )
        };
        if let Some(c) = key.and_then(|k| Self::roman(t, k)) {
            return Ok(c);
        }
        let (body, bass) = match t.rsplit_once('/').filter(|(_, b)| class(b).is_some_and(|c| c.1.is_empty())) {
            Some((a, b)) => (a, class(b).map(|c| c.0)),
            None => (t, None),
        };
        let (root, rest) = class(body).filter(|_| body.starts_with(|c: char| c.is_ascii_uppercase())).ok_or_else(bad)?;
        let tones = quality(rest).ok_or_else(bad)?;
        Ok(Self { root, tones, bass: bass.filter(|b| *b != root), name: t.into() })
    }
    fn roman(text: &str, key: &Scale) -> Option<Self> {
        let marks: i32 = text.chars().take_while(|c| "#b".contains(*c)).map(|c| if c == '#' { 1 } else { -1 }).sum();
        let t = text.trim_start_matches(['#', 'b']);
        let end = t.find(|c: char| !"ivIV".contains(c)).unwrap_or(t.len());
        let (word, rest) = t.split_at(end);
        let degree = ["i", "ii", "iii", "iv", "v", "vi", "vii"].iter().position(|w| *w == word.to_lowercase())?;
        let small = word.chars().all(|c| c.is_lowercase());
        if !small && !word.chars().all(|c| c.is_uppercase()) {
            return None;
        }
        // With a sign in front the degree is counted in the major scale.
        let steps: &[i32] = if marks != 0 || key.steps.len() != 7 { SCALES[0].1 } else { &key.steps };
        let root = (key.root + steps[degree] + marks).rem_euclid(12);
        let own = if small && !rest.starts_with(['m', '°', 'o', 'ø', 'd']) { format!("m{rest}") } else { rest.to_owned() };
        Some(Self { root, tones: quality(&own)?, bass: None, name: format!("{}{own}", class_name(root)) })
    }
    pub fn classes(&self) -> Vec<i32> {
        self.tones.iter().map(|t| (self.root + t).rem_euclid(12)).collect()
    }
    /// Lowest note at or above a limit, for a bass part.
    pub fn low(&self, from: i32) -> i32 {
        let b = self.bass.unwrap_or(self.root);
        from + (b - from).rem_euclid(12)
    }
    /// Three to five notes close to `centre`, moving as little as possible
    /// from the chord before.
    pub fn close(&self, centre: i32, before: Option<&[i32]>) -> Vec<i32> {
        let mut tones: Vec<i32> = self.tones.iter().map(|t| t % 12).collect();
        // Five and more notes leave out the fifth, which adds the least.
        if tones.len() > 4 {
            tones.retain(|t| *t != 7);
        }
        tones.sort_unstable();
        tones.dedup();
        let base = centre - 6 + (self.root - centre + 6).rem_euclid(12);
        let mut best: Option<(f64, Vec<i32>)> = None;
        for octave in [-12, 0, 12] {
            for i in 0..tones.len() {
                let mut v: Vec<i32> = (0..tones.len()).map(|k| base + octave + tones[(i + k) % tones.len()] + if i + k >= tones.len() { 12 } else { 0 }).collect();
                v.sort_unstable();
                let mean = v.iter().sum::<i32>() as f64 / v.len() as f64;
                let far = (mean - centre as f64).abs();
                let step = before.map_or(0., |b| {
                    v.iter().map(|n| b.iter().map(|m| (n - m).abs()).min().unwrap_or(0) as f64).sum::<f64>()
                        + b.iter().map(|m| v.iter().map(|n| (n - m).abs()).min().unwrap_or(0) as f64).sum::<f64>()
                });
                let cost = far * if before.is_some() { 0.45 } else { 1. } + step;
                if best.as_ref().is_none_or(|b| cost < b.0) {
                    best = Some((cost, v));
                }
            }
        }
        best.map(|b| b.1).unwrap_or_default()
    }
    /// A shape a hand can hold on a guitar. One entry per string from the
    /// lowest, None where the string is not played.
    pub fn guitar(&self) -> [Option<i32>; 6] {
        const OPEN: [i32; 6] = [40, 45, 50, 55, 59, 64];
        let classes = self.classes();
        let bass = self.bass.unwrap_or(self.root);
        let must: Vec<i32> = self.tones.iter().filter(|t| **t != 7).map(|t| (self.root + t).rem_euclid(12)).collect();
        let mut best: Option<(f64, [Option<i32>; 6])> = None;
        for low in 0..9i32 {
            // The bass goes on one of the lower strings, all below are silent.
            for start in 0..4usize {
                let options: Vec<Vec<Option<i32>>> = (0..6)
                    .map(|s| {
                        if s < start {
                            return vec![None];
                        }
                        let frets = std::iter::once(0).chain(low.max(1)..low.max(1) + 4);
                        let mut v: Vec<Option<i32>> = frets
                            .filter(|f| {
                                let c = (OPEN[s] + f) % 12;
                                if s == start { c == bass } else { classes.contains(&c) }
                            })
                            .map(Some)
                            .collect();
                        v.dedup();
                        if s > start {
                            v.push(None);
                        }
                        v
                    })
                    .collect();
                if options.iter().any(Vec::is_empty) {
                    continue;
                }
                let mut pick = [0usize; 6];
                loop {
                    let shape: [Option<i32>; 6] = std::array::from_fn(|s| options[s][pick[s]]);
                    let sounding: Vec<i32> = (0..6).filter_map(|s| shape[s].map(|f| (OPEN[s] + f) % 12)).collect();
                    let fretted: Vec<i32> = shape.iter().flatten().copied().filter(|f| *f > 0).collect();
                    let least = fretted.iter().min().copied().unwrap_or(0);
                    let above = fretted.iter().filter(|f| **f > least).count();
                    let barre = fretted.iter().filter(|f| **f == least).count();
                    let fingers = above + usize::from(barre > 0) + if barre > 1 && shape.iter().flatten().any(|f| *f == 0) { barre - 1 } else { 0 };
                    if fingers <= 4 {
                        let missing = must.iter().filter(|c| !sounding.contains(c)).count() as f64;
                        let gaps = (start..6).filter(|s| shape[*s].is_none()).count() as f64;
                        let inner = (start..5).filter(|s| shape[*s].is_none() && shape[s + 1..].iter().any(Option::is_some)).count() as f64;
                        let cost = missing * 9. + gaps * 1.6 + inner * 3. + start as f64 * 0.5 + fingers as f64 * 0.5 + least as f64 * 0.55
                            - fretted.iter().filter(|f| **f == 0).count() as f64;
                        if best.as_ref().is_none_or(|b| cost < b.0) {
                            best = Some((cost, shape));
                        }
                    }
                    let mut s = 0;
                    while s < 6 {
                        pick[s] += 1;
                        if pick[s] < options[s].len() {
                            break;
                        }
                        pick[s] = 0;
                        s += 1;
                    }
                    if s == 6 {
                        break;
                    }
                }
            }
        }
        let shape = best.map(|b| b.1).unwrap_or([None; 6]);
        std::array::from_fn(|s| shape[s].map(|f| OPEN[s] + f))
    }
}

/// The key a value names, when there is one.
pub fn key(v: &Value) -> Result<Option<Scale>> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Scale::parse(s).map(Some),
        _ => {
            ensure!(false, problem("bad-key", format!("{v} is not a key"), "Write \"A minor\" or \"C major\""));
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tones(t: &str) -> Vec<i32> {
        Chord::parse(t, None).unwrap().tones
    }
    #[test]
    fn notes_and_scales() {
        assert_eq!(
            [note("C4"), note("a4"), note("F#3"), note("Bb-1"), note("Cb4"), note("B#3"), note("60"), note("H2"), note("C")],
            [Some(60), Some(69), Some(54), Some(10), Some(59), Some(60), Some(60), None, None]
        );
        assert_eq!((name(60), name(61), name(10)), ("C4".into(), "C#4".into(), "Bb-1".into()));
        let s = Scale::parse("A minor").unwrap();
        assert!(s.holds(60) && !s.holds(61));
        assert_eq!((s.nearest(61.2), s.nearest(60.4), s.shift(69, 2), s.shift(69, -1), s.shift(69, 7)), (62, 60, 72, 67, 81));
        assert_eq!(Scale::parse("C D E G A").unwrap().steps, [0, 2, 4, 7, 9]);
        assert!(format!("{}", Scale::parse("A minr").unwrap_err()).contains("A minor"));
    }
    #[test]
    fn chord_names() {
        for (t, want) in [
            ("C", vec![0, 4, 7]),
            ("Am", vec![0, 3, 7]),
            ("G7", vec![0, 4, 7, 10]),
            ("Fmaj7", vec![0, 4, 7, 11]),
            ("Bm7b5", vec![0, 3, 6, 10]),
            ("Bdim7", vec![0, 3, 6, 9]),
            ("Dsus4", vec![0, 5, 7]),
            ("E5", vec![0, 7]),
            ("Caug", vec![0, 4, 8]),
            ("C6", vec![0, 4, 7, 9]),
            ("Cadd9", vec![0, 4, 7, 14]),
            ("A7#9", vec![0, 4, 7, 10, 15]),
            ("F#m9", vec![0, 3, 7, 10, 14]),
            ("Dm(maj7)", vec![0, 3, 7, 11]),
            ("G13", vec![0, 4, 7, 10, 14, 21]),
            ("Csus2", vec![0, 2, 7]),
        ] {
            assert_eq!(tones(t), want, "{t}");
        }
        let d = Chord::parse("D/F#", None).unwrap();
        assert_eq!((d.root, d.bass, d.low(36)), (2, Some(6), 42));
        assert!(Chord::parse("Hm", None).is_err() && Chord::parse("Cxyz", None).is_err());
        let k = Scale::parse("C major").unwrap();
        for (t, root, want) in
            [("ii7", 2, vec![0, 3, 7, 10]), ("V", 7, vec![0, 4, 7]), ("bVII", 10, vec![0, 4, 7]), ("viio", 11, vec![0, 3, 6]), ("IVmaj7", 5, vec![0, 4, 7, 11])]
        {
            let c = Chord::parse(t, Some(&k)).unwrap();
            assert_eq!((c.root, c.tones), (root, want), "{t}");
        }
        assert_eq!(Chord::parse("VI", Some(&Scale::parse("A minor").unwrap())).unwrap().root, 5);
    }
    #[test]
    fn hands_find_the_usual_shapes() {
        let shape = |t: &str| Chord::parse(t, None).unwrap().guitar().map(|n| n.unwrap_or(0));
        assert_eq!(shape("E"), [40, 47, 52, 56, 59, 64]);
        assert_eq!(shape("Am"), [0, 45, 52, 57, 60, 64]);
        assert_eq!(shape("C"), [0, 48, 52, 55, 60, 64]);
        assert_eq!(shape("G")[0], 43);
        assert_eq!(shape("F")[0], 41);
        for t in ["Bm7", "F#m", "Ebmaj7", "C#7", "Gsus4", "D/F#", "Bb9"] {
            let c = Chord::parse(t, None).unwrap();
            let g = c.guitar();
            let on: Vec<i32> = g.iter().flatten().copied().collect();
            assert!(on.len() >= 4 && on[0] % 12 == c.bass.unwrap_or(c.root), "{t} {g:?}");
        }
        // Chords follow each other without jumps.
        let (c, f) = (Chord::parse("C", None).unwrap(), Chord::parse("F", None).unwrap());
        let a = c.close(60, None);
        let b = f.close(60, Some(&a));
        assert!(a.iter().zip(&b).map(|(x, y)| (x - y).abs()).sum::<i32>() <= 5, "{a:?} {b:?}");
    }
}
