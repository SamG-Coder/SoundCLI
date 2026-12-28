//! Every threshold the audition uses, with its unit in the name or comment. A
//! caller may choose others for one production. The values used are stored
//! beside each audition.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct Settings {
    pub audio: Audio,
    pub balance: Balance,
    pub voice: Voice,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct Audio {
    /// Delivery ceiling after lossy encoding, dBTP.
    pub true_peak_limit: f64,
    /// Rows whose peak lies this close to the file's ceiling count as limited, dB.
    pub limiter_window_db: f64,
    /// Average level change between adjacent seconds worth listing, LU.
    pub level_jump_lu: f64,
    /// Below this level a passage counts as silence, dBFS.
    pub silence_dbfs: f64,
    /// Shortest silence or dropout inside the programme that is listed, seconds.
    pub silence_seconds: f64,
    /// Mono fold-down loss that is listed, dB. Uncorrelated channels lose 3 dB.
    pub mono_loss_db: f64,
    /// Shortest mono-loss region, seconds.
    pub mono_seconds: f64,
    /// Channel level difference held over a second that is listed, dB.
    pub balance_db: f64,
    /// Departure of a frequency region from its own typical share, dB.
    pub tonal_shift_db: f64,
    /// Distance of a whole range from the balance of released music, dB.
    pub tone_balance_db: f64,
    /// Height of a narrow tone over its surroundings, dB.
    pub tone_db: f64,
    /// Share of active time a narrow tone must persist.
    pub tone_share: f64,
    /// Click residual against its surroundings, multiples of local spread.
    pub click_ratio: f64,
    /// Smallest click step that is listed, dBFS.
    pub click_dbfs: f64,
    /// Average DC offset that is listed, dBFS.
    pub dc_dbfs: f64,
    /// Mains fundamental candidates, Hz.
    pub mains_hz: Vec<f64>,
}
impl Default for Audio {
    fn default() -> Self {
        Self {
            true_peak_limit: -1.,
            limiter_window_db: 0.3,
            level_jump_lu: 6.,
            silence_dbfs: -60.,
            silence_seconds: 0.25,
            mono_loss_db: 4.,
            mono_seconds: 0.2,
            balance_db: 3.,
            tonal_shift_db: 6.,
            tone_balance_db: 6.,
            tone_db: 12.,
            tone_share: 0.5,
            click_ratio: 14.,
            click_dbfs: -48.,
            dc_dbfs: -60.,
            mains_hz: vec![50., 60.],
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct Balance {
    /// Weighted share of speech-relevant bands heard over the accompaniment.
    /// Below this, the lead is reported as covered.
    pub lead_audibility: f64,
    /// Shortest covered passage, seconds.
    pub lead_seconds: f64,
    /// A band counts as contested when two parts are this close, dB.
    pub contest_db: f64,
    /// Kick and bass attacks closer than this count as one collision, ms.
    pub collision_ms: f64,
    /// Attacks from two percussion parts inside this gap sound as a flam, ms.
    pub flam_ms: [f64; 2],
    /// A backing voice this close to the lead reads as a second lead, dB.
    pub double_lead_db: f64,
    /// Reverberation this close to the direct voice obscures words, dB.
    pub reverb_db: f64,
}
impl Default for Balance {
    fn default() -> Self {
        Self { lead_audibility: 0.45, lead_seconds: 0.3, contest_db: 3., collision_ms: 30., flam_ms: [20., 60.], double_lead_db: 3., reverb_db: 3. }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct Voice {
    pub low_hz: f64,
    pub high_hz: f64,
    /// Lowest periodicity that counts as sung or voiced, 0 to 1.
    pub periodicity: f64,
    /// Shortest sung note, seconds.
    pub note_seconds: f64,
    /// Pitch step between adjacent voiced frames that is listed, semitones.
    pub jump_semitones: f64,
    /// Timing gap between doubled voices that is listed, ms.
    pub double_ms: f64,
    /// Pitch gap between doubled voices that is listed, cents.
    pub double_cents: f64,
    /// Sibilant energy above the voice's own typical level, dB.
    pub sibilance_db: f64,
    /// Pause that separates two phrases, seconds.
    pub phrase_gap: f64,
}
impl Default for Voice {
    fn default() -> Self {
        Self {
            low_hz: 65.,
            high_hz: 900.,
            periodicity: 0.7,
            note_seconds: 0.08,
            jump_semitones: 3.,
            double_ms: 40.,
            double_cents: 35.,
            sibilance_db: 9.,
            phrase_gap: 0.35,
        }
    }
}
