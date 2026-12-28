//! The last step of a mix: bring it to a loudness and keep its peaks below a
//! ceiling.
use crate::{
    audio,
    dsp::{self, Frame},
    fx, meter, problem,
};
use anyhow::Result;
use serde_json::{Value, json};

/// Loudness goals by name, in LUFS, with the usual ceiling in dBTP.
pub const GOALS: [(&str, f64, f64, &str); 6] = [
    ("streaming", -14., -1., "Spotify, YouTube, Tidal and most players"),
    ("apple", -16., -1., "Apple Music with Sound Check"),
    ("podcast", -16., -1., "Speech for podcast players"),
    ("broadcast", -23., -1., "European radio and television (EBU R 128)"),
    ("atsc", -24., -2., "American television (ATSC A/85)"),
    ("club", -9., -0.5, "Dense music for dance floors"),
];
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Goal {
    /// LUFS. Without it only the ceiling is kept.
    pub loudness: Option<f64>,
    /// dBTP.
    pub ceiling: f64,
}
impl Goal {
    /// `loudness` is a number or one of the names above.
    pub fn read(loudness: &Value, ceiling: &Value) -> Result<Self> {
        let mut g = Goal { loudness: None, ceiling: -1. };
        match loudness {
            Value::Null => {}
            Value::String(s) if GOALS.iter().any(|x| x.0 == s) => {
                let x = GOALS.iter().find(|x| x.0 == s).unwrap();
                (g.loudness, g.ceiling) = (Some(x.1), x.2);
            }
            v => {
                let n = crate::param::quantity(v, "LUFS").filter(|n| (-60.0..=-3.).contains(n));
                g.loudness = Some(n.ok_or_else(|| {
                    problem("bad-value", format!("loudness cannot be {v}"), format!("Use -60 to -3 LUFS, or one of {}", GOALS.map(|x| x.0).join(", ")))
                })?);
            }
        }
        if !ceiling.is_null() {
            g.ceiling = crate::param::quantity(ceiling, "dBTP")
                .filter(|n| (-20.0..=0.).contains(n))
                .ok_or_else(|| problem("bad-value", format!("ceiling cannot be {ceiling}"), "Use -20 to 0 dBTP"))?;
        }
        Ok(g)
    }
}
/// Reach the goal and report how much work it took.
pub fn finish(x: &mut Vec<Frame>, rate: u32, goal: &Goal) -> Value {
    let before = meter::loudness(x, rate, 2);
    let mut out = json!({});
    if before <= dsp::FLOOR {
        return json!({"note": "The sound is silent"});
    }
    let mut gain = goal.loudness.map_or(0., |l| l - before);
    let mut most = 0f64;
    let mut used: Vec<f32> = Vec::new();
    if gain + meter::true_peak(x) <= goal.ceiling {
        audio::scale(x, dsp::gain(gain) as f32);
    } else {
        let source = x.clone();
        let mut last = f64::NEG_INFINITY;
        for _ in 0..5 {
            x.copy_from_slice(&source);
            audio::scale(x, dsp::gain(gain) as f32);
            used = fx::limit(x, rate, goal.ceiling, 60., 4.);
            most = -(used.iter().fold(0f32, |m, v| m.min(*v)) as f64);
            let Some(want) = goal.loudness else { break };
            let now = meter::loudness(x, rate, 2);
            // More gain into the limiter must still make it louder.
            if (want - now).abs() < 0.08 || now - last < 0.05 || most > 24. {
                break;
            }
            last = now;
            gain += (want - now).clamp(-3., 6.);
        }
    }
    let after = meter::loudness(x, rate, 2);
    out["loudness"] = dsp::r(after, 1);
    out["truePeak"] = dsp::r(meter::true_peak(x), 1);
    out["gainDb"] = dsp::r(gain, 1);
    if most > 0.05 {
        let busy = used.iter().filter(|g| **g < -1.).count() as f64 / used.len().max(1) as f64;
        out["limiter"] = json!({"mostDb": dsp::r(most, 1), "timeAbove1DbPercent": dsp::r(100. * busy, 1)});
        if most > 7. || busy > 0.25 {
            out["note"] = json!("The limiter works hard. A quieter goal or a compressor before it keeps more life");
        }
    }
    if let Some(l) = goal.loudness.filter(|l| (after - l).abs() > 0.5) {
        out["note"] = json!(format!("The goal of {l} LUFS was not reached without crushing the sound"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::tests::noise;
    #[test]
    fn goals_are_reached_and_peaks_kept() -> Result<()> {
        // Quiet noise with loud peaks.
        let mut x = noise(6., 0.05);
        (0..12).for_each(|i| (0..200).for_each(|k| x[i * 24000 + k] = [0.7 * (k as f32 * 0.2).sin(); 2]));
        for (goal, ceiling) in [(json!("streaming"), Value::Null), (json!(-23), json!(-3)), (json!("-12 LUFS"), Value::Null)] {
            let g = Goal::read(&goal, &ceiling)?;
            let mut y = x.clone();
            let r = finish(&mut y, 48000, &g);
            assert!((meter::loudness(&y, 48000, 2) - g.loudness.unwrap()).abs() < 0.3, "{goal} {r}");
            assert!(meter::true_peak(&y) <= g.ceiling + 0.02, "{goal} {r}");
        }
        let mut y = x.clone();
        finish(&mut y, 48000, &Goal { loudness: None, ceiling: -1. });
        assert_eq!(y, x);
        assert!(Goal::read(&json!("loud"), &Value::Null).is_err() && Goal::read(&json!(-14), &json!(3)).is_err());
        Ok(())
    }
}
