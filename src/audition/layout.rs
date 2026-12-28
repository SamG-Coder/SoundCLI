//! What is known about a mix besides its sound: its parts, its sections, the
//! versions of its voices, and what is meant to be the way it is.
use super::{clock::Stem, issues::KINDS, settings::Settings};
use crate::{files, problem};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Layout {
    pub stems: Vec<Stem>,
    /// The stems were written together with the mix, so their places are known.
    pub exact: bool,
    /// Versions of a voice, from the original recording to the one in the mix.
    pub voice_traces: Vec<VoiceTrace>,
    /// Voices to compare phrase by phrase. Without this the lead is compared
    /// with every other dry voice in the mix.
    pub voice_layers: Option<VoiceLayers>,
    pub sections: Vec<Named>,
    /// Places that are meant to be the way they are.
    pub intents: Vec<Intent>,
    pub settings: Settings,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VoiceTrace {
    pub name: String,
    /// Stem names, oldest first. `a + b` plays two stems together, for example a
    /// voice with its reverberation. The mix is added as the last one.
    pub stages: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VoiceLayers {
    pub lead: String,
    pub voices: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Named {
    pub name: String,
    pub start: f64,
    pub end: f64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Intent {
    pub start: f64,
    pub end: f64,
    /// Kinds of finding this covers. Empty covers any finding in the range.
    #[serde(default)]
    pub categories: Vec<String>,
    /// Only findings about these parts. Empty covers all.
    #[serde(default)]
    pub tracks: Vec<String>,
    pub reason: String,
}
/// Read places that are meant to be the way they are, written as
/// `{"from": 1, "to": 3, "kinds": ["fade-in"], "why": "slow opening"}` or a
/// list of them. Without a range the whole programme is meant. `place` turns
/// a written position into seconds.
pub fn intents(v: &Value, place: impl Fn(&Value) -> Result<f64>) -> Result<Vec<Intent>> {
    const FORM: &str = "Write {\"from\": 1, \"to\": 3, \"kinds\": [\"fade-in\"], \"tracks\": [\"Pad\"], \"why\": \"slow opening\"}";
    let words = |v: &Value| -> Vec<String> {
        match v {
            Value::String(s) => vec![s.clone()],
            v => v.as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::to_owned)).collect(),
        }
    };
    let read = |x: &Value| -> Result<Intent> {
        let o = x.as_object().ok_or_else(|| problem("bad-value", format!("{x} is not an intended place"), FORM))?;
        if let Some(k) = o.keys().find(|k| !["from", "to", "kinds", "tracks", "why"].contains(&k.as_str())) {
            return Err(problem("unknown-setting", format!("An intended place has no {k}"), FORM));
        }
        let at = |k: &str, usual: f64| if x[k].is_null() { Ok(usual) } else { place(&x[k]) };
        let reason = x["why"].as_str().ok_or_else(|| problem("missing-setting", "An intended place needs a reason", FORM))?;
        Ok(Intent { start: at("from", 0.)?, end: at("to", 1e6)?, categories: words(&x["kinds"]), tracks: words(&x["tracks"]), reason: reason.into() })
    };
    let list = match v {
        Value::Null => Vec::new(),
        Value::Array(l) => l.iter().map(read).collect::<Result<_>>()?,
        x => vec![read(x)?],
    };
    Layout { intents: list.clone(), ..Default::default() }.check()?;
    Ok(list)
}
impl Layout {
    pub fn check(&self) -> Result<()> {
        let bad = |what: String, hint: &str| problem("bad-layout", what, hint);
        let mut names = std::collections::HashSet::new();
        for s in &self.stems {
            ensure!(!s.name.contains(',') && !s.name.trim().is_empty(), bad(format!("{:?} cannot be the name of a stem", s.name), "Use a name without commas"));
            ensure!(names.insert(s.name.as_str()), bad(format!("The stem {} appears twice", s.name), "Give every stem a name of its own"));
        }
        let known = |n: &str| ensure_known(n, &names);
        for s in &self.stems {
            s.from.iter().try_for_each(|f| known(f)).with_context(|| format!("Stem {}", s.name))?;
        }
        for t in &self.voice_traces {
            ensure!(!t.stages.is_empty(), bad(format!("The voice {} names no stems", t.name), "List its versions, the original first"));
            t.stages.iter().flat_map(|s| s.split(" + ")).try_for_each(known).with_context(|| format!("Voice {}", t.name))?;
        }
        if let Some(v) = &self.voice_layers {
            std::iter::once(&v.lead).chain(&v.voices).try_for_each(|n| known(n)).context("Voice layers")?;
        }
        for i in &self.intents {
            ensure!(i.end > i.start && !i.reason.trim().is_empty(), bad("An intended place needs a range and a reason".into(), "Give from, to and why"));
            for c in &i.categories {
                ensure!(
                    KINDS.iter().any(|k| k.0 == c),
                    bad(
                        format!("There is no kind of finding {c}"),
                        &files::nearest(c, KINDS.iter().map(|k| k.0)).map_or_else(|| "See the guide audition".into(), |n| format!("Did you mean {n}?"))
                    )
                );
            }
        }
        Ok(())
    }
    pub fn stem(&self, name: &str) -> Result<&Stem> {
        self.stems.iter().find(|s| s.name == name).with_context(|| format!("No stem named {name}"))
    }
}
fn ensure_known(name: &str, names: &std::collections::HashSet<&str>) -> Result<()> {
    let near = || files::nearest(name, names.iter().copied()).map_or_else(String::new, |n| format!("Did you mean {n}?"));
    ensure!(names.contains(name), problem("bad-layout", format!("There is no stem {name}"), near()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn mistakes_are_refused() {
        let read = |v: serde_json::Value| serde_json::from_value::<Layout>(v);
        for (v, say) in [
            (json!({"stems": [{"name": "a", "role": "bass", "file": "a.wav"}, {"name": "a", "role": "bass", "file": "b.wav"}]}), "twice"),
            (
                json!({"stems": [{"name": "Hall", "role": "effect", "file": "a.wav", "from": ["Voise"]}, {"name": "Voice", "role": "lead-vocal", "file": "b.wav"}]}),
                "Did you mean Voice",
            ),
            (json!({"intents": [{"start": 0, "end": 2, "categories": ["fade-inn"], "reason": "slow"}]}), "Did you mean fade-in"),
            (json!({"intents": [{"start": 2, "end": 2, "reason": "slow"}]}), "range"),
        ] {
            let e = read(v).unwrap().check().unwrap_err();
            assert!(format!("{e:#}").contains(say), "{e:#}");
        }
        assert!(read(json!({"stem": []})).is_err());
    }
}
