//! How the mix would survive ordinary playback. Each system is a published
//! kind of limitation (bandwidth, one loudspeaker, low level, low bit rate)
//! expressed as a filter, not a model of any product.
use super::{
    balance::GROUPS,
    dsp::{self, Frame, db, r},
    levels, media,
    media::Pcm,
    settings,
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use rustfft::{FftPlanner, num_complex::Complex32};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Flat,
    /// Corner and slope in dB per octave at the bottom, corner and slope at the
    /// top, and one broad resonance (Hz, dB).
    Band {
        low: (f64, f64),
        high: (f64, f64),
        bump: (f64, f64),
    },
    /// Tone balance lost to the ear when the level drops, phon to phon.
    Quiet {
        from: f64,
        to: f64,
    },
}
#[derive(Clone, Copy, Debug)]
pub struct System {
    pub name: &'static str,
    pub about: &'static str,
    pub mono: bool,
    pub shape: Shape,
}
pub const SYSTEMS: [System; 7] = [
    System { name: "full-range", about: "Reference. Headphones or full-range loudspeakers", mono: false, shape: Shape::Flat },
    System { name: "mono", about: "Both channels averaged to one loudspeaker", mono: true, shape: Shape::Flat },
    System {
        name: "phone",
        about: "Small mono loudspeaker without bass below about 400 Hz",
        mono: true,
        shape: Shape::Band { low: (420., 24.), high: (13000., 18.), bump: (2500., 4.) },
    },
    System {
        name: "laptop",
        about: "Small stereo loudspeakers without bass below about 180 Hz",
        mono: false,
        shape: Shape::Band { low: (180., 18.), high: (16000., 12.), bump: (1500., 2.) },
    },
    System {
        name: "bass-limited",
        about: "Compact loudspeaker or television, rolling off below 90 Hz",
        mono: false,
        shape: Shape::Band { low: (90., 18.), high: (20000., 6.), bump: (120., 2.) },
    },
    System { name: "quiet", about: "Played at 50 phon instead of 80, by the ISO 226 equal-loudness contours", mono: false, shape: Shape::Quiet { from: 80., to: 50. } },
    System { name: "narrow-band", about: "300 Hz to 3.4 kHz, as in a call", mono: true, shape: Shape::Band { low: (300., 36.), high: (3400., 36.), bump: (1000., 0.) } },
];
impl System {
    pub fn find(name: &str) -> Result<&'static System> {
        SYSTEMS.iter().find(|s| s.name == name).with_context(|| format!("Choose one of {}", SYSTEMS.iter().map(|s| s.name).collect::<Vec<_>>().join(", ")))
    }
    /// Response in dB.
    pub fn response(&self, hz: f64) -> f64 {
        match self.shape {
            Shape::Flat => 0.,
            Shape::Band { low, high, bump } => {
                let edge = |x: f64, slope: f64| -db(1. + x.powf(slope / 3.0103));
                let peak = bump.1 * (-0.5 * ((hz.max(1.) / bump.0).log2() / 0.7).powi(2)).exp();
                edge(low.0 / hz.max(1.), low.1) + edge(hz / high.0, high.1) + peak
            }
            Shape::Quiet { from, to } => (contour(from, hz) - from) - (contour(to, hz) - to),
        }
    }
}

const ISO_HZ: [f64; 29] = [
    20., 25., 31.5, 40., 50., 63., 80., 100., 125., 160., 200., 250., 315., 400., 500., 630., 800., 1000., 1250., 1600., 2000., 2500., 3150., 4000., 5000., 6300., 8000.,
    10000., 12500.,
];
const ISO_A: [f64; 29] = [
    0.532, 0.506, 0.480, 0.455, 0.432, 0.409, 0.387, 0.367, 0.349, 0.330, 0.315, 0.301, 0.288, 0.276, 0.267, 0.259, 0.253, 0.250, 0.246, 0.244, 0.243, 0.243, 0.243,
    0.242, 0.242, 0.245, 0.254, 0.271, 0.301,
];
const ISO_L: [f64; 29] = [
    -31.6, -27.2, -23.0, -19.1, -15.9, -13.0, -10.3, -8.1, -6.2, -4.5, -3.1, -2.0, -1.1, -0.4, 0.0, 0.3, 0.5, 0.0, -2.7, -4.1, -1.0, 1.7, 2.5, 1.2, -2.1, -7.1, -11.2,
    -10.7, -3.1,
];
const ISO_T: [f64; 29] =
    [78.5, 68.7, 59.5, 51.1, 44.0, 37.5, 31.5, 26.5, 22.1, 17.9, 14.4, 11.4, 8.6, 6.2, 4.4, 3.0, 2.2, 2.4, 3.5, 1.7, -1.3, -4.2, -6.0, -5.4, -1.5, 6.0, 12.6, 13.9, 12.3];
/// Sound pressure level that sounds as loud as `phon`, ISO 226:2003.
fn contour(phon: f64, hz: f64) -> f64 {
    let at = |i: usize| {
        let a = 4.47e-3 * (10f64.powf(0.025 * phon) - 1.15) + (0.4 * 10f64.powf((ISO_T[i] + ISO_L[i]) / 10. - 9.)).powf(ISO_A[i]);
        10. / ISO_A[i] * a.log10() - ISO_L[i] + 94.
    };
    let hz = hz.clamp(ISO_HZ[0], ISO_HZ[28]);
    let i = ISO_HZ.partition_point(|f| *f <= hz).clamp(1, 28);
    let t = (hz / ISO_HZ[i - 1]).log2() / (ISO_HZ[i] / ISO_HZ[i - 1]).log2();
    at(i - 1) + t * (at(i) - at(i - 1))
}

const TAPS: usize = 4096;
/// Linear-phase filter with the system's response. Delay is removed on use.
fn design(system: &System, rate: f64) -> Vec<f32> {
    let n = 2 * TAPS;
    let mut z: Vec<Complex32> = (0..n)
        .map(|k| {
            let hz = k.min(n - k) as f64 * rate / n as f64;
            Complex32::new(dsp::gain(system.response(hz).max(-90.)) as f32, 0.)
        })
        .collect();
    FftPlanner::new().plan_fft_inverse(n).process(&mut z);
    (0..TAPS)
        .map(|i| {
            let t = i as f64 - TAPS as f64 / 2.;
            let k = (i + n - TAPS / 2) % n;
            z[k].re / n as f32 * dsp::kaiser(t / (TAPS as f64 / 2.), 7.) as f32
        })
        .collect()
}
/// Part of a recording as the system would play it.
pub fn render(pcm: &Pcm, system: &System, start: isize, len: usize) -> Result<Vec<Frame>> {
    let fold = |v: &Frame| if system.mono { [0.5 * (v[0] + v[1]); 2] } else { *v };
    if system.shape == Shape::Flat {
        return Ok(pcm.read(start, len)?.iter().map(fold).collect());
    }
    let h = design(system, pcm.rate as f64);
    let n = 4 * TAPS;
    let block = n - TAPS;
    let mut plan = FftPlanner::new();
    let (forward, inverse) = (plan.plan_fft_forward(n), plan.plan_fft_inverse(n));
    let mut f = vec![Complex32::default(); n];
    for (z, v) in f.iter_mut().zip(&h) {
        z.re = *v / n as f32;
    }
    forward.process(&mut f);
    let parts = (0..len.div_ceil(block))
        .into_par_iter()
        .map(|i| -> Result<Vec<Frame>> {
            // Overlap-save: each block needs the filter's length of history.
            let at = start + (i * block) as isize + (TAPS / 2) as isize - TAPS as isize;
            let x = pcm.read(at, n)?;
            let mut z: Vec<Complex32> = x
                .iter()
                .map(|v| {
                    let v = fold(v);
                    Complex32::new(v[0], v[1])
                })
                .collect();
            forward.process(&mut z);
            z.iter_mut().zip(&f).for_each(|(a, b)| *a *= b);
            inverse.process(&mut z);
            Ok(z[TAPS..].iter().take(block.min(len - i * block)).map(|v| [v.re, v.im]).collect())
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(parts.into_iter().flatten().collect())
}

/// Encode and decode at a low bit rate, then report what changed.
pub fn lossy(path: &Path, pcm: &Pcm, kbps: u32) -> Result<Value> {
    // Playback probes are decoded again under the same input policy as the source.
    let dir = tempfile::tempdir_in(crate::files::folder(crate::files::CACHE)?)?;
    let file = dir.path().join("low.m4a");
    let out = media::ffmpeg()
        .arg("-i")
        .arg(path)
        .args(["-map", "0:a:0", "-vn", "-c:a", "aac", "-b:a", &format!("{kbps}k")])
        .arg(&file)
        .output()
        .context("Start the AAC encoder")?;
    ensure!(out.status.success(), "Low bit rate test failed. {}", String::from_utf8_lossy(&out.stderr).trim());
    let (_, coded) = media::open(&file, Some(pcm.rate))?;
    let s = settings::Audio::default();
    let (a, b) = (levels::measure(pcm, 0., &s)?, levels::measure(&coded, 0., &s)?);
    let (x, y) = (super::spectrum::measure(pcm, 0., &s)?, super::spectrum::measure(&coded, 0., &s)?);
    let change = |name: &str| {
        let m = |t: &super::store::Table| db(t.get(name).iter().map(|v| dsp::power(*v as f64)).sum::<f64>() / t.rows().max(1) as f64);
        m(&y.regions) - m(&x.regions)
    };
    Ok(json!({
        "system": format!("aac-{kbps}k"), "about": format!("Encoded again as AAC at {kbps} kb/s"),
        "loudnessChangeLu": r(b.integrated - a.integrated, 2),
        "truePeakDbtp": r(b.true_peak, 2),
        "airChangeDb": r(change("air"), 1), "brillianceChangeDb": r(change("brilliance"), 1),
        "sideShareChange": r(dsp::median(b.fine.get("correlation")) - dsp::median(a.fine.get("correlation")), 3),
    }))
}

/// Solved levels of the stems in the mix.
pub struct Parts {
    pub names: Vec<String>,
    pub lead: Option<String>,
    /// Level of every part in every band.
    pub bands: std::sync::Arc<super::store::Table>,
}
/// Loudness kept by the mix and by each part on every system.
pub fn survey(pcm: &Pcm, start: f64, b: Option<&Parts>) -> Result<Value> {
    let s = settings::Audio::default();
    let reference = levels::measure(pcm, start, &s)?;
    let mut out = Vec::new();
    for system in &SYSTEMS[1..] {
        let y = Pcm::from_frames(render(pcm, system, 0, pcm.frames)?, pcm.rate, 2);
        let m = levels::measure(&y, start, &s)?;
        let (a, c) = (reference.loudness.get("shortTerm"), m.loudness.get("shortTerm"));
        let loss: Vec<f32> = a.iter().zip(c).map(|(p, q)| if *p > -40. { q - p } else { f32::NAN }).collect();
        let worst = (0..loss.len()).filter(|i| loss[*i].is_finite()).min_by(|x, y| loss[*x].total_cmp(&loss[*y]));
        let parts = b.map(|b| {
            // Average response over each band, weighted by that part's power.
            let gain: Vec<f64> =
                GROUPS.iter().map(|g| (0..8).map(|i| dsp::power(system.response(g.1 * (g.2 / g.1).powf((i as f64 + 0.5) / 8.)))).sum::<f64>() / 8.).collect();
            let kept: Vec<f64> = (0..b.names.len())
                .map(|i| {
                    let sum = |g: usize| b.bands.columns[i * GROUPS.len() + g].values.iter().map(|v| dsp::power(*v as f64)).sum::<f64>();
                    let (before, after) = (0..GROUPS.len()).fold((0., 0.), |(p, q), g| (p + sum(g), q + sum(g) * gain[g]));
                    db(after / before.max(1e-12))
                })
                .collect();
            let lead = b.lead.as_ref().and_then(|l| b.names.iter().position(|n| n == l)).map_or(0., |l| kept[l]);
            let mut rows: Vec<(f64, Value)> =
                kept.iter().enumerate().map(|(i, k)| (*k - lead, json!({"part": b.names[i], "changeDb": r(*k, 1), "againstLeadDb": r(*k - lead, 1)}))).collect();
            rows.sort_by(|a, b| a.0.total_cmp(&b.0));
            rows.into_iter().map(|r| r.1).collect::<Vec<_>>()
        });
        out.push(json!({
            "system": system.name, "about": system.about,
            "loudnessChangeLu": r(m.integrated - reference.integrated, 1),
            "largestShortTermLossLu": worst.map(|i| r(loss[i] as f64, 1)),
            "atSeconds": worst.map(|i| r(reference.loudness.time(i), 1)),
            "parts": parts,
        }));
    }
    Ok(json!(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::fixture::*;

    #[test]
    fn contours_match_the_standard() {
        // By definition 1 kHz reads the phon value. 63 Hz at 60 phon needs
        // 86.1 dB in the published table.
        assert!((contour(40., 1000.) - 40.).abs() < 0.1);
        assert!((contour(60., 1000.) - 60.).abs() < 0.1);
        assert!((contour(40., 100.) - 64.4).abs() < 0.5, "{}", contour(40., 100.));
        let quiet = System::find("quiet").unwrap();
        assert!(quiet.response(50.) < -10. && quiet.response(1000.).abs() < 0.1);
    }

    #[test]
    fn a_phone_drops_bass_and_keeps_time() {
        let mut x = sine(50., 3., 0.4);
        add(&mut x, &sine(1500., 3., 0.1), 0);
        x[72000] += 0.5;
        let p = both(&x);
        let phone = System::find("phone").unwrap();
        let y = render(&p, phone, 24000, 96000).unwrap();
        let s = crate::audition::spectrum::measure(&Pcm::from_frames(y.clone(), RATE, 2), 0., &Default::default()).unwrap();
        assert!(s.regions.get("subBass")[20] < -60., "{}", s.regions.get("subBass")[20]);
        assert!((s.regions.get("mids")[20] as f64 - (db(0.005) + phone.response(1500.))).abs() < 0.5);
        // The impulse stays where it was because the filter delay is removed.
        let d: Vec<f32> = (1..y.len()).map(|i| (y[i][0] - y[i - 1][0]).abs()).collect();
        let at = (0..d.len()).max_by(|a, b| d[*a].total_cmp(&d[*b])).unwrap();
        assert!(at.abs_diff(48000) <= 2, "{at}");
    }

    #[test]
    fn mono_playback_loses_only_the_side() {
        let x = noise(3., 0.2, 1);
        let y: Vec<f32> = x.iter().map(|v| -v).collect();
        let mono = System::find("mono").unwrap();
        assert!(render(&stereo(&x, &y), mono, 0, 48000).unwrap().iter().all(|v| v[0].abs() < 1e-6));
        assert_eq!(render(&both(&x), mono, 100, 4).unwrap()[2][0], x[102]);
    }
}
