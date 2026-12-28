//! Trial corrections of a short excerpt, so a suggestion can be heard and
//! measured before anyone changes a mix. Each one is small, says what it did
//! and compares the reading before and after. Sources and mixes stay as
//! they are.
use super::{
    balance::GROUPS,
    dsp::{self, Frame, db, gain, power, r},
    issues::Issue,
    spectrum::{RANGES, REGIONS},
};
use rayon::prelude::*;
use rustfft::{FftPlanner, num_complex::Complex32};
use serde_json::{Value, json};

/// One part as it sounds inside the mix during the excerpt.
pub struct Part {
    pub name: String,
    pub frames: Vec<Frame>,
    /// Gain from the stem file to the mix.
    pub gain: f64,
}
pub struct Excerpt<'a> {
    pub mix: &'a [Frame],
    pub rate: u32,
    /// Time of the first frame in the mix.
    pub start: f64,
    /// Parts at their level in the mix.
    pub parts: &'a [Part],
    /// Attacks of the bass drum inside the excerpt.
    pub kicks: &'a [f64],
    /// Break traced to a part.
    pub breaks: Option<Break>,
}
pub struct Break {
    /// First frame of the excerpt after the jump.
    pub at: usize,
    pub part: String,
    pub gain: [f64; 2],
    /// Change of gain that closes the jump in each channel.
    pub close: [f64; 2],
}
pub struct Trial {
    pub what: String,
    pub frames: Vec<Frame>,
    pub reading: &'static str,
    pub unit: &'static str,
    pub before: f64,
    pub after: f64,
}
impl Trial {
    pub fn info(&self) -> Value {
        json!({"made": true, "what": self.what, "reading": self.reading, "unit": self.unit, "before": r(self.before, 2), "after": r(self.after, 2), "note": "Applied to this excerpt only"})
    }
}

/// Multiply a sound by gains that depend on time and frequency, one for the
/// middle and one for the sides. A gain of one returns the input.
pub fn shape(x: &[Frame], rate: u32, n: usize, gains: impl Fn(f64, f64) -> [f64; 2] + Sync) -> Vec<Frame> {
    let hop = n / 2;
    let window: Vec<f32> = (0..n).map(|i| (std::f64::consts::PI * (i as f64 + 0.5) / n as f64).sin() as f32).collect();
    let mut plan = FftPlanner::new();
    let (forward, inverse) = (plan.plan_fft_forward(n), plan.plan_fft_inverse(n));
    let blocks: Vec<Vec<Frame>> = (0..x.len() / hop + 2)
        .into_par_iter()
        .map(|b| {
            let at = b as isize * hop as isize - hop as isize;
            let read = |i: usize| x.get((at + i as isize) as usize).copied().unwrap_or([0.; 2]);
            let mut z: Vec<Complex32> = (0..n)
                .map(|i| {
                    let v = read(i);
                    Complex32::new(0.5 * (v[0] + v[1]) * window[i], 0.5 * (v[0] - v[1]) * window[i])
                })
                .collect();
            forward.process(&mut z);
            let t = (at + hop as isize) as f64 / rate as f64;
            let mut out = z.clone();
            for k in 0..=n / 2 {
                let g = gains(t, k as f64 * rate as f64 / n as f64);
                let (even, odd) = ((0.5 * (g[0] + g[1])) as f32, (0.5 * (g[0] - g[1])) as f32);
                let m = (n - k) % n;
                out[k] = z[k] * even + z[m].conj() * odd;
                out[m] = z[m] * even + z[k].conj() * odd;
            }
            inverse.process(&mut out);
            out.iter()
                .zip(&window)
                .map(|(v, w)| {
                    let v = v * (*w / n as f32);
                    [v.re + v.im, v.re - v.im]
                })
                .collect()
        })
        .collect();
    let mut out = vec![[0f32; 2]; x.len()];
    for (b, block) in blocks.iter().enumerate() {
        let at = b as isize * hop as isize - hop as isize;
        for (i, v) in block.iter().enumerate() {
            if let Some(o) = out.get_mut((at + i as isize) as usize).filter(|_| at + i as isize >= 0) {
                o[0] += v[0];
                o[1] += v[1];
            }
        }
    }
    out
}
/// One between `a` and `b`, easing over `fade` outside them.
fn inside(t: f64, a: f64, b: f64, fade: f64) -> f64 {
    dsp::ease(((t - a) / fade + 1.).min((b - t) / fade + 1.).clamp(0., 1.))
}
/// One inside a band, easing over a third of an octave beyond its edges.
pub fn band(hz: f64, lo: f64, hi: f64) -> f64 {
    let hz = hz.max(1.);
    dsp::ease((3. * (hz / lo).log2() + 1.).min(3. * (hi / hz).log2() + 1.).clamp(0., 1.))
}
fn cut(db: f64, amount: f64) -> [f64; 2] {
    [gain(db * amount); 2]
}
/// Average level of a band over a stretch, dBFS.
pub fn level(x: &[Frame], rate: u32, lo: f64, hi: f64) -> f64 {
    let f = dsp::Stft::new(4096.min((x.len().max(512) / 2).next_power_of_two()));
    let mut w = f.work();
    let mut p = vec![[0f32; 3]; f.half()];
    let (mut sum, mut n) = (0f64, 0);
    let mut at = 0;
    while at + f.n <= x.len() {
        f.run(&x[at..at + f.n], &mut w);
        f.powers(&w, &mut p);
        for (k, v) in p.iter().enumerate() {
            let hz = f.hz(k, rate);
            if hz >= lo && hz < hi {
                sum += 0.5 * (v[0] + v[1]) as f64;
            }
        }
        n += 1;
        at += f.n / 2;
    }
    db(sum / n.max(1) as f64)
}
/// Largest loss in mono over 100 ms windows, dB.
pub fn mono_loss(x: &[Frame], rate: u32) -> f64 {
    let n = rate as usize / 10;
    let mut worst = 0f64;
    for w in x.windows(n).step_by(n / 10) {
        let (mut m, mut s) = (0f64, 0f64);
        for v in w {
            m += (0.5 * (v[0] + v[1]) as f64).powi(2);
            s += (0.5 * (v[0] - v[1]) as f64).powi(2);
        }
        if db((m + s) / n as f64) > -48. {
            worst = worst.max(db((m + s) / m.max(1e-15)));
        }
    }
    worst
}
fn slice<'a>(x: &'a [Frame], e: &Excerpt, a: f64, b: f64) -> &'a [Frame] {
    let at = |t: f64| (((t - e.start) * e.rate as f64).max(0.) as usize).min(x.len());
    let (p, q) = (at(a), at(b));
    // At least a tenth of a second, so the spectrum has something to read.
    let least = (e.rate as usize / 8).min(x.len());
    if q - p < least { &x[p.min(x.len() - least)..][..least] } else { &x[p..q] }
}
fn plus(mix: &[Frame], change: impl IntoIterator<Item = Vec<Frame>>) -> Vec<Frame> {
    let mut out = mix.to_vec();
    for c in change {
        for (o, v) in out.iter_mut().zip(&c) {
            o[0] += v[0];
            o[1] += v[1];
        }
    }
    out
}
/// What a part gains or loses when it is shaped.
fn change(p: &Part, rate: u32, n: usize, gains: impl Fn(f64, f64) -> [f64; 2] + Sync) -> Vec<Frame> {
    shape(&p.frames, rate, n, |t, hz| gains(t, hz).map(|g| g - 1.))
}
fn sum(parts: &[&Part]) -> Vec<Frame> {
    let mut out = vec![[0f32; 2]; parts.first().map_or(0, |p| p.frames.len())];
    for p in parts {
        for (o, v) in out.iter_mut().zip(&p.frames) {
            o[0] += v[0];
            o[1] += v[1];
        }
    }
    out
}
fn region(issue: &Issue) -> Option<(f64, f64)> {
    let name = issue.measurement.get("band")?.as_str()?;
    let own: &[(&str, f64, f64)] = if issue.category == "tone-balance" { &RANGES } else { &REGIONS };
    own.iter().chain(GROUPS.iter()).find(|b| b.0 == name).map(|b| (b.1, b.2))
}
fn value(issue: &Issue, key: &str) -> f64 {
    issue.measurement.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN)
}

/// Frequency range a finding is about, if it is about one.
pub fn range(issue: &Issue) -> Option<(f64, f64)> {
    let hz = |v: f64, by: f64| v.is_finite().then_some((v / by, v * by));
    match issue.category.as_str() {
        "part-harsh" => Some((2000., 8000.)),
        "part-boomy" => Some((60., 250.)),
        "lead-covered" | "lead-covered-throughout" | "reverb-over-words" => Some((500., 5000.)),
        "kick-covered" | "wide-bass" | "bass-cancellation" => Some((30., 130.)),
        "narrow-tone" => hz(value(issue, "hz"), 1.03),
        "broad-resonance" | "shared-range" => hz(value(issue, "hz"), 1.3),
        _ => region(issue),
    }
}
/// Try the first suggestion of a finding on the excerpt. The error says why
/// there is nothing to try.
pub fn attempt(issue: &Issue, e: &Excerpt) -> Result<Trial, String> {
    // Times relative to the excerpt.
    let (a, b) = ((issue.start_seconds - e.start).max(0.), (issue.end_seconds - e.start).min(e.mix.len() as f64 / e.rate as f64));
    let named = |list: &[String]| -> Vec<&Part> { list.iter().filter_map(|n| e.parts.iter().find(|p| p.name == *n)).collect() };
    let missing = || "The stems for this place are not available".to_string();
    let compare = |out: &[Frame], lo: f64, hi: f64| [e.mix, out].map(|x| level(slice(x, e, issue.start_seconds, issue.end_seconds), e.rate, lo, hi));
    match issue.category.as_str() {
        "bad-splice" | "click" => {
            let Break { at: b, part: name, gain: [before, after], close } =
                e.breaks.as_ref().ok_or("The break is not traced to a part, so the passage has to be rendered again")?;
            let p = e.parts.iter().find(|p| p.name == *name).ok_or_else(missing)?;
            let b = *b;
            let half = e.rate as usize / 100;
            let scale = 1. / p.gain.max(1e-6);
            let mut out = e.mix.to_vec();
            for i in b.saturating_sub(half)..(b + half).min(out.len()) {
                let want = dsp::ease((i + half - b) as f64 / (2 * half) as f64) - if i < b { 0. } else { 1. };
                for c in 0..2 {
                    out[i][c] += (p.frames[i][c] as f64 * scale * want * close[c]) as f32;
                }
            }
            let step = |x: &[Frame]| {
                (b.saturating_sub(1)..=b + 1)
                    .filter(|i| *i > 0 && *i < x.len())
                    .map(|i| (0..2).map(|c| (x[i][c] - x[i - 1][c]).abs() as f64).fold(0., f64::max))
                    .fold(0., f64::max)
            };
            Ok(Trial {
                what: format!("The level of {name} moves from {before:.2} to {after:.2} over 20 ms instead of within one sample"),
                before: step(e.mix),
                after: step(&out),
                frames: out,
                reading: "largest step between neighbouring samples",
                unit: "of full scale",
            })
        }
        "mono-loss" => {
            let limit = 2.5;
            let part = slice(e.mix, e, issue.start_seconds, issue.end_seconds);
            let loss = mono_loss(part, e.rate);
            // Middle and side energy at the worst moment give the side gain.
            let share = power(loss) - 1.;
            let g = ((power(limit) - 1.) / share.max(1e-9)).sqrt().min(1.);
            let out = shape(e.mix, e.rate, 2048, |t, _| [1., 1. + (g - 1.) * inside(t, a, b, 0.08)]);
            let after = mono_loss(slice(&out, e, issue.start_seconds, issue.end_seconds), e.rate);
            Ok(Trial {
                what: format!("Side signal lowered by {:.1} dB during the event", -db(g * g)),
                frames: out,
                reading: "largest loss in mono",
                unit: "dB",
                before: loss,
                after,
            })
        }
        "mud" | "boxy" | "harsh" | "bright" | "low-end-swell" | "dull" | "thin" => {
            let ((lo, hi), shift) = (region(issue).ok_or("The finding names no band")?, value(issue, "shiftDb"));
            let size = (-0.5 * shift).clamp(-6., 4.);
            let out = shape(e.mix, e.rate, 2048, |t, hz| cut(size, inside(t, a, b, 0.15) * band(hz, lo, hi)));
            let [before, after] = compare(&out, lo, hi);
            Ok(Trial {
                what: format!("{lo:.0} to {hi:.0} Hz moved by {size:+.1} dB during the event, half of the measured difference"),
                frames: out,
                reading: "level of the band",
                unit: "dBFS",
                before,
                after,
            })
        }
        "narrow-tone" | "mains-hum" => {
            let hz = [value(issue, "hz"), value(issue, "mainsHz")].into_iter().find(|v| v.is_finite()).ok_or("The finding names no frequency")?;
            let lines: Vec<f64> = if issue.category == "mains-hum" { (1..=6).map(|k| k as f64 * hz).collect() } else { vec![hz] };
            let out = shape(e.mix, e.rate, 32768, |_, f| cut(-12., lines.iter().map(|l| dsp::ease(1. - (f - l).abs() / (l * 0.012).max(3.))).fold(0., f64::max)));
            let (lo, hi) = (hz * 0.99, hz * 1.01);
            let read = |x: &[Frame]| level(x, e.rate, lo - 6., hi + 6.);
            Ok(Trial {
                what: format!("Notch of 12 dB at {}", lines.iter().map(|l| format!("{l:.0} Hz")).collect::<Vec<_>>().join(", ")),
                before: read(e.mix),
                after: read(&out),
                frames: out,
                reading: "level at the tone",
                unit: "dBFS",
            })
        }
        "lead-covered" | "lead-covered-throughout" => {
            let lead = e.parts.iter().find(|p| Some(&p.name) == issue.affected_tracks.first()).ok_or_else(missing)?;
            let cover = named(&issue.affected_tracks[1..]);
            if cover.is_empty() {
                return Err(missing());
            }
            let (lo, hi) = (500., 5000.);
            let out = plus(e.mix, cover.iter().map(|p| change(p, e.rate, 2048, |t, hz| cut(-3., inside(t, a, b, 0.12) * band(hz, lo, hi)))));
            let shaped: Vec<Frame> = plus(&sum(&cover), cover.iter().map(|p| change(p, e.rate, 2048, |t, hz| cut(-3., inside(t, a, b, 0.12) * band(hz, lo, hi)))));
            let read = |x: &[Frame]| {
                level(slice(&lead.frames, e, issue.start_seconds, issue.end_seconds), e.rate, lo, hi)
                    - level(slice(x, e, issue.start_seconds, issue.end_seconds), e.rate, lo, hi)
            };
            let names = cover.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ");
            Ok(Trial {
                what: format!("{names} lowered by 3 dB between 500 Hz and 5 kHz while the lead is covered"),
                before: read(&sum(&cover)),
                after: read(&shaped),
                frames: out,
                reading: "lead against the parts that cover it",
                unit: "dB",
            })
        }
        "reverb-over-words" => {
            let wet = named(&issue.affected_tracks[..1.min(issue.affected_tracks.len())]);
            let wet = wet.first().ok_or_else(missing)?;
            let size = -(value(issue, "tailAgainstWordsDb") + 9.).clamp(3., 8.);
            let gains = |t: f64, hz: f64| cut(size, inside(t, a - 0.1, b + 0.15, 0.12) * band(hz, 250., 12000.));
            let out = plus(e.mix, [change(wet, e.rate, 2048, gains)]);
            let read = |x: &[Frame]| level(slice(x, e, issue.start_seconds, issue.end_seconds), e.rate, 500., 4000.);
            Ok(Trial {
                what: format!("{} lowered by {:.0} dB while the phrase begins", wet.name, -size),
                before: read(&wet.frames),
                after: read(&shape(&wet.frames, e.rate, 2048, gains)),
                frames: out,
                reading: "tail between 500 Hz and 4 kHz",
                unit: "dBFS",
            })
        }
        "pile-up" | "shared-range" => {
            let list = named(&issue.affected_tracks);
            let (lo, hi) =
                region(issue).or_else(|| Some(value(issue, "hz")).filter(|v| v.is_finite()).map(|hz| (hz / 1.4, hz * 1.4))).ok_or("The finding names no band")?;
            let loud = |p: &&Part| level(slice(&p.frames, e, issue.start_seconds, issue.end_seconds), e.rate, lo, hi);
            let first = list.iter().copied().max_by(|a, b| loud(a).total_cmp(&loud(b))).filter(|_| list.len() > 1).ok_or_else(missing)?;
            let rest: Vec<&Part> = list.into_iter().filter(|p| p.name != first.name).collect();
            let gains = |t: f64, hz: f64| cut(-3., inside(t, a, b, 0.15) * band(hz, lo, hi));
            let out = plus(e.mix, rest.iter().map(|p| change(p, e.rate, 4096, gains)));
            let all = sum(&rest);
            let read = |x: &[Frame]| loud(&first) - level(slice(x, e, issue.start_seconds, issue.end_seconds), e.rate, lo, hi);
            Ok(Trial {
                what: format!("{} keeps {lo:.0} to {hi:.0} Hz, the others step back by 3 dB there", first.name),
                before: read(&all),
                after: read(&shape(&all, e.rate, 4096, gains)),
                frames: out,
                reading: "strongest part against the others in the band",
                unit: "dB",
            })
        }
        "kick-covered" => {
            let bass = named(&issue.affected_tracks[1.min(issue.affected_tracks.len())..]);
            if bass.is_empty() || e.kicks.is_empty() {
                return Err(missing());
            }
            let near = |t: f64| e.kicks.iter().map(|k| inside(t, k - e.start - 0.01, k - e.start + 0.08, 0.05)).fold(0., f64::max);
            let gains = |t: f64, hz: f64| cut(-3., near(t) * band(hz, 25., 130.));
            let out = plus(e.mix, bass.iter().map(|p| change(p, e.rate, 1024, gains)));
            let all = sum(&bass);
            let read = |x: &[Frame]| {
                let v: Vec<f32> = e.kicks.iter().map(|k| level(slice(x, e, *k, k + 0.09), e.rate, 30., 130.) as f32).collect();
                dsp::median(&v)
            };
            Ok(Trial {
                what: "The bass parts dip by 3 dB below 130 Hz for a tenth of a second on every hit".into(),
                before: read(&all),
                after: read(&shape(&all, e.rate, 1024, gains)),
                frames: out,
                reading: "bass during the hits",
                unit: "dBFS",
            })
        }
        "percussion-flam" => {
            let late = issue.measurement.get("later").and_then(Value::as_str).unwrap_or_default().to_string();
            let p = *named(&[late]).first().ok_or_else(missing)?;
            let (ms, share, rest) = (value(issue, "usualMs"), value(issue, "shareApart"), value(issue, "shareAfterMoving"));
            if ms.is_nan() || ms < 5. || rest >= 0.8 * share {
                return Err("The distance between the hits varies too much for one move".into());
            }
            let k = (ms / 1000. * e.rate as f64).round() as usize;
            let (n, edge) = (p.frames.len(), e.rate as f64 / 50.);
            let frames = (0..n)
                .map(|i| {
                    // The move eases in and out at the edges of the excerpt.
                    let w = dsp::ease((i as f64 / edge).min(n.saturating_sub(k + i) as f64 / edge)) as f32;
                    let moved = p.frames.get(i + k).copied().unwrap_or_default();
                    std::array::from_fn(|c| e.mix[i][c] + w * (moved[c] - p.frames[i][c]))
                })
                .collect();
            Ok(Trial {
                what: format!("{} moved {ms:.0} ms earlier", p.name),
                before: 100. * share,
                after: 100. * rest,
                frames,
                reading: "shared attacks in the whole song that can be heard as two",
                unit: "%",
            })
        }
        "second-lead" => {
            let list = named(&issue.affected_tracks);
            let [back, lead] = list[..] else { return Err(missing()) };
            let size = -(value(issue, "againstLeadDb") + 4.).clamp(1., 6.);
            let gains = |t: f64, _: f64| cut(size, inside(t, a, b, 0.15));
            let out = plus(e.mix, [change(back, e.rate, 2048, gains)]);
            let read = |x: &[Frame]| {
                level(slice(x, e, issue.start_seconds, issue.end_seconds), e.rate, 250., 4000.)
                    - level(slice(&lead.frames, e, issue.start_seconds, issue.end_seconds), e.rate, 250., 4000.)
            };
            Ok(Trial {
                what: format!("{} lowered by {:.1} dB", back.name, -size),
                before: read(&back.frames),
                after: read(&shape(&back.frames, e.rate, 2048, gains)),
                frames: out,
                reading: "backing voice against the lead",
                unit: "dB",
            })
        }
        "part-harsh" | "part-boomy" => {
            let p = *named(&issue.affected_tracks).first().ok_or_else(missing)?;
            let (lo, hi) = if issue.category == "part-harsh" { (2000., 8000.) } else { (60., 250.) };
            let size = (-0.5 * value(issue, "shiftDb")).clamp(-6., -1.);
            let gains = |t: f64, hz: f64| cut(size, inside(t, a, b, 0.15) * band(hz, lo, hi));
            let out = plus(e.mix, [change(p, e.rate, 2048, gains)]);
            let read = |x: &[Frame]| level(slice(x, e, issue.start_seconds, issue.end_seconds), e.rate, lo, hi);
            Ok(Trial {
                what: format!("{} moved by {size:.1} dB between {lo:.0} and {hi:.0} Hz", p.name),
                before: read(&p.frames),
                after: read(&shape(&p.frames, e.rate, 2048, gains)),
                frames: out,
                reading: "level of the band in this part",
                unit: "dBFS",
            })
        }
        "clipping" | "flat-tops" | "dropout" | "repeated-block" => Err("Lost samples cannot be brought back from the file. Render the passage again".into()),
        "off-pitch" | "pitch-jump" | "hard-tuning" | "voice-change" => Err("The voice itself would have to change, which this trial leaves alone".into()),
        _ => Err("No single cautious change follows from this measurement".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::{super::issues::*, *};
    fn tone(hz: f64, level: f64, seconds: f64) -> Vec<Frame> {
        (0..(seconds * 48000.) as usize).map(|i| [(level * (std::f64::consts::TAU * hz * i as f64 / 48000.).sin()) as f32; 2]).collect()
    }
    #[test]
    fn shaping_with_unit_gain_changes_nothing() {
        let x: Vec<Frame> = tone(440., 0.4, 0.5).iter().enumerate().map(|(i, v)| [v[0], v[1] * 0.5 + 0.1 * (i as f32 * 0.7).sin()]).collect();
        let y = shape(&x, 48000, 2048, |_, _| [1.; 2]);
        let worst = x.iter().zip(&y).flat_map(|(a, b)| [(a[0] - b[0]).abs(), (a[1] - b[1]).abs()]).fold(0., f32::max);
        assert!(worst < 2e-6, "{worst}");
    }
    #[test]
    fn a_band_and_the_side_can_be_lowered_alone() {
        let x: Vec<Frame> = tone(200., 0.2, 1.).iter().zip(tone(3000., 0.2, 1.)).map(|(a, b)| [a[0] + b[0], a[0] - b[0]]).collect();
        let cut_high = shape(&x, 48000, 2048, |_, hz| cut(-6., band(hz, 2000., 4000.)));
        assert!((level(&x, 48000, 2500., 3500.) - level(&cut_high, 48000, 2500., 3500.) - 6.).abs() < 0.05);
        assert!((level(&x, 48000, 100., 300.) - level(&cut_high, 48000, 100., 300.)).abs() < 0.01);
        // The high tone is pure side here.
        let narrow = shape(&x, 48000, 2048, |_, _| [1., 0.5]);
        assert!((level(&x, 48000, 2500., 3500.) - level(&narrow, 48000, 2500., 3500.) - 6.02).abs() < 0.05);
        assert!((level(&x, 48000, 100., 300.) - level(&narrow, 48000, 100., 300.)).abs() < 0.01);
    }
    #[test]
    fn mono_loss_comes_down_to_the_limit() {
        let mid = tone(300., 0.2, 2.);
        let side = tone(410., 0.3, 2.);
        let x: Vec<Frame> = mid.iter().zip(&side).map(|(m, s)| [m[0] + s[0], m[0] - s[0]]).collect();
        let e = Excerpt { mix: &x, rate: 48000, start: 10., parts: &[], kicks: &[], breaks: None };
        let t = attempt(&Issue::new("mono-loss", Domain::Sound, Class::MeasuredAnomaly, 10.5, 11.5), &e).unwrap();
        assert!((t.before - 5.1).abs() < 0.2 && t.after < 2.8, "{} {}", t.before, t.after);
        // Outside the event nothing moves.
        assert!((t.frames[2000][0] - x[2000][0]).abs() < 1e-5);
    }
    #[test]
    fn a_level_switch_is_replaced_by_a_ramp() {
        let drum = tone(170., 0.5, 1.);
        let bed = tone(90., 0.2, 1.);
        let b = 24_070;
        let mix: Vec<Frame> = bed.iter().zip(&drum).enumerate().map(|(i, (a, d))| [a[0] + d[0] * if i < b { 0.6 } else { 0.95 }; 2]).collect();
        let part = Part { name: "drum".into(), frames: drum.iter().map(|v| [v[0] * 0.95, v[1] * 0.95]).collect(), gain: 0.95 };
        let e = Excerpt {
            mix: &mix,
            rate: 48000,
            start: 0.,
            parts: &[part],
            kicks: &[],
            breaks: Some(Break { at: b, part: "drum".into(), gain: [0.6, 0.95], close: [0.35; 2] }),
        };
        let t = attempt(&Issue::new("bad-splice", Domain::Sound, Class::MeasuredAnomaly, 0.5, 0.502), &e).unwrap();
        assert!(t.after < 0.3 * t.before, "{} to {}", t.before, t.after);
        // A late part moves as a whole, and only that part.
        let late: Vec<Frame> = (0..48_000).map(|i| if i == 24_480 { [0.5; 2] } else { [0.; 2] }).collect();
        let mix: Vec<Frame> = bed.iter().zip(&late).map(|(a, d)| [a[0] + d[0]; 2]).collect();
        let e = Excerpt { mix: &mix, rate: 48000, start: 0., parts: &[Part { name: "beats".into(), frames: late, gain: 1. }], kicks: &[], breaks: None };
        let mut flam = Issue::new("percussion-flam", Domain::Balance, Class::ArtisticIssue, 0.45, 0.6).read("usualMs", 10., 1).read("shareApart", 0.5, 2).read(
            "shareAfterMoving",
            0.1,
            2,
        );
        flam.measurement.insert("later".into(), json!("beats"));
        let t = attempt(&flam, &e).unwrap();
        assert!((t.frames[24_000][0] - bed[24_000][0] - 0.5).abs() < 1e-6 && (t.frames[24_480][0] - bed[24_480][0]).abs() < 1e-6);
        let quiet = Issue::new("off-pitch", Domain::Voice, Class::ArtisticIssue, 0.1, 0.4);
        assert!(attempt(&quiet, &e).is_err());
    }
}
