//! Settings of effects, instruments and tools. Each setting describes itself,
//! so the same list checks a request, explains a mistake and fills the catalog.
use crate::{
    clock::Clock,
    curve::{Curve, Point},
    files,
    music::theory::Scale,
    problem,
};
use anyhow::Result;
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Debug)]
pub enum Kind {
    /// A number with a unit. `moves` allows a list of [position, value] points.
    Num {
        unit: &'static str,
        min: f64,
        max: f64,
        usual: Option<f64>,
        moves: bool,
    },
    /// Seconds, or a note value at the current tempo.
    Time {
        min: f64,
        max: f64,
        usual: Option<&'static str>,
    },
    /// The first word is the default.
    Choice(&'static [&'static str]),
    Flag(bool),
    /// Free text with a default.
    Text(Option<&'static str>),
    /// An existing sound file.
    File,
    /// One or more texts.
    List,
    /// A key such as "A minor". Usually the key of the session.
    Key,
    /// Any JSON, checked by its user.
    Data,
}
#[derive(Clone, Copy, Debug)]
pub struct Param {
    pub name: &'static str,
    pub kind: Kind,
    pub about: &'static str,
}
pub const fn num(name: &'static str, unit: &'static str, min: f64, max: f64, usual: f64, about: &'static str) -> Param {
    Param { name, kind: Kind::Num { unit, min, max, usual: Some(usual), moves: false }, about }
}
pub const fn curve(name: &'static str, unit: &'static str, min: f64, max: f64, usual: f64, about: &'static str) -> Param {
    Param { name, kind: Kind::Num { unit, min, max, usual: Some(usual), moves: true }, about }
}
/// A number the program chooses itself unless it is given.
pub const fn auto(name: &'static str, unit: &'static str, min: f64, max: f64, about: &'static str) -> Param {
    Param { name, kind: Kind::Num { unit, min, max, usual: None, moves: false }, about }
}
pub const fn time(name: &'static str, min: f64, max: f64, usual: &'static str, about: &'static str) -> Param {
    Param { name, kind: Kind::Time { min, max, usual: Some(usual) }, about }
}
pub const fn choice(name: &'static str, words: &'static [&'static str], about: &'static str) -> Param {
    Param { name, kind: Kind::Choice(words), about }
}
pub const fn flag(name: &'static str, usual: bool, about: &'static str) -> Param {
    Param { name, kind: Kind::Flag(usual), about }
}
pub const fn text(name: &'static str, about: &'static str) -> Param {
    Param { name, kind: Kind::Text(None), about }
}
pub const fn file(name: &'static str, about: &'static str) -> Param {
    Param { name, kind: Kind::File, about }
}
pub const fn key(name: &'static str, about: &'static str) -> Param {
    Param { name, kind: Kind::Key, about }
}
pub const fn list(name: &'static str, about: &'static str) -> Param {
    Param { name, kind: Kind::List, about }
}
pub const fn data(name: &'static str, about: &'static str) -> Param {
    Param { name, kind: Kind::Data, about }
}

/// Description for the catalog. Short keys, because an agent reads many.
pub fn describe(p: &Param) -> Value {
    let mut o = json!({"about": p.about});
    match p.kind {
        Kind::Num { unit, min, max, usual, moves } => {
            o["range"] = json!([min, max]);
            if !unit.is_empty() {
                o["unit"] = json!(unit);
            }
            o["default"] = usual.map_or(json!("automatic"), |u| json!(u));
            if moves {
                o["moves"] = json!(true);
            }
        }
        Kind::Time { min, max, usual } => {
            o["range"] = json!([min, max]);
            o["unit"] = json!("s or note value");
            o["default"] = json!(usual.unwrap_or("automatic"));
        }
        Kind::Choice(w) => {
            o["choices"] = json!(w);
            o["default"] = json!(w[0]);
        }
        Kind::Flag(v) => o["default"] = json!(v),
        Kind::Text(v) => o["default"] = json!(v),
        Kind::File => o["unit"] = json!("file"),
        Kind::List => o["unit"] = json!("one or more"),
        Kind::Key => o["unit"] = json!("key such as \"A minor\", or \"chromatic\""),
        Kind::Data => {}
    }
    o
}
pub fn describe_all(list: &[Param]) -> Value {
    Value::Object(list.iter().map(|p| (p.name.to_owned(), describe(p))).collect())
}

/// The setting as JSON Schema, for clients of the server.
pub fn schema(p: &Param) -> Value {
    let mut o = match p.kind {
        Kind::Num { min, max, .. } => json!({"type": "number", "minimum": min, "maximum": max}),
        Kind::Choice(w) => json!({"type": "string", "enum": w}),
        Kind::Flag(_) => json!({"type": "boolean"}),
        Kind::Text(_) | Kind::File | Kind::Key => json!({"type": "string"}),
        Kind::List => json!({"type": "array", "items": {"type": "string"}}),
        Kind::Time { .. } | Kind::Data => json!({}),
    };
    let unit = match p.kind {
        Kind::Num { unit, .. } if !unit.is_empty() => format!(" ({unit})"),
        _ => String::new(),
    };
    o["description"] = json!(format!("{}{unit}", p.about));
    match p.kind {
        Kind::Num { usual: Some(u), .. } => o["default"] = json!(u),
        Kind::Choice(w) => o["default"] = json!(w[0]),
        Kind::Flag(f) => o["default"] = json!(f),
        Kind::Text(Some(t)) | Kind::Time { usual: Some(t), .. } => o["default"] = json!(t),
        _ => {}
    }
    o
}

#[derive(Clone, Debug)]
enum Setting {
    List(Vec<String>),
    None,
    Curve(Curve),
    Word(String),
    Flag(bool),
    Data(Value),
}
/// Checked settings, complete with defaults.
#[derive(Clone, Debug)]
pub struct Values {
    owner: String,
    list: Vec<(&'static str, bool, Setting)>,
}
/// A number that may carry a unit: "-6 dB", "2.5k", "30ms", "40%".
pub fn quantity(v: &Value, unit: &str) -> Option<f64> {
    if let Some(n) = v.as_f64() {
        return Some(n);
    }
    let t = v.as_str()?.trim().to_lowercase();
    let split = t.char_indices().find(|(i, c)| !(c.is_ascii_digit() || *c == '.' || (*i == 0 && (*c == '-' || *c == '+')))).map_or(t.len(), |(i, _)| i);
    let n: f64 = t[..split].parse().ok()?;
    let mark = t[split..].trim();
    let share = match (mark, unit) {
        ("", _) => 1.,
        ("k" | "khz", "Hz") => 1000.,
        ("ms", "s") => 0.001,
        ("s", "ms") => 1000.,
        ("%", "" | "share") => 0.01,
        ("x" | "times", _) => 1.,
        (":1", "to 1") => 1.,
        (a, b) if a == b.to_lowercase() => 1.,
        ("semitones" | "st", "semitones") | ("cents" | "ct", "cents") | ("lufs" | "lu" | "dbtp" | "dbfs" | "db", "dB" | "LUFS" | "dBTP") => 1.,
        _ => return None,
    };
    Some(n * share)
}
/// Automation: [[position, value], [position, value, "hold"], ...].
pub fn points(v: &Value, unit: &str, clock: &Clock, log: bool) -> Result<Option<Curve>> {
    let Some(list) = v.as_array().filter(|l| !l.is_empty() && l.iter().all(Value::is_array)) else { return Ok(None) };
    let mut out: Vec<Point> = Vec::new();
    for p in list {
        let (Some(value), t) = (quantity(&p[1], unit), clock.place(&p[0])?) else { return Ok(None) };
        if out.last().is_some_and(|l| l.t > t) {
            return Err(problem("bad-points", format!("The point {p} lies before the one in front of it"), "Write points in order of time"));
        }
        out.push(Point { t, v: value, hold: p[2] == "hold" });
    }
    Ok(Some(Curve::new(out, log)))
}
fn range(min: f64, max: f64, unit: &str) -> String {
    format!("{min} to {max}{}{unit}", if unit.is_empty() { "" } else { " " })
}
impl Values {
    /// Check `given` against the list. `skip` names keys handled by others.
    pub fn read(owner: &str, params: &'static [Param], given: &Map<String, Value>, skip: &[&str], clock: &Clock) -> Result<Self> {
        for k in given.keys().filter(|k| !skip.contains(&k.as_str())) {
            if !params.iter().any(|p| p.name == k) {
                let names: Vec<&str> = params.iter().map(|p| p.name).collect();
                let near = files::nearest(k, names.iter().copied()).map_or(String::new(), |n| format!("Did you mean {n}? "));
                return Err(problem(
                    "unknown-setting",
                    format!("{owner} has no setting {k}"),
                    format!("{near}It has {}", if names.is_empty() { "no settings".into() } else { names.join(", ") }),
                ));
            }
        }
        let mut list = Vec::with_capacity(params.len());
        for p in params {
            let v = given.get(p.name).filter(|v| !v.is_null());
            list.push((p.name, v.is_some(), Self::one(owner, p, v, clock)?));
        }
        Ok(Self { owner: owner.to_owned(), list })
    }
    fn one(owner: &str, p: &Param, v: Option<&Value>, clock: &Clock) -> Result<Setting> {
        let wrong = |v: &Value, want: String| problem("bad-value", format!("{owner} {} cannot be {v}", p.name), format!("Use {want}"));
        Ok(match (p.kind, v) {
            (Kind::Num { usual, .. }, None) => usual.map_or(Setting::None, |u| Setting::Curve(Curve::fixed(u))),
            (Kind::Num { unit, min, max, moves, .. }, Some(v)) => {
                let text = format!("{}{}", range(min, max, unit), if moves { ", or points such as [[\"1\", value], [\"9\", value]]" } else { "" });
                let c = match quantity(v, unit) {
                    Some(n) => Curve::fixed(n),
                    None if v == "auto" || v == "automatic" => return Ok(Setting::None),
                    None if moves => points(v, unit, clock, unit == "Hz")?.ok_or_else(|| wrong(v, text.clone()))?,
                    None => return Err(wrong(v, text)),
                };
                if !(c.lowest() >= min - 1e-9 && c.highest() <= max + 1e-9) {
                    return Err(wrong(v, text));
                }
                Setting::Curve(c)
            }
            (Kind::Time { min, max, usual }, v) => {
                let fallback = usual.map(Value::from);
                let Some(v) = v.or(fallback.as_ref()) else { return Ok(Setting::None) };
                // Without a tempo a default note value is read at 120.
                let s = if !clock.musical() && fallback.as_ref() == Some(v) { Clock::steady(120.).length(v, 0.)? } else { clock.length(v, 0.)? };
                if !(min - 1e-9..=max + 1e-9).contains(&s) {
                    return Err(wrong(v, format!("{} s or a note value such as \"1/8\"", range(min, max, ""))));
                }
                Setting::Curve(Curve::fixed(s))
            }
            (Kind::Choice(w), None) => Setting::Word(w[0].into()),
            (Kind::Choice(w), Some(v)) => {
                let word = v.as_str().unwrap_or_default().to_lowercase().replace([' ', '_'], "-");
                match w.iter().find(|c| **c == word) {
                    Some(c) => Setting::Word((*c).into()),
                    None => {
                        return Err(wrong(
                            v,
                            format!("one of {}{}", w.join(", "), files::nearest(&word, w.iter().copied()).map_or(String::new(), |n| format!(". Did you mean {n}?"))),
                        ));
                    }
                }
            }
            (Kind::Flag(f), None) => Setting::Flag(f),
            (Kind::Flag(_), Some(v)) => Setting::Flag(match v {
                Value::Bool(b) => *b,
                Value::String(s) if ["true", "yes", "on"].contains(&s.as_str()) => true,
                Value::String(s) if ["false", "no", "off"].contains(&s.as_str()) => false,
                _ => return Err(wrong(v, "true or false".into())),
            }),
            (Kind::Text(t), None) => t.map_or(Setting::None, |t| Setting::Word(t.into())),
            (Kind::Text(_) | Kind::File, Some(v)) => Setting::Word(match v {
                Value::String(s) if !s.trim().is_empty() => s.trim().to_owned(),
                Value::Number(n) if !matches!(p.kind, Kind::File) => n.to_string(),
                _ => return Err(wrong(v, "text".into())),
            }),
            (Kind::Key, Some(v)) => {
                Scale::parse(v.as_str().unwrap_or_default())?;
                Setting::Word(v.as_str().unwrap_or_default().to_owned())
            }
            (Kind::List, Some(v)) => {
                let word = |x: &Value| x.as_str().map(|s| s.trim().to_owned()).or(x.is_number().then(|| x.to_string())).filter(|s| !s.is_empty());
                let words = |l: &[Value]| l.iter().map(word).collect::<Option<Vec<_>>>().filter(|l| !l.is_empty());
                let l = match v {
                    // Some clients send the list as text.
                    Value::String(s) if s.trim_start().starts_with('[') => serde_json::from_str::<Vec<Value>>(s).ok().and_then(|l| words(&l)),
                    Value::Array(l) => words(l),
                    v => words(std::slice::from_ref(v)),
                };
                Setting::List(l.ok_or_else(|| wrong(v, "one text or a list of texts".into()))?)
            }
            (Kind::File | Kind::Key | Kind::Data | Kind::List, None) => Setting::None,
            (Kind::Data, Some(v)) => Setting::Data(match v {
                Value::String(s) if s.trim_start().starts_with(['[', '{']) => {
                    serde_json::from_str(s).map_err(|e| problem("bad-json", format!("{owner} {} is not valid JSON: {e}", p.name), "Check quotes and brackets"))?
                }
                v => v.clone(),
            }),
        })
    }
    fn find(&self, name: &str) -> &Setting {
        &self.list.iter().find(|(n, ..)| *n == name).unwrap_or_else(|| panic!("{} has no setting {name}", self.owner)).2
    }
    pub fn owner(&self) -> &str {
        &self.owner
    }
    /// Whether the caller chose this setting.
    pub fn given(&self, name: &str) -> bool {
        self.list.iter().any(|(n, g, _)| *n == name && *g)
    }
    /// The number, or its first value when it moves.
    pub fn num(&self, name: &str) -> f64 {
        self.maybe(name).unwrap_or_else(|| panic!("{} {name} has no value", self.owner))
    }
    pub fn maybe(&self, name: &str) -> Option<f64> {
        match self.find(name) {
            Setting::Curve(c) => Some(c.first()),
            _ => None,
        }
    }
    pub fn curve(&self, name: &str) -> &Curve {
        match self.find(name) {
            Setting::Curve(c) => c,
            _ => panic!("{} {name} has no value", self.owner),
        }
    }
    pub fn word(&self, name: &str) -> &str {
        self.text(name).unwrap_or_default()
    }
    pub fn text(&self, name: &str) -> Option<&str> {
        match self.find(name) {
            Setting::Word(w) => Some(w),
            _ => None,
        }
    }
    pub fn flag(&self, name: &str) -> bool {
        matches!(self.find(name), Setting::Flag(true))
    }
    pub fn data(&self, name: &str) -> &Value {
        match self.find(name) {
            Setting::Data(v) => v,
            _ => &Value::Null,
        }
    }
    pub fn list(&self, name: &str) -> &[String] {
        match self.find(name) {
            Setting::List(l) => l,
            _ => &[],
        }
    }
    /// A required file or text, or an explanation of what is missing.
    pub fn need(&self, name: &str) -> Result<&str> {
        self.text(name).ok_or_else(|| problem("missing-setting", format!("{} needs {name}", self.owner), ""))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const LIST: &[Param] = &[
        curve("threshold", "dB", -80., 0., -20., ""),
        num("freq", "Hz", 20., 20000., 1000., ""),
        auto("makeup", "dB", -24., 24., ""),
        time("time", 0.001, 4., "1/8", ""),
        choice("mode", &["soft", "hard"], ""),
        flag("link", true, ""),
    ];
    fn read(v: Value) -> Result<Values> {
        Values::read("test", LIST, v.as_object().unwrap(), &["type"], &Clock::steady(120.))
    }
    #[test]
    fn units_curves_and_defaults() -> Result<()> {
        let v = read(json!({"type":"x","threshold":[["1",-30],["3","-10 dB"]],"freq":"2.5k","time":"1/4.","link":"off"}))?;
        assert_eq!((v.num("freq"), v.num("time"), v.flag("link"), v.word("mode"), v.maybe("makeup")), (2500., 0.75, false, "soft", None));
        assert_eq!(v.curve("threshold").at(2.), -20.);
        assert!(v.given("freq") && !v.given("mode"));
        assert_eq!(read(json!({}))?.num("time"), 0.25);
        Ok(())
    }
    #[test]
    fn mistakes_are_explained() {
        let say = |v: Value| format!("{}", read(v).unwrap_err());
        assert!(say(json!({"treshold":-3})).contains("Did you mean threshold"));
        assert!(say(json!({"threshold":3})).contains("-80 to 0 dB"));
        assert!(say(json!({"mode":"sfot"})).contains("Did you mean soft"));
        assert!(say(json!({"freq":"3 apples"})).contains("20 to 20000 Hz"));
        assert!(say(json!({"threshold":[[2,-3],[1,-3]]})).contains("in order"));
    }
}
