//! Turn measurements into findings. Each rule states what kind of claim it
//! makes. Anything that depends on taste is an artistic issue, whatever its
//! size, and a reading that other causes could explain says so.
use super::{
    balance::{Balance, GROUPS},
    defects::Defects,
    dsp::{self, db, join, median, power, runs},
    interplay::Interplay,
    issues::{Class, Domain, Issue},
    levels::{self, Levels},
    media::{AudioInfo, Pcm},
    pumping::Pump,
    rhythm::Rhythm,
    settings::{self, Settings},
    spectrum::{REGIONS, Spectrum},
    stereo::Stereo,
    store::Table,
    trace::{self, Layer, Trace},
    voice::{Phrase, Sound, Voice},
};
use serde_json::json;

/// 0.3 at the limit, 0.55 at twice the limit and 0.8 at four times.
fn over(value: f64, limit: f64) -> f64 {
    if value.is_finite() { (0.3 + 0.25 * (value / limit).max(0.01).log2()).clamp(0.05, 0.95) } else { 0.1 }
}
/// Short events matter less than ones that last two seconds.
fn lasting(seconds: f64) -> f64 {
    0.75 + 0.25 * (seconds / 2.).clamp(0., 1.)
}
/// Keep the strongest as separate findings and fold the rest into one, so a
/// frequent small fault does not bury everything else.
fn gather(mut list: Vec<Issue>, keep: usize) -> Vec<Issue> {
    // One entry for a single further place would save nothing.
    if list.len() <= keep + 1 {
        return list;
    }
    list.sort_by(|a, b| b.rank().total_cmp(&a.rank()));
    let rest = list.split_off(keep);
    let mut one = rest[0].clone();
    let mut places: Vec<[f64; 2]> = rest.iter().map(|i| [i.start_seconds, i.end_seconds]).collect();
    places.sort_by(|a, b| a[0].total_cmp(&b[0]));
    one.summary = format!("{} more places with the same finding, all milder. The strongest of them: {}", rest.len(), one.summary);
    one.score = (one.score * 0.8 * 100.).round() / 100.;
    one.occurrences = places;
    list.push(one);
    list
}
fn number(v: &serde_json::Value, key: &str) -> f64 {
    v[key].as_f64().unwrap_or(f64::NAN)
}

pub fn sound(pcm: &Pcm, start: f64, info: &AudioInfo, l: &Levels, sp: &Spectrum, st: &Stereo, d: &Defects, rh: &Rhythm, pump: &Pump, s: &settings::Audio) -> Vec<Issue> {
    let rate = pcm.rate as f64;
    let end = start + pcm.seconds();
    let time = |sample: usize| start + sample as f64 / rate;
    let new = |category: &str, class: Class, a: f64, b: f64| Issue::new(category, Domain::Sound, class, a, b);
    let mut out = Vec::new();
    let fades = levels::fades(l, s.silence_dbfs);
    let fading = |t: f64| fades.iter().any(|f| t >= f.start - 0.3 && t <= f.end + 0.3);

    // Peaks above the delivery limit.
    let peaks = l.fine.get("truePeak");
    let places = join(runs(peaks.iter().map(|v| *v as f64 > s.true_peak_limit + 0.005)), 50, 1);
    if !places.is_empty() {
        let at = (0..peaks.len()).max_by(|a, b| peaks[*a].total_cmp(&peaks[*b])).unwrap();
        let excess = l.true_peak - s.true_peak_limit;
        let class = if l.true_peak > 0. { Class::ConfirmedError } else { Class::MeasuredAnomaly };
        let first = l.fine.time(places[0].0);
        out.push(
            new("true-peak", class, first, l.fine.time(places[places.len() - 1].1))
                .at(l.fine.time(at))
                .score(0.25 + 0.25 * excess, 0.97)
                .say(format!(
                    "True peak reaches {:.1} dBTP, {excess:.1} dB above the delivery limit of {:.1} dBTP, in {}",
                    l.true_peak,
                    s.true_peak_limit,
                    if places.len() == 1 { "one place".into() } else { format!("{} places", places.len()) }
                ))
                .read("truePeakDbtp", l.true_peak, 2)
                .read("samplePeakDbfs", l.sample_peak, 2)
                .from(&["8× oversampled peak of every sample"])
                .because(&["Level raised after limiting", "Lossy encoding overshoot", "Limiter without true-peak detection"])
                .fix(&["Lower the limiter ceiling by the excess and export again"])
                .also(places.iter().take(200).map(|p| [l.fine.time(p.0), l.fine.time(p.1)])),
        );
    }
    // Flat tops only happen when samples hit a ceiling.
    let mut groups: Vec<(usize, usize, usize, f32)> = Vec::new();
    for f in &l.flats {
        match groups.last_mut() {
            Some(g) if f.sample < g.1 + pcm.rate as usize / 4 => {
                g.1 = f.sample + f.length;
                g.2 += 1;
                g.3 = g.3.max(f.level.abs());
            }
            _ => groups.push((f.sample, f.sample + f.length, 1, f.level.abs())),
        }
    }
    let clips = groups.iter().map(|g| {
        let level = db((g.3 as f64).powi(2));
        let hard = level > -0.1;
        new(if hard { "clipping" } else { "flat-tops" }, if hard { Class::ConfirmedError } else { Class::MeasuredAnomaly }, time(g.0), time(g.1))
            .score(over(g.2 as f64, 3.) * if hard { 1. } else { 0.75 }, if info.lossy { 0.6 } else { 0.9 })
            .say(format!("{} clipped wave top{} at {:.1} dBFS", g.2, if g.2 == 1 { "" } else { "s" }, (level * 10.).round() / 10. + 0.))
            .read("flatRuns", g.2 as f64, 0)
            .read("levelDbfs", level, 2)
            .from(&["Runs of equal samples at a local maximum"])
            .because(&["Overload before or during export", "A limiter or saturator with a hard ceiling"])
            .fix(&["Return to the version before the overload. Lowering the level now does not restore the wave"])
    });
    out.extend(gather(clips.collect(), 6));
    if l.limited_share > 0.02 {
        let psr = number(&l.summary["peakToShortTermLu"], "median");
        out.push(
            new("limiting", Class::ArtisticIssue, start, end)
                .score(over(l.limited_share, 0.05), 0.7)
                .say(format!("The limiter holds {:.1}% of the programme at its ceiling. Peaks stand {psr:.1} LU above the short-term loudness", l.limited_share * 100.))
                .read("shareAtCeiling", l.limited_share, 4)
                .read("medianPeakToShortTermLu", psr, 1)
                .from(&["Share of 10 ms rows whose peak lies within the limiter window of the file's ceiling"])
                .because(&["Loudness target reached by limiting"])
                .fix(&["Compare with a master about 1 dB quieter at matched loudness before changing anything"]),
        );
    }
    if pump.present() {
        out.push(
            new("pumping", Class::ArtisticIssue, pump.worst.first().map_or(start, |w| w.0), pump.worst.first().map_or(end, |w| w.0 + 0.4))
                .score(over(pump.dip, 1.5).min(0.5), if pump.control.is_finite() { 0.35 } else { 0.25 })
                .say(format!("The upper bands dip {:.1} dB after low attacks and recover in {:.0} ms", pump.dip, pump.recovery_ms))
                .read("typicalDipDb", pump.dip, 2)
                .read("recoveryMs", pump.recovery_ms, 0)
                .read("dipAfterOtherAttacksDb", pump.control, 2)
                .from(&["Median 1.5 to 8 kHz level around strong low attacks, beyond the dip after other attacks"])
                .because(&["Bus compression driven by the bass drum", "Deliberate side-chain movement", "Parts that rest on the beat"])
                .fix(&["Listen at matched loudness. If it is unwanted, raise the detector's high-pass filter or lower the ratio"])
                .also(pump.worst.iter().map(|w| [w.0, w.0 + 0.4])),
        );
    }
    for j in levels::jumps(l, s.level_jump_lu).into_iter().filter(|j| !fading(j.seconds)) {
        let section = rh.sections.iter().any(|x| (x.start - j.seconds).abs() < 1.2);
        out.push(
            new("level-jump", Class::ArtisticIssue, j.seconds - 1., j.seconds + 1.)
                .at(j.seconds)
                .score(over(j.change.abs(), s.level_jump_lu) * if section { 0.6 } else { 1. }, 0.85)
                .say(format!("Loudness {} by {:.1} LU within a second", if j.change > 0. { "rises" } else { "falls" }, j.change.abs()))
                .read("changeLu", j.change, 1)
                .read("beforeLufs", j.before, 1)
                .read("afterLufs", j.after, 1)
                .note("atSectionChange", json!(section))
                .from(&["Average loudness of the second before and after"])
                .because(&["Arrangement change", "Automation or an edit between takes"])
                .fix(&["Check that the change is wanted. Otherwise ease the level over a bar"]),
        );
    }
    for f in &fades {
        out.push(
            new(if f.into { "fade-in" } else { "fade-out" }, Class::IntentionalEffect, f.start, f.end)
                .score(0.05, f.steadiness)
                .say(format!("Steady fade {} over {:.1} s", if f.into { "in" } else { "out" }, f.end - f.start))
                .read("steadiness", f.steadiness, 2)
                .from(&["Loudness that moves in one direction to or from silence"]),
        );
    }
    for g in &d.silences {
        let (a, b) = (time(g.start), time(g.end));
        let tail = b >= end - 0.05;
        let lead = a <= start + 0.05;
        let planned = (tail && fades.iter().any(|f| !f.into && f.end >= a - 1.)) || (lead && b - a < 0.5);
        out.push(
            new(
                if tail {
                    "silent-ending"
                } else if lead {
                    "silent-start"
                } else {
                    "silence"
                },
                if planned { Class::IntentionalEffect } else { Class::MeasuredAnomaly },
                a,
                b,
            )
            .score(if planned { 0.05 } else { over(b - a, if tail || lead { 2. } else { s.silence_seconds }) }, 0.95)
            .say(format!(
                "{:.2} s of silence{}",
                b - a,
                if tail {
                    " at the end"
                } else if lead {
                    " at the start"
                } else {
                    " inside the programme"
                }
            ))
            .read("seconds", b - a, 3)
            .note("digitalZero", json!(g.digital))
            .from(&["Level below the silence limit"])
            .because(if tail { &["The fade ended before the file"] } else { &["An edit, a mute or a planned stop"] })
            .fix(if planned { &[] } else { &["Trim it, or cover it with room tone if it is not planned"] }),
        );
    }
    for c in &d.cuts {
        let t = time(c.sample);
        out.push(
            new(if c.ending { "abrupt-ending" } else { "abrupt-start" }, Class::MeasuredAnomaly, (t - 0.02).max(start), (t + 0.02).min(end))
                .at(t)
                .score(over(c.level + 60., 25.) * 0.7, 0.9)
                .say(if c.ending {
                    format!("The sound is cut off at {:.0} dBFS instead of dying away", c.level)
                } else {
                    format!("The sound begins at once at {:.0} dBFS, which clicks", c.level)
                })
                .read("levelDbfs", c.level, 1)
                .from(&["Level in the last or first milliseconds of the sound"])
                .because(&["The file was trimmed inside the music", "A loop that is meant to join its own beginning"])
                .fix(&["Fade over at least 10 ms, or keep the last note until it has died away"]),
        );
    }
    let gaps = d.dropouts.iter().map(|g| {
        let ms = (g.end - g.start) as f64 / rate * 1000.;
        new("dropout", if g.digital { Class::ConfirmedError } else { Class::MeasuredAnomaly }, time(g.start), time(g.end))
            .score(over(ms, 3.).max(0.5), if g.digital { 0.97 } else { 0.7 })
            .say(format!("Sound drops out for {ms:.1} ms, {:.0} dB below its surroundings", g.depth))
            .read("ms", ms, 2)
            .read("depthDb", g.depth, 1)
            .note("digitalZero", json!(g.digital))
            .from(&["Short fall between two loud passages"])
            .because(&["Lost buffer while recording or rendering", "A bad edit"])
            .fix(&["Render the passage again from its source"])
    });
    out.extend(gather(gaps.collect(), 8));
    let clicks = d.clicks.iter().map(|c| {
        let t = time(c.sample);
        new(if c.step { "bad-splice" } else { "click" }, Class::MeasuredAnomaly, t - 0.002, t + 0.002)
            .at(t)
            .score(over(c.ratio, s.click_ratio) * 0.9, (0.45 + 0.2 * (c.ratio / s.click_ratio).log2()).clamp(0.4, 0.95))
            .say(format!(
                "{} of {:.0} dBFS in the {} channel, {:.0} times its surroundings",
                if c.step { "The wave jumps to a new value, a step" } else { "Single-sample impulse" },
                c.level,
                if c.channel == 0 { "left" } else { "right" },
                c.ratio
            ))
            .read("levelDbfs", c.level, 1)
            .read("ratio", c.ratio, 1)
            .from(&["Residual of a local linear prediction"])
            .because(&["An edit without a crossfade", "A very sharp attack in percussion or a string", "Buffer error"])
            .fix(&["Listen to the excerpt. If it is not part of the playing, add a crossfade of a few ms"])
    });
    out.extend(gather(clicks.collect(), 6));
    for x in &d.repeats {
        let ms = x.length as f64 / rate * 1000.;
        out.push(
            new("repeated-block", Class::ConfirmedError, time(x.sample), time(x.sample + x.length))
                .score(over(ms, 5.).max(0.5), 0.95)
                .say(format!("{ms:.1} ms of audio repeats exactly {:.1} ms later", x.lag as f64 / rate * 1000.))
                .read("ms", ms, 2)
                .read("lagMs", x.lag as f64 / rate * 1000., 2)
                .from(&["Identical consecutive samples"])
                .because(&["A buffer was written twice"])
                .fix(&["Render the passage again from its source"]),
        );
    }
    let dc = number(&l.summary["dcOffset"], "worstDbfs");
    if dc > s.dc_dbfs {
        out.push(
            new("dc-offset", Class::MeasuredAnomaly, start, end)
                .score(over(power(dc).sqrt(), power(s.dc_dbfs).sqrt()), 0.97)
                .say(format!("The wave is centred {dc:.0} dBFS away from zero"))
                .read("dbfs", dc, 1)
                .from(&["Average of all samples"])
                .because(&["Analogue offset in the interface", "Asymmetric processing"])
                .fix(&["Apply a high-pass filter below 20 Hz"]),
        );
    }
    if pcm.channels > 1 {
        out.extend(stereo(l, st, start, end, s));
    }
    // Narrow tones that stay when the music changes. One that lies on a note of
    // the scale is most likely the music itself, so it is listed without a claim.
    let (musical, strange): (Vec<_>, Vec<_>) = sp.tones.iter().partition(|t| t.cents.abs() < 20.);
    if !musical.is_empty() {
        out.push(
            new("steady-notes", Class::InsufficientEvidence, start, end)
                .score(0.1, 0.4)
                .say(format!("{}: {}", if musical.len() == 1 { "A narrow tone stands out for more than half of the programme. It lies on a note of the scale, so held notes explain it".to_string() } else { format!("{} narrow tones stand out for more than half of the programme. They lie on notes of the scale, so held notes explain them", musical.len()) }, musical.iter().take(8).map(|t| format!("{} ({:.0} Hz)", t.note, t.hz)).collect::<Vec<_>>().join(", ")))
                .note("tones", json!(musical.iter().map(|t| json!({"hz": dsp::r(t.hz, 1), "note": t.note, "cents": dsp::r(t.cents, 0), "prominenceDb": dsp::r(t.prominence, 1), "shareOfTime": dsp::r(t.share, 2)})).collect::<Vec<_>>()))
                .from(&["Peaks that persist in half-second spectra"])
                .because(&["A drone or pedal note in the music", "Room or instrument resonance"])
                .fix(&["Only if one of them sounds like a ring: find it in the stems and use a narrow cut there"]),
        );
    }
    let passing = sp.passing.iter().map(|t| {
        new("narrow-tone", Class::MeasuredAnomaly, t.start, t.end)
            .score(over(t.prominence, s.tone_db + 8.) * lasting(t.end - t.start), 0.5)
            .say(format!("A steady tone at {:.0} Hz sounds for {:.1} s, {:.0} dB above its surroundings. No other tone starts or stops with it, which is unusual for an instrument", t.hz, t.end - t.start, t.prominence))
            .read("hz", t.hz, 1)
            .read("prominenceDb", t.prominence, 1)
            .read("againstProgrammeDb", t.relative, 1)
            .from(&["Peak followed through half-second spectra, with steady pitch and level"])
            .because(&["Feedback", "Electronic whistle", "A single held synthesizer tone"])
            .fix(&["Listen to the excerpt. If it is unwanted, use a narrow cut on the part that holds it, for these seconds only"])
    });
    out.extend(gather(passing.collect(), 4));
    for t in strange {
        out.push(
            new("narrow-tone", Class::MeasuredAnomaly, start, end)
                .score(over(t.prominence, s.tone_db) * (0.5 + 0.5 * t.share), 0.7)
                .say(format!("A narrow tone at {:.0} Hz stands {:.0} dB above its surroundings for {:.0}% of the programme", t.hz, t.prominence, t.share * 100.))
                .read("hz", t.hz, 1)
                .read("prominenceDb", t.prominence, 1)
                .read("shareOfTime", t.share, 2)
                .note("nearestNote", json!(t.note))
                .read("centsFromNote", t.cents, 0)
                .from(&["Peak that persists in half-second spectra"])
                .because(&["Electronic whistle", "Room or instrument resonance"])
                .fix(&["Find it in the stems. If it is unwanted, use a narrow cut there and not on the mix"]),
        );
    }
    for h in sp.hum.iter().filter(|h| h.present) {
        out.push(
            new("mains-hum", Class::MeasuredAnomaly, start, end)
                .score(over(h.level + 80., 10.), 0.8)
                .say(format!("Hum at {:.0} Hz with {} harmonics, strongest at {:.0} dBFS", h.mains, h.lines.len(), h.level))
                .read("mainsHz", h.mains, 0)
                .read("levelDbfs", h.level, 1)
                .from(&["Lines at exact multiples of the mains frequency"])
                .because(&["Ground loop", "Unbalanced cable near a power supply"])
                .fix(&["Notch the fundamental and its harmonics on the affected recording"]),
        );
    }
    // Only the widest differences. Styles differ from each other by several dB.
    let mut apart: Vec<&(&str, f64)> = sp.against.iter().filter(|a| a.1.abs() >= s.tone_balance_db).collect();
    apart.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
    for (name, d) in apart.into_iter().take(2) {
        let g = super::spectrum::RANGES.iter().find(|g| g.0 == *name).unwrap();
        out.push(
            new("tone-balance", Class::ArtisticIssue, start, end)
                .score(over(d.abs(), s.tone_balance_db) * 0.8, 0.5)
                .say(format!("{} holds {:.0} dB {} than usual in released music", super::spectrum::figures(g), d.abs(), if *d > 0. { "more" } else { "less" }))
                .note("band", json!(name))
                .read("againstReleasedDb", *d, 1)
                .from(&["Long-term spectrum against the published average of popular recordings, at equal level between 200 Hz and 4 kHz"])
                .because(&["The balance of the parts", "A style or an arrangement that differs from popular music on purpose"])
                .fix(&[if *d > 0. {
                    "Turn down the part that holds this range, or lower it with a wide filter by half the difference at most"
                } else {
                    "Turn up the part that belongs to this range, or lift it with a wide filter by half the difference at most"
                }]),
        );
    }
    for (hz, height) in sp.bumps.iter().filter(|b| b.1 >= 4.) {
        out.push(
            new("broad-resonance", Class::ArtisticIssue, start, end)
                // A bulge alone is no fault, so it never leads the list.
                .score((over(*height, 5.) * 0.8).min(0.5), 0.45)
                .say(format!("The long-term spectrum bulges {height:.1} dB above its own trend around {hz:.0} Hz"))
                .read("hz", *hz, 0)
                .read("aboveTrendDb", *height, 1)
                .from(&["Average spectrum on a 1/24-octave grid against its smooth trend"])
                .because(&["Key and register of the song", "Instrument body or room resonance", "Several parts sharing one band"])
                .fix(&["See which stems hold the band. A dynamic cut on one of them is safer than equalising the mix"]),
        );
    }
    out.extend(tonal(sp, l, rh, &fades, s));
    out
}
fn stereo(l: &Levels, st: &Stereo, start: f64, end: f64, s: &settings::Audio) -> Vec<Issue> {
    let new = |category: &str, class: Class, a: f64, b: f64| Issue::new(category, Domain::Sound, class, a, b);
    let mut out = Vec::new();
    // Mono loss over 100 ms, weighted by power, where there is sound to lose.
    let (a, b, c) = (l.fine.get("rmsL"), l.fine.get("rmsR"), l.fine.get("correlation"));
    let n = a.len();
    let of = |f: &dyn Fn(usize) -> f64| levels::Sums::new((0..n).map(f));
    let left = of(&|i| power(a[i] as f64));
    let right = of(&|i| power(b[i] as f64));
    let both = of(&|i| if c[i].is_finite() { c[i] as f64 * (power(a[i] as f64) * power(b[i] as f64)).sqrt() } else { 0. });
    let loss: Vec<f32> = (0..n)
        .map(|i| {
            let (x, y) = (left.around(i, 5), right.around(i, 5));
            if db(0.5 * (x + y)) < -48. { 0. } else { -levels::fold(x, y, both.around(i, 5)) as f32 }
        })
        .collect();
    let least = (s.mono_seconds * 100.) as usize;
    let mut found = Vec::new();
    for (i, j) in join(runs(loss.iter().map(|v| *v as f64 > s.mono_loss_db)), 8, least) {
        let worst = (i..j).max_by(|x, y| loss[*x].total_cmp(&loss[*y])).unwrap();
        let (p, q) = (l.fine.time(i), l.fine.time(j));
        let rho = median(&c[i..j]);
        found.push(
            new("mono-loss", Class::MeasuredAnomaly, p, q)
                .at(l.fine.time(worst))
                .score(over(loss[worst] as f64, s.mono_loss_db) * lasting(q - p), 0.95)
                .say(format!("Playing in mono loses {:.1} dB for {:.1} s. Left and right partly cancel", loss[worst], q - p))
                .read("largestLossDb", loss[worst] as f64, 1)
                .read("correlation", rho, 2)
                .from(&["Level of the averaged channels against the average level of both, 100 ms windows"])
                .because(&["Wide reverberation or pad with opposite polarity between the channels", "A doubler or delay between the channels"])
                .fix(&["Lower the side signal of the widest effect return in this range", "Keep the main stereo image and check again in mono"]),
        );
    }
    out.extend(gather(found, 6));
    let balance = st.image.get("balance");
    let level = |t: f64| l.loudness.get("shortTerm").get(l.loudness.row_at(t)).copied().unwrap_or(-90.);
    for (i, j) in join(runs((0..balance.len()).map(|i| balance[i].abs() as f64 > s.balance_db && level(st.image.time(i)) > -45.)), 1, 2) {
        let (p, q) = (st.image.time(i), st.image.time(j));
        let size = median(&balance[i..j]);
        out.push(
            new("channel-imbalance", Class::ArtisticIssue, p, q)
                // The tail of one instrument is no fault of the mix.
                .score(over(size.abs(), s.balance_db) * lasting(q - p) * (1. - (l.integrated - 6. - level(0.5 * (p + q)) as f64) / 12.).clamp(0.3, 1.), 0.9)
                .say(format!("The {} channel is {:.1} dB louder for {:.1} s", if size > 0. { "right" } else { "left" }, size.abs(), q - p))
                .read("rightMinusLeftDb", size, 1)
                .from(&["Channel level in half-second windows"])
                .because(&["A part panned alone in an open passage", "Uneven gain between the channels"])
                .fix(&["Leave it if one instrument is meant to sit there. Otherwise match the channel gains"]),
        );
    }
    for d in &st.delays {
        out.push(
            new("channel-delay", Class::MeasuredAnomaly, d.start, d.end)
                .score(over(d.ms.abs(), 0.3) * lasting(d.end - d.start), 0.5 + 0.5 * d.strength.clamp(0., 1.))
                .say(format!("The {} channel is late by {:.2} ms", if d.ms > 0. { "right" } else { "left" }, d.ms.abs()))
                .read("rightLateMs", d.ms, 2)
                .from(&["Phase correlation between the channels"])
                .because(&["Spaced microphones", "Haas-style widening", "A plug-in delay on one channel"])
                .fix(&["If it is not intended, move the late channel by the measured time"]),
        );
    }
    // Below this level a copy ripples the spectrum by less than 2.5 dB.
    for c in st.combs.iter().filter(|c| c.copy >= 0.15) {
        out.push(
            new("comb-filter", Class::MeasuredAnomaly, start, end)
                .score(over(c.copy, 0.3) * c.share, 0.6)
                .say(format!("A copy {:.2} ms late at {:.0}% level cuts notches from {:.0} Hz upwards", c.ms, c.copy * 100., c.first_notch))
                .read("delayMs", c.ms, 2)
                .read("copyLevel", c.copy, 2)
                .read("firstNotchHz", c.first_notch, 0)
                .from(&["Even ripple across the spectrum at the same delay for most of the programme"])
                .because(&["The same source recorded or routed twice", "A strong early reflection"])
                .fix(&["Align or mute one of the two copies"]),
        );
    }
    let low = number(&st.summary, "lowEndMonoDeltaDb");
    if low < -1.5 {
        out.push(
            new("wide-bass", Class::MeasuredAnomaly, start, end)
                .score(over(-low, 1.5), 0.9)
                .say(format!("Bass below 120 Hz loses {:.1} dB in mono", -low))
                .read("monoDeltaDb", low, 1)
                .from(&["Mono fold-down of the 20 to 120 Hz bands"])
                .because(&["Stereo widening or chorus on a bass part"])
                .fix(&["Make the bass parts mono below about 120 Hz"]),
        );
    }
    out
}
/// A band that leaves its usual place in the mix for a second or more. The
/// comparison is with the song itself, never with an ideal curve.
fn tonal(sp: &Spectrum, l: &Levels, rh: &Rhythm, fades: &[levels::Fade], s: &settings::Audio) -> Vec<Issue> {
    let n = sp.regions.rows();
    let total: Vec<f64> = (0..n).map(|i| REGIONS.iter().map(|r| power(sp.regions.get(r.0)[i] as f64)).sum()).collect();
    let loud = l.integrated;
    let active: Vec<bool> = (0..n)
        .map(|i| {
            let t = sp.regions.time(i);
            let v = l.loudness.get("shortTerm")[l.loudness.row_at(t)] as f64;
            v > loud - 12. && !fades.iter().any(|f| t >= f.start && t <= f.end + 0.5)
        })
        .collect();
    let mut out = Vec::new();
    for (name, lo, hi) in &REGIONS[1..] {
        let v = sp.regions.get(name);
        let share: Vec<f32> = {
            let p = levels::Sums::new((0..n).map(|i| power(v[i] as f64)));
            let t = levels::Sums::new(total.iter().copied());
            (0..n).map(|i| (db(p.around(i, 10)) - db(t.around(i, 10))) as f32).collect()
        };
        let own: Vec<f32> = {
            let p = levels::Sums::new((0..n).map(|i| power(v[i] as f64)));
            (0..n).map(|i| db(p.around(i, 10)) as f32).collect()
        };
        let typical = |v: &[f32]| median(&v.iter().zip(&active).filter(|x| *x.1).map(|x| *x.0).collect::<Vec<_>>());
        let (usual, height) = (typical(&share), typical(&own));
        if usual < -45. {
            continue;
        }
        // A band also gains share when another one falls silent. It has to
        // change by itself as well.
        let shift: Vec<f32> = (0..n)
            .map(|i| {
                let (a, b) = (share[i] - usual as f32, own[i] - height as f32);
                if a.signum() != b.signum() {
                    0.
                } else if a > 0. {
                    a.min(b)
                } else {
                    a.max(b)
                }
            })
            .collect();
        // A song with quiet and full passages moves by itself. Only what goes
        // beyond that movement is listed.
        let moves: Vec<f32> = (0..n).filter(|i| active[*i]).map(|i| shift[i]).collect();
        let limit = s.tonal_shift_db.max(2.5 * dsp::spread(&moves));
        let mut found = Vec::new();
        for sign in [1f64, -1.] {
            let words = match (*name, sign > 0.) {
                ("subBass" | "bass", true) => ("low-end-swell", "more low end than the rest of the song", "Sum of bass layers, or a held low note"),
                ("upperBass" | "lowMids", true) => ("mud", "a build-up in the band where mixes turn muddy", "Reverberation, pads and guitar bodies adding up"),
                ("mids", true) => ("boxy", "a forward middle that can sound boxy or nasal", "Few other parts playing, or a resonance"),
                ("upperMids", true) => ("harsh", "extra energy where hearing is most sensitive", "Bright guitar or voice peaks"),
                ("presence" | "brilliance" | "air", true) => ("bright", "more top end than the rest of the song", "Cymbals, hiss, or consonants"),
                ("presence" | "brilliance", false) => ("dull", "less top end than the rest of the song", "Parts dropping out, or a filter closing"),
                ("bass", false) => ("thin", "less bass than the rest of the song", "Bass parts resting"),
                _ => continue,
            };
            for (a, b) in join(runs((0..n).map(|i| active[i] && sign * shift[i] as f64 > limit)), 10, 20) {
                let (p, q) = (sp.regions.time(a), sp.regions.time(b));
                let size = median(&shift[a..b]);
                let section = rh.sections.iter().find(|x| (x.start..x.end).contains(&((p + q) / 2.)));
                // A whole section with another colour is an arrangement.
                let whole = section.is_some_and(|x| q - p > 0.6 * (x.end - x.start));
                found.push(
                    Issue::new(words.0, Domain::Sound, Class::ArtisticIssue, p, q)
                        .score(over(size.abs(), limit) * lasting(q - p) * if whole { 0.6 } else { 0.9 }, if whole { 0.3 } else { 0.45 })
                        .say(format!(
                            "{lo:.0} to {hi:.0} Hz sits {:.1} dB {} its usual share for {:.1} s: {}",
                            size.abs(),
                            if size > 0. { "above" } else { "below" },
                            q - p,
                            words.1
                        ))
                        .note("band", json!(name))
                        .read("shiftDb", size, 1)
                        .read("limitDb", limit, 1)
                        .read("usualShareDb", usual, 1)
                        .note("section", json!(section.map(|x| x.label.clone())))
                        .note("fillsSection", json!(whole))
                        .from(&["Level of the band and its share of the mix, one-second windows, against the song's own median. The smaller change counts"])
                        .because(&[words.2, "A deliberate change of arrangement"])
                        .fix(&["Find the part responsible in the stems before equalising the mix"]),
                );
            }
        }
        out.extend(gather(found, 4));
    }
    out
}

pub fn balance(b: &Balance, ip: &Interplay, certain: f64, s: &settings::Balance) -> Vec<Issue> {
    let new = |category: &str, class: Class, a: f64, c: f64| Issue::new(category, Domain::Balance, class, a, c);
    let mut out = Vec::new();
    // How well the stems rebuild the mix limits every claim made here.
    let sure = |base: f64| base * (0.4 + 0.6 * certain.clamp(0., 1.));
    if let Some(lead) = b.lead {
        let clear = dsp::smooth(&b.clarity.columns[lead].values.iter().map(|v| if v.is_finite() { *v } else { 1. }).collect::<Vec<_>>(), 3);
        let level = &b.level.columns[lead].values;
        let loud = dsp::percentile(level, 0.9);
        let sings: Vec<bool> = level.iter().map(|v| *v as f64 > loud - 18.).collect();
        let mut found = Vec::new();
        let heard: Vec<f32> = (0..clear.len()).filter(|i| sings[*i]).map(|i| clear[i]).collect();
        let song = median(&heard);
        // A lead that is covered all the time is one finding about the balance.
        // Single places count when they fall well below the song's own usual.
        if song < s.lead_audibility && heard.len() > 60 {
            let mut who: Vec<(f64, usize)> = (0..b.names.len())
                .filter(|i| *i != lead)
                .map(|i| (dsp::mean(&(0..clear.len()).filter(|t| sings[*t]).map(|t| b.cover.columns[i].values[t]).collect::<Vec<_>>()), i))
                .filter(|w| w.0 > 0.03)
                .collect();
            who.sort_by(|a, c| c.0.total_cmp(&a.0));
            let first = sings.iter().position(|v| *v).unwrap_or(0);
            let last = sings.iter().rposition(|v| *v).unwrap_or(0);
            // The eight seconds that show it best: much singing, little of it clear.
            let hidden = levels::Sums::new((0..clear.len()).map(|i| if sings[i] { 1. - clear[i] as f64 } else { 0. }));
            let shown = (first..=last).max_by(|x, y| hidden.around(*x, 80).total_cmp(&hidden.around(*y, 80))).unwrap_or(first);
            out.push(
                new("lead-covered-throughout", Class::ArtisticIssue, b.clarity.time(first), b.clarity.time(last))
                    .at(b.clarity.time(shown))
                    .score(over(1. - song, 1. - s.lead_audibility) + 0.05, sure(0.75))
                    .say(format!(
                        "Over the whole song only {:.0}% of the lead's word-carrying range stands clear of the other parts{}",
                        song * 100.,
                        who.first().map_or(String::new(), |w| format!(". {} covers the most", b.names[w.1]))
                    ))
                    .read("medianShareHeard", song, 2)
                    .read("lowestTenth", dsp::percentile(&heard, 0.1), 2)
                    .note("coveredBy", json!(who.iter().take(5).map(|w| json!({"part": b.names[w.1], "share": dsp::r(w.0, 2)})).collect::<Vec<_>>()))
                    .tracks(std::iter::once(b.names[lead].clone()).chain(who.iter().take(3).map(|w| b.names[w.1].clone())))
                    .from(&["Loudness in 40 hearing bands with spreading, weighted by speech importance (ANSI S3.5), while the lead sings"])
                    .because(&["A spacious mix that places the voice inside its reverberation", "Long effect returns between 500 Hz and 4 kHz"])
                    .fix(&[
                        "If words should be clearer, duck the covering returns by 2 to 3 dB between 1 and 4 kHz while the lead sings",
                        "Keep it if the distant voice is the aim",
                    ]),
            );
        }
        let limit = s.lead_audibility.min(0.6 * song);
        for (x, y) in join(runs((0..clear.len()).map(|i| sings[i] && (clear[i] as f64) < limit)), 3, (s.lead_seconds * 20.) as usize) {
            let (p, q) = (b.clarity.time(x), b.clarity.time(y));
            let heard = median(&clear[x..y]);
            let mut who: Vec<(f64, usize)> =
                (0..b.names.len()).filter(|i| *i != lead).map(|i| (dsp::mean(&b.cover.columns[i].values[x..y]), i)).filter(|w| w.0.is_finite()).collect();
            who.sort_by(|a, c| c.0.total_cmp(&a.0));
            let top = who.first().map(|w| w.1);
            // The voice band where the strongest cover sits.
            let band = top.map(|t| {
                (3..8)
                    .max_by(|g, h| {
                        let lead_of = |g: usize, i: usize| (x..y).map(|r| power(b.bands.columns[i * GROUPS.len() + g].values[r] as f64)).sum::<f64>();
                        (db(lead_of(*g, t)) - db(lead_of(*g, lead))).total_cmp(&(db(lead_of(*h, t)) - db(lead_of(*h, lead))))
                    })
                    .unwrap()
            });
            let names: Vec<String> = who.iter().take(3).filter(|w| w.0 > 0.05).map(|w| b.names[w.1].clone()).collect();
            let dip = match (names.first(), band) {
                (Some(n), Some(g)) => format!("Or dip {n} by 2 to 3 dB at {} while the lead sings", super::spectrum::figures(&GROUPS[g])),
                _ => "Or dip the covering part while the lead sings".to_string(),
            };
            found.push(
                new("lead-covered", Class::ArtisticIssue, p, q)
                    .at(b.clarity.time((x..y).min_by(|i, j| clear[*i].total_cmp(&clear[*j])).unwrap()))
                    .score((0.3 + 0.5 * (1. - heard / limit).max(0.)) * lasting(q - p) + 0.1, sure(0.75))
                    .say(format!(
                        "Only {:.0}% of the lead's word-carrying range stands clear of the other parts for {:.1} s{}",
                        heard * 100.,
                        q - p,
                        names.first().map_or(String::new(), |n| format!(", covered mostly by {n}"))
                    ))
                    .read("shareHeard", heard, 2)
                    .read("usualInThisSong", song, 2)
                    .note("coveredBy", json!(who.iter().take(4).map(|w| json!({"part": b.names[w.1], "share": dsp::r(w.0, 2)})).collect::<Vec<_>>()))
                    .note("mainBand", json!(band.map(|g| GROUPS[g].0)))
                    .tracks(std::iter::once(b.names[lead].clone()).chain(names.clone()))
                    .from(&["Loudness in 40 hearing bands with spreading, weighted by speech importance (ANSI S3.5)"])
                    .because(&["Another part plays in the same range", "The lead drops in level at the end of a phrase"])
                    .fix(&["Ride the lead up 1 to 2 dB here", &dip]),
            );
        }
        out.extend(gather(found, 10));
    }
    let mut rival: Vec<Issue> = b
        .pairs
        .iter()
        // Reverberation and pads fill the same space by design. A pair counts
        // when at least one of them plays a tune, a rhythm or words.
        .filter(|p| {
            p.seconds > 3.
                && p.overlap > 0.4
                && ![p.a, p.b].iter().all(|i| b.wet[*i] || b.roles[*i].contains("pad"))
                && ![p.a, p.b].iter().any(|i| b.roles[*i] == "texture")
        })
        .map(|p| {
            let with_lead = b.lead.is_some_and(|l| l == p.a || l == p.b);
            // Two parts with one job usually double each other on purpose.
            let family = b.roles[p.a] == b.roles[p.b];
            // Two loudspeakers tell parts on different sides apart, one does not.
            let wide = p.apart > 0.2;
            new("shared-range", Class::ArtisticIssue, p.worst, p.worst + 1.)
                .score(
                    // Parts of a full arrangement usually share up to a half.
                    over(p.overlap, 0.5)
                        * if with_lead {
                            1.
                        } else if family {
                            0.6
                        } else {
                            0.8
                        }
                        * (1. - 1.2 * p.apart).max(0.5),
                    sure(0.65),
                )
                .say(format!(
                    "{} and {} share {:.0}% of their loudness while both play, mostly around {:.0} Hz{}",
                    b.names[p.a],
                    b.names[p.b],
                    p.overlap * 100.,
                    p.hz,
                    if wide { ". They sit on different sides, which keeps them apart except in mono" } else { "" }
                ))
                .read("apartInStereo", p.apart, 2)
                .read("sharedLoudness", p.overlap, 2)
                .read("worstSecond", p.worst_overlap, 2)
                .read("hz", p.hz, 0)
                .read("secondsTogether", p.seconds, 1)
                .tracks([b.names[p.a].clone(), b.names[p.b].clone()])
                .from(&["Loudness both parts hold in the same hearing bands at the same time"])
                .because(&["Same register", "One part doubles the other on purpose"])
                .fix(&[
                    "Decide which part leads in this range, then thin the other there, for example with carve",
                    "Pan them to different sides, or move one to another octave",
                ])
        })
        .collect();
    rival.sort_by(|a, c| c.score.total_cmp(&a.score));
    rival.truncate(5);
    out.extend(rival);
    if let Some(v) = b.low_sum.columns.first().map(|c| &c.values) {
        for (x, y) in join(runs(v.iter().map(|d| (*d as f64) < -2.5)), 0, 1) {
            let (p, q) = (b.low_sum.time(x), b.low_sum.time(y));
            let size = -v[x..y].iter().copied().fold(0f32, f32::min) as f64;
            out.push(
                new("bass-cancellation", Class::MeasuredAnomaly, p, q)
                    .score(over(size, 3.) * lasting(q - p), sure(0.7))
                    .say(format!("The low parts together are {size:.1} dB weaker than their separate levels add up to. They partly cancel"))
                    .read("lossDb", size, 1)
                    .from(&["Sum of the low parts against the sum of their powers, two-second windows"])
                    .because(&["Two bass layers on the same note with opposite phase"])
                    .fix(&["Flip or shift one layer by a few ms, or keep one layer below 100 Hz"]),
            );
        }
    }
    for k in &ip.covered_kicks {
        out.push(
            new("kick-covered", Class::ArtisticIssue, k.start, k.end)
                .score(over(-k.size, s.contest_db) * lasting(k.end - k.start), sure(0.6))
                .say(format!("The bass is {:.1} dB stronger than {} during its hits for {:.1} s", -k.size, k.parts[0], k.end - k.start))
                .read("kickOverBassDb", k.size, 1)
                .tracks(k.parts.clone())
                .from(&["35 to 130 Hz energy in the first 80 ms of every hit"])
                .because(&["Bass notes start with the bass drum", "The arrangement gives the low end to the bass"])
                .fix(&["Decide which one leads. A short dip in the bass on each hit keeps both"]),
        );
    }
    for f in ip.flams.iter().filter(|f| f.share > 0.3) {
        let (at, gap) = f.worst.first().copied().unwrap_or_default();
        let (first, second) = (at + gap.min(0.) / 1000., at + gap.max(0.) / 1000.);
        let (late, early) = if f.median >= 0. { (&f.b, &f.a) } else { (&f.a, &f.b) };
        let usual = f.median.abs();
        let words = if usual < 5. {
            format!("The attacks of {early} and {late} agree on average")
        } else {
            format!("The attacks of {late} usually fall {usual:.0} ms after those of {early}")
        };
        let mut fix = Vec::new();
        if usual >= 5. && f.rest < 0.8 * f.share {
            fix.push(format!("Move {late} {usual:.0} ms earlier. That alone would leave {:.0}% apart instead of {:.0}%", f.rest * 100., f.share * 100.));
        }
        if fix.is_empty() || f.rest > 0.15 {
            fix.push("What varies from hit to hit needs the attacks of the live part as a guide. Or lower one of the two".into());
        }
        out.push(
            new("percussion-flam", Class::ArtisticIssue, first - 0.05, second + 0.1)
                .at(0.5 * (first + second))
                .score(over(f.share, 0.35), sure(0.6))
                .say(format!(
                    "{words}. In {:.0}% of {} shared attacks they lie {:.0} ms or more apart and can be heard as two. At {} it is {:.0} ms",
                    f.share * 100.,
                    f.pairs,
                    s.flam_ms[0],
                    super::query::when(first, first),
                    gap.abs()
                ))
                .read("shareApart", f.share, 2)
                .read("shareAfterMoving", f.rest, 2)
                .note("later", json!(late))
                .read("usualMs", usual, 1)
                .read("hereMs", gap.abs(), 1)
                .read("spreadMs", f.spread, 1)
                .tracks([f.a.clone(), f.b.clone()])
                .from(&["Distance between paired attacks of the two parts"])
                .because(&["Live playing against a programmed grid", "A stem placed with a small offset"])
                .fix(&fix.iter().map(String::as_str).collect::<Vec<_>>())
                .also(f.worst.iter().map(|w| [w.0 - 0.05, w.0 + 0.1])),
        );
    }
    let mut leads: Vec<Issue> = Vec::new();
    for l in &ip.second_leads {
        leads.push(
            new("second-lead", Class::ArtisticIssue, l.start, l.end)
                .score(over(l.size + s.double_lead_db + 2., 3.) * lasting(l.end - l.start), sure(0.65))
                .say(format!("{} is as strong as {} for {:.1} s ({:+.1} dB), so it reads as a second lead", l.parts[0], l.parts[1], l.end - l.start, l.size))
                .read("againstLeadDb", l.size, 1)
                .tracks(l.parts.clone())
                .from(&["250 Hz to 4 kHz level of both voices while they sing together"])
                .because(&["The backing voice was raised for this phrase", "The lead sings softly here"])
                .fix(&["Lower the backing voice until it sits 4 to 8 dB under the lead, unless a duet is intended"]),
        );
    }
    out.extend(gather(leads, 6));
    let mut washed: Vec<Issue> = Vec::new();
    for w in &ip.washed {
        washed.push(
            new("reverb-over-words", Class::ArtisticIssue, w.start, w.end)
                .score(over(w.size + s.reverb_db + 3., 3.), sure(0.65))
                .say(format!(
                    "As the next phrase begins, the reverberation in the air is {:.1} dB {} than its first words. Most of it is {}",
                    w.size.abs(),
                    if w.size > 0. { "louder" } else { "quieter" },
                    w.parts[0]
                ))
                .read("tailAgainstWordsDb", w.size, 1)
                .tracks(w.parts.clone())
                .from(&["All effect returns just before the phrase against the strongest quarter second in the lead's first half second, 500 Hz to 4 kHz"])
                .because(&["Long decay", "A soft phrase start after a loud ending"])
                .fix(&["Duck the return 3 to 6 dB as the phrase begins, or shorten its decay above 500 Hz"]),
        );
    }
    out.extend(gather(washed, 6));
    let mut piles: Vec<Issue> = Vec::new();
    for (group, p) in &ip.pileups {
        piles.push(
            new("pile-up", Class::ArtisticIssue, p.start, p.end)
                .score(over(p.size, 4.) * lasting(p.end - p.start), sure(0.6))
                .say(format!(
                    "Parts of similar strength crowd {} for {:.1} s, {:.1} at a time: {}",
                    super::balance::GROUPS.iter().find(|g| g.0 == group).map_or(group.clone(), super::spectrum::figures),
                    p.end - p.start,
                    p.size,
                    p.parts.join(", ")
                ))
                .note("band", json!(group))
                .read("averageParts", p.size, 1)
                .tracks(p.parts.clone())
                .from(&["Parts within 6 dB of the strongest one in the band"])
                .because(&["Full arrangement with several sustained parts"])
                .fix(&["Choose one part to own this band and lower the others there by 2 to 3 dB"]),
        );
    }
    out.extend(gather(piles, 5));
    let empty = ip.unled.iter().map(|u| {
        new("no-part-forward", Class::ArtisticIssue, u.start, u.end)
            .score(0.3 * lasting(u.end - u.start), sure(0.5))
            .say(format!("No part stands forward for {:.0} s. The strongest holds {:.0}% of the loudness", u.end - u.start, u.size * 100.))
            .read("largestShare", u.size, 2)
            .from(&["Share of loudness per part"])
            .because(&["A deliberate wash of sound", "Every part held at a similar level"])
            .fix(&["If the passage feels aimless, let one part lead by 2 to 3 dB"])
    });
    out.extend(gather(empty.collect(), 3));
    out.extend(coloured(b, certain));
    out
}

/// `source` is what the voice was measured on. A full mix lowers confidence.
/// `original` is the recording this voice was made from, `takes` are other
/// voices that sing the same song.
pub fn voice(name: &str, v: &Voice, original: Option<&Voice>, takes: &[&Voice], isolated: bool, s: &settings::Voice) -> Vec<Issue> {
    let new = |category: &str, class: Class, a: f64, c: f64| Issue::new(category, Domain::Voice, class, a, c).tracks([name]);
    let sure = |base: f64| if isolated { base } else { base * 0.4 };
    let mut out = Vec::new();
    let pick = |k: Sound| v.events.iter().filter(move |e| e.kind == k);
    let hiss = pick(Sound::Sibilant).filter(|e| e.size > s.sibilance_db).map(|e| {
        new("sibilance", Class::ArtisticIssue, e.start, e.end)
            .score(over(e.size, s.sibilance_db) * 0.8, sure(0.7))
            .say(format!("A hard s or t stands {:.0} dB above the voice's own typical hiss", e.size))
            .read("aboveTypicalDb", e.size, 1)
            .from(&["5 to 9 kHz energy of the isolated voice"])
            .because(&["Consonant close to the microphone", "High-frequency boost after de-essing"])
            .fix(&["De-ess this consonant only"])
    });
    out.extend(gather(hiss.collect(), 4));
    let pops = pick(Sound::Pop).map(|e| {
        new("plosive", Class::MeasuredAnomaly, e.start, e.end)
            .score(over(e.size, 9.) * 0.8, sure(0.7))
            .say(format!("Breath blast on a p or b, {:.0} dB of low rumble", e.size))
            .read("rumbleDb", e.size, 1)
            .from(&["Energy below 80 Hz that rises without a pitch"])
            .because(&["No pop shield", "Handling noise"])
            .fix(&["High-pass this syllable at about 100 Hz"])
    });
    out.extend(gather(pops.collect(), 4));
    // The pitch of a full mix leaps from part to part.
    let jumps = super::voice::cuts(v, original, takes).into_iter().filter(|_| isolated).map(|(e, proven)| {
        new("pitch-jump", Class::MeasuredAnomaly, e.start - 0.05, e.end + 0.05)
            .score(over(e.size.abs(), 5.) * 0.7, if proven { 0.7 } else { 0.45 })
            .say(format!(
                "The pitch leaps {:.1} semitones {} within {:.0} ms and holds the new note, without a slide or a stop",
                e.size.abs(),
                if e.size > 0. { "up" } else { "down" },
                (e.end - e.start) * 1000.
            ))
            .read("semitones", e.size, 1)
            .from(&[
                "Pitch track of the isolated voice, 10 ms steps",
                if proven { "The original recording makes no such leap here" } else { "The vowel runs on through the leap" },
            ])
            .because(&["A splice between takes", if proven { "Pitch correction that chose another note" } else { "Register break or yodel" }])
            .fix(&["Listen to the excerpt. Only a splice needs repair"])
    });
    out.extend(gather(jumps.collect(), 4));
    // Only notes that hold still can be out of tune. A slide passes every pitch.
    let off =
        v.notes.iter().filter(|n| isolated && n.cents.abs() > 35. && n.end - n.start > 0.3 && n.vibrato_cents < 40. && n.drift.abs() < 30. && n.spread < 20.).map(|n| {
            let next = dsp::note_name(n.midi + if n.cents > 0. { 1 } else { -1 });
            new("off-pitch", Class::ArtisticIssue, n.start, n.end)
                .score(over(n.cents.abs(), 35.) * lasting((n.end - n.start) * 2.), sure(0.6))
                .say(if n.cents.abs() > 42. {
                    format!("A held note lies halfway between {} and {next}, {:.0} cents from the nearer", dsp::note_name(n.midi), n.cents.abs())
                } else {
                    format!("A held {} sits {:.0} cents {}", dsp::note_name(n.midi), n.cents.abs(), if n.cents > 0. { "sharp" } else { "flat" })
                })
                .read("cents", n.cents, 0)
                .read("spreadCents", n.spread, 0)
                .read("hz", n.hz, 1)
                .note("note", json!(dsp::note_name(n.midi)))
                .from(&["Median pitch of the note against the song's own tuning"])
                .because(&["Expressive intonation or a blue note", "A note between two scale steps", "Drift at the end of a breath"])
                .fix(&["Leave it if it sounds expressive. A correction of half the error is less audible than a full one"])
        });
    out.extend(gather(off.collect(), 5));
    let reading = v.summary["pitchCorrection"]["reading"].as_str().unwrap_or("");
    if isolated && reading.starts_with("strong") {
        out.push(
            new("hard-tuning", Class::ArtisticIssue, v.phrases.first().map_or(0., |p| p.start), v.phrases.last().map_or(0., |p| p.end))
                .score(0.5, sure(0.6))
                .say("Notes lock exactly to the scale and hold still, as with fast pitch correction")
                .note("pitchCorrection", v.summary["pitchCorrection"].clone())
                .from(&["Share of time the pitch stays level and exactly on a scale step"])
                .because(&["Pitch correction with a fast response", "A synthetic voice"])
                .fix(&["Use a slower response or a lower strength if a natural voice is wanted"]),
        );
    }
    out
}
/// `versions` is the trace of one voice, `phrases` those of its original.
pub fn traced(name: &str, t: &Trace, phrases: &[Phrase]) -> Vec<Issue> {
    let mut out = Vec::new();
    for c in &t.causes {
        let of = |i: &usize| phrases.get(*i).map(|p| [p.start, p.end]);
        let places: Vec<[f64; 2]> = c.phrases.iter().filter_map(of).collect();
        // Only the phrases that were compared can carry the finding.
        let seen: Vec<[f64; 2]> = t.stages.iter().filter(|s| s.name == c.stage).flat_map(|s| s.changes.iter().filter_map(|x| of(&x.phrase))).collect();
        let (a, b) = places.first().map_or_else(|| (seen.first().map_or(0., |p| p[0]), seen.last().map_or(0., |p| p[1])), |p| (p[0], p[1]));
        let (class, base) = if c.name.starts_with("accompaniment") { (Class::ArtisticIssue, 0.45) } else { (Class::MeasuredAnomaly, 0.6) };
        let action = match c.name {
            n if n.starts_with("consonants") => "Restore 4 to 9 kHz on the voice, or ease the de-esser and any high cut after this version",
            n if n.starts_with("syllables") => "Lower the reverberation and doubles between 1 and 4 kHz, or duck them while words are sung",
            n if n.starts_with("a second copy") => "Align the copy with the lead by the measured delay, or lower it by at least 8 dB",
            n if n.starts_with("vocal resonances") => "Shift pitch with formant preservation, or go back to the version before the shift",
            n if n.starts_with("pitch") => "Reduce the strength of pitch correction in this version",
            n if n.starts_with("voice became") => "Go back one version. Denoising, separation or saturation added roughness",
            _ => "Make room for the voice in the accompaniment before changing the voice itself",
        };
        out.push(
            Issue::new("voice-change", Domain::Voice, class, a, b)
                .score(0.3 + 0.2 * c.strength.max(0.1).log2(), base)
                .say(format!("{name}: {}. From \"{}\" on, {}", c.name, c.stage, c.words()))
                .note("cause", json!(c.name))
                .note("entersAt", json!(c.stage))
                .read("size", c.size, 2)
                .note("unit", json!(c.unit))
                .read("timesNoticeable", c.strength, 2)
                .tracks([c.stage.clone()])
                .from(&["Phrase-by-phrase comparison of every version with the original recording"])
                .because(&["Processing between the previous version and this one"])
                .fix(&[action])
                .also(places),
        );
    }
    out
}
pub fn layered(lead: &str, list: &[Layer], s: &settings::Voice) -> Vec<Issue> {
    let mut late = Vec::new();
    let mut sour = Vec::new();
    let mut tails = Vec::new();
    let mut entries = Vec::new();
    for l in list {
        let heard = if l.level.is_finite() { (1. + (l.level + 4.) / 20.).clamp(0.15, 1.) } else { 0.6 };
        if l.level < trace::FELT_DB {
            continue;
        }
        let new = |c: &str| Issue::new(c, Domain::Voice, Class::MeasuredAnomaly, l.start, l.end).tracks([l.voice.clone(), lead.to_string()]);
        if l.lag_ms.abs() > s.double_ms && l.agreement > 0.35 {
            late.push(
                new("double-timing")
                    .score(over(l.lag_ms.abs(), s.double_ms) * heard, (0.4 + 0.5 * l.agreement).min(0.85))
                    .say(format!("{} sings {:.0} ms {} the lead in this phrase", l.voice, l.lag_ms.abs(), if l.lag_ms > 0. { "after" } else { "before" }))
                    .read("lagMs", l.lag_ms, 0)
                    .read("agreement", l.agreement, 2)
                    .read("againstLeadDb", l.level, 1)
                    .from(&["Rise and fall of syllable level in both voices"])
                    .because(&["Natural difference between takes", "The take was placed by its first word only"])
                    .fix(&["Move this phrase by the measured time, keeping 10 to 20 ms of natural spread"]),
            );
        }
        // The interval has to hold still before it can be called wrong.
        if l.cents.abs() > s.double_cents && l.shared > 0.3 && l.steady < 30. {
            sour.push(
                new("double-pitch")
                    .score(over(l.cents.abs(), s.double_cents) * heard, 0.6)
                    .say(format!("{} is {:.0} cents {} the nearest interval to the lead", l.voice, l.cents.abs(), if l.cents > 0. { "above" } else { "below" }))
                    .read("cents", l.cents, 0)
                    .note("intervalSemitones", json!(l.interval))
                    .read("steadyWithinCents", l.steady, 0)
                    .read("againstLeadDb", l.level, 1)
                    .from(&["Pitch ratio of both voices while both are voiced"])
                    .because(&["Natural intonation in one of the takes", "Different notes, so the interval is not steady"])
                    .fix(&["Correct the backing voice by about half the difference"]),
            );
        }
        // A harmony has its own phrasing. Only a voice on the lead's notes is
        // expected to begin and end with it.
        let double = l.interval % 12 == 0;
        // A phrase that is shifted as a whole is listed above.
        if double && l.start_gap_ms.abs() > trace::ENTRANCE_MS && !(l.lag_ms.abs() > s.double_ms && l.agreement > 0.35) {
            entries.push(
                new("ragged-entrance")
                    .at(l.start)
                    .score(over(l.start_gap_ms.abs(), trace::ENTRANCE_MS) * 0.8 * heard, 0.55)
                    .say(format!("{} comes in {:.0} ms {} the lead", l.voice, l.start_gap_ms.abs(), if l.start_gap_ms > 0. { "after" } else { "before" }))
                    .read("startGapMs", l.start_gap_ms, 0)
                    .read("againstLeadDb", l.level, 1)
                    .from(&["The moment each voice rises to 18 dB below its own level in the phrase"])
                    .because(&["A breath or a pick-up note in one take", "Phrasing that differs between the takes"])
                    .fix(&["Trim or move the first syllable of the backing voice, unless the early or late entrance is intended"]),
            );
        }
        if double && l.end_gap_ms.abs() > trace::ENDING_MS {
            tails.push(
                new("ragged-ending")
                    .at(l.end)
                    .score(over(l.end_gap_ms.abs(), trace::ENDING_MS) * 0.8 * heard, 0.55)
                    .say(format!("{} lets go {:.0} ms {} the lead", l.voice, l.end_gap_ms.abs(), if l.end_gap_ms > 0. { "after" } else { "before" }))
                    .read("endGapMs", l.end_gap_ms, 0)
                    .read("againstLeadDb", l.level, 1)
                    .from(&["The moment each voice falls 18 dB below its own level in the phrase"])
                    .because(&["Different breath lengths", "A tail left on purpose"])
                    .fix(&["Shorten the longer one with a fade, unless the hang is intended"]),
            );
        }
    }
    let mut out = gather(late, 5);
    out.extend(gather(sour, 5));
    out.extend(gather(entries, 4));
    out.extend(gather(tails, 4));
    out
}

/// Findings that need the whole recording: too little contrast, or a long
/// stretch without change.
pub fn shape(l: &Table, sections: &[super::rhythm::Section], range: f64, s: &Settings) -> Vec<Issue> {
    let _ = s;
    let mut out = Vec::new();
    let end = l.time(l.rows());
    if range < 4. && end > 60. {
        out.push(
            Issue::new("little-contrast", Domain::Sound, Class::ArtisticIssue, l.start, end)
                .score(over(4. - range, 1.5) * 0.7, 0.6)
                .say(format!("Loudness varies by only {range:.1} LU across the song, so quiet and full sections sound equally loud"))
                .read("loudnessRangeLu", range, 1)
                .note("sections", json!(sections.len()))
                .from(&["Loudness range after EBU Tech 3342"])
                .because(&["Limiting", "An arrangement with constant density"])
                .fix(&["If the song should grow, lower the opening by 1 to 2 LU instead of raising the ending"]),
        );
    }
    out
}

/// Parts that play notes in two tunings. A tuning away from 440 Hz that all
/// parts share is no fault.
pub fn tuned(list: &[super::engine::Tuned], start: f64, end: f64) -> Vec<Issue> {
    let mut sure: Vec<_> = list.iter().filter(|t| t.agreement > 0.4).collect();
    if sure.len() < 2 {
        return Vec::new();
    }
    // Tuning repeats every semitone, so measure from the clearest part.
    let base = sure.iter().max_by(|a, b| a.agreement.total_cmp(&b.agreement)).unwrap().cents;
    let away = |t: &super::engine::Tuned| (t.cents - base + 50.).rem_euclid(100.) - 50.;
    sure.sort_by(|a, b| away(a).total_cmp(&away(b)));
    let cut = (1..sure.len()).max_by(|i, j| (away(sure[*i]) - away(sure[*i - 1])).total_cmp(&(away(sure[*j]) - away(sure[*j - 1])))).unwrap();
    let (low, high) = sure.split_at(cut);
    let middle = |v: &[&super::engine::Tuned]| median(&v.iter().map(|t| away(t) as f32).collect::<Vec<_>>());
    let apart = middle(high) - middle(low);
    if apart < 8. {
        return Vec::new();
    }
    let names = |v: &[&super::engine::Tuned]| v.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    let a4 = |v: &[&super::engine::Tuned]| median(&v.iter().map(|t| t.a4 as f32).collect::<Vec<_>>());
    let weakest = sure.iter().map(|t| t.agreement).fold(1., f64::min);
    vec![
        Issue::new("two-tunings", Domain::Balance, Class::MeasuredAnomaly, start, end)
            .score(over(apart, 12.), 0.3 + 0.6 * weakest)
            .say(format!(
                "The parts are tuned {apart:.0} cents apart: {} at A4 = {:.1} Hz, {} at {:.1} Hz",
                names(high).join(", "),
                a4(high),
                names(low).join(", "),
                a4(low)
            ))
            .read("centsApart", apart, 1)
            .note("higher", json!({"parts": names(high), "a4": dsp::r(a4(high), 1)}))
            .note("lower", json!({"parts": names(low), "a4": dsp::r(a4(low), 1)}))
            .tracks(names(if low.len() < high.len() { low } else { high }))
            .from(&["Position of all partials between 100 Hz and 2 kHz against the semitone grid, part by part"])
            .because(&["Synthetic parts made at 440 Hz against a live instrument tuned by ear", "Speed change of one part"])
            .fix(&["Make the synthetic parts at the tuning of the live ones. Below about 10 cents this is heard as slow beating rather than as a wrong note"]),
    ]
}
/// A part whose own balance leaves its usual colour while it can be heard.
fn coloured(b: &Balance, certain: f64) -> Vec<Issue> {
    let mut out = Vec::new();
    for i in (0..b.names.len()).filter(|i| !b.wet[*i] && !["drum", "percussion", "kick"].iter().any(|w| b.roles[*i].contains(w))) {
        let band = |part: usize, g: usize, t: usize| power(b.bands.columns[part * GROUPS.len() + g].values[t] as f64);
        let rows = b.level.rows();
        let all = levels::Sums::new((0..rows).map(|t| (0..GROUPS.len()).map(|g| band(i, g, t)).sum()));
        let level: Vec<f32> = (0..rows).map(|t| db(all.around(t, 8)) as f32).collect();
        let loud = dsp::percentile(&level, 0.9);
        let heard: Vec<bool> = level.iter().map(|v| *v as f64 > (loud - 14.).max(-55.)).collect();
        if heard.iter().filter(|h| **h).count() < 60 {
            continue;
        }
        let low = b.roles[i].contains("bass");
        let kinds = [
            (
                "part-harsh",
                6..8usize,
                "2 to 8 kHz",
                "Hard picking, a bright note or a loud consonant",
                "Use a dynamic cut on this part between 2 and 5 kHz, only in this passage",
                !low,
            ),
            (
                "part-boomy",
                1..3,
                "60 to 250 Hz",
                "A body or room resonance on this note, or singing close to the microphone",
                "Use a dynamic cut on this part at the resonance, only in this passage",
                !low && !b.roles[i].contains("pad"),
            ),
        ];
        for (name, groups, words, cause, action, wanted) in kinds {
            if !wanted {
                continue;
            }
            let own = levels::Sums::new((0..rows).map(|t| groups.clone().map(|g| band(i, g, t)).sum()));
            let share: Vec<f32> = (0..rows).map(|t| (db(own.around(t, 8)) - db(all.around(t, 8))) as f32).collect();
            let known: Vec<f32> = (0..rows).filter(|t| heard[*t]).map(|t| share[t]).collect();
            let (usual, limit) = (median(&known), (2.5 * dsp::spread(&known)).max(6.));
            let mut found = Vec::new();
            for (x, y) in join(runs((0..rows).map(|t| heard[t] && share[t] as f64 > usual + limit)), 6, 8) {
                let size = median(&share[x..y]) - usual;
                // It matters when this part is what is heard in the band.
                let level = |p: usize| (x..y).map(|t| groups.clone().map(|g| band(p, g, t)).sum::<f64>()).sum::<f64>();
                let all: f64 = (0..b.names.len()).map(level).sum();
                let holds = level(i) / all.max(1e-20);
                if holds < 0.25 {
                    continue;
                }
                let (p, q) = (b.level.time(x), b.level.time(y));
                found.push(
                    Issue::new(name, Domain::Balance, Class::ArtisticIssue, p, q)
                        .score(over(size, limit) * lasting(q - p) * (0.5 + 0.5 * holds), 0.6 * (0.4 + 0.6 * certain.clamp(0., 1.)))
                        .say(format!("{}: {words} stands {size:.1} dB above this part's own usual balance for {:.1} s", b.names[i], q - p))
                        .read("shiftDb", size, 1)
                        .read("limitDb", limit, 1)
                        .read("shareOfTheBandInTheMix", holds, 2)
                        .tracks([b.names[i].clone()])
                        .from(&["Band levels of the stem at its level in the mix, against its own median"])
                        .because(&[cause])
                        .fix(&[action]),
                );
            }
            out.extend(gather(found, 3));
        }
    }
    out
}

/// Stems whose stated position does not match the mix.
pub fn misplaced(places: &[super::engine::Place], parts: &[std::sync::Arc<super::clock::Placed>], seconds: f64) -> Vec<Issue> {
    let drifting = places.iter().zip(parts).filter_map(|(p, q)| {
        let a = p.seen.as_ref().filter(|a| a.agreement > 0.6 && a.windows >= 6)?;
        let total = a.drift_ms_per_minute * seconds / 60.;
        (total.abs() > 5.).then(|| {
            Issue::new("stem-drift", Domain::Balance, Class::MeasuredAnomaly, 0., seconds)
                .score(over(total.abs(), 20.).min(0.6), 0.7)
                .say(format!(
                    "{} runs {:.3}% {} than the mix, {:.0} ms over its length",
                    q.stem.name,
                    a.drift_ms_per_minute.abs() / 600.,
                    if total > 0. { "faster" } else { "slower" },
                    total.abs()
                ))
                .read("driftMsPerMinute", a.drift_ms_per_minute, 2)
                .tracks([q.stem.name.clone()])
                .from(&["Phase correlation of the stem with the mix in windows across the song"])
                .because(&["Two recorders without a common clock", "A sample rate that was read wrongly"])
                .fix(&["Resample the stem by the measured ratio"])
        })
    });
    places
        .iter()
        .zip(parts)
        .filter(|(p, _)| p.shift_ms.abs() > 1.)
        .map(|(p, q)| {
            Issue::new("stem-position", Domain::Balance, Class::MeasuredAnomaly, 0., q.pcm.seconds().min(1.))
                .score(over(p.shift_ms.abs(), 5.).min(0.35), 0.6)
                .say(format!("{} was placed {:.1} ms {} where it sounds in the mix", q.stem.name, p.shift_ms.abs(), if p.shift_ms > 0. { "before" } else { "after" }))
                .read("lagMs", p.shift_ms, 2)
                .tracks([q.stem.name.clone()])
                .from(&["Phase correlation of the stem with the mix in windows across the song"])
                .because(&["A wrong start time for the stem", "The stem was moved after it was exported"])
                .fix(&["Correct where the stem starts. The mix itself is not affected"])
        })
        .chain(drifting)
        .collect()
}
/// Name the parts behind a tone that was only measured on the finished mix.
pub fn blame(list: &mut [Issue], bands: &Table, stems: &serde_json::Value) {
    let role = |part: &str| stems["names"].as_array().into_iter().flatten().position(|n| n == part).and_then(|k| stems["roles"][k].as_str()).unwrap_or("");
    for i in list.iter_mut().filter(|i| i.domain == Domain::Sound && i.affected_tracks.is_empty()) {
        let Some((lo, hi)) = super::trial::range(i) else { continue };
        if i.category == "narrow-tone" {
            continue;
        }
        let held = super::balance::holders(bands, lo, hi, i.start_seconds, i.end_seconds);
        let main: Vec<_> = held.iter().filter(|h| h.share > 0.12).take(3).collect();
        let Some(first) = main.first() else { continue };
        i.measurement.insert(
            "heldBy".into(),
            json!(main.iter().map(|h| json!({"part": h.name, "share": dsp::r(h.share, 2), "againstItsUsualDb": dsp::r(h.change, 1)})).collect::<Vec<_>>()),
        );
        i.affected_tracks = main.iter().map(|h| h.name.clone()).collect();
        // Whoever moved with the band is the likely reason for a local change.
        let shift = i.measurement.get("shiftDb").and_then(serde_json::Value::as_f64);
        let moved = shift.and_then(|s| {
            held.iter().filter(|h| h.share > 0.12 && h.change * s.signum() > 2.).max_by(|a, b| (a.change.abs() * a.share).total_cmp(&(b.change.abs() * b.share)))
        });
        // A part that rests takes its range with it.
        let rests: Vec<_> = held.iter().filter(|h| h.usual > 0.15 && h.change < -12.).collect();
        let gone: f64 = rests.iter().map(|h| h.usual).sum();
        let rests = shift.filter(|s| *s < 0. && -dsp::db((1. - gone).max(1e-6)) > -0.5 * s).and(rests.first());
        i.summary = match (shift, moved) {
            (Some(_), _) if rests.is_some() => format!("{}. {} usually holds {:.0}% of it and rests there", i.summary, rests.map_or("", |h| &h.name), gone * 100.),
            (Some(_), Some(m)) => format!(
                "{}. It comes mainly from {}, {:.0} dB {} its own usual level there and {:.0}% of the band",
                i.summary,
                m.name,
                m.change.abs(),
                if m.change > 0. { "above" } else { "below" },
                m.share * 100.
            ),
            (Some(_), None) => format!("{}. No part moves by itself, so it follows from the arrangement", i.summary),
            (None, _) => format!("{}. {} holds {:.0}% of it", i.summary, first.name, first.share * 100.),
        };
        if rests.is_some() {
            i.suggested_actions =
                vec!["Nothing, if this passage is meant to be calmer. Otherwise let the part play on softly, or lift the range on the parts that remain".into()];
        } else if let (Some(s), Some(m)) = (shift, moved) {
            let at = super::spectrum::figures(&("", lo, hi));
            i.suggested_actions = vec![if s > 0. {
                format!("If it bothers the ear, dip {} by 2 to 4 dB at {at} here and leave the mix alone", m.name)
            } else {
                format!("If it sounds empty, raise {} by 2 to 3 dB at {at} here and leave the mix alone", m.name)
            }];
        }
        i.evidence.push("Level of every stem in the band during the event against its own median".into());
        // Causes that belong to the music rather than to the mix.
        let (beat, by) = (role(&first.name), moved.map(|m| role(&m.name)));
        let struck = |r: &str| ["drum", "percussion", "cymbal"].iter().any(|w| r.contains(w));
        if shift.is_some() && (moved.is_none() || rests.is_some()) {
            i.possible_causes.insert(0, "Fewer or other instruments play here".into());
            i.soften(0.5);
        } else if shift.is_some_and(|s| s > 0.) && by.is_some_and(struck) && i.end_seconds - i.start_seconds < 3. {
            i.possible_causes.insert(0, "An accent, such as a cymbal at the start of a section".into());
            i.soften(0.5);
        } else if i.category == "broad-resonance" && hi < 130. && (struck(beat) || beat.contains("kick") || beat.contains("bass")) {
            i.possible_causes.insert(0, "The keynote of the bass drum or the bass".into());
            i.soften(0.5);
        }
    }
}
/// Use one stage's evidence to judge another's claim.
pub fn reconcile(list: &mut Vec<Issue>, stems: Option<&serde_json::Value>) {
    let Some(d) = stems else { return };
    // A texture such as vinyl noise is made of crackle.
    let role = |part: &str| d["names"].as_array().into_iter().flatten().position(|n| n == part).and_then(|k| d["roles"][k].as_str()).unwrap_or("");
    let breaks: Vec<&serde_json::Value> = d["breaks"].as_array().into_iter().flatten().collect();
    let crackle: Vec<&str> = breaks.iter().filter(|b| b["own"] == true).filter_map(|b| b["part"].as_str()).filter(|p| role(p) == "texture").collect();
    let on_purpose = |i: &mut Issue, part: &str| {
        i.class = Class::IntentionalEffect;
        i.review_required = false;
        i.affected_tracks = vec![part.into()];
        i.summary = format!("{}. It belongs to the crackle of {part}", i.summary.split(". ").next().unwrap_or_default());
        i.suggested_actions = vec![format!("Turn {part} down if the crackle is too strong")];
    };
    for i in list.iter_mut().filter(|i| matches!(i.category.as_str(), "bad-splice" | "click") && !i.occurrences.is_empty()) {
        if crackle.len() * 5 >= breaks.len() * 4 && !crackle.is_empty() {
            on_purpose(i, crackle[0]);
        }
    }
    // The overtones of mains hum are part of it.
    let mains: Vec<f64> = list.iter().filter(|i| i.category == "mains-hum").filter_map(|i| i.measurement.get("mainsHz")?.as_f64()).collect();
    list.retain(|i| {
        let hz = i.measurement.get("hz").and_then(serde_json::Value::as_f64).unwrap_or(0.);
        i.category != "narrow-tone" || !mains.iter().any(|m| hz < 12.5 * m && (hz - (hz / m).round() * m).abs() < 1.)
    });
    for i in list.iter_mut().filter(|i| i.category == "narrow-tone") {
        let hz = i.measurement.get("hz").and_then(serde_json::Value::as_f64).unwrap_or(0.);
        let held = d["tones"].as_array().into_iter().flatten().find(|t| (number(t, "hz") - hz).abs() < 0.2 && number(t, "share") > 0.5);
        let Some((t, part)) = held.and_then(|t| Some((t, t["part"].as_str()?))) else { continue };
        i.affected_tracks = vec![part.into()];
        i.summary = format!("{}. {part} holds {:.0}% of it", i.summary, number(t, "share") * 100.);
        let moves = number(t, "movesDb");
        i.measurement.insert("movesDb".into(), json!(moves));
        if moves > 4. {
            // It grows and fades with the notes, so it is part of the sound.
            i.class = Class::ArtisticIssue;
            i.possible_causes = vec![format!("An overtone of {part}, whose level follows the playing")];
            i.soften(0.5);
        } else {
            i.summary += ", at one steady level whatever is played";
            i.confidence = i.confidence.max(0.85);
        }
        i.suggested_actions = vec![format!("If it bothers the ear, use a narrow cut at {hz:.0} Hz on {part} and leave the mix alone")];
        i.evidence.push("Power of the tone in every stem".into());
    }
    // What differs between left and right, and hum, come from one part as a rule.
    for i in list.iter_mut().filter(|i| ["mono-loss", "wide-bass", "mains-hum"].contains(&i.category.as_str())) {
        let hum = i.category == "mains-hum";
        let held = if hum {
            d["hum"].as_array().into_iter().flatten().find(|h| h["mainsHz"].as_f64() == i.measurement.get("mainsHz").and_then(serde_json::Value::as_f64))
        } else {
            d["sides"].as_array().into_iter().flatten().find(|s| s["kind"] == i.category.as_str() && (number(s, "start") - i.start_seconds).abs() < 0.01)
        };
        let Some((h, part)) = held.and_then(|h| Some((h, h["part"].as_str()?))).filter(|(h, _)| number(h, "share") > 0.4) else { continue };
        i.affected_tracks = vec![part.into()];
        i.summary = format!("{}. {part} brings {:.0}% of {}", i.summary, number(h, "share") * 100., if hum { "it" } else { "what differs between the channels" });
        i.suggested_actions = vec![match i.category.as_str() {
            "mains-hum" => format!("Use dehum on {part}"),
            "wide-bass" => format!("Use mono-bass on {part}"),
            _ => format!("Narrow {part}, for example width amount=0.6, and check again in mono"),
        }];
        i.evidence.push("The same reading in every stem".into());
    }
    // One or two parts alone are not a record, so its balance says nothing.
    if d["names"].as_array().map_or(0, Vec::len) < 3 {
        list.retain(|i| i.category != "tone-balance" && i.category != "no-part-forward");
        for i in list.iter_mut().filter(|i| i.category == "broad-resonance") {
            i.soften(0.4);
            i.possible_causes = vec!["The colour of the instrument itself".into()];
        }
    }
    // Nothing beats in the low end, so nothing can drive the level.
    if d["kick"].is_null() && number(&d["balance"], "explained") > 0.9 {
        list.retain(|i| i.category != "pumping");
    }
    for b in breaks {
        let at = number(b, "atSeconds");
        let part = b["part"].as_str();
        for i in list.iter_mut().filter(|i| matches!(i.category.as_str(), "bad-splice" | "click") && i.occurrences.is_empty() && (i.peak_seconds - at).abs() < 0.002) {
            i.measurement.insert("origin".into(), b.clone());
            // The first sample after the jump.
            i.peak_seconds = at;
            if let Some(p) = part.filter(|p| b["own"] == true && role(p) == "texture") {
                on_purpose(i, p);
                continue;
            }
            let (says, because, fix): (String, &str, &str) = match part {
                Some(p) if b["own"] == true => {
                    (format!("{p} itself holds it"), "A very sharp attack in that recording, or an edit inside it", "Repair that stem at this moment, then mix again")
                }
                Some(p) => {
                    i.confidence = i.confidence.max(0.9);
                    (
                        format!(
                            "It is made in the mix: the level of {p} changes from {:.2} to {:.2} within one sample while {p} sounds",
                            number(b, "before"),
                            number(b, "after")
                        ),
                        "A level or automation step without a ramp, for example at a bar line",
                        "Let the level of this part move over 5 to 20 ms, then mix again",
                    )
                }
                None => (
                    "No stem holds it and no single level change explains it".into(),
                    "Processing after the mix, or a part that has no stem",
                    "Compare the mix before and after mastering at this moment",
                ),
            };
            i.summary = format!("{}. {says}", i.summary);
            i.affected_tracks = part.map(str::to_owned).into_iter().collect();
            i.possible_causes = vec![because.into()];
            i.suggested_actions = vec![fix.into()];
            i.evidence.push("Comparison of the break with every stem at the same sample".into());
        }
    }
    if let Some(dip) = d["gainAfterKicks"]["dipDb"].as_f64() {
        // The measured gain settles what the level alone could only suggest.
        if dip < 1. {
            list.retain(|i| i.category != "pumping");
        } else {
            let at = d["gainAfterKicks"]["recoveryMs"].as_f64().unwrap_or(f64::NAN);
            list.retain(|i| i.category != "pumping");
            list.push(
                Issue::new("pumping", Domain::Sound, Class::ArtisticIssue, 0., number(d, "end").max(1.))
                    .score(over(dip, 2.), 0.8)
                    .say(format!("The finished mix turns its upper bands down by {dip:.1} dB after each bass drum hit and recovers in {at:.0} ms"))
                    .read("dipDb", dip, 2)
                    .read("recoveryMs", at, 0)
                    .from(&["Gain of the mix against the sum of its parts, averaged over the hits"])
                    .because(&["Bus compression or limiting driven by the bass drum", "Deliberate side-chain movement"])
                    .fix(&["If it is unwanted, raise the detector's high-pass filter or lower the ratio"]),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_resting_part_explains_a_duller_passage() {
        // Drums hold the top for a minute, then only the guitar plays on.
        let level = |drums: f32, end: f32| (0..70).map(|i| if i < 60 { drums } else { end }).collect::<Vec<f32>>();
        let told = |end: f32, guitar: f32| {
            let bands = Table::new(Default::default(), 0., 1.).with("Drums.air", "dB", level(-30., end)).with("Guitar.air", "dB", level(-42., guitar));
            let mut list = vec![
                Issue::new("dull", Domain::Sound, Class::ArtisticIssue, 60., 70.)
                    .score(0.6, 0.5)
                    .say("The air sits 12 dB below its usual share")
                    .note("band", json!("air"))
                    .read("shiftDb", -12., 1),
            ];
            blame(&mut list, &bands, &json!({"names": ["Drums", "Guitar"], "roles": ["drums", "guitar"]}));
            list.remove(0)
        };
        let rest = told(-100., -42.);
        assert!(rest.summary.ends_with("Drums usually holds 93% of it and rests there"), "{}", rest.summary);
        assert!(rest.possible_causes[0].contains("instruments play here") && rest.suggested_actions[0].starts_with("Nothing"));
        // The drums play on but lost their top: that is something to look at.
        let lost = told(-41., -42.);
        assert!(lost.summary.contains("comes mainly from Drums") && lost.score > 1.5 * rest.score, "{} {}", lost.summary, lost.score);
    }
}
