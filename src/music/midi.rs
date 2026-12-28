//! Standard MIDI files: read notes and tempo, write notes.
use super::notation::Note;
use crate::problem;
use anyhow::{Context, Result};
use midly::{Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};
use std::path::Path;

#[derive(Clone, Debug, Default)]
pub struct Part {
    pub name: String,
    /// Channel counted from 1. Channel 10 holds drums.
    pub channel: u8,
    pub program: Option<u8>,
    pub notes: Vec<Note>,
}
pub struct Song {
    pub parts: Vec<Part>,
    /// Quarter note and tempo there.
    pub tempo: Vec<(f64, f64)>,
    pub meter: Option<(u8, u8)>,
}
pub fn read(path: &Path) -> Result<Song> {
    let raw = std::fs::read(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let smf = Smf::parse(&raw).map_err(|e| problem("bad-midi", format!("{} is not a MIDI file", path.display()), e.to_string()))?;
    let Timing::Metrical(ppq) = smf.header.timing else {
        return Err(problem("bad-midi", "This MIDI file counts film frames instead of beats", "Export it again with ticks per quarter note"));
    };
    let ppq = ppq.as_int() as f64;
    let mut song = Song { parts: Vec::new(), tempo: Vec::new(), meter: None };
    for track in &smf.tracks {
        let mut t = 0u64;
        let mut name = String::new();
        let mut parts: Vec<Part> = (1..=16).map(|c| Part { channel: c, ..Part::default() }).collect();
        let mut open: Vec<(u8, u8, u64, u8)> = Vec::new();
        for e in track {
            t += e.delta.as_int() as u64;
            match e.kind {
                TrackEventKind::Meta(MetaMessage::TrackName(n)) => name = String::from_utf8_lossy(n).trim().to_owned(),
                TrackEventKind::Meta(MetaMessage::Tempo(us)) => song.tempo.push((t as f64 / ppq, 60e6 / us.as_int().max(1) as f64)),
                TrackEventKind::Meta(MetaMessage::TimeSignature(a, b, ..)) if song.meter.is_none() => song.meter = Some((a, 1 << b.min(6))),
                TrackEventKind::Midi { channel, message } => {
                    let c = channel.as_int();
                    let mut end = |key: u8, open: &mut Vec<(u8, u8, u64, u8)>| {
                        if let Some(i) = open.iter().position(|o| o.0 == c && o.1 == key) {
                            let (_, k, from, vel) = open.remove(i);
                            parts[c as usize].notes.push(Note {
                                at: from as f64 / ppq,
                                length: (t.max(from + 1) - from) as f64 / ppq,
                                pitch: k as f64,
                                force: vel as f64 / 127.,
                            });
                        }
                    };
                    match message {
                        MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                            end(key.as_int(), &mut open);
                            open.push((c, key.as_int(), t, vel.as_int()));
                        }
                        MidiMessage::NoteOn { key, .. } | MidiMessage::NoteOff { key, .. } => end(key.as_int(), &mut open),
                        MidiMessage::ProgramChange { program } => parts[c as usize].program = Some(program.as_int()),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        for mut p in parts.into_iter().filter(|p| !p.notes.is_empty()) {
            p.notes.sort_by(|a, b| a.at.total_cmp(&b.at).then(a.pitch.total_cmp(&b.pitch)));
            p.name = name.clone();
            song.parts.push(p);
        }
    }
    song.tempo.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(song)
}
/// Put events in order and store the time between them.
fn lay(mut events: Vec<(u32, u8, TrackEventKind)>) -> Vec<TrackEvent> {
    events.sort_by_key(|e| (e.0, e.1));
    let mut last = 0;
    let mut track: Vec<TrackEvent> = events
        .into_iter()
        .map(|(t, _, kind)| {
            let delta = t - last;
            last = t;
            TrackEvent { delta: delta.into(), kind }
        })
        .collect();
    track.push(TrackEvent { delta: 0.into(), kind: TrackEventKind::Meta(MetaMessage::EndOfTrack) });
    track
}
/// Write parts as one file. `tempo` holds quarter notes and tempos.
pub fn write(path: &Path, parts: &[Part], tempo: &[(f64, f64)], meter: (u8, u8)) -> Result<()> {
    const PPQ: f64 = 480.;
    let tick = |q: f64| (q * PPQ).round().max(0.) as u32;
    let mut smf = Smf::new(Header::new(Format::Parallel, Timing::Metrical((PPQ as u16).into())));
    let mut first = vec![(0, 0, TrackEventKind::Meta(MetaMessage::TimeSignature(meter.0, meter.1.max(1).trailing_zeros() as u8, 24, 8)))];
    for (q, bpm) in if tempo.is_empty() { &[(0., 120.)] } else { tempo } {
        first.push((tick(*q), 1, TrackEventKind::Meta(MetaMessage::Tempo(((60e6 / bpm) as u32).into()))));
    }
    smf.tracks.push(lay(first));
    for p in parts {
        let c = p.channel.clamp(1, 16) - 1;
        let mut e = vec![(0, 0, TrackEventKind::Meta(MetaMessage::TrackName(p.name.as_bytes())))];
        if let Some(n) = p.program {
            e.push((0, 1, TrackEventKind::Midi { channel: c.into(), message: MidiMessage::ProgramChange { program: n.min(127).into() } }));
        }
        for n in &p.notes {
            let key = (n.pitch.round().clamp(0., 127.) as u8).into();
            let vel = ((n.force * 127.).round().clamp(1., 127.) as u8).into();
            let (a, b) = (tick(n.at), tick(n.at + n.length).max(tick(n.at) + 1));
            e.push((a, 3, TrackEventKind::Midi { channel: c.into(), message: MidiMessage::NoteOn { key, vel } }));
            e.push((b, 2, TrackEventKind::Midi { channel: c.into(), message: MidiMessage::NoteOff { key, vel: 0.into() } }));
        }
        smf.tracks.push(lay(e));
    }
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d)?;
    }
    smf.save(path).with_context(|| format!("Cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notes_survive_a_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("a.mid");
        let notes = vec![
            Note { at: 0., length: 1., pitch: 60., force: 0.8 },
            Note { at: 1., length: 0.5, pitch: 60., force: 0.4 },
            Note { at: 1., length: 2.25, pitch: 67., force: 1. },
        ];
        write(&p, &[Part { name: "Lead".into(), channel: 1, program: Some(4), notes: notes.clone() }], &[(0., 96.), (4., 120.)], (3, 4))?;
        let s = read(&p)?;
        assert_eq!((s.parts.len(), s.parts[0].name.as_str(), s.parts[0].program, s.meter), (1, "Lead", Some(4), Some((3, 4))));
        for (a, b) in s.parts[0].notes.iter().zip(&notes) {
            assert!((a.at - b.at).abs() < 1e-9 && (a.length - b.length).abs() < 1e-9 && a.pitch == b.pitch && (a.force - b.force).abs() < 0.01);
        }
        assert!((s.tempo[1].1 - 120.).abs() < 0.01 && s.tempo[1].0 == 4.);
        Ok(())
    }
}
