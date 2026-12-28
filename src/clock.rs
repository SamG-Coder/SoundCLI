//! Musical time. A clock turns bars, beats and note values into seconds and
//! back, through changes of tempo and meter. Without a tempo it only knows
//! seconds.
//!
//! Numbers are seconds. Text is musical: `"5"` is the start of bar 5, `"5.3"`
//! its third beat, `"5.3.2"` the second sixteenth of that beat, and `"5.3+1/8"`
//! an eighth note later. Lengths are `"2 bars"`, `"3 beats"`, `"1/8"`,
//! `"1/8."` (dotted) or `"1/8t"` (triplet).
use crate::problem;
use anyhow::{Result, ensure};
use serde_json::Value;

/// Positions inside are counted in quarter notes from the start.
#[derive(Clone, Debug, PartialEq)]
pub struct Clock {
    /// Quarter note, tempo there, whether the tempo slides to the next entry.
    tempo: Vec<(f64, f64, bool)>,
    /// Seconds at each tempo entry.
    marks: Vec<f64>,
    /// First bar with this meter, quarter note where it starts, beats, beat value.
    meter: Vec<(f64, f64, f64, f64)>,
}
fn bad(v: &Value, what: &str) -> anyhow::Error {
    problem(
        "bad-time",
        format!("{v} is not a {what}"),
        "Use seconds as a number, or text such as \"5.3\" for bar 5 beat 3, \"2 bars\", \"1/8\", \"1/4.\", \"1/8t\" or \"250 ms\"",
    )
}
/// Quarter notes in a note value such as 1/8, 1/8. or 1/8t.
pub fn note_value(text: &str) -> Option<f64> {
    let t = text.trim();
    let (t, share) = match t.chars().last()? {
        '.' => (&t[..t.len() - 1], 1.5),
        't' | 'T' => (&t[..t.len() - 1], 2. / 3.),
        _ => (t, 1.),
    };
    let (a, b) = t.split_once('/')?;
    let v = 4. * a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok()? * share;
    (v.is_finite() && v > 0.).then_some(v)
}
/// Seconds in text such as "250 ms", "1.5s" or "1:23.5".
fn plain_seconds(t: &str) -> Option<f64> {
    let t = t.trim();
    if let Some(v) = t.strip_suffix("ms") {
        return Some(v.trim().parse::<f64>().ok()? / 1000.);
    }
    if let Some(v) = t.strip_suffix("sec").or_else(|| t.strip_suffix('s')) {
        return v.trim().parse().ok();
    }
    let (m, s) = t.split_once(':')?;
    Some(m.trim().parse::<f64>().ok()? * 60. + s.trim().parse::<f64>().ok()?)
}
impl Clock {
    /// Knows seconds only.
    pub fn plain() -> Self {
        Self { tempo: Vec::new(), marks: Vec::new(), meter: vec![(1., 0., 4., 1.)] }
    }
    pub fn steady(bpm: f64) -> Self {
        Self { tempo: vec![(0., bpm, false)], marks: vec![0.], meter: vec![(1., 0., 4., 1.)] }
    }
    /// `tempo` is a number or a list of [bar, bpm] with an optional "ramp".
    /// `meter` is "3/4" or a list of [bar, "6/8"].
    pub fn new(tempo: &Value, meter: &Value) -> Result<Self> {
        let mut c = Self::plain();
        let read = |v: &Value| -> Result<(f64, f64)> {
            let (a, b) = v
                .as_str()
                .and_then(|s| s.split_once('/'))
                .ok_or_else(|| problem("bad-meter", format!("{v} is not a meter"), "Use text such as \"4/4\", \"3/4\" or \"6/8\""))?;
            let (a, b) = (a.trim().parse::<f64>().unwrap_or(0.), b.trim().parse::<f64>().unwrap_or(0.));
            ensure!(
                (1.0..=32.).contains(&a) && a.fract() == 0. && [1., 2., 4., 8., 16.].contains(&b),
                problem("bad-meter", format!("{v} is not a meter"), "Use text such as \"4/4\" or \"6/8\"")
            );
            Ok((a, 4. / b))
        };
        match meter {
            Value::Null => {}
            Value::Array(list) => {
                c.meter.clear();
                for e in list {
                    let bar = e[0].as_f64().or_else(|| e[0].as_str()?.parse().ok()).filter(|b| *b >= 1. && b.fract() == 0.);
                    let bar = bar
                        .ok_or_else(|| problem("bad-meter", format!("{e} does not start with a bar number"), "Write changes of meter as [[1, \"4/4\"], [9, \"3/4\"]]"))?;
                    let (beats, value) = read(&e[1])?;
                    let start = c.meter.last().map_or(0., |m| m.1 + (bar - m.0) * m.2 * m.3);
                    ensure!(c.meter.last().map_or(bar == 1., |m| bar > m.0), problem("bad-meter", "Meters must start at bar 1 and go forward", ""));
                    c.meter.push((bar, start, beats, value));
                }
                ensure!(!c.meter.is_empty(), problem("bad-meter", "The list of meters is empty", ""));
            }
            v => {
                let (beats, value) = read(v)?;
                c.meter = vec![(1., 0., beats, value)];
            }
        }
        let check = |v: Option<f64>| {
            v.filter(|b| (10.0..=999.).contains(b))
                .ok_or_else(|| problem("bad-tempo", "The tempo must be 10 to 999 quarter notes per minute", "Use a number such as 120, or [[1, 120], [17, 90]]"))
        };
        match tempo {
            Value::Null => {}
            Value::Array(list) => {
                for e in list {
                    let at = c.quarters(&e[0])?;
                    ensure!(c.tempo.last().map_or(at == 0., |t| at > t.0), problem("bad-tempo", "Tempo changes must start at bar 1 and go forward", ""));
                    c.tempo.push((at, check(e[1].as_f64())?, e[2] == "ramp"));
                }
                ensure!(!c.tempo.is_empty(), problem("bad-tempo", "The list of tempos is empty", ""));
            }
            v => c.tempo = vec![(0., check(v.as_f64())?, false)],
        }
        for i in 0..c.tempo.len() {
            let t = if i == 0 { 0. } else { c.marks[i - 1] + c.span(i - 1, c.tempo[i].0 - c.tempo[i - 1].0) };
            c.marks.push(t);
        }
        Ok(c)
    }
    pub fn musical(&self) -> bool {
        !self.tempo.is_empty()
    }
    /// Seconds from tempo entry `i` to `q` quarter notes later.
    fn span(&self, i: usize, q: f64) -> f64 {
        let (a, bpm, ramp) = self.tempo[i];
        let next = self.tempo.get(i + 1).filter(|n| ramp && (n.1 - bpm).abs() > 1e-9);
        match next {
            // The tempo changes evenly per quarter note.
            Some(n) => {
                let k = (n.1 - bpm) / (n.0 - a);
                60. / k * ((bpm + k * q) / bpm).ln()
            }
            None => q * 60. / bpm,
        }
    }
    pub fn seconds(&self, quarter: f64) -> f64 {
        if self.tempo.is_empty() {
            return quarter;
        }
        let i = self.tempo.partition_point(|t| t.0 <= quarter).max(1) - 1;
        self.marks[i] + self.span(i, quarter - self.tempo[i].0)
    }
    pub fn quarter(&self, seconds: f64) -> f64 {
        if self.tempo.is_empty() {
            return seconds;
        }
        let i = self.marks.partition_point(|t| *t <= seconds).max(1) - 1;
        let (a, bpm, ramp) = self.tempo[i];
        let s = seconds - self.marks[i];
        match self.tempo.get(i + 1).filter(|n| ramp && (n.1 - bpm).abs() > 1e-9) {
            Some(n) => {
                let k = (n.1 - bpm) / (n.0 - a);
                a + bpm / k * ((s * k / 60.).exp() - 1.)
            }
            None => a + s * bpm / 60.,
        }
    }
    pub fn tempo_at(&self, seconds: f64) -> Option<f64> {
        let q = self.quarter(seconds);
        (!self.tempo.is_empty()).then(|| 60. / (self.seconds(q + 0.01) - self.seconds(q)) * 0.01)
    }
    fn meter_at(&self, quarter: f64) -> (f64, f64, f64, f64) {
        self.meter[self.meter.partition_point(|m| m.1 <= quarter + 1e-9).max(1) - 1]
    }
    /// Quarter notes per bar at a position.
    pub fn bar_length(&self, quarter: f64) -> f64 {
        let m = self.meter_at(quarter);
        m.2 * m.3
    }
    /// Quarter notes per beat at a position.
    pub fn beat_length(&self, quarter: f64) -> f64 {
        self.meter_at(quarter).3
    }
    /// Start of a bar, counted from 1, in quarter notes.
    pub fn bar(&self, bar: f64) -> f64 {
        let m = self.meter[self.meter.partition_point(|m| m.0 <= bar).max(1) - 1];
        m.1 + (bar - m.0) * m.2 * m.3
    }
    /// Bar number and quarter notes into it.
    pub fn bar_of(&self, quarter: f64) -> (f64, f64) {
        let m = self.meter_at(quarter);
        let n = ((quarter - m.1) / (m.2 * m.3) + 1e-9).floor();
        (m.0 + n, quarter - m.1 - n * m.2 * m.3)
    }
    /// A position in quarter notes.
    pub fn quarters(&self, v: &Value) -> Result<f64> {
        if let Some(s) = v.as_f64() {
            return Ok(self.quarter(s));
        }
        let text = v.as_str().map(str::trim).ok_or_else(|| bad(v, "position"))?;
        if let Some(s) = plain_seconds(text) {
            return Ok(self.quarter(s));
        }
        let (place, extra) = match text.find(['+', '-']).filter(|i| *i > 0) {
            Some(i) => (&text[..i], Some((&text[i + 1..], if text.as_bytes()[i] == b'-' { -1. } else { 1. }))),
            None => (text, None),
        };
        let parts: Vec<f64> = place
            .trim()
            .trim_start_matches("bar")
            .trim()
            .split('.')
            .map(|p| p.trim().parse::<f64>().ok().filter(|v| *v >= 1. && v.fract() == 0.))
            .collect::<Option<_>>()
            .ok_or_else(|| bad(v, "position"))?;
        ensure!(parts.len() <= 3, bad(v, "position"));
        let start = self.bar(parts[0]);
        let beat = self.beat_length(start);
        let mut q = start + (parts.get(1).unwrap_or(&1.) - 1.) * beat + (parts.get(2).unwrap_or(&1.) - 1.) * 0.25;
        if let Some((e, sign)) = extra {
            q += sign * self.length_quarters(&Value::from(e), q)?;
        }
        Ok(q)
    }
    /// A position in seconds.
    pub fn place(&self, v: &Value) -> Result<f64> {
        if let Some(s) = v.as_f64().or_else(|| v.as_str().and_then(plain_seconds)) {
            ensure!(s.is_finite(), bad(v, "position"));
            return Ok(s);
        }
        let q = self.quarters(v)?;
        ensure!(self.musical(), problem("no-tempo", format!("{v} is a bar, but there is no tempo"), "Give a tempo, or use seconds as a number"));
        Ok(self.seconds(q))
    }
    /// A length in quarter notes, starting at a quarter note.
    pub fn length_quarters(&self, v: &Value, at: f64) -> Result<f64> {
        if let Some(s) = v.as_f64().or_else(|| v.as_str().and_then(plain_seconds)) {
            return Ok(self.quarter(self.seconds(at) + s) - at);
        }
        let text = v.as_str().map(str::trim).ok_or_else(|| bad(v, "length"))?;
        if let Some(q) = note_value(text) {
            return Ok(q);
        }
        let split = text.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(text.len());
        let n: f64 = text[..split].trim().parse().map_err(|_| bad(v, "length"))?;
        ensure!(n.is_finite() && n >= 0., bad(v, "length"));
        match text[split..].trim() {
            "bar" | "bars" => {
                let (bar, into) = self.bar_of(at);
                let end = bar + n;
                let whole = self.bar(end.floor()) + end.fract() * self.bar_length(self.bar(end.floor()));
                Ok(whole + into - at)
            }
            "beat" | "beats" => Ok(n * self.beat_length(at)),
            _ => Err(bad(v, "length")),
        }
    }
    /// A length in seconds, starting at a time.
    pub fn length(&self, v: &Value, at: f64) -> Result<f64> {
        if let Some(s) = v.as_f64().or_else(|| v.as_str().and_then(plain_seconds)) {
            ensure!(s.is_finite(), bad(v, "length"));
            return Ok(s);
        }
        let q = self.quarter(at);
        let n = self.length_quarters(v, q)?;
        ensure!(self.musical(), problem("no-tempo", format!("{v} is a musical length, but there is no tempo"), "Give a tempo, or use seconds as a number"));
        Ok(self.seconds(q + n) - at)
    }
    /// Bar and beat of a time, such as "12.3".
    pub fn name(&self, seconds: f64) -> Option<String> {
        if !self.musical() {
            return None;
        }
        let q = self.quarter(seconds) + 1e-6;
        let (bar, into) = self.bar_of(q);
        Some(format!("{bar}.{}", (into / self.beat_length(q)).floor() + 1.))
    }
    /// Start of every beat up to a time, with whether it begins a bar.
    pub fn beats(&self, until: f64) -> Vec<(f64, bool)> {
        let mut out = Vec::new();
        let mut q = 0.;
        while self.musical() && out.len() < 100_000 {
            let t = self.seconds(q);
            if t >= until {
                break;
            }
            out.push((t, self.bar_of(q).1 < 1e-6));
            q += self.beat_length(q);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn near(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-6, "{a} is not {b}");
    }
    #[test]
    fn bars_beats_and_lengths() -> Result<()> {
        let c = Clock::new(&json!(120), &Value::Null)?;
        for (v, s) in [
            (json!(3.5), 3.5),
            (json!("1"), 0.),
            (json!("5"), 8.),
            (json!("5.3"), 9.),
            (json!("5.3.2"), 9.125),
            (json!("5.3+1/8"), 9.25),
            (json!("5-1/8t"), 8. - 1. / 6.),
            (json!("1:02.5"), 62.5),
            (json!("250 ms"), 0.25),
        ] {
            near(c.place(&v)?, s);
        }
        for (v, s) in [(json!("2 bars"), 4.), (json!("3 beats"), 1.5), (json!("1/8"), 0.25), (json!("1/8."), 0.375), (json!("1/4t"), 1. / 3.), (json!(0.2), 0.2)] {
            near(c.length(&v, 0.7)?, s);
        }
        assert_eq!(c.name(9.13).as_deref(), Some("5.3"));
        assert!(Clock::plain().place(&json!("5")).is_err());
        assert!(c.place(&json!("0")).is_err() && c.place(&json!("a")).is_err() && c.length(&json!("2 cows"), 0.).is_err());
        Ok(())
    }
    #[test]
    fn meter_and_tempo_may_change() -> Result<()> {
        let c = Clock::new(&json!([["1", 120], ["3", 60]]), &json!([[1, "4/4"], [2, "6/8"]]))?;
        near(c.place(&json!("2"))?, 2.);
        near(c.place(&json!("2.4"))?, 2.75);
        near(c.place(&json!("3"))?, 3.5);
        near(c.place(&json!("4"))?, 6.5);
        near(c.length(&json!("2 bars"), 0.)?, 3.5);
        let r = Clock::new(&json!([["1", 60, "ramp"], ["5", 120]]), &Value::Null)?;
        // Mean of 1/tempo between 60 and 120 over 16 quarter notes.
        near(r.place(&json!("5"))?, 16. * 2f64.ln());
        near(r.tempo_at(r.place(&json!("5"))? + 1.).unwrap(), 120.);
        for i in 0..50 {
            let q = i as f64 * 0.9;
            near(r.quarter(r.seconds(q)), q);
        }
        assert_eq!(r.beats(3.).iter().filter(|b| b.1).count(), 1);
        Ok(())
    }
}
