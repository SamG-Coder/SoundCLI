//! From a finding to a change: what may answer it, whether it did, and what
//! else it brought.
use super::{Song, edit};
use crate::audition::{
    balance::is_voice,
    engine::Analysis,
    issues::{Issue, Severity},
    query, trial,
};
use anyhow::Result;
use serde_json::{Value, json};

pub struct Remedy {
    pub finding: Issue,
    /// Operations for `edit`.
    pub ops: Vec<Value>,
    pub why: String,
    /// Changes the character of a performance, so it waits to be asked for.
    pub taste: bool,
}
/// Who keeps a frequency range when two parts want it, the first one first.
fn turn(role: &str) -> usize {
    const ORDER: [&str; 15] =
        ["lead-vocal", "backing-vocal", "lead", "kick", "snare", "drums", "bass", "percussion", "guitar", "piano", "keys", "synth", "strings", "pad", "texture"];
    ORDER.iter().position(|r| *r == role).unwrap_or(if role == "effect" { 20 } else { 11 })
}
struct Desk<'a> {
    v: &'a Value,
    song: &'a Song,
}
impl Desk<'_> {
    fn role(&self, name: &str) -> &str {
        self.song.strips().find(|s| s.name == name).map_or("", |s| &s.role)
    }
    /// The place of a track or bus in the session.
    fn place(&self, name: &str) -> Result<Vec<Value>, String> {
        let list = |k: &str| self.v[k].as_array().into_iter().flatten().any(|t| t["name"] == name);
        ["tracks", "buses"].into_iter().find(|k| list(k)).map(|k| vec![json!(k), json!(name)]).ok_or_else(|| format!("{name} is not a track of the session"))
    }
    fn at(&self, name: &str, rest: &[&str]) -> Result<Value, String> {
        let mut p = self.place(name)?;
        p.extend(rest.iter().map(|r| json!(r)));
        Ok(Value::Array(p))
    }
    /// Put an effect at the end of a chain.
    fn add(&self, name: &str, effect: Value) -> Result<Value, String> {
        Ok(json!({"add": self.at(name, &["fx"])?, "value": effect}))
    }
    /// Settings of an effect that is there already, with its number.
    fn has(&self, strip: &Value, kind: &str, by: Option<&str>) -> Option<(usize, Value)> {
        let list = match &strip["fx"] {
            Value::String(t) => crate::fx::to_json(t).ok()?,
            l => l.clone(),
        };
        list.as_array()?.iter().position(|e| e["type"] == kind && by.is_none_or(|b| e["by"] == b)).map(|i| (i, list[i].clone()))
    }
    fn strip(&self, name: &str) -> &Value {
        ["tracks", "buses"].iter().flat_map(|k| self.v[*k].as_array().into_iter().flatten()).find(|t| t["name"] == name).unwrap_or(&Value::Null)
    }
    /// Let one part make room for another, or more room than before.
    fn carve(&self, name: &str, by: &str, amount: f64, range: Option<(f64, f64)>) -> Result<Value, String> {
        if let Some((i, e)) = self.has(self.strip(name), "carve", Some(by)) {
            let now = e["amount"].as_f64().unwrap_or(4.);
            if now >= 9. {
                return Err(format!("{name} already makes {now} dB of room for {by}"));
            }
            return Ok(json!({"set": self.at(name, &["fx", &i.to_string(), "amount"])?, "value": (now + 2.).min(9.)}));
        }
        let mut e = json!({"type": "carve", "by": by, "amount": amount});
        if let Some((lo, hi)) = range {
            e["from"] = json!(lo.round());
            e["to"] = json!(hi.round());
        }
        self.add(name, e)
    }
    /// Turn a part up or down.
    fn turn(&self, name: &str, by: f64) -> Result<Value, String> {
        match &self.strip(name)["gain"] {
            Value::Null => Ok(json!({"set": self.at(name, &["gain"])?, "value": tenth(by)})),
            Value::Number(n) => Ok(json!({"set": self.at(name, &["gain"])?, "value": tenth(n.as_f64().unwrap_or(0.) + by)})),
            // A level that moves keeps its movement.
            _ => self.add(name, json!({"type": "gain", "db": tenth(by)})),
        }
    }
}
fn tenth(v: f64) -> f64 {
    (v * 10.).round() / 10.
}
fn number(i: &Issue, key: &str) -> f64 {
    i.measurement.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN)
}
/// The change to try for a finding. The error says why there is none.
pub fn remedy(v: &Value, song: &Song, i: &Issue) -> Result<Remedy, String> {
    let d = Desk { v, song };
    let part = |k: usize| i.affected_tracks.get(k).map(String::as_str).ok_or_else(|| "It is not known which track causes it".to_string());
    let done = |ops: Vec<Value>, why: String| Ok(Remedy { finding: i.clone(), ops, why, taste: false });
    let taste = |ops: Vec<Value>, why: String| Ok(Remedy { finding: i.clone(), ops, why, taste: true });
    let range = trial::range(i);
    match i.category.as_str() {
        "shared-range" => {
            let (a, b) = (part(0)?, part(1)?);
            let (keeps, yields) = if turn(d.role(a)) <= turn(d.role(b)) { (a, b) } else { (b, a) };
            done(vec![d.carve(yields, keeps, 4., None)?], format!("{yields}: room for {keeps} in the frequencies both use, only while both play"))
        }
        "lead-covered" | "lead-covered-throughout" => {
            let lead = part(0)?;
            let amount = if i.category == "lead-covered" { 3. } else { 4. };
            let ops = i.affected_tracks.iter().skip(1).take(2).map(|n| d.carve(n, lead, amount, Some((300., 6000.)))).collect::<Result<Vec<_>, _>>()?;
            if ops.is_empty() {
                return Err("No single track covers the lead".into());
            }
            done(
                ops,
                format!("{}: room for {lead} between 300 Hz and 6 kHz while it sounds", i.affected_tracks[1..].iter().take(2).cloned().collect::<Vec<_>>().join(", ")),
            )
        }
        "second-lead" => {
            let down = (number(i, "againstLeadDb") + 4.).clamp(1., 6.);
            done(vec![d.turn(part(0)?, -down)?], format!("{} sits lower, so {} leads", part(0)?, part(1).unwrap_or("the lead")))
        }
        "reverb-over-words" => {
            let lead = song.strips().find(|s| s.role == "lead-vocal").map(|s| s.name.clone()).ok_or("There is no lead voice")?;
            let amount = (number(i, "tailAgainstWordsDb") + 9.).clamp(3., 8.);
            done(
                vec![d.add(part(0)?, json!({"type": "duck", "by": lead, "amount": tenth(amount), "attack": 30, "release": 400}))?],
                format!("{} steps back while {lead} sings and blooms between the phrases", part(0)?),
            )
        }
        "kick-covered" => {
            let (kick, bass) = (part(0)?, part(1)?);
            done(
                vec![d.carve(bass, kick, (2. - number(i, "kickOverBassDb")).clamp(3., 8.), Some((30., 130.)))?],
                format!("{bass} dips for a moment at every hit of {kick}"),
            )
        }
        "pile-up" => {
            let mut names: Vec<&str> = i.affected_tracks.iter().map(String::as_str).collect();
            names.sort_by_key(|n| turn(d.role(n)));
            let (lo, hi) = range.ok_or("Its range is unknown")?;
            let ops = names[1..].iter().take(3).map(|n| d.carve(n, names[0], 3., Some((lo / 1.2, hi * 1.2)))).collect::<Result<Vec<_>, _>>()?;
            done(ops, format!("{} owns this range and the others make room", names[0]))
        }
        "mud" | "boxy" | "harsh" | "bright" | "low-end-swell" | "dull" | "thin" => {
            let shift = number(i, "shiftDb");
            // Whoever moved with the band is the reason. Nobody means that the
            // arrangement changed.
            let held = i.measurement.get("heldBy").and_then(Value::as_array).cloned().unwrap_or_default();
            let moved = held
                .iter()
                .filter(|h| h["againstItsUsualDb"].as_f64().unwrap_or(0.) * shift.signum() > 2.)
                .max_by(|a, b| a["share"].as_f64().unwrap_or(0.).total_cmp(&b["share"].as_f64().unwrap_or(0.)))
                .and_then(|h| h["part"].as_str())
                .ok_or("It follows from the arrangement, no single track moves")?;
            let (lo, hi) = range.ok_or("Its range is unknown")?;
            let centre = (lo * hi).sqrt();
            let gain = if shift > 0. { -(shift / 2.).clamp(1.5, 5.) } else { (-shift / 2.).clamp(1., 3.) };
            let places: Vec<[f64; 2]> = std::iter::once([i.start_seconds, i.end_seconds]).chain(i.occurrences.iter().copied()).map(|p| p.map(dsp_r)).collect();
            done(
                vec![d.add(moved, json!({"type": "bell", "freq": centre.round(), "q": tenth(centre / (hi - lo)).max(0.3), "gain": tenth(gain), "during": places}))?],
                format!("{moved} changes by {} dB around {centre:.0} Hz, only here", tenth(gain)),
            )
        }
        "tone-balance" => {
            let off = number(i, "againstReleasedDb");
            let by = -off.signum() * (off.abs() / 2.).clamp(1., 4.);
            let (lo, hi) = range.ok_or("Its range is unknown")?;
            let first = i.measurement.get("heldBy").and_then(|h| h[0].as_object().cloned());
            let (name, share) = first.and_then(|h| Some((h["part"].as_str()?.to_owned(), h["share"].as_f64()?))).ok_or("It is not known which track holds this range")?;
            if hi <= 250. && ["bass", "kick"].contains(&d.role(&name)) {
                return taste(vec![d.turn(&name, by)?], format!("{name} carries this range, so its level changes by {} dB", tenth(by)));
            }
            let shape = if hi <= 130. {
                json!({"type": "low-shelf", "freq": hi.round(), "gain": tenth(by)})
            } else if lo >= 5000. {
                json!({"type": "high-shelf", "freq": lo.round(), "gain": tenth(by)})
            } else {
                json!({"type": "bell", "freq": (lo * hi).sqrt().round(), "q": 0.7, "gain": tenth(by)})
            };
            if share > 0.6 {
                return taste(vec![d.add(&name, shape)?], format!("{name} holds {:.0}% of this range and changes by {} dB there", share * 100., tenth(by)));
            }
            taste(
                vec![json!({"add": ["master", "fx"], "value": shape, "at": 0})],
                format!("The whole mix changes by {} dB in this range, half of the difference", tenth(by)),
            )
        }
        "broad-resonance" => {
            let (name, hz, height) = (part(0)?, number(i, "hz"), number(i, "aboveTrendDb"));
            if i.measurement.get("heldBy").and_then(|h| h[0]["share"].as_f64()).unwrap_or(0.) < 0.5 {
                return Err("Several tracks share it".into());
            }
            done(
                vec![d.add(name, json!({"type": "bell", "freq": hz, "q": 2, "gain": -tenth((height / 2.).clamp(1.5, 4.))}))?],
                format!("A shallow cut on {name} at the bulge"),
            )
        }
        "narrow-tone" => {
            if number(i, "movesDb") > 4. {
                return Err("It is an overtone of the instrument".into());
            }
            done(vec![d.add(part(0)?, json!({"type": "notch", "freq": number(i, "hz"), "q": 30}))?], "A very narrow cut removes the tone and little else".into())
        }
        "mains-hum" => done(
            vec![d.add(part(0)?, json!({"type": "dehum", "freq": number(i, "mainsHz")}))?],
            "The mains frequency and its overtones are removed from the track that holds them".into(),
        ),
        "mono-loss" => {
            let name = part(0)?;
            if let Some((k, e)) = d.has(d.strip(name), "width", None) {
                let now = e["amount"].as_f64().unwrap_or(1.);
                return done(vec![json!({"set": d.at(name, &["fx", &k.to_string(), "amount"])?, "value": tenth(now * 0.7)})], format!("{name} becomes narrower"));
            }
            done(vec![d.add(name, json!({"type": "width", "amount": 0.6}))?], format!("{name} becomes narrower"))
        }
        "wide-bass" => done(vec![d.add(part(0)?, json!({"type": "mono-bass", "freq": 120}))?], format!("The bass of {} moves to the centre", part(0)?)),
        "click" | "bad-splice" => {
            let name = part(0)?;
            if i.measurement.get("origin").is_none_or(|o| o["own"] != true) || self::clips(d.strip(name)) == 0 {
                return Err("No recording holds it".into());
            }
            done(vec![json!({"add": d.at(name, &["fx"])?, "value": {"type": "declick"}, "at": 0})], format!("Clicks in {name} are found and redrawn"))
        }
        "part-harsh" | "part-boomy" => {
            let (hz, q) = if i.category == "part-harsh" { (3600., 0.7) } else { (130., 0.8) };
            let most = (number(i, "shiftDb") / 2. + 1.).clamp(2., 6.);
            done(
                vec![d.add(part(0)?, json!({"type": "dynamic-eq", "freq": hz, "q": q, "range": -tenth(most)}))?],
                format!("{} is held back there only while it is too strong", part(0)?),
            )
        }
        "sibilance" => {
            let name = part(0)?;
            if let Some((k, e)) = d.has(d.strip(name), "de-esser", None) {
                return done(
                    vec![json!({"set": d.at(name, &["fx", &k.to_string(), "threshold"])?, "value": e["threshold"].as_f64().unwrap_or(-14.) - 3.})],
                    "The de-esser that is there starts earlier".into(),
                );
            }
            done(vec![d.add(name, json!({"type": "de-esser"}))?], format!("Sharp sounds of {name} are softened"))
        }
        "plosive" => done(vec![json!({"add": d.at(part(0)?, &["fx"])?, "value": {"type": "deplosive"}, "at": 0})], format!("Bursts of air in {} are softened", part(0)?)),
        "off-pitch" => {
            let name = part(0)?;
            if !is_voice(d.role(name)) || d.has(d.strip(name), "tune", None).is_some() {
                return Err("It is tuned already, or not a voice".into());
            }
            taste(vec![d.add(name, json!({"type": "tune", "amount": 0.6, "speed": 140}))?], format!("{name} moves gently towards the notes of the key"))
        }
        "pumping" => match d.has(&v["master"], "compressor", None) {
            Some((k, e)) if e["low-cut"].as_f64().unwrap_or(0.) < 150. => done(
                vec![json!({"set": ["master", "fx", k.to_string(), "low-cut"], "value": 150})],
                "The compressor of the master no longer reacts to the bass drum".into(),
            ),
            _ => Err("No compressor of the master explains it".into()),
        },
        "limiting" => {
            let goal = song.goal.loudness.ok_or("The master has no loudness goal")?;
            done(
                vec![json!({"set": "master.loudness", "value": tenth(goal - 1.5)})],
                "A little less loudness leaves the peaks alive. Players even out loudness anyway".into(),
            )
        }
        "true-peak" | "clipping" if song.goal.ceiling > -1. => {
            done(vec![json!({"set": "master.ceiling", "value": -1})], "Peaks between the samples stay below the limit of every player".into())
        }
        "dc-offset" => done(vec![json!({"add": ["master", "fx"], "value": {"type": "dc"}, "at": 0})], "The wave is centred again".into()),
        _ => Err("Only an ear, another take or another arrangement can answer it".into()),
    }
}
fn dsp_r(t: f64) -> f64 {
    (t * 1000.).round() / 1000.
}
fn clips(strip: &Value) -> usize {
    strip["clips"].as_array().map_or(0, Vec::len)
}

/// Changes for several findings, and the reasons for those without one.
pub fn plan(v: &Value, list: &[&Issue], named: bool) -> Result<(Vec<Remedy>, Vec<(String, String)>)> {
    let song = Song::read(v)?;
    let (mut out, mut without): (Vec<Remedy>, Vec<(String, String)>) = (Vec::new(), Vec::new());
    for i in list {
        match remedy(v, &song, i) {
            Ok(r) if r.taste && !named => without.push((i.id.clone(), format!("A matter of taste: {}. Name this finding to try it", r.why))),
            // Two findings with one answer need it once.
            Ok(r) if out.iter().any(|o| r.ops.iter().all(|x| o.ops.contains(x))) => {
                without.push((i.id.clone(), "Another change of this round answers it as well".into()))
            }
            Ok(r) => out.push(r),
            Err(e) => without.push((i.id.clone(), e)),
        }
    }
    Ok((out, without))
}
/// Apply remedies one after another. One that no longer fits is left out.
pub fn apply(v: &Value, list: &[&Remedy]) -> (Value, Vec<Result<Vec<String>, String>>) {
    let mut now = v.clone();
    let notes = list
        .iter()
        .map(|r| {
            edit(&now, &r.ops).map_err(|e| format!("{e:#}")).map(|(new, notes)| {
                now = new;
                notes
            })
        })
        .collect();
    (now, notes)
}

/// The same finding in another audition.
fn again<'a>(i: &Issue, a: &'a Analysis) -> Option<&'a Issue> {
    let same = |x: &&Issue| {
        x.category == i.category && (x.affected_tracks.first() == i.affected_tracks.first() || x.affected_tracks.iter().all(|t| i.affected_tracks.contains(t)))
    };
    let near = |x: &Issue| (x.start_seconds - i.start_seconds).abs() + (x.end_seconds - i.end_seconds).abs();
    let list = a.issues.iter().filter(same).filter(|x| matches!(i.category.as_str(), "shared-range") || x.overlaps(i.start_seconds - 1., i.end_seconds + 1.));
    list.min_by(|x, y| near(x).total_cmp(&near(y)))
}
/// What a finding is about in one number, whether or not it is still listed,
/// with the unit and whether less is better.
fn reading(a: &Analysis, i: &Issue) -> Option<(f64, &'static str, bool)> {
    let (s, e) = (i.start_seconds, i.end_seconds);
    match i.category.as_str() {
        "shared-range" => {
            let pair = |p: &&Value| i.affected_tracks.iter().all(|t| p["a"] == t.as_str() || p["b"] == t.as_str());
            Some((a.data("stems")["pairs"].as_array()?.iter().find(pair)?["overlap"].as_f64()? * 100., "% shared loudness", true))
        }
        "lead-covered" | "lead-covered-throughout" => Some((query::heard(a, s, e)? * 100., "% of the lead heard clearly", false)),
        "mono-loss" => Some((query::mono_loss(&*query::table(a, "sound", "levels")?, s, e), "dB lost in mono", true)),
        "tone-balance" => {
            Some((a.data("sound")["spectrum"]["againstReleasedMusicDb"][i.measurement.get("band")?.as_str()?].as_f64()?.abs(), "dB from released music", true))
        }
        "pumping" => Some((a.data("stems")["gainAfterKicks"]["dipDb"].as_f64()?, "dB dip after the bass drum", true)),
        _ => None,
    }
}
/// How a change turned out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Gone,
    Better,
    Same,
    Worse,
}
impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Self::Gone => "gone",
            Self::Better => "better",
            Self::Same => "same",
            Self::Worse => "worse",
        }
    }
    pub fn helped(self) -> bool {
        matches!(self, Self::Gone | Self::Better)
    }
}
pub fn judge(i: &Issue, before: &Analysis, after: &Analysis) -> (Outcome, Value) {
    let now = again(i, after);
    let (x, y) = (reading(before, i), reading(after, i));
    // At least a twentieth of the reading has to move.
    let moved = match (x, y) {
        (Some((x, _, less)), Some((y, ..))) if x.is_finite() && y.is_finite() => {
            Some(if less { x - y } else { y - x }).map(|d| if d.abs() < 0.05 * x.abs() { 0. } else { d })
        }
        _ => None,
    };
    let outcome = match (now, moved) {
        (_, Some(d)) if d < 0. => Outcome::Worse,
        (None, _) => Outcome::Gone,
        (Some(_), Some(d)) if d > 0. => Outcome::Better,
        (Some(n), None) if n.score <= i.score - 0.04 => Outcome::Better,
        (Some(n), None) if n.score >= i.score + 0.04 => Outcome::Worse,
        _ => Outcome::Same,
    };
    let mut o = json!({"severity": [i.severity, now.map(|n| json!(n.severity)).unwrap_or(json!("gone"))]});
    if let (Some((x, unit, _)), Some((y, ..))) = (x, y) {
        o["reading"] = json!({"what": unit, "before": tenth(x), "after": tenth(y)});
    }
    (outcome, o)
}
/// Findings of at least medium weight that only the second audition has.
pub fn fresh<'a>(before: &Analysis, after: &'a Analysis) -> Vec<&'a Issue> {
    crate::audition::charts::open(after).into_iter().filter(|i| i.severity >= Severity::Medium && again(i, before).is_none_or(|b| b.score < i.score - 0.15)).collect()
}
