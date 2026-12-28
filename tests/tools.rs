//! The tools for sound files, called as an agent calls them, on real files in a
//! temporary project folder.
use anyhow::Result;
use serde_json::{Value, json};
use soundcli::{
    audio::{self, Sound},
    command, dsp, files,
    session::{Options, Song, render},
    tools::call,
    wav,
};
use std::{
    path::Path,
    sync::{Mutex, MutexGuard, OnceLock},
};

type Frames = Vec<[f32; 2]>;
/// Tests share one project folder, because a process has one current folder.
fn project() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    static ROOT: OnceLock<tempfile::TempDir> = OnceLock::new();
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = ROOT.get_or_init(|| tempfile::tempdir().unwrap());
    files::enter(root.path().to_str()).unwrap();
    guard
}
fn save(name: &str, x: &Frames, channels: usize) {
    wav::write(Path::new(name), x, 48000, channels, wav::Width::Float).unwrap();
}
fn load(name: &Value) -> Frames {
    Sound::open(Path::new(name.as_str().unwrap()), Some(48000)).unwrap().1.frames
}
/// A short song with known tempo, chords and melody.
fn song(tracks: &[&str]) -> Frames {
    let all = json!({
        "Drums": {"name": "Drums", "instrument": "drums", "parts": [{"at": "1", "pattern": {"kick": "x.......x.x.....", "snare": "....x.......x...", "hat": "x.x.x.x.x.x.x.x."}, "times": 8}]},
        "Bass": {"name": "Bass", "instrument": "bass-guitar", "gain": -3, "parts": [{"at": "1", "chords": "Em | C | G | D", "play": {"pattern": "x...x...", "low": true}, "times": 2}]},
        "Piano": {"name": "Piano", "instrument": "piano", "gain": -4, "parts": [{"at": "1", "chords": "Em | C | G | D", "times": 2}]},
        "Flute": {"name": "Flute", "instrument": "flute", "parts": [{"at": "1", "notes": "E4:1/4 G4 B4:1/2 | C5:1/4 B4 G4:1/2 | B4:1/4 D5 G5:1/2 | F#5:1/4 D5 A4:1/2"}]}});
    let list: Vec<&Value> = tracks.iter().map(|t| &all[t]).collect();
    render(&Song::read(&json!({"soundcli": "session/1", "tempo": 112, "key": "E minor", "tracks": list})).unwrap(), &Options::default()).unwrap().mix
}

#[test]
fn listening_tells_tempo_key_chords_and_melody() -> Result<()> {
    let _p = project();
    save("band.wav", &song(&["Drums", "Bass", "Piano"]), 2);
    save("flute.wav", &song(&["Flute"]), 2);
    let o = call("listen", &json!({"files": ["band.wav"], "detail": ["chords", "beats", "attacks", "phrases"]}))?;
    let bpm = o["tempo"]["bpm"].as_f64().unwrap();
    assert!((bpm - 112.).abs() < 0.3 && o["tempo"]["steady"] == true && o["tempo"]["firstBar"].as_f64().unwrap() < 0.05, "{}", o["tempo"]);
    assert!(["E minor", "G major"].contains(&o["key"]["name"].as_str().unwrap()), "{}", o["key"]);
    assert!(o["chords"].as_str().unwrap().starts_with("Em | C | G | D | Em | C | G | D"), "{}", o["chords"]);
    assert!(o["attacks"].as_array().unwrap().len() > 50 && o["beats"].as_array().unwrap().len() >= 32 && o["phrases"].as_array().unwrap().len() == 1, "{o}");
    let o = call("notes", &json!({"file": "flute.wav", "tempo": 112, "midi": "tune", "list": true}))?;
    assert!(o["text"].as_str().unwrap().starts_with("E4:1/4 G4 B4:1/2 | C5:1/4 B4 G4:1/2 | B4:1/4 D5 G5:1/2 | F#5:1/4 D5 A4:1/2"), "{}", o["text"]);
    assert!(Path::new("out/tune.mid").exists() && o["medianCentsOff"].as_f64().unwrap() < 10.);
    let e = call("notes", &json!({"file": "band.wav"})).unwrap_err();
    assert!(format!("{e:#}").contains("no single clear pitch"));
    Ok(())
}

#[test]
fn a_recording_is_cleaned_cut_and_measured() -> Result<()> {
    let _p = project();
    let tune = song(&["Flute"]);
    let mut x: Frames = vec![[0.; 2]; 96000];
    x.extend(&tune);
    x.extend(vec![[0f32; 2]; 96000]);
    x.iter_mut().enumerate().for_each(|(i, v)| {
        let hum = (1..6).map(|k| (std::f64::consts::TAU * 60.01 * k as f64 * i as f64 / 48000.).sin() * 0.006 / k as f64).sum::<f64>() as f32;
        *v = [v[0] + hum, v[1] + hum];
    });
    save("take.wav", &x, 2);
    let o = call("clean", &json!({"files": "take.wav", "trim": true}))?;
    assert!(o["chain"].as_str().unwrap().starts_with("dehum freq=60") && o["holds"] == "one voice", "{o:#}");
    let y = load(&o["file"]);
    assert!(y.len() < x.len() - 48000 && dsp::db(audio::power(&y[..1200])) < -65., "{o:#}");
    let o = call("clean", &json!({"files": "take.wav", "propose": true, "only": "hum"}))?;
    assert!(o["repaired"][0]["fix"] == "dehum freq=60" && o["file"] == "take.wav", "{o:#}");
    let e = call("clean", &json!({"files": "take.wav", "only": "hiss"})).unwrap_err();
    assert!(format!("{e:#}").contains("only cannot be hiss"));
    Ok(())
}

#[test]
fn a_mix_is_taken_apart_and_finished() -> Result<()> {
    let _p = project();
    let x = song(&["Drums", "Bass", "Piano"]);
    save("mix.wav", &x, 2);
    let o = call("separate", &json!({"files": "mix.wav", "into": "drums"}))?;
    let (a, b) = (load(&o["parts"][0]["file"]), load(&o["parts"][1]["file"]));
    let worst = x.iter().zip(a.iter().zip(&b)).map(|(x, (a, b))| (x[0] - a[0] - b[0]).abs().max((x[1] - a[1] - b[1]).abs())).fold(0f32, f32::max);
    assert!(worst < 1e-5 && o["parts"][0]["part"] == "drums", "{worst} {o}");
    let o = call(
        "batch",
        &json!({"calls": [
        {"tool": "master", "files": "mix.wav", "loudness": -12, "out": "loud"},
        {"tool": "convert", "files": "$last.file", "format": ["mp3", "flac", "opus"], "tags": {"title": "Test Song", "artist": "Nobody"}},
        {"tool": "listen", "files": ["$2.made.0.file", "$2.made.1.file"]}]}),
    )?;
    assert_eq!(o["failed"], 0, "{o:#}");
    let heard = &o["results"][2]["answer"]["files"];
    for h in heard.as_array().unwrap() {
        assert!((h["levels"]["loudness"].as_f64().unwrap() + 12.).abs() < 0.4 && h["levels"]["truePeak"].as_f64().unwrap() < 0., "{h}");
        assert!(h["tags"].to_string().contains("Test Song"), "{h}");
    }
    Ok(())
}

#[test]
fn portrait_plan_and_paired_exports() -> Result<()> {
    let _p = project();
    for (name, audio) in [("landscape.mp4", true), ("quiet.mp4", false)] {
        let mut cmd = command("ffmpeg");
        cmd.args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=25:duration=2"]);
        if audio {
            cmd.args(["-f", "lavfi", "-i", "sine=frequency=300:duration=2", "-c:a", "aac"]);
        }
        assert!(cmd.arg(name).status()?.success());
        let plan = call("video_trace", &json!({"video":name}))?;
        if !audio {
            let wrong = json!({"video":"landscape.mp4","plan":plan["file"],"width":180});
            assert!(format!("{:#}", call("reframe", &wrong).unwrap_err()).contains("Different source"));
        }
        let outside = json!({"video":name,"plan":plan["file"],"width":180,"wide":[[1,7]]});
        assert!(format!("{:#}", call("reframe", &outside).unwrap_err()).contains("Wide interval"));
        let settings = json!({"video":name,"plan":plan["file"],"width":180,"wide":[[0,0.5]]});
        let result = call("reframe", &settings)?;
        assert_eq!(result["picture"]["height"], 320);
        assert_eq!(result["picture"]["frameRate"], 25.);
        assert!(Path::new(result["review"].as_str().unwrap()).is_file());
        assert_eq!(result["file"] != result["original"], audio);
        if audio {
            assert_eq!(result["delivery"]["picture"]["untouched"], true);
        }
    }
    Ok(())
}

#[test]
fn a_video_gets_its_sound() -> Result<()> {
    let _p = project();
    for (name, extra) in [("silent.mp4", &["-an"][..]), ("talk.mp4", &["-f", "lavfi", "-i", "sine=frequency=300:duration=4", "-c:a", "aac", "-shortest"][..])] {
        let mut c = command("ffmpeg");
        c.args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=160x90:rate=25:duration=4"]);
        let done = c.args(extra).args(["-pix_fmt", "yuv420p", name]).status()?;
        assert!(done.success(), "{name}");
    }
    save("song.wav", &song(&["Drums"]), 2);
    let o = call("mux", &json!({"video": "silent.mp4", "sound": "song.wav", "at": 0.5}))?;
    assert!(o["picture"]["untouched"] == true && (o["seconds"].as_f64().unwrap() - 4.).abs() < 0.1 && o["soundLaterMs"].as_f64().unwrap().abs() < 2., "{o:#}");
    let y = load(&o["file"]);
    assert!(dsp::db(audio::power(&y[..20000])) < -60. && dsp::db(audio::power(&y[24000..48000])) > -40.);
    assert!(o["warnings"][0].as_str().unwrap().contains("left out"), "{o:#}");
    let o = call("mux", &json!({"video": "talk.mp4", "sound": "song.wav", "keep": -6}))?;
    assert!(o["picture"]["untouched"] == true, "{o:#}");
    let e = call("mux", &json!({"video": "song.wav", "sound": "song.wav"})).unwrap_err();
    assert!(format!("{e:#}").contains("holds no video"), "{e:#}");
    Ok(())
}
