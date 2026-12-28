//! Takes from beginning to end, with the real program and a file in place of
//! the microphone. No microphone is switched on and no window opens.
use anyhow::Result;
use serde_json::{Value, json};
use soundcli::{audio::Sound, wav};
use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

fn tone(hz: f64, seconds: f64, level: f64) -> Vec<[f32; 2]> {
    (0..(seconds * 48000.) as usize).map(|i| [(level * (std::f64::consts::TAU * hz * i as f64 / 48000.).sin()) as f32; 2]).collect()
}
fn run(root: &Path, args: &[&str]) -> Value {
    // Waits until the pipes close, which is also a test: a recording that
    // goes on must not hold them.
    let out = Command::new(env!("CARGO_BIN_EXE_soundcli")).arg("--root").arg(root).args(args).output().unwrap();
    let text = if out.status.success() { &out.stdout } else { &out.stderr };
    serde_json::from_slice(text).unwrap_or_else(|_| panic!("{args:?}: {}", String::from_utf8_lossy(text)))
}
fn project() -> Result<(tempfile::TempDir, Vec<[f32; 2]>)> {
    let d = tempfile::tempdir()?;
    // A voice in a quiet room: silence, two notes, silence.
    let x = [tone(100., 0.4, 0.0005), tone(220., 1.2, 0.3), tone(330., 0.8, 0.3), tone(100., 6., 0.0005)].concat();
    wav::write(&d.path().join("person.wav"), &x, 48000, 2, wav::Width::Float)?;
    Ok((d, x))
}

#[test]
fn a_take_is_started_watched_and_stopped() -> Result<()> {
    let (d, x) = project()?;
    let r = d.path();
    let begun = Instant::now();
    let o = run(r, &["record_start", "verse", "--replay", "person.wav"]);
    assert!(o["status"] == "recording" && o["file"] == "takes/verse.wav" && o["window"] == false, "{o}");
    assert!(begun.elapsed() < Duration::from_secs(4), "The answer waited for the end of the take");
    let e = run(r, &["record_start", "--replay", "person.wav"]);
    assert_eq!(e["error"]["code"], "busy");
    std::thread::sleep(Duration::from_millis(900));
    let s = run(r, &["record_status"]);
    assert!(s["status"] == "recording" && s["microphone"] == "off" && s["pitch"] == "A3" && (s["peak"].as_f64().unwrap() + 10.5).abs() < 0.5, "{s}");
    let o = run(r, &["record_stop"]);
    assert!(o["status"] == "complete" && o["ended"] == "stopped" && o["advice"] == "Good level", "{o}");
    let (_, y) = Sound::open(&r.join("takes/verse.wav"), None)?;
    assert!((y.seconds() - o["seconds"].as_f64().unwrap()).abs() < 0.001 && y.seconds() > 0.8 && y.frames[..] == x[..y.frames.len()]);
    assert_eq!(run(r, &["record_stop"])["error"]["code"], "nothing-running");
    // The same name again never replaces the first take.
    let o = run(r, &["record_start", "verse", "--replay", "person.wav", "--seconds", "1"]);
    assert_eq!(o["file"], "takes/verse (2).wav");
    let o = run(r, &["record_status", "--wait", "10"]);
    assert!(o["ended"] == "the longest time was reached" && (o["seconds"].as_f64().unwrap() - 1.).abs() < 0.1, "{o}");
    let list = run(r, &["record_takes"]);
    assert!(list["takes"].as_array().unwrap().len() == 2 && list["takes"][0]["file"] == "takes/verse (2).wav" && list["takes"][1]["advice"] == "Good level", "{list}");
    Ok(())
}
#[test]
fn a_take_sung_to_a_session_lands_in_its_place() -> Result<()> {
    let (d, x) = project()?;
    let r = d.path();
    let song = json!({"soundcli": "session/1", "tempo": 240, "tracks": [
        {"name": "Drums", "instrument": "drums", "parts": [{"pattern": {"kick": "x...x...x...x..."}, "times": 4}]},
        {"name": "Voice", "instrument": "flute", "parts": [{"notes": "A4:1"}]}]});
    std::fs::write(r.join("song.json"), song.to_string())?;
    let new = run(r, &["session_new", "song", "--session", &format!("@{}", r.join("song.json").display())]);
    assert!(new["error"].is_null(), "{new}");
    let o = run(r, &["record_start", "chorus", "--with", "song", "--at", "3", "--without", "Voice", "--replay", "person.wav"]);
    assert!(o["status"] == "counting" && o["with"] == "song", "{o}");
    let o = run(r, &["record_status", "--wait", "20"]);
    // Four beats of a quarter second and a breath before them, two bars of
    // backing with their echo, and two seconds more.
    assert!(o["ended"] == "the backing ended" && o["seconds"].as_f64().unwrap() > 1.4 + 2. + 2., "{o}");
    assert_eq!(o["clip"], json!({"file": "takes/chorus.wav", "at": "3", "from": 1.4}));
    let clip = format!("tracks.Voice.clips = [{}]", o["clip"]);
    let e = run(r, &["session_edit", "song", "remove tracks.Voice.instrument", "remove tracks.Voice.parts", &clip]);
    assert!(e["error"].is_null(), "{e}");
    run(r, &["session_render", "song", "--only", "Voice", "--out", "voice"]);
    let (_, y) = Sound::open(&r.join("out/voice.wav"), Some(48000))?;
    // What was sung 1.4 s into the take is heard at the start of bar 3.
    let at = |y: &[[f32; 2]], t: f64| y[(t * 48000.) as usize][0];
    let level = at(&y.frames, 2.0502) / at(&x, 1.4502);
    assert!(level > 0.05 && (0..200).all(|i| (at(&y.frames, 2.05 + i as f64 * 1e-4) - level * at(&x, 1.45 + i as f64 * 1e-4)).abs() < 0.02), "{level}");
    Ok(())
}
#[test]
fn silence_ends_a_take_and_a_killed_one_is_saved() -> Result<()> {
    let (d, x) = project()?;
    let r = d.path();
    run(r, &["record_start", "--replay", "person.wav", "--silence", "1.5"]);
    let o = run(r, &["record_status", "--wait", "20"]);
    assert!(o["ended"] == "it was silent" && (3.8..4.6).contains(&o["seconds"].as_f64().unwrap()), "{o}");
    // Somebody ends the recording process by force.
    run(r, &["record_start", "lost", "--replay", "person.wav"]);
    std::thread::sleep(Duration::from_millis(1700));
    let id = std::fs::read_to_string(r.join(".soundcli/record/process"))?;
    let done = if cfg!(windows) { Command::new("taskkill").args(["/F", "/PID", id.trim()]).output()? } else { Command::new("kill").args(["-9", id.trim()]).output()? };
    assert!(done.status.success());
    std::thread::sleep(Duration::from_millis(200));
    let o = run(r, &["record_status"]);
    assert!(o["status"] == "interrupted" && o["message"].as_str().unwrap().contains("are saved"), "{o}");
    let (_, y) = Sound::open(&r.join("takes/lost.wav"), None)?;
    assert!(y.seconds() >= 1. && y.frames[..] == x[..y.frames.len()], "{}", y.seconds());
    Ok(())
}
#[test]
fn wrong_wishes_are_refused_before_anybody_sings() -> Result<()> {
    let (d, _) = project()?;
    let r = d.path();
    for (args, code, say) in [
        (vec!["record_start", "../out", "--replay", "person.wav"], "outside", "inside the project"),
        (vec!["record_start", "--replay", "person.wav", "--inputs", "3"], "no-recording", "no input 3"),
        (vec!["record_start", "--replay", "person.wav", "--with", "nothing"], "no-file", "neither a session nor"),
        (vec!["record_start", "--replay", "person.wav", "--click"], "missing-setting", "needs a tempo"),
        (vec!["record_start", "--replay", "nobody.wav"], "no-file", "nobody.wav"),
    ] {
        let e = run(r, &args);
        assert!(e["error"]["code"] == code && e["error"]["message"].as_str().unwrap().contains(say), "{args:?}: {e}");
    }
    assert_eq!(run(r, &["record_status"])["microphone"], "off");
    assert!(!r.join("takes/take.wav").exists());
    let takes = run(r, &["record_takes"]);
    assert_eq!(takes, json!({"takes": []}));
    Ok(())
}
