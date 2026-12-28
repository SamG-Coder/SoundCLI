//! Quick facts about any sound: where it sounds, its beat and bars, chords and
//! pitch. The audition asks more questions and takes longer.
use crate::{
    audition::{harmony, stage::Stage},
    dsp::{self, Frame, Stft},
    media::Pcm,
    music::theory,
    track::{self, Row, Sung},
};
use anyhow::Result;

/// A stretch with sound in it.
#[derive(Clone, Debug)]
pub struct Stretch {
    pub from: f64,
    pub to: f64,
    /// Loudest tenth of a second, dBFS.
    pub level: f64,
}
/// Stretches with sound, divided by silences of at least `gap` seconds.
pub fn stretches(x: &[Frame], rate: u32, gap: f64) -> Vec<Stretch> {
    let hop = (rate as usize / 100).max(1);
    let level: Vec<f32> = x.chunks(hop).map(|c| dsp::db(c.iter().map(|s| (s[0] * s[0]).max(s[1] * s[1]) as f64).sum::<f64>() / c.len() as f64) as f32).collect();
    let (floor, loud) = (dsp::percentile(&level, 0.05), dsp::percentile(&level, 0.95));
    if loud < -80. {
        return Vec::new();
    }
    // A take has noise between its phrases. A finished song may never pause.
    let limit = (if loud - floor > 18. { floor + (0.4 * (loud - floor)).clamp(6., 30.) } else { -60. }).max(loud - 45.);
    let end = x.len() as f64 / rate as f64;
    let power: Vec<f32> = level.iter().map(|v| dsp::power(*v as f64) as f32).collect();
    let calm = dsp::smooth(&power, 5);
    dsp::join(dsp::runs(level.iter().map(|v| *v as f64 > limit)), (gap * 100.) as usize, 4)
        .into_iter()
        .map(|(a, b)| Stretch {
            from: (a as f64 / 100. - 0.02).max(0.),
            to: (b as f64 / 100. + 0.08).min(end),
            level: dsp::db(calm[a..b].iter().copied().fold(0., f32::max) as f64),
        })
        .collect()
}

/// The beat of a recording.
pub struct Beat {
    pub times: Vec<f64>,
    pub bpm: f64,
    /// How clearly attacks prefer the beats, 0 to 1.
    pub sure: f64,
    /// One tempo from start to end, as made by a machine or to a click.
    pub steady: bool,
    /// Number of the first beat that begins a bar of four, and how clearly.
    pub bar: usize,
    pub bar_sure: f64,
}
/// Pitch classes of a stretch, strongest partials first among equals.
fn classes(peaks: &[Vec<(f64, f64)>], a: usize, b: usize, shift: f64, low: bool) -> [f64; 12] {
    let mut c = [0f64; 12];
    for &(p, w) in peaks[a.min(peaks.len())..b.min(peaks.len())].iter().flatten() {
        // Below about 200 Hz the bass speaks.
        if (p < -14.) == low {
            c[((p - shift).round() as i64 + 9).rem_euclid(12) as usize] += w;
        }
    }
    let most = c.iter().copied().fold(1e-12, f64::max);
    c.map(|v| (v / most).sqrt())
}
fn alike(a: &[f64; 12], b: &[f64; 12]) -> f64 {
    let dot = |x: &[f64; 12], y: &[f64; 12]| x.iter().zip(y).map(|(p, q)| p * q).sum::<f64>();
    dot(a, b) / (dot(a, a) * dot(b, b)).sqrt().max(1e-9)
}
/// Partials of a recording on a grid of an eighth of a second.
pub struct Partials {
    list: Vec<Vec<(f64, f64)>>,
    shift: f64,
}
const GRID: f64 = 8.;
impl Partials {
    pub fn new(pcm: &Pcm, a4: f64) -> Result<Self> {
        Ok(Self { list: harmony::peaks(pcm, (pcm.rate as f64 / GRID) as usize, 45.)?, shift: 12. * (a4 / 440.).log2() })
    }
    fn classes(&self, from: f64, to: f64, low: bool) -> [f64; 12] {
        // Leave out the ringing of the chord before.
        let a = (from * GRID + 0.6).round().max(0.) as usize;
        classes(&self.list, a, ((to * GRID).round() as usize).max(a + 1), self.shift, low)
    }
}
/// Period, start and share of beats on it, when beats follow one steady grid.
fn grid(times: &[f64]) -> Option<(f64, f64, f64)> {
    let gaps: Vec<f32> = times.windows(2).map(|w| (w[1] - w[0]) as f32).collect();
    let mut period = dsp::median(&gaps);
    let mut start = times[times.len() / 2];
    // Beats guessed through a quiet passage lie beside the grid, so the line
    // is drawn again through those that fit.
    for share in [0.2, 0.1, 0.05] {
        let near: Vec<(f64, f64)> = times.iter().map(|t| (((t - start) / period).round(), *t)).filter(|(k, t)| (t - start - k * period).abs() < share * period).collect();
        (period, start, _) = dsp::line(&near).filter(|l| l.0 > 0.1)?;
    }
    let on = times.iter().filter(|t| ((*t - start) / period - ((*t - start) / period).round()).abs() * period < 0.03).count();
    Some((period, start, on as f64 / times.len() as f64))
}
/// The beat of a recording that lasts from `first` to `last`.
pub fn beat(sound: &Stage, partials: &Partials, first: f64, last: f64) -> Result<Option<Beat>> {
    let t = sound.table("beats")?;
    let mut times: Vec<f64> = (0..t.rows()).map(|i| t.time(i)).collect();
    let sure = sound.data["rhythm"]["beatConfidence"].as_f64().unwrap_or(0.);
    if times.len() < 8 || sure < 0.15 {
        return Ok(None);
    }
    let mut bpm = dsp::median(t.get("bpm"));
    // When every second beat is weak, only hi-hats divide it: count half.
    let force = |p: usize| dsp::median(&t.get("strength").iter().skip(p).step_by(2).copied().collect::<Vec<_>>());
    let (x, y) = (force(0), force(1));
    if bpm > 125. && x.max(y) > 1.8 * x.min(y) {
        times = times.iter().skip((y > x) as usize).step_by(2).copied().collect();
        bpm /= 2.;
    }
    let steady = match grid(&times) {
        Some((period, start, on)) if on > 0.75 => {
            bpm = 60. / period;
            let k = ((first - 0.06 - start) / period).ceil();
            times = (0..).map(|i| start + (k + i as f64) * period).take_while(|t| *t < last).collect();
            true
        }
        _ => false,
    };
    if times.len() < 4 {
        return Ok(None);
    }
    let step = 60. / bpm;
    // A bar begins where the bass drum falls and where chords change.
    let curve = sound.table("attacks")?;
    let low = curve.get("low");
    let kick: Vec<f64> = times
        .iter()
        .map(|t| {
            let k = curve.row_at(*t);
            low[k.saturating_sub(5)..(k + 6).min(low.len())].iter().copied().fold(0f32, f32::max) as f64
        })
        .collect();
    let chords: Vec<[f64; 12]> = (0..times.len()).map(|i| partials.classes(times[i], times.get(i + 1).copied().unwrap_or(times[i] + step), false)).collect();
    let change: Vec<f64> = (0..times.len()).map(|i| if i == 0 { 0. } else { 1. - alike(&chords[i - 1], &chords[i]) }).collect();
    let phase = |v: &[f64]| -> [f64; 4] {
        let sum: [f64; 4] = std::array::from_fn(|p| v.iter().skip(p).step_by(4).sum::<f64>() / v.iter().skip(p).step_by(4).count().max(1) as f64);
        let mean = sum.iter().sum::<f64>() / 4.;
        let spread = (sum.iter().map(|s| (s - mean).powi(2)).sum::<f64>() / 4.).sqrt().max(1e-6);
        sum.map(|s| (s - mean) / spread * (spread / mean.max(1e-6)).min(1.))
    };
    let (a, b) = (phase(&kick), phase(&change));
    let score: [f64; 4] = std::array::from_fn(|p| a[p] + 1.5 * b[p]);
    let bar = (0..4).max_by(|a, b| score[*a].total_cmp(&score[*b])).unwrap();
    let second = (0..4).filter(|p| *p != bar).map(|p| score[p]).fold(f64::MIN, f64::max);
    Ok(Some(Beat { times, bpm, sure, steady, bar, bar_sure: ((score[bar] - second) / 1.5).clamp(0., 1.) }))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chord {
    pub from: f64,
    pub to: f64,
    /// None where no chord is clear.
    pub name: Option<String>,
}
/// Major and minor triads, with sevenths where they sound, found by comparing
/// pitch classes with every chord and preferring changes on strong beats.
pub fn chords(partials: &Partials, beat: Option<&Beat>, end: f64) -> Vec<Chord> {
    let marks: Vec<f64> = match beat {
        Some(b) => {
            let mut v = b.times.clone();
            if v[0] > 0.3 {
                v.insert(0, 0.);
            }
            v
        }
        None => (0..(end * 2.) as usize).map(|i| i as f64 / 2.).collect(),
    };
    let strong = |i: usize| {
        beat.map_or(1., |b| match (i as isize - (marks.len() - b.times.len()) as isize - b.bar as isize).rem_euclid(4) {
            0 => 0.5,
            2 => 1.,
            _ => 1.8,
        })
    };
    let part: Vec<(f64, f64)> = marks.iter().enumerate().map(|(i, a)| (*a, marks.get(i + 1).copied().unwrap_or(end))).filter(|(a, b)| b - a > 0.05).collect();
    if part.is_empty() {
        return Vec::new();
    }
    // Each chord tone brings its own overtones a fifth and a third above.
    let shapes: Vec<[f64; 12]> = (0..24)
        .map(|k| {
            let mut c = [0f64; 12];
            for (step, w) in [(0, 1.), (if k < 12 { 4 } else { 3 }, 0.8), (7, 0.9)] {
                for (over, share) in [(0, 1.), (7, 0.25), (4, 0.1)] {
                    c[(k + step + over) % 12] += w * share;
                }
            }
            c
        })
        .collect();
    let heard: Vec<([f64; 12], [f64; 12])> = part.iter().map(|(a, b)| (partials.classes(*a, *b, false), partials.classes(*a, *b, true))).collect();
    let score = |i: usize, k: usize| -> f64 {
        let (c, bass) = &heard[i];
        if k == 24 { 5.5 } else { 10. * alike(c, &shapes[k]) + 1.2 * bass[k % 12] }
    };
    let mut cost: Vec<f64> = (0..25).map(|k| score(0, k)).collect();
    let mut from: Vec<[usize; 25]> = vec![[0; 25]];
    for i in 1..part.len() {
        let best = (0..25).max_by(|a, b| cost[*a].total_cmp(&cost[*b])).unwrap();
        let toll = 1.6 * strong(i);
        let mut back = [0; 25];
        cost = (0..25)
            .map(|k| {
                let (j, v) = if cost[k] >= cost[best] - toll { (k, cost[k]) } else { (best, cost[best] - toll) };
                back[k] = j;
                v + score(i, k)
            })
            .collect();
        from.push(back);
    }
    let mut k = (0..25).max_by(|a, b| cost[*a].total_cmp(&cost[*b])).unwrap();
    let mut path = vec![0; part.len()];
    for i in (0..part.len()).rev() {
        path[i] = k;
        k = from[i][k];
    }
    let mut out = Vec::new();
    let mut a = 0;
    for b in 1..=part.len() {
        if b < part.len() && path[b] == path[a] {
            continue;
        }
        let k = path[a];
        let name = (k < 24).then(|| {
            let mut c = [0f64; 12];
            heard[a..b].iter().for_each(|h| (0..12).for_each(|i| c[i] += h.0[i] / (b - a) as f64));
            let tone = |n: usize| c[(k + n) % 12];
            let own = (tone(0) + tone(7) + tone(if k < 12 { 4 } else { 3 })) / 3.;
            // The third has an overtone right on the major seventh of a major
            // chord and on the minor seventh of a minor one.
            let seventh = match (tone(10) > if k < 12 { 0.62 } else { 0.85 } * own, tone(11) > 0.85 * own) {
                (true, false) => "7",
                (false, true) if k < 12 => "maj7",
                _ => "",
            };
            format!("{}{}{seventh}", theory::class_name(k as i32), if k < 12 { "" } else { "m" })
        });
        out.push(Chord { from: part[a].0, to: part[b - 1].1, name });
        a = b;
    }
    out
}
/// Chords as text for a session, one bar after another from the first bar.
pub fn progression(list: &[Chord], b: &Beat) -> String {
    let at = |t: f64| list.iter().rev().find(|c| c.from <= t + 0.05).and_then(|c| c.name.as_deref()).unwrap_or("R");
    let bars: Vec<String> = b.times[b.bar..]
        .chunks(4)
        .filter(|c| c.len() == 4)
        .map(|c| {
            let mut row: Vec<(&str, usize)> = Vec::new();
            for t in c {
                match row.last_mut().filter(|r| r.0 == at(*t)) {
                    Some(r) => r.1 += 1,
                    None => row.push((at(*t), 1)),
                }
            }
            let even = row.iter().all(|r| r.1 == row[0].1);
            row.iter().map(|(n, k)| if even { n.to_string() } else { format!("{n}:{k}") }).collect::<Vec<_>>().join(" ")
        })
        .collect();
    let mut out: Vec<&str> = Vec::new();
    for (i, b) in bars.iter().enumerate() {
        out.push(if i > 0 && bars[i - 1] == *b { "%" } else { b });
    }
    out.join(" | ")
}

/// Pitches of the loud moments with a clear one, and how many such moments
/// there are.
fn clear(rows: &[Row]) -> (Vec<f32>, usize) {
    let loud = dsp::percentile(&rows.iter().map(|r| r.level).collect::<Vec<_>>(), 0.95) as f32;
    let active: Vec<&Row> = rows.iter().filter(|r| r.level > loud - 25.).collect();
    (active.iter().filter(|r| r.hz.is_finite() && r.sure > 0.9).map(|r| r.hz).collect(), active.len())
}
/// The pitch line of a sound with one voice, or None when several notes sound
/// together or nothing has a pitch.
pub fn single(x: &[Frame], rate: u32) -> Option<Vec<Row>> {
    let rows = track::follow(x, rate, 55., 1400.);
    let (sung, all) = clear(&rows);
    (all > 20 && sung.len() as f64 > 0.6 * all as f64).then_some(rows)
}
/// Share of the loud moments with one clear pitch, and the lowest note in Hz.
/// Speech reaches about a half, a band almost nothing.
pub fn clear_pitch(x: &[Frame], rate: u32) -> (f64, f64) {
    let rows = track::follow(&x[..x.len().min(rate as usize * 60)], rate, 55., 1100.);
    let (sung, all) = clear(&rows);
    if sung.is_empty() {
        return (0., 0.);
    }
    let lowest = track::notes(&rows).iter().filter(|n| n.to - n.from >= 12).map(|n| n.pitch).fold(f64::MAX, f64::min);
    (sung.len() as f64 / all as f64, if lowest < f64::MAX { theory::hz(lowest) } else { dsp::percentile(&sung, 0.02) })
}

/// Notes of one voice. Where an echo rings into the next note, the wave repeats
/// at a pitch far below both that nobody played. Such a note moves to its
/// strongest partial.
pub fn notes(x: &[Frame], rate: u32, rows: &[Row]) -> Vec<Sung> {
    let f = Stft::new((rate as usize / 6).next_power_of_two());
    let (mut w, mut p) = (f.work(), vec![[0f32; 3]; f.half()]);
    let bin = rate as f64 / f.n as f64;
    let mut out: Vec<Sung> = Vec::new();
    let mut moved = false;
    for mut n in track::notes(rows) {
        let middle = ((n.from + n.to) as f64 / 2. * track::STEP * rate as f64) as usize;
        let a = middle.saturating_sub(f.n / 2);
        let mut part = x[a.min(x.len())..(a + f.n).min(x.len())].to_vec();
        part.resize(f.n, [0.; 2]);
        f.run(&part, &mut w);
        f.powers(&w, &mut p);
        let hz = theory::hz(n.pitch);
        let power: Vec<f64> = (1..=12)
            .map(|h| {
                let (c, reach) = (h as f64 * hz / bin, (0.03 * h as f64 * hz / bin).max(1.5));
                p[((c - reach).max(0.) as usize).min(p.len())..((c + reach) as usize + 1).min(p.len())].iter().map(|v| (v[0] + v[1]) as f64).sum()
            })
            .collect();
        let was = moved;
        moved = power[..3].iter().sum::<f64>() < 0.03 * power.iter().sum::<f64>();
        if moved {
            let top = (0..12).max_by(|a, b| power[*a].total_cmp(&power[*b])).unwrap();
            n.pitch += 12. * (top as f64 + 1.).log2();
        }
        match out.last_mut().filter(|l| (moved || was) && n.from - l.to <= 3 && (l.pitch - n.pitch).abs() < 0.6) {
            Some(l) => l.to = n.to,
            None => out.push(n),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::tests::sine,
        session::{Options, Song, render},
    };
    use serde_json::json;

    #[test]
    fn phrases_are_divided_by_their_pauses() {
        let mut x = vec![[1e-4f32, -1e-4]; 48000 * 6];
        for (a, b) in [(0.5, 1.5), (1.7, 2.), (4., 5.)] {
            let s = sine(300., 48000, b - a, 0.2);
            x[(a * 48000.) as usize..][..s.len()].copy_from_slice(&s);
        }
        let v = stretches(&x, 48000, 0.5);
        assert!(v.len() == 2 && (v[0].from - 0.48).abs() < 0.03 && (v[0].to - 2.08).abs() < 0.03 && (v[1].from - 3.98).abs() < 0.03, "{v:?}");
        assert!((v[0].level + 17.).abs() < 0.5 && stretches(&vec![[0.; 2]; 48000], 48000, 0.5).is_empty());
    }
    #[test]
    fn a_grid_is_found_behind_a_loose_start() {
        let mut v: Vec<f64> = (0..80).map(|i| 3.1 + i as f64 * 0.6 + 0.004 * (i as f64 * 1.7).sin()).collect();
        v.splice(0..0, [0.2, 0.93, 1.5, 2.3]);
        let (period, start, on) = grid(&v).unwrap();
        assert!((period - 0.6).abs() < 1e-4 && on > 0.9 && ((start - 3.1) / 0.6).fract().min(1. - ((start - 3.1) / 0.6).fract()).abs() < 0.01, "{period} {start} {on}");
        // A player who slows down has no single tempo.
        let slow: Vec<f64> = (0..80).map(|i| i as f64 * 0.5 + (i * i) as f64 * 0.0015).collect();
        assert!(grid(&slow).is_none_or(|g| g.2 < 0.5));
    }
    #[test]
    fn an_echo_makes_no_phantom_notes() {
        let mut x = vec![[0f32; 2]; 48000 * 3];
        // C5 sounds while A4 still rings. Both repeat at F2.
        for (at, hz, len) in [(0.2, 440., 1.2), (0.8, 523.25, 1.)] {
            let s = sine(hz, 48000, len, 0.2);
            x[(at * 48000.) as usize..].iter_mut().zip(s).for_each(|(a, b)| *a = [a[0] + b[0], a[1] + b[1]]);
        }
        let rows = track::follow(&x, 48000, 55., 1400.);
        assert!(track::notes(&rows).iter().any(|n| n.pitch < 60.), "the test needs a phantom");
        let v = notes(&x, 48000, &rows);
        assert!(v.iter().all(|n| (68.5..72.5).contains(&n.pitch)), "{v:?}");
    }
    #[test]
    fn chords_of_a_band_are_heard() -> Result<()> {
        let v = json!({"soundcli": "session/1", "tempo": 104, "key": "A minor", "tracks": [
            {"name": "Drums", "instrument": "drums", "gain": -6, "parts": [{"at": "1.2", "pattern": {"hat": "x.x.x."}}, {"at": "2", "pattern": {"kick": "x.......x.x.....", "snare": "....x.......x...", "hat": "x.x.x.x.x.x.x.x."}, "times": 8}]},
            {"name": "Bass", "instrument": "bass-guitar", "gain": -4, "parts": [{"at": "2", "chords": "Am | F | C | G | Am | Dm E | Am | Am", "play": {"pattern": "x...x...", "low": true}}]},
            {"name": "Piano", "instrument": "piano", "gain": -6, "parts": [{"at": "2", "chords": "Am | F | C | G | Am | Dm E | Am | Am"}]}]});
        let song = Song::read(&v)?;
        let x = render(&song, &Options { raw: false, ..Options::default() })?.mix;
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("band.wav");
        crate::wav::write(&file, &x, 48000, 2, crate::wav::Width::Float)?;
        let (_, pcm) = crate::media::open(&file, None)?;
        let list = chords(&Partials::new(&pcm, 440.)?, None, pcm.seconds());
        let bar = 4. * 60. / 104.;
        let name = |b: f64| list.iter().rev().find(|c| c.from <= b).and_then(|c| c.name.clone()).unwrap_or_default();
        let read: Vec<String> = (0..8).map(|i| name((1.5 + i as f64) * bar - 0.1)).collect();
        assert_eq!(read, ["Am", "F", "C", "G", "Am", "Dm", "Am", "Am"], "{list:?}");
        assert!(list.iter().any(|c| c.name.as_deref() == Some("E") && (c.from - 6.5 * bar).abs() < 0.6), "{list:?}");
        Ok(())
    }
}
