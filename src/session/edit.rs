//! Changing a session: small operations on named places, a history of every
//! version, and the way back.
use super::{Song, path};
use crate::{files, problem};
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const VERBS: [&str; 7] = ["set", "add", "remove", "move", "rename", "merge", "duplicate"];

/// Apply operations such as `{"set": "tracks.Bass.gain", "value": -4}` in
/// order. Returns the new session and one line per change. Nothing is saved.
pub fn edit(v: &Value, ops: &[Value]) -> Result<(Value, Vec<String>)> {
    let mut new = v.clone();
    let mut notes = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let op = op.as_str().map_or_else(|| Ok(op.clone()), from_text);
        notes.push(op.and_then(|op| apply(&mut new, &op)).with_context(|| format!("Operation {i}"))?);
    }
    Song::read(&new).context("The session would no longer be valid, so nothing was changed")?;
    Ok((new, notes))
}
/// An operation written as text: "tracks.Bass.gain = -4", "remove tracks.Pad",
/// "add tracks.Bass.fx = compressor ratio=3", "rename tracks.Bass = Low".
fn from_text(text: &str) -> Result<Value> {
    let text = text.trim();
    let (verb, rest) = text.split_once(char::is_whitespace).filter(|(v, _)| VERBS.contains(v)).map_or(("set", text), |(v, r)| (v, r.trim()));
    if verb == "remove" {
        return Ok(json!({"remove": rest}));
    }
    let (place, value) = rest.split_once('=').ok_or_else(|| {
        problem("bad-operation", format!("{text:?} has no ="), "Write \"tracks.Bass.gain = -4\", \"remove tracks.Pad\" or \"add tracks.Bass.fx = compressor ratio=3\"")
    })?;
    let (place, value) = (place.trim(), value.trim());
    let value = serde_json::from_str(value).unwrap_or_else(|_| json!(value));
    let key = match verb {
        "move" => "at",
        "rename" | "duplicate" => "to",
        _ => "value",
    };
    Ok(json!({verb: place, key: value}))
}
/// What differs between two versions, one line per place.
pub fn difference(a: &Value, b: &Value) -> Vec<String> {
    fn walk(place: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
        let at = |k: &str| if place.is_empty() { k.to_owned() } else { format!("{place}.{k}") };
        match (a, b) {
            _ if a == b => {}
            (Value::Object(x), Value::Object(y)) => {
                x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))).for_each(|k| walk(&at(k), &a[k], &b[k], out));
            }
            (Value::Array(x), Value::Array(y)) if x.iter().chain(y).all(|e| label(e).is_some()) => {
                let find = |l: &[Value], n: &str| l.iter().find(|e| label(e) == Some(n)).cloned();
                let mut names: Vec<&str> = x.iter().chain(y).filter_map(label).collect();
                let mut seen = Vec::new();
                names.retain(|n| {
                    !seen.contains(n) && {
                        seen.push(*n);
                        true
                    }
                });
                let mut found = false;
                for n in names {
                    match (find(x, n), find(y, n)) {
                        (Some(p), Some(q)) if p != q => walk(&at(n), &p, &q, out),
                        (Some(_), None) => out.push(format!("{} removed", at(n))),
                        (None, Some(_)) => out.push(format!("{} added", at(n))),
                        _ => continue,
                    }
                    found = true;
                }
                if !found {
                    out.push(format!("{place}: other order or count"));
                }
            }
            (Value::Null, _) => out.push(format!("{place}: set to {}", short(b))),
            (_, Value::Null) => out.push(format!("{place}: {} removed", short(a))),
            _ => out.push(format!("{place}: {} to {}", short(a), short(b))),
        }
    }
    let mut out = Vec::new();
    walk("", a, b, &mut out);
    out
}
/// The part of a session at a place.
pub fn part(v: &Value, place: &str) -> Result<Value> {
    let mut v = v.clone();
    Ok(walk(&mut v, &steps(&json!(place))?, false)?.clone())
}
/// Steps of a place: names, numbers from 0, separated by dots. A list allows
/// names that hold dots.
fn steps(v: &Value) -> Result<Vec<String>> {
    let out: Vec<String> = match v {
        Value::String(s) => s.split('.').map(|s| s.trim().to_owned()).collect(),
        Value::Array(l) => l.iter().map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_owned)).collect(),
        _ => Vec::new(),
    };
    ensure!(
        !out.is_empty() && out.iter().all(|s| !s.is_empty()),
        problem("bad-path", format!("{v} is not a place in a session"), "Write places as \"tracks.Bass.gain\" or \"tracks.Bass.fx.0.threshold\"")
    );
    Ok(out)
}
/// Names by which entries of a list can be called.
fn label(v: &Value) -> Option<&str> {
    v["name"].as_str().or_else(|| v["type"].as_str())
}
fn index(list: &[Value], step: &str) -> Result<usize> {
    if let Ok(n) = step.parse::<usize>() {
        ensure!(n < list.len(), problem("bad-path", format!("There is no entry {n}, only {}", list.len()), "Entries count from 0"));
        return Ok(n);
    }
    let same: Vec<usize> = (0..list.len()).filter(|i| label(&list[*i]).is_some_and(|l| l.eq_ignore_ascii_case(step))).collect();
    match same.len() {
        1 => Ok(same[0]),
        0 => {
            let names: Vec<&str> = list.iter().filter_map(label).collect();
            Err(problem(
                "bad-path",
                format!("There is no {step}"),
                files::nearest(step, names.iter().copied()).map_or_else(
                    || if names.is_empty() { "The list is empty".into() } else { format!("There are {}", names.join(", ")) },
                    |n| format!("Did you mean {n}?"),
                ),
            ))
        }
        n => Err(problem("bad-path", format!("{step} appears {n} times"), format!("Use a number: {}", same.iter().map(usize::to_string).collect::<Vec<_>>().join(", ")))),
    }
}
/// Walk to a place. Effects written as text become a list on the way.
fn walk<'a>(v: &'a mut Value, steps: &[String], create: bool) -> Result<&'a mut Value> {
    let mut at = v;
    for (i, s) in steps.iter().enumerate() {
        if s == "fx" {
            let fx = &mut at["fx"];
            if let Some(t) = fx.as_str() {
                *fx = as_list(t)?;
            }
        }
        at = match at {
            Value::Array(l) => {
                let k = index(l, s)?;
                &mut l[k]
            }
            Value::Object(o) => {
                if !o.contains_key(s) {
                    ensure!(
                        create,
                        problem(
                            "bad-path",
                            format!("{} has no {s}", if i == 0 { "The session".into() } else { steps[..i].join(".") }),
                            files::nearest(s, o.keys().map(String::as_str))
                                .map_or_else(|| format!("It has {}", o.keys().cloned().collect::<Vec<_>>().join(", ")), |n| format!("Did you mean {n}?"))
                        )
                    );
                    o.insert(s.clone(), Value::Null);
                }
                o.get_mut(s).unwrap()
            }
            Value::Null if create => {
                *at = json!({ s.as_str(): null });
                &mut at[s.as_str()]
            }
            _ => return Err(problem("bad-path", format!("{} holds a single value", steps[..i].join(".")), "The place ends there")),
        };
    }
    Ok(at)
}
/// A chain written as text, as a list of objects.
fn as_list(text: &str) -> Result<Value> {
    crate::fx::to_json(text)
}
fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 80 { s.chars().take(77).collect::<String>() + "..." } else { s }
}
fn apply(v: &mut Value, op: &Value) -> Result<String> {
    let o = op.as_object().ok_or_else(|| problem("bad-operation", format!("{op} is not an operation"), "Write {\"set\": \"tracks.Bass.gain\", \"value\": -4}"))?;
    let verbs: Vec<&str> = VERBS.into_iter().filter(|k| o.contains_key(*k)).collect();
    ensure!(verbs.len() == 1, problem("bad-operation", format!("{} names {} actions", short(op), verbs.len()), format!("Use one of {}", VERBS.join(", "))));
    let verb = verbs[0];
    let allowed: &[&str] = match verb {
        "set" | "merge" => &["value"],
        "add" => &["value", "at"],
        "move" => &["at"],
        "rename" | "duplicate" => &["to"],
        _ => &[],
    };
    super::known(&format!("the operation {verb}"), &o.iter().filter(|(k, _)| *k != verb).map(|(k, v)| (k.clone(), v.clone())).collect(), allowed)?;
    let place = steps(&op[verb])?;
    let name = place.join(".");
    let (last, parent) = place.split_last().unwrap();
    let at = |n: usize| -> Result<usize> {
        match &op["at"] {
            Value::Null => Ok(n),
            x => x.as_u64().map(|k| (k as usize).min(n)).ok_or_else(|| problem("bad-operation", format!("at cannot be {x}"), "Give a position counted from 0")),
        }
    };
    Ok(match verb {
        "set" => {
            ensure!(o.contains_key("value"), problem("bad-operation", format!("set {name} has no value"), "Add value. Use remove to delete"));
            let slot = walk(v, &place, true)?;
            let old = std::mem::replace(slot, op["value"].clone());
            format!("{name}: {} to {}", if old.is_null() { "unset".into() } else { short(&old) }, short(slot))
        }
        "merge" => {
            let new = op["value"].as_object().ok_or_else(|| problem("bad-operation", "merge needs an object as value", ""))?;
            let slot = walk(v, &place, false)?;
            let old = slot.as_object_mut().ok_or_else(|| problem("bad-operation", format!("{name} is not an object"), "Use set"))?;
            for (k, x) in new {
                if x.is_null() {
                    old.shift_remove(k);
                } else {
                    old.insert(k.clone(), x.clone());
                }
            }
            format!("{name}: changed {}", new.keys().cloned().collect::<Vec<_>>().join(", "))
        }
        "add" => {
            let slot = walk(v, &place, true)?;
            if slot.is_null() {
                *slot = json!([]);
            }
            let is_fx = last == "fx";
            if let Some(t) = slot.as_str().filter(|_| is_fx) {
                *slot = as_list(t)?;
            }
            let list = slot
                .as_array_mut()
                .ok_or_else(|| problem("bad-operation", format!("{name} is not a list"), "add works on tracks, buses, parts, clips, fx and sections"))?;
            let new = match &op["value"] {
                Value::Null => return Err(problem("bad-operation", format!("add {name} has no value"), "")),
                Value::String(t) if is_fx => as_list(t)?.as_array().cloned().unwrap_or_default(),
                x => vec![x.clone()],
            };
            let k = at(list.len())?;
            let text = new.iter().map(|x| label(x).map_or_else(|| short(x), str::to_owned)).collect::<Vec<_>>().join(", ");
            new.into_iter().rev().for_each(|x| list.insert(k, x));
            format!("{name}: added {text} at {k}")
        }
        "remove" => match walk(v, parent, false)? {
            Value::Array(l) => {
                let k = index(l, last)?;
                format!("{name}: removed {}", short(&l.remove(k)))
            }
            Value::Object(o) => {
                let old = o.shift_remove(last).ok_or_else(|| problem("bad-path", format!("There is no {name}"), ""))?;
                format!("{name}: removed {}", short(&old))
            }
            _ => return Err(problem("bad-path", format!("There is no {name}"), "")),
        },
        "move" => {
            let list = walk(v, parent, false)?.as_array_mut().ok_or_else(|| problem("bad-operation", format!("{name} is not in a list"), ""))?;
            let k = index(list, last)?;
            let x = list.remove(k);
            let to = at(list.len())?;
            list.insert(to, x);
            format!("{name}: moved from {k} to {to}")
        }
        "duplicate" => {
            let new = files::text(op, "to")?;
            let list = walk(v, parent, false)?.as_array_mut().ok_or_else(|| problem("bad-operation", format!("{name} is not in a list"), ""))?;
            let k = index(list, last)?;
            let mut x = list[k].clone();
            ensure!(x["name"].is_string(), problem("bad-operation", format!("{name} has no name"), "duplicate works on tracks and buses"));
            x["name"] = json!(new);
            list.insert(k + 1, x);
            format!("{name}: copied as {new}")
        }
        _ => {
            let new = files::text(op, "to")?.to_owned();
            let slot = walk(v, &place, false)?;
            let old =
                slot["name"].as_str().map(str::to_owned).ok_or_else(|| problem("bad-operation", format!("{name} has no name"), "rename works on tracks and buses"))?;
            slot["name"] = json!(new);
            refer(v, &old, &new);
            format!("{old} is now called {new}")
        }
    })
}
/// Point sends, destinations and listeners to a new name.
fn refer(v: &mut Value, old: &str, new: &str) {
    match v {
        Value::Array(l) => l.iter_mut().for_each(|x| refer(x, old, new)),
        Value::Object(o) => {
            for k in ["to", "by"] {
                if o.get(k).and_then(Value::as_str) == Some(old) {
                    o.insert(k.into(), json!(new));
                }
            }
            if let Some(Value::Object(s)) = o.get_mut("sends") {
                *s = std::mem::take(s).into_iter().map(|(k, x)| (if k == old { new.to_owned() } else { k }, x)).collect::<Map<_, _>>();
            }
            if let Some(Value::String(s)) = o.get_mut("fx") {
                *s = s.replace(&format!("by={old}"), &format!("by={new}")).replace(&format!("by=\"{old}\""), &format!("by=\"{new}\""));
            }
            o.values_mut().for_each(|x| refer(x, old, new));
        }
        _ => {}
    }
}

pub struct History {
    pub number: usize,
    pub note: String,
    pub at: u64,
    pub session: Value,
}
fn folder(name: &str) -> PathBuf {
    Path::new(files::SESSIONS).join(".history").join(files::slug(name))
}
/// Every version, the oldest first.
pub fn history(name: &str) -> Result<Vec<History>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(folder(name)).into_iter().flatten().flatten() {
        let p = e.path();
        let Some(number) = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse().ok()) else { continue };
        let v = files::read(&p)?;
        out.push(History { number, note: v["note"].as_str().unwrap_or_default().to_owned(), at: v["at"].as_u64().unwrap_or(0), session: v["session"].clone() });
    }
    out.sort_by_key(|h| h.number);
    Ok(out)
}
fn keep(name: &str, number: usize, session: &Value, note: &str) -> Result<()> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    files::folder(folder(name))?;
    files::write(folder(name).join(format!("{number:04}.json")), &json!({"at": now, "note": note, "session": session}))
}
/// Save a checked session as its next version and return the number.
pub fn save(name: &str, v: &Value, note: &str) -> Result<usize> {
    let p = path(name);
    let list = history(name)?;
    let mut number = list.last().map_or(0, |h| h.number);
    // The file may have been changed by hand since.
    if p.is_file() {
        let now = files::read(&p)?;
        if list.last().is_none_or(|h| h.session != now) {
            number += 1;
            keep(name, number, &now, "changed outside")?;
        }
        if &now == v {
            return Ok(number);
        }
    }
    number += 1;
    keep(name, number, v, note)?;
    files::folder(files::SESSIONS)?;
    files::write(p, v)?;
    Ok(number)
}
/// Bring back a version. Without a number the one before the current is used.
pub fn restore(name: &str, number: Option<usize>) -> Result<(usize, usize)> {
    let list = history(name)?;
    let now = files::read(path(name))?;
    let from = match number {
        Some(n) => list.iter().find(|h| h.number == n),
        None => list.iter().rev().find(|h| h.session != now),
    };
    let h = from.ok_or_else(|| {
        problem("no-version", "There is no such version", format!("There are {}", list.iter().map(|h| h.number.to_string()).collect::<Vec<_>>().join(", ")))
    })?;
    Ok((h.number, save(name, &h.session, &format!("back to version {}", h.number))?))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn start() -> Value {
        json!({"soundcli": "session/1", "tempo": 120, "tracks": [
            {"name": "Bass", "instrument": "bass-guitar", "parts": [{"notes": "C2"}], "fx": "compressor ratio=4 | duck by=Kick", "sends": {"Room": -10}},
            {"name": "Kick", "instrument": "drums", "parts": [{"pattern": {"kick": "x..."}}], "to": "Drums"}],
            "buses": [{"name": "Room", "fx": "reverb mix=1"}, {"name": "Drums"}]})
    }
    #[test]
    fn places_are_named_and_changed() -> Result<()> {
        let (v, n) = edit(
            &start(),
            &[
                json!({"set": "tracks.bass.gain", "value": -4}),
                json!({"set": "tracks.Bass.fx.compressor.threshold", "value": -20}),
                json!({"add": "tracks.Bass.fx", "value": "high-pass freq=40", "at": 0}),
                json!({"add": "tracks", "value": {"name": "Pad", "instrument": "pad"}}),
                json!({"rename": "buses.Drums", "to": "Kit"}),
                json!({"rename": "tracks.Kick", "to": "BD"}),
                json!({"rename": "buses.Room", "to": "Hall"}),
                json!({"merge": "tracks.Pad", "value": {"gain": -8, "pan": 0.2}}),
                json!({"move": "tracks.Pad", "at": 0}),
                json!({"duplicate": "tracks.Bass", "to": "Bass 2"}),
                json!({"remove": "tracks.Bass 2.sends"}),
            ],
        )?;
        assert_eq!(n.len(), 11);
        assert_eq!(v["tracks"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect::<Vec<_>>(), ["Pad", "Bass", "Bass 2", "BD"]);
        let b = &v["tracks"][1];
        assert_eq!(
            (b["gain"].as_i64(), b["fx"][0]["type"].as_str(), b["fx"][1]["threshold"].as_i64(), b["fx"][2]["by"].as_str()),
            (Some(-4), Some("high-pass"), Some(-20), Some("BD"))
        );
        assert!(b["sends"]["Hall"] == -10 && v["tracks"][3]["to"] == "Kit" && v["tracks"][2]["sends"].is_null());
        assert!(n[0].contains("unset to -4"), "{}", n[0]);
        Ok(())
    }
    #[test]
    fn operations_may_be_text() -> Result<()> {
        let ops = [
            "tracks.Bass.gain = -4",
            "add tracks.Bass.fx = high-pass freq=40",
            "remove buses.Drums",
            "tracks.Kick.to = null",
            "rename tracks.Kick = BD",
            "move tracks.BD = 0",
            "duplicate tracks.Bass = Bass 2",
            "tracks.Bass 2.pan = 0.3",
        ]
        .map(|s| json!(s));
        let (v, _) = edit(&start(), &ops)?;
        assert!(v["tracks"][0]["name"] == "BD" && v["tracks"][2]["pan"] == 0.3 && v["tracks"][1]["fx"][2]["freq"] == 40, "{v}");
        assert_eq!(
            difference(&start(), &v),
            [
                "tracks.Bass.fx: \"compressor ratio=4 | duck by=Kick\" to [{\"type\":\"compressor\",\"ratio\":4},{\"type\":\"duck\",\"by\":\"BD\"},{\"type\":\"high-pass...",
                "tracks.Bass.gain: set to -4",
                "tracks.Kick removed",
                "tracks.BD added",
                "tracks.Bass 2 added",
                "buses.Drums removed"
            ]
        );
        assert_eq!(part(&v, "tracks.Bass.gain")?, -4);
        assert!(edit(&start(), &[json!("tracks.Bass.gain")]).is_err());
        Ok(())
    }
    #[test]
    fn a_bad_change_changes_nothing() {
        for (op, say) in [
            (json!({"set": "tracks.Bas.gain", "value": 1}), "Did you mean Bass"),
            (json!({"set": "tracks.Bass.gain", "value": 900}), "no longer be valid"),
            (json!({"remove": "buses.Room"}), "no longer be valid"),
            (json!({"set": "tracks.Bass.gain"}), "has no value"),
            (json!({"sett": "tracks"}), "names 0 actions"),
            (json!({"remove": "tracks.9"}), "only 2"),
        ] {
            let e = edit(&start(), &[op]).err().unwrap();
            assert!(format!("{e:#}").contains(say), "{e:#}");
        }
    }
}
