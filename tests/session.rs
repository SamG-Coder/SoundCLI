//! Whole sessions, rendered inside a temporary project folder.
use anyhow::Result;
use serde_json::{Value, json};
use soundcli::{
    audio::{self, Sound},
    clock::Clock,
    dsp, files, fx, meter,
    session::{self, Options, Song, render},
    track,
};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Tests share one project folder, because a process has one current folder.
fn project() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    static ROOT: OnceLock<tempfile::TempDir> = OnceLock::new();
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = ROOT.get_or_init(|| tempfile::tempdir().unwrap());
    files::enter(root.path().to_str()).unwrap();
    guard
}
fn song(v: Value) -> Song {
    let mut o = json!({"soundcli": "session/1", "tempo": 120});
    o.as_object_mut().unwrap().extend(v.as_object().unwrap().clone());
    Song::read(&o).unwrap()
}
fn part(x: &[[f32; 2]], a: f64, b: f64) -> f64 {
    dsp::db(audio::power(&x[(a * 48000.) as usize..(b * 48000.) as usize]))
}
fn tone(hz: f64, seconds: f64, level: f64) -> Vec<[f32; 2]> {
    (0..(seconds * 48000.) as usize).map(|i| [(level * (std::f64::consts::TAU * hz * i as f64 / 48000.).sin()) as f32; 2]).collect()
}

#[test]
fn a_whole_song_renders_and_its_stems_add_up() -> Result<()> {
    let _p = project();
    let v = json!({
        "key": "A minor", "swing": 0.2, "loose": 0.3, "sections": [["1", "A"], ["3", "B"]],
        "tracks": [
            {"name": "Drums", "instrument": "drums", "parts": [{"pattern": {"kick": "x...x...x...x...", "snare": "....x.......x...", "hat": "x.x.x.x.x.x.x.x."}, "times": 4}], "fx": "drum-bus", "to": "Band"},
            {"name": "Bass", "instrument": "bass-guitar", "parts": [{"chords": "Am7 | Dm7 G7 | Cmaj7 | E7", "play": {"pattern": "x..x..x."}}], "fx": "bass-solid | duck by=Drums amount=4", "gain": -2, "to": "Band"},
            {"name": "Piano", "instrument": "piano", "parts": [{"chords": "Am7 | Dm7 G7 | Cmaj7 | E7"}], "gain": [["1", -4], ["3", -8]], "pan": -0.3, "sends": {"Room": -10}},
            {"name": "Lead", "instrument": "lead", "parts": [{"at": "3", "notes": "A4:1/4 C5 E5:1/2 | D5:1/4 B4 G#4:1/2"}], "pan": 0.2, "sends": {"Room": -14}},
            {"name": "Off", "instrument": "pad", "parts": [{"notes": "A3:4"}], "mute": true}],
        "buses": [{"name": "Band", "gain": -1}, {"name": "Room", "fx": "reverb kind=hall mix=1"}],
        "master": {"fx": "master-gentle", "loudness": -14}});
    let s = song(v);
    let folder = std::path::PathBuf::from("out/stems");
    let r = render(&s, &Options { stems: Some(folder), ..Options::default() })?;
    assert_eq!((r.made, r.kept), (4, 0));
    assert!((r.master["loudness"].as_f64().unwrap() + 14.).abs() < 0.3 && r.master["truePeak"].as_f64().unwrap() <= -0.9, "{}", r.master);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    // Four bars of 2 s, then the room rings on.
    assert!(r.mix.len() > 8 * 48000 && r.mix.len() < 14 * 48000);
    let names: Vec<(&str, &str, bool)> = r.stems.iter().map(|s| (s.name.as_str(), s.role.as_str(), s.wet)).collect();
    assert_eq!(names, [("Drums", "drums", false), ("Bass", "bass", false), ("Piano", "piano", false), ("Lead", "lead", false), ("Room", "effect", true)]);
    assert_eq!(r.stems[4].from, ["Piano", "Lead"]);
    // The stems through the master are the mix.
    let mut sum = vec![[0f32; 2]; r.mix.len()];
    for t in &r.stems {
        let x = Sound::open(&t.file, None)?.1.frames;
        assert_eq!(x.len(), sum.len());
        audio::add(&mut sum, &x, 0, 1.);
    }
    fx::run(&s.master, &fx::Job { rate: 48000, clock: &s.clock, scale: None, other: &fx::from_file(48000) }, &mut sum)?;
    let raw = meter::loudness(&sum, 48000, 2);
    assert!((raw - r.master["loudnessBefore"].as_f64().unwrap()).abs() < 0.15, "{raw} {}", r.master);
    // A new fader needs no new tracks. Hearing one track leaves the others out.
    let mut v2 = s;
    v2.tracks[1].strip.gain = soundcli::curve::Curve::fixed(-9.);
    let r2 = render(&v2, &Options::default())?;
    assert_eq!((r2.made, r2.kept), (0, 4));
    let solo = render(&v2, &Options { only: vec!["Lead".into()], ..Options::default() })?;
    assert_eq!(solo.strips.iter().map(|s| s["name"].as_str().unwrap()).collect::<Vec<_>>(), ["Lead", "Band", "Room"]);
    assert!(part(&solo.mix, 0.5, 3.5) < -70. && part(&solo.mix, 4.5, 7.) > -40.);
    Ok(())
}

#[test]
fn clips_are_cut_moved_stretched_and_looped() -> Result<()> {
    let _p = project();
    // Two seconds of 220 Hz, then two of 330 Hz.
    let mut x = tone(220., 2., 0.3);
    x.extend(tone(330., 2., 0.3));
    let file = files::output("take.wav", "takes", "wav")?;
    audio::save(&file, &Sound::new(x, 48000), audio::Format::parse("wav", Some(32), None)?, &[])?;
    let hear = |clip: Value| -> Result<Vec<[f32; 2]>> {
        let s = song(json!({"tracks": [{"name": "T", "clips": [clip]}], "length": 12}));
        Ok(render(&s, &Options::default())?.mix)
    };
    let hz = |x: &[[f32; 2]], a: f64, b: f64| {
        let r = track::follow(&x[(a * 48000.) as usize..(b * 48000.) as usize], 48000, 80., 1000.);
        r[r.len() / 2].hz as f64
    };
    let f = files::show(&file);
    let y = hear(json!({"file": f, "at": "2", "from": 1, "to": 3, "gain": -6}))?;
    assert!(part(&y, 0., 1.99) < -100. && part(&y, 4.1, 6.) < -100.);
    assert!((part(&y, 2.2, 3.8) + 13.47 + 6.).abs() < 0.1, "{}", part(&y, 2.2, 3.8));
    assert!((hz(&y, 2.1, 2.9) - 220.).abs() < 0.5 && (hz(&y, 3.1, 3.9) - 330.).abs() < 0.5);
    let y = hear(json!({"file": f, "fit": "4 bars", "pitch": 12}))?;
    assert!((hz(&y, 1., 3.) - 440.).abs() < 1.5 && (hz(&y, 5., 7.) - 660.).abs() < 2. && part(&y, 8.1, 9.) < -80.);
    let y = hear(json!({"file": f, "to": 0.5, "until": "3+1/8"}))?;
    assert!(part(&y, 0., 4.2) > -14. && part(&y, 4.3, 5.) < -100.);
    let y = hear(json!({"file": f, "reverse": true}))?;
    assert!((hz(&y, 0.2, 1.8) - 330.).abs() < 0.5);
    let y = hear(json!({"file": f, "warp": [[0, "1"], [2, "3"], [4, "4"]]}))?;
    assert!((hz(&y, 3., 3.9) - 220.).abs() < 1. && (hz(&y, 4.2, 5.5) - 330.).abs() < 1. && part(&y, 6.1, 7.) < -100.);
    // Marks inside the file leave its start and end at their own speed.
    let y = hear(json!({"file": f, "at": "2", "warp": [[1, "3"], [2, "3.3"]]}))?;
    assert!(part(&y, 2.1, 2.9) < -100. && part(&y, 3.1, 6.9) > -14. && part(&y, 7.1, 8.) < -100.);
    assert!((hz(&y, 4.1, 4.9) - 220.).abs() < 1. && (hz(&y, 5.2, 6.8) - 330.).abs() < 1.);
    for (bad, say) in [
        (json!({"file": f, "from": 9}), "It lasts 4"),
        (json!({"file": "takes/tak.wav"}), "Did you mean takes/take.wav"),
        (json!({"file": f, "fit": "1 bar", "bpm": 90}), "together"),
    ] {
        let e = Song::read(&json!({"soundcli": "session/1", "tempo": 120, "tracks": [{"name": "T", "clips": [bad]}]})).err().unwrap();
        assert!(format!("{e:#}").contains(say), "{e:#}");
    }
    Ok(())
}

#[test]
fn a_loop_flows_back_into_its_start() -> Result<()> {
    let _p = project();
    let s = song(
        json!({"length": "1 bar", "loop": true, "tracks": [{"name": "P", "instrument": "piano", "parts": [{"at": "1.4", "notes": "C4:1/4"}], "fx": "reverb decay=2 mix=0.4"}]}),
    );
    let r = render(&s, &Options::default())?;
    assert_eq!(r.mix.len(), 96000);
    // The room of the last beat is heard in the first one.
    assert!(part(&r.mix, 0.05, 0.5) > part(&r.mix, 1.5, 2.) - 30.);
    let step = (r.mix[0][0] - r.mix[95999][0]).abs();
    assert!(step < 0.02, "{step}");
    Ok(())
}

#[test]
fn versions_are_kept_and_brought_back() -> Result<()> {
    let _p = project();
    let first = json!({"soundcli": "session/1", "tempo": 100, "tracks": [{"name": "A", "instrument": "piano"}]});
    assert_eq!(session::save("My Song", &first, "new")?, 1);
    let (_, v) = session::open(Some("my-song"))?;
    let (second, _) = session::edit(&v, &[json!({"set": "tempo", "value": 90})])?;
    assert_eq!(session::save("My Song", &second, "slower")?, 2);
    // Someone changes the file by hand.
    let mut third = second.clone();
    third["tempo"] = json!(80);
    files::write(session::path("My Song"), &third)?;
    assert_eq!(session::save("My Song", &first, "back")?, 4);
    let notes: Vec<String> = session::history("My Song")?.into_iter().map(|h| h.note).collect();
    assert_eq!(notes, ["new", "slower", "changed outside", "back"]);
    assert_eq!(session::restore("My Song", Some(2))?, (2, 5));
    assert_eq!(session::open(None)?.1["tempo"], 90);
    assert_eq!(session::restore("My Song", None)?.0, 4);
    let o = session::outline("my-song", &session::open(Some("My Song"))?.1)?;
    assert!(o["warnings"][0].as_str().unwrap().contains("nothing plays"), "{o}");
    let e = session::open(Some("my-sogn")).err().unwrap();
    assert!(format!("{e}").contains("Did you mean my-song"));
    Ok(())
}

#[test]
fn notes_travel_through_a_midi_file() -> Result<()> {
    let _p = project();
    let v = json!({"soundcli": "session/1", "tempo": 96, "meter": "3/4", "tracks": [
        {"name": "Keys", "instrument": "piano", "parts": [{"notes": "C4:1/4 E4 G4 | C5:3/4"}]},
        {"name": "Kit", "instrument": "drums", "parts": [{"pattern": {"kick": "x...........", "hat": "x.x.x.x.x.x."}}]}]});
    let s = Song::read(&v)?;
    let p = files::output("song", "out", "mid")?;
    assert_eq!(session::write_midi(&s, &v, &p)?, 11);
    let f = files::show(&p);
    let back = Song::read(
        &json!({"soundcli": "session/1", "tempo": 96, "meter": "3/4", "tracks": [{"name": "K", "instrument": "piano", "parts": [{"midi": f, "track": "Keys"}]}]}),
    )?;
    assert_eq!(back.tracks[0].lines, s.tracks[0].lines.iter().map(|l| session::parts::Line { force: (l.force * 127.).round() / 127., ..*l }).collect::<Vec<_>>());
    assert!(Clock::steady(96.).musical());
    Ok(())
}
