//! The list of tools. The command line and the server both read it, so a tool
//! written once appears in both, with its checks and its description.
mod audition;
mod basics;
mod batch;
mod listen;
mod portrait;
mod record;
mod session;
mod sound;
mod video;

use crate::{
    clock::Clock,
    files,
    param::{self, Param, Values},
    problem,
};
use anyhow::Result;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

pub struct Tool {
    pub name: &'static str,
    pub about: &'static str,
    pub params: &'static [Param],
    /// Settings that must be given.
    pub needs: &'static [&'static str],
    /// Settings the command line takes without their name, in this order. When
    /// the last one is a list it takes everything that follows.
    pub plain: &'static [&'static str],
    /// The same call for the command line.
    pub example: &'static str,
    /// Writes nothing except stored measurements and pictures of them.
    pub reads: bool,
    pub run: fn(&Values) -> Result<Value>,
}

static ALL: LazyLock<Vec<&'static Tool>> = LazyLock::new(|| {
    [basics::LIST, listen::LIST, session::LIST, audition::LIST, sound::LIST, video::LIST, portrait::LIST, record::LIST, batch::LIST].into_iter().flatten().collect()
});
pub fn all() -> &'static [&'static Tool] {
    &ALL
}
pub fn find(name: &str) -> Result<&'static Tool> {
    let plain = name.to_lowercase().replace(['-', ' '], "_");
    all().iter().copied().find(|t| t.name == plain).ok_or_else(|| {
        let near = files::nearest(&plain, all().iter().map(|t| t.name));
        problem(
            "unknown-tool",
            format!("There is no tool {name}"),
            near.map_or_else(|| format!("There are {}", all().iter().map(|t| t.name).collect::<Vec<_>>().join(", ")), |n| format!("Did you mean {n}?")),
        )
    })
}
/// Check the settings and run a tool.
pub fn call(name: &str, args: &Value) -> Result<Value> {
    let t = find(name)?;
    let empty = Map::new();
    let o = match args {
        Value::Null => &empty,
        Value::Object(o) => o,
        _ => return Err(problem("bad-arguments", format!("{} needs an object of settings", t.name), t.example)),
    };
    let v = Values::read(t.name, t.params, o, &[], &Clock::plain())?;
    if let Some(n) = t.needs.iter().find(|n| !v.given(n)) {
        let about = t.params.iter().find(|p| p.name == *n).map_or("", |p| p.about);
        return Err(problem("missing-setting", format!("{} needs {n}: {about}", t.name), format!("Example: {}", t.example)));
    }
    (t.run)(&v)
}
/// A tool as JSON Schema.
pub fn schema(t: &Tool) -> Value {
    let list: Map<String, Value> = t.params.iter().map(|p| (p.name.to_owned(), param::schema(p))).collect();
    let mut o = json!({"type": "object", "properties": list, "additionalProperties": false});
    if !t.needs.is_empty() {
        o["required"] = json!(t.needs);
    }
    o
}
/// Everything about one tool, for reading.
pub fn help(t: &Tool) -> Value {
    json!({"tool": t.name, "about": t.about, "needs": t.needs, "settings": param::describe_all(t.params), "example": t.example})
}

/// Seconds inside a file: 12.5, "12.5", "1:02.5" or "250 ms".
fn seconds(v: &Value) -> Result<f64> {
    if let Some(n) = v.as_str().and_then(|s| s.trim().parse::<f64>().ok()).or_else(|| v.as_f64()) {
        return Ok(n);
    }
    Clock::plain().place(v).map_err(|_| problem("bad-time", format!("{v} is not a time in a file"), "Use seconds such as 12.5, or \"1:02.5\""))
}
/// A list of sentences, or nothing at all.
fn note(o: &mut Value, key: &str, list: Vec<String>) {
    if !list.is_empty() {
        o[key] = json!(list);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_tool_is_described() {
        let mut seen = Vec::new();
        for t in all() {
            assert!(!seen.contains(&t.name) && t.name.chars().all(|c| c.is_ascii_lowercase() || c == '_'), "{}", t.name);
            seen.push(t.name);
            assert!(t.about.len() > 40 && t.about.ends_with('.'), "{}: {}", t.name, t.about);
            assert!(t.example.starts_with(&format!("soundcli {}", t.name)), "{}", t.example);
            for n in t.needs.iter().chain(t.plain) {
                assert!(t.params.iter().any(|p| p.name == *n), "{} {n}", t.name);
            }
            for p in t.params {
                assert!(
                    !p.about.is_empty() && !p.about.ends_with('.') && p.name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                    "{} {}",
                    t.name,
                    p.name
                );
                assert!(schema(t)["properties"][p.name]["description"].is_string());
            }
        }
    }
    #[test]
    fn mistakes_name_the_way_out() {
        let say = |n: &str, a: Value| format!("{}", call(n, &a).unwrap_err());
        assert!(say("proces", json!({})).contains("Did you mean process"));
        assert!(say("process", json!({"files": "a.wav"})).contains("process needs fx"));
        assert!(say("process", json!({"fils": "a.wav"})).contains("Did you mean files"));
        assert!(say("process", json!([1])).contains("object of settings"));
    }
}
