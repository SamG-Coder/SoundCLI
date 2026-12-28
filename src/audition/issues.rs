//! Findings. Every one says what kind of statement it is, how sure the
//! measurement is, what was measured, and what else could explain it.
use super::{clock::Clock, dsp, layout::Intent};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub const SCHEMA: &str = "soundcli/issue/1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub enum Class {
    /// Wrong by definition, whatever the artistic aim.
    ConfirmedError,
    /// Certain as a measurement. Whether it matters depends on intent.
    MeasuredAnomaly,
    /// Within normal practice but likely to be noticed.
    ArtisticIssue,
    /// Matches a fade, a section change or a declared effect.
    IntentionalEffect,
    /// The material does not allow a conclusion.
    InsufficientEvidence,
}
impl Class {
    pub fn title(self) -> &'static str {
        match self {
            Self::ConfirmedError => "Confirmed technical error",
            Self::MeasuredAnomaly => "Measured anomaly",
            Self::ArtisticIssue => "Potential artistic issue",
            Self::IntentionalEffect => "Intentional effect",
            Self::InsufficientEvidence => "Insufficient evidence",
        }
    }
    fn weight(self) -> f64 {
        match self {
            Self::ConfirmedError => 1.,
            Self::MeasuredAnomaly => 0.85,
            Self::ArtisticIssue => 0.7,
            Self::InsufficientEvidence => 0.15,
            Self::IntentionalEffect => 0.05,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Domain {
    Sound,
    Balance,
    Voice,
}

pub type Kind = (&'static str, Domain, &'static str);
/// Every kind of finding, the area it belongs to and what it looks for.
pub const KINDS: &[Kind] = &[
    ("clipping", Domain::Sound, "Runs of samples at full scale"),
    ("flat-tops", Domain::Sound, "Runs of equal peaks below full scale"),
    ("true-peak", Domain::Sound, "Peaks between the samples above the limit"),
    ("limiting", Domain::Sound, "Peaks held down through the whole song"),
    ("pumping", Domain::Sound, "The whole mix dipping after bass drum hits"),
    ("dropout", Domain::Sound, "Sound that stops for a moment"),
    ("bad-splice", Domain::Sound, "A wave that jumps to a new value"),
    ("click", Domain::Sound, "Single samples that stand out"),
    ("repeated-block", Domain::Sound, "The same samples twice in a row"),
    ("abrupt-start", Domain::Sound, "A beginning that is cut off"),
    ("abrupt-ending", Domain::Sound, "An ending that is cut off"),
    ("silence", Domain::Sound, "A gap inside the programme"),
    ("silent-start", Domain::Sound, "Silence at the beginning"),
    ("silent-ending", Domain::Sound, "Silence at the end"),
    ("fade-in", Domain::Sound, "A steady rise at the beginning"),
    ("fade-out", Domain::Sound, "A steady fall at the end"),
    ("level-jump", Domain::Sound, "A sudden change of loudness"),
    ("little-contrast", Domain::Sound, "Quiet and full sections that are equally loud"),
    ("dc-offset", Domain::Sound, "A constant offset of the wave"),
    ("mains-hum", Domain::Sound, "50 or 60 Hz hum with its overtones"),
    ("narrow-tone", Domain::Sound, "Whistles and other steady tones"),
    ("steady-notes", Domain::Sound, "Narrow tones that held notes explain"),
    ("broad-resonance", Domain::Sound, "Wide bumps in the long-term spectrum"),
    ("tone-balance", Domain::Sound, "A range far from the usual balance of released music"),
    ("low-end-swell", Domain::Sound, "More low end than usual in this song"),
    ("mud", Domain::Sound, "More upper bass and low mids than usual in this song"),
    ("boxy", Domain::Sound, "More mids than usual in this song"),
    ("harsh", Domain::Sound, "More 2 to 4 kHz than usual in this song"),
    ("bright", Domain::Sound, "More top end than usual in this song"),
    ("dull", Domain::Sound, "Less top end than usual in this song"),
    ("thin", Domain::Sound, "Less bass than usual in this song"),
    ("mono-loss", Domain::Sound, "Level lost on a single loudspeaker"),
    ("channel-imbalance", Domain::Sound, "One channel louder than the other"),
    ("channel-delay", Domain::Sound, "One channel later than the other"),
    ("comb-filter", Domain::Sound, "A short copy of the sound added to itself"),
    ("wide-bass", Domain::Sound, "Low bass that differs between the channels"),
    ("lead-covered", Domain::Balance, "Moments in which other parts hide the lead"),
    ("lead-covered-throughout", Domain::Balance, "A lead that is hidden through most of the song"),
    ("shared-range", Domain::Balance, "Two parts competing for the same range"),
    ("pile-up", Domain::Balance, "Many parts of similar strength in one band"),
    ("no-part-forward", Domain::Balance, "Passages in which no part leads"),
    ("second-lead", Domain::Balance, "A backing voice as loud as the lead"),
    ("reverb-over-words", Domain::Balance, "Reverberation running into the next phrase"),
    ("kick-covered", Domain::Balance, "A bass drum hidden by the bass"),
    ("bass-cancellation", Domain::Balance, "Bass parts that cancel each other"),
    ("percussion-flam", Domain::Balance, "Two percussion parts hitting apart"),
    ("part-harsh", Domain::Balance, "A single part unusually sharp"),
    ("part-boomy", Domain::Balance, "A single part unusually boomy"),
    ("two-tunings", Domain::Balance, "Parts tuned apart from each other"),
    ("stem-position", Domain::Balance, "A stem that lies elsewhere in the mix"),
    ("stem-drift", Domain::Balance, "A stem that runs at another speed"),
    ("sibilance", Domain::Voice, "Hard s and t sounds"),
    ("plosive", Domain::Voice, "Breath blasts on p and b"),
    ("off-pitch", Domain::Voice, "Held notes between two notes of the scale"),
    ("pitch-jump", Domain::Voice, "Leaps that the performance does not explain"),
    ("hard-tuning", Domain::Voice, "Signs of heavy pitch correction"),
    ("voice-change", Domain::Voice, "What a version of the voice lost against the original"),
    ("double-timing", Domain::Voice, "A doubled phrase that is early or late"),
    ("double-pitch", Domain::Voice, "A doubled phrase that is out of tune with the lead"),
    ("ragged-entrance", Domain::Voice, "Doubles that do not begin together"),
    ("ragged-ending", Domain::Voice, "Doubles that do not end together"),
];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    /// Category and start time, so the same fault keeps its name between runs.
    pub id: String,
    pub category: String,
    pub domain: Domain,
    pub class: Class,
    pub start_seconds: f64,
    pub end_seconds: f64,
    /// Where the reading is worst.
    pub peak_seconds: f64,
    pub severity: Severity,
    /// 0 to 1. Severity is this number in words.
    pub score: f64,
    /// How sure the measurement is, 0 to 1. Not a judgement of importance.
    pub confidence: f64,
    pub summary: String,
    pub measurement: Map<String, Value>,
    #[serde(default)]
    pub affected_tracks: Vec<String>,
    pub evidence: Vec<String>,
    pub possible_causes: Vec<String>,
    pub suggested_actions: Vec<String>,
    pub review_required: bool,
    /// Other places with the same finding.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub occurrences: Vec<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Value>,
}
impl Issue {
    pub fn new(category: &str, domain: Domain, class: Class, start: f64, end: f64) -> Self {
        debug_assert!(category == "range" || KINDS.iter().any(|k| k.0 == category && k.1 == domain), "{category} is missing in the table of kinds");
        Self {
            id: String::new(),
            category: category.into(),
            domain,
            class,
            start_seconds: round(start),
            end_seconds: round(end.max(start)),
            peak_seconds: round((start + end) / 2.),
            severity: Severity::Low,
            score: 0.1,
            confidence: 0.5,
            summary: String::new(),
            measurement: Map::new(),
            affected_tracks: Vec::new(),
            evidence: Vec::new(),
            possible_causes: Vec::new(),
            suggested_actions: Vec::new(),
            review_required: !matches!(class, Class::ConfirmedError | Class::IntentionalEffect),
            occurrences: Vec::new(),
            location: None,
        }
    }
    pub fn at(mut self, seconds: f64) -> Self {
        self.peak_seconds = round(seconds);
        self
    }
    pub fn score(mut self, score: f64, confidence: f64) -> Self {
        self.score = (score.clamp(0., 1.) * 100.).round() / 100.;
        self.confidence = (confidence.clamp(0., 1.) * 100.).round() / 100.;
        self.severity = match self.score {
            s if s >= 0.8 => Severity::Critical,
            s if s >= 0.55 => Severity::High,
            s if s >= 0.3 => Severity::Medium,
            _ => Severity::Low,
        };
        self
    }
    /// Attention by a factor, for a finding with a natural explanation.
    pub fn soften(&mut self, by: f64) {
        let (score, sure) = (self.score * by, self.confidence);
        *self = self.clone().score(score, sure);
    }
    pub fn say(mut self, text: impl Into<String>) -> Self {
        self.summary = text.into().split(". ").map(capital).collect::<Vec<_>>().join(". ");
        self
    }
    pub fn read(mut self, name: &str, value: f64, places: i32) -> Self {
        self.measurement.insert(name.into(), dsp::r(value, places));
        self
    }
    pub fn note(mut self, name: &str, value: Value) -> Self {
        self.measurement.insert(name.into(), value);
        self
    }
    pub fn tracks(mut self, names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.affected_tracks = names.into_iter().map(Into::into).collect();
        self
    }
    pub fn from(mut self, evidence: &[&str]) -> Self {
        self.evidence.extend(evidence.iter().map(|s| s.to_string()));
        self
    }
    pub fn because(mut self, causes: &[&str]) -> Self {
        self.possible_causes.extend(causes.iter().map(|s| s.to_string()));
        self
    }
    pub fn fix(mut self, actions: &[&str]) -> Self {
        self.suggested_actions.extend(actions.iter().map(|s| s.to_string()));
        self
    }
    pub fn also(mut self, places: impl IntoIterator<Item = [f64; 2]>) -> Self {
        self.occurrences = places.into_iter().map(|p| p.map(round)).collect();
        self
    }
    /// Order of attention: how bad, how sure, and what kind of statement.
    pub fn rank(&self) -> f64 {
        self.score * (0.35 + 0.65 * self.confidence) * self.class.weight()
    }
    pub fn overlaps(&self, start: f64, end: f64) -> bool {
        let hit = |a: f64, b: f64| a < end && b >= start;
        hit(self.start_seconds, self.end_seconds) || self.occurrences.iter().any(|o| hit(o[0], o[1]))
    }
}
/// Microseconds, fine enough to name the exact sample again.
fn round(x: f64) -> f64 {
    (x * 1e6).round() / 1e6 + 0.
}

/// A sentence may begin with the name of a part.
pub fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}
/// Mark what is meant to be so, name every issue, add sample positions and
/// sort by attention.
pub fn finish(mut list: Vec<Issue>, intents: &[Intent], clock: &Clock) -> Vec<Issue> {
    for i in &mut list {
        let declared = intents.iter().find(|d| {
            i.start_seconds >= d.start - 0.25
                && i.end_seconds <= d.end + 0.25
                && (d.categories.is_empty() || d.categories.contains(&i.category))
                && (d.tracks.is_empty() || !i.affected_tracks.is_empty() && i.affected_tracks.iter().all(|t| d.tracks.contains(t)))
        });
        // An error by definition stays an error even inside a declared effect.
        if let Some(d) = declared.filter(|_| i.class != Class::ConfirmedError) {
            i.class = Class::IntentionalEffect;
            i.review_required = false;
            i.evidence.push(format!("Marked as intended: {}", d.reason));
        }
        i.location = Some(json!({"start": clock.locate(i.start_seconds), "end": clock.locate(i.end_seconds), "peak": clock.locate(i.peak_seconds)}));
    }
    list.sort_by(|a, b| a.start_seconds.total_cmp(&b.start_seconds).then(a.category.cmp(&b.category)));
    let mut seen: HashMap<String, usize> = HashMap::new();
    for i in &mut list {
        // A momentary event is named after its moment, a passage after its start.
        let at = if i.end_seconds - i.start_seconds < 0.05 { i.peak_seconds } else { i.start_seconds };
        let base = format!("{}-{at:07.2}", i.category);
        let n = seen.entry(base.clone()).or_default();
        *n += 1;
        i.id = if *n == 1 { base } else { format!("{base}-{n}") };
    }
    list.sort_by(|a, b| b.rank().total_cmp(&a.rank()).then(a.start_seconds.total_cmp(&b.start_seconds)));
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_are_stable_and_intent_softens_only_judgements() {
        let make = || {
            vec![
                Issue::new("fade-out", Domain::Sound, Class::MeasuredAnomaly, 10., 12.).score(0.6, 0.9),
                Issue::new("clipping", Domain::Sound, Class::ConfirmedError, 10.5, 10.6).score(0.9, 1.),
                Issue::new("mud", Domain::Sound, Class::ArtisticIssue, 3., 5.).score(0.9, 0.3),
            ]
        };
        let intent = Intent { start: 9., end: 13., categories: vec![], tracks: vec![], reason: "closing fade".into() };
        let clock = Clock { rate: 48000, samples: 48000 * 20, ..Default::default() };
        let a = finish(make(), std::slice::from_ref(&intent), &clock);
        let mut other = make();
        other.reverse();
        let b = finish(other, &[intent], &clock);
        assert_eq!(a.iter().map(|i| &i.id).collect::<Vec<_>>(), b.iter().map(|i| &i.id).collect::<Vec<_>>());
        assert_eq!(a[0].id, "clipping-0010.50");
        assert_eq!(a[0].class, Class::ConfirmedError);
        assert_eq!(a.last().unwrap().class, Class::IntentionalEffect);
        assert_eq!(a[0].location.as_ref().unwrap()["start"]["sample"], 504000);
        // Any sample survives the way through seconds and back.
        for sample in [1i64, 4_084_640, 4_084_641, 4_084_642, 6_435_999] {
            assert_eq!(clock.sample(round(clock.seconds(sample))), sample);
        }
        assert!(a[1].overlaps(4.9, 6.) && !a[1].overlaps(5.1, 6.));
    }
    #[test]
    fn every_kind_that_is_raised_is_in_the_table() {
        let source = include_str!("findings.rs");
        let raised: Vec<&str> = source.split("new(\"").skip(1).filter_map(|s| s.split('"').next()).collect();
        assert!(raised.len() > 40, "{}", raised.len());
        for kind in raised {
            assert!(KINDS.iter().any(|k| k.0 == kind), "{kind} is missing in the table of kinds");
        }
        let names: std::collections::BTreeSet<&str> = KINDS.iter().map(|k| k.0).collect();
        assert_eq!(names.len(), KINDS.len(), "A kind is listed twice");
        // And the other way around: nothing is promised that is never raised.
        for k in KINDS {
            assert!([source, include_str!("levels.rs"), include_str!("spectrum.rs")].iter().any(|s| s.contains(&format!("\"{}\"", k.0))), "{} is never raised", k.0);
        }
    }
}
