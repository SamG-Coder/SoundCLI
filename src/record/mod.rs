//! Recording. A process of its own owns the microphone and writes the file, so
//! closing a window or a terminal never costs a take. Everyone else reads a
//! small note about the take, which is renewed a dozen times a second.
#[cfg(feature = "record")]
mod capture;
pub mod panel;
pub mod tape;
#[cfg(all(windows, feature = "record"))]
pub mod window;

use crate::{
    audio::Sound,
    command, dsp, files, problem,
    session::{self, Song},
    times, wav,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tape::Tape;

/// Notes of a running recording. Nothing here is needed afterwards.
const HOME: &str = ".soundcli/record";
/// First argument of the process that records.
const RECORD: &str = "__record";
const WINDOW: &str = "__window";
/// Seconds recorded after the backing has ended, for the last note.
const TAIL: f64 = 2.;

fn place(name: &str) -> PathBuf {
    Path::new(HOME).join(name)
}
fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// What a take should be.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Wish {
    /// Name of the file, or nothing for "take".
    pub name: Option<String>,
    pub device: Option<String>,
    /// Inputs of the device to keep, counted from 1.
    pub inputs: Vec<usize>,
    /// Longest take, and the pause that ends one.
    pub seconds: Option<f64>,
    pub silence: Option<f64>,
    pub playback: Option<Playback>,
    /// Words for the person, such as the lyrics.
    pub say: Option<String>,
    /// A file that plays the part of the microphone.
    pub replay: Option<String>,
}
/// What the person hears while recording.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Playback {
    pub file: Option<String>,
    /// Where in the file the backing begins, and how long it is from there.
    pub from: f64,
    pub length: Option<f64>,
    pub gain: f64,
    /// Seconds before the backing begins.
    pub lead: f64,
    /// Clicks in seconds from the start of the backing, and whether they are strong.
    pub beats: Vec<(f64, bool)>,
    /// Name of the backing, and the place in the session where it begins.
    pub of: String,
    pub at: Option<Value>,
}
/// Where the backing is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cue {
    /// Beats of the count-in heard so far.
    pub count: usize,
    /// The count-in is not over.
    pub waits: bool,
    /// Seconds in the take at which the backing begins.
    pub begins: Option<f64>,
    /// Seconds of the backing heard so far.
    pub played: f64,
}
/// Something that delivers sound as time passes.
trait Source {
    fn rate(&self) -> u32;
    fn channels(&self) -> usize;
    fn about(&self) -> Value;
    /// Append what has arrived. False means that nothing more will follow.
    fn read(&mut self, out: &mut Vec<f32>) -> Result<bool>;
    /// Switch the input off. What is under way can still be read.
    fn close(&mut self);
    fn cue(&self) -> Cue {
        Cue::default()
    }
    fn jumps(&self) -> usize {
        0
    }
}
/// A file in place of a microphone, as fast as it would be spoken. A backing is
/// not played, but the take is placed as if it were.
struct Replay {
    sound: Sound,
    playback: Option<Playback>,
    begun: Instant,
    at: usize,
    open: bool,
}
impl Source for Replay {
    fn rate(&self) -> u32 {
        self.sound.rate
    }
    fn channels(&self) -> usize {
        2
    }
    fn about(&self) -> Value {
        json!({"name": "a file", "replay": true, "sampleRate": self.sound.rate, "channels": 2})
    }
    fn read(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        let to = ((self.begun.elapsed().as_secs_f64() * self.sound.rate as f64) as usize).min(self.sound.frames.len());
        if self.open {
            out.extend(self.sound.frames[self.at..to].iter().flatten());
            self.at = to;
        }
        Ok(self.open && to < self.sound.frames.len())
    }
    fn close(&mut self) {
        self.open = false;
    }
    fn cue(&self) -> Cue {
        let Some(p) = &self.playback else { return Cue::default() };
        let t = self.at as f64 / self.sound.rate as f64;
        Cue { count: p.beats.iter().filter(|b| b.0 < 0. && b.0 + p.lead < t).count(), waits: t < p.lead, begins: Some(p.lead), played: (t - p.lead).max(0.) }
    }
}
pub fn headless() -> bool {
    std::env::var("SOUNDCLI_HEADLESS").as_deref() == Ok("1")
}
fn indicator_ready() -> bool {
    #[cfg(all(windows, feature = "record"))]
    {
        window_open() && window::visible()
    }
    #[cfg(not(all(windows, feature = "record")))]
    {
        false
    }
}
fn source(w: &Wish) -> Result<Box<dyn Source>> {
    if let Some(f) = &w.replay {
        let (_, sound) = Sound::open(Path::new(f), None)?;
        return Ok(Box::new(Replay { sound, playback: w.playback.clone(), begun: Instant::now(), at: 0, open: true }));
    }
    ensure!(headless() || indicator_ready(), problem("no-window", "Recorder indicator unavailable", "Open the Windows recorder or explicitly enable headless recording"));
    #[cfg(feature = "record")]
    return Ok(Box::new(capture::Live::open(w)?));
    #[cfg(not(feature = "record"))]
    Err(no_input())
}
#[cfg(not(feature = "record"))]
fn no_input() -> anyhow::Error {
    problem("no-microphone", "This copy of soundCLI was built without microphone support", "Build it with the feature record")
}
/// All microphones. Asking for them does not switch any of them on.
pub fn devices() -> Result<Value> {
    #[cfg(feature = "record")]
    return capture::devices();
    #[cfg(not(feature = "record"))]
    Err(no_input())
}

fn lock(name: &str) -> Result<File> {
    files::folder(HOME)?;
    File::options().create(true).truncate(false).write(true).open(place(name)).context("The notes of the recorder cannot be opened")
}
/// Somebody holds this lock. The system frees it when a process ends.
fn held(name: &str) -> bool {
    place(name).exists() && lock(name).is_ok_and(|f| f.try_lock().is_err())
}
/// A recording is under way in this project.
pub fn active() -> bool {
    held("take.lock")
}
pub fn window_open() -> bool {
    held("window.lock")
}
/// The take is not finished.
pub fn busy(v: &Value) -> bool {
    matches!(v["status"].as_str(), Some("starting" | "counting" | "recording" | "saving"))
}
/// The current take, or the last one.
pub fn state() -> Option<Value> {
    let look = || files::read(place("take.json")).ok();
    let v = look()?;
    // A process needs a moment to start.
    let new = v["status"] == "starting" && now().saturating_sub(v["since"].as_u64().unwrap_or(0)) < 10_000;
    if !busy(&v) || new || active() {
        return Some(v);
    }
    // It may have finished between the two looks.
    let mut v = look()?;
    if busy(&v) {
        let file = PathBuf::from(v["file"].as_str().unwrap_or_default());
        let kept = wav::mend(&file).ok().flatten();
        v["status"] = json!("interrupted");
        v["message"] = json!(match &kept {
            Some(h) => format!("The recorder was ended from outside. The first {:.1} s are saved", h.frames as f64 / h.rate as f64),
            None => "The recorder was ended from outside before anything was saved".into(),
        });
        v["seconds"] = json!(kept.map_or(0., |h| h.frames as f64 / h.rate as f64));
        let _ = files::write(place("take.json"), &v);
        let _ = keep(&v);
    }
    Some(v)
}
/// The note that stays beside the recording.
fn keep(v: &Value) -> Result<()> {
    let mut o = v.clone();
    let gone = ["since", "peak", "pitch", "count", "backing"];
    o.as_object_mut().context("The note is not an object")?.retain(|k, _| !gone.contains(&k.as_str()));
    files::write(note_of(Path::new(v["file"].as_str().context("The take has no file")?)), &o)
}
fn note_of(file: &Path) -> PathBuf {
    file.with_extension("json")
}

/// Run this program again as a process that outlives the one that asked.
fn launch(word: &str) -> Result<()> {
    #[cfg(windows)]
    keep_pipes()?;
    let mut c = command(std::env::current_exe()?.to_str().context("The program has an unusual name")?);
    if files::strict() {
        c.env("SOUNDCLI_STRICT", "1");
    }
    c.arg(word).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Without a console window, and not reached by Ctrl+C in this one.
        c.creation_flags(0x0800_0000 | 0x0000_0200);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let mut child = c.spawn().context("The recorder cannot be started")?;
    std::thread::spawn(move || child.wait());
    Ok(())
}
/// Windows hands every inheritable handle to a child. Whoever reads our output
/// through a pipe would then wait until the recording ends.
#[cfg(windows)]
fn keep_pipes() -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT, SetHandleInformation};
    for h in [std::io::stdin().as_raw_handle(), std::io::stdout().as_raw_handle(), std::io::stderr().as_raw_handle()] {
        let mut flags = 0;
        // SAFETY: the streams stay open. Only their inheritance changes, and a
        // missing or foreign handle is reported by the first call.
        let failed = unsafe { GetHandleInformation(h, &mut flags) != 0 && flags & HANDLE_FLAG_INHERIT != 0 && SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) == 0 };
        ensure!(!failed, "The output of this program cannot be protected");
    }
    Ok(())
}

/// Start a take in a process of its own and wait until sound arrives.
pub fn start(w: &Wish) -> Result<Value> {
    let running = || problem("busy", "A recording is under way", "Wait for it with record_status --wait, or end it with record_stop");
    ensure!(!active(), running());
    if let Some(v) = state().filter(busy) {
        ensure!(v["status"] != "starting", running());
    }
    let file = files::output(w.name.as_deref().unwrap_or("take"), files::TAKES, "wav")?;
    let _ = std::fs::remove_file(place("stop"));
    files::write(place("wish.json"), &serde_json::to_value(w)?)?;
    files::write(place("take.json"), &json!({"file": files::show(&file), "status": "starting", "since": now()}))?;
    launch(RECORD)?;
    let begun = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(40));
        let v = state().context("The note of the take is missing")?;
        match v["status"].as_str() {
            Some("starting") if begun.elapsed() < Duration::from_secs(15) => {}
            Some("starting") => return Err(problem("no-recording", "The recorder did not start", "Run doctor and record_devices")),
            Some("failed") => return Err(problem("no-recording", v["message"].as_str().unwrap_or("The recording failed"), "Look at record_devices")),
            _ => return Ok(v),
        }
    }
}
/// Ask the running take to end. It takes a moment to be saved.
pub fn ask_to_stop() -> Result<()> {
    files::folder(HOME)?;
    std::fs::write(place("stop"), "").context("The recorder cannot be asked to stop")
}

/// The process that records. Its answer is the note.
fn record() -> Result<()> {
    let own = lock("take.lock")?;
    ensure!(own.try_lock().is_ok(), "Another recording is under way");
    let mut v = files::read(place("take.json"))?;
    ensure!(v["status"] == "starting", "Nobody asked for this recording");
    std::fs::write(place("process"), std::process::id().to_string())?;
    let done = files::read(place("wish.json")).and_then(|w| Ok(serde_json::from_value::<Wish>(w)?)).and_then(|w| take(&w, &mut v));
    if let Err(e) = done {
        v["status"] = json!("failed");
        v["message"] = json!(format!("{e:#}"));
    }
    if v["status"] != "failed" || Path::new(v["file"].as_str().unwrap_or_default()).exists() {
        keep(&v)?;
    }
    files::write(place("take.json"), &v)
}
fn take(w: &Wish, v: &mut Value) -> Result<()> {
    let path = PathBuf::from(files::text(v, "file")?);
    let require_window = w.replay.is_none() && !headless();
    let mut s = source(w)?;
    let (rate, channels) = (s.rate(), s.channels());
    for i in &w.inputs {
        ensure!((1..=channels).contains(i), problem("bad-value", format!("The microphone has no input {i}"), format!("It has {channels}")));
    }
    let keep: Vec<usize> = if w.inputs.is_empty() { (0..channels.min(2)).collect() } else { w.inputs.iter().map(|i| i - 1).collect() };
    let mut tape = Tape::new(&path, rate, channels, keep)?;
    let show = |v: &Value| {
        // A reader on Windows can hold the file for a moment. The next note is near.
        let _ = files::write(place("take.json"), v);
    };
    v["input"] = s.about();
    if let Some(p) = &w.playback {
        v["with"] = json!(p.of);
    }
    let mut block = Vec::new();
    let mut window_check = Instant::now();
    let mut told: Option<Instant> = None;
    let mut warnings = Vec::new();
    let longest = |s: &dyn Source| match (w.seconds, w.playback.as_ref().and_then(|p| p.length)) {
        (Some(n), _) => n,
        (None, Some(n)) => s.cue().begins.map_or(f64::MAX, |b| b + n + TAIL),
        (None, None) => 3600.,
    };
    let reason = loop {
        block.clear();
        let more = match s.read(&mut block) {
            Ok(more) => more,
            Err(e) => {
                tape.push(&block)?;
                ensure!(tape.seconds() > 0., "{e:#}");
                warnings.push(format!("{e:#}. Everything until then is saved"));
                break "the input failed";
            }
        };
        tape.push(&block)?;
        let cue = s.cue();
        if tape.seconds() > 0. && told.is_none_or(|t| t.elapsed() > Duration::from_millis(80)) {
            let now = tape.look();
            for k in ["seconds", "peak", "highest", "clipped", "pitch"] {
                v[k] = now[k].clone();
            }
            v["status"] = json!(if cue.waits { "counting" } else { "recording" });
            (v["count"], v["backing"]) = (json!(cue.waits.then_some(cue.count)), json!(w.playback.is_some().then(|| dsp::r(cue.played, 2))));
            v.as_object_mut().unwrap().retain(|_, x| !x.is_null());
            show(v);
            told = Some(Instant::now());
        }
        if require_window && window_check.elapsed() >= Duration::from_millis(150) {
            window_check = Instant::now();
            if !window_open() {
                break "recorder window closed";
            }
        }
        if place("stop").exists() {
            break "stopped";
        } else if tape.seconds() >= longest(&*s) {
            break if w.seconds.is_none() && w.playback.is_some() { "the backing ended" } else { "the longest time was reached" };
        } else if !more {
            break "the sound ended";
        } else if w.silence.is_some_and(|n| tape.over(n)) {
            break "it was silent";
        }
        std::thread::sleep(Duration::from_millis(12));
    };
    let (cue, jumps) = (s.cue(), s.jumps());
    s.close();
    block.clear();
    if reason != "the input failed" && s.read(&mut block).is_ok() {
        tape.push(&block)?;
    }
    v["status"] = json!("saving");
    show(v);
    let seconds = tape.seconds();
    let clipped = tape.finish()?;
    ensure!(seconds > 0., "No sound arrived");
    let judged = tape::judge(&path, clipped)?;
    (v["seconds"], v["ended"]) = (dsp::r(seconds, 3), json!(reason));
    for k in ["levels", "short", "advice", "clipped"] {
        v[k] = judged[k].clone();
    }
    warnings.extend(judged["warnings"].as_array().into_iter().flatten().filter_map(|w| w.as_str().map(str::to_owned)));
    if jumps > 1 {
        warnings.push(format!("The clock of the microphone jumped {}. Listen for gaps", times(jumps)));
    }
    if let Some(p) = &w.playback {
        match cue.begins {
            Some(b) => {
                // The clip puts the take where it was sung, without the count-in.
                let mut c = json!({"file": v["file"], "at": p.at.clone().unwrap_or(json!(0)), "from": dsp::r(b.max(0.), 4)});
                if b < 0. {
                    c["at"] = json!(format!("{:.4} s", p.from - b));
                }
                v["clip"] = c;
            }
            None if p.file.is_some() => warnings.push("The sound system gave no time for the backing, so the take must be placed by ear".into()),
            None => {}
        }
    }
    if !warnings.is_empty() {
        v["warnings"] = json!(warnings);
    }
    v["status"] = json!("complete");
    v.as_object_mut().unwrap().retain(|k, x| !x.is_null() && !["peak", "pitch", "count", "backing"].contains(&k.as_str()));
    Ok(())
}

/// The file and the beats of a session for the headphones.
pub fn from_session(name: &str, at: Option<&str>, without: &[String], count: Option<f64>, click: bool) -> Result<Playback> {
    let (name, v) = session::open(Some(name))?;
    let song = Song::read(&v)?;
    let mut only = Vec::new();
    for w in without {
        ensure!(
            song.strips().any(|s| s.name.eq_ignore_ascii_case(w)),
            problem(
                "unknown-name",
                format!("The session has no track {w}"),
                format!("There are {}", song.strips().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", "))
            )
        );
    }
    if !without.is_empty() {
        only = song.strips().map(|s| s.name.clone()).filter(|n| !without.iter().any(|w| w.eq_ignore_ascii_case(n))).collect();
    }
    let r = session::render(&song, &session::Options { only, ..Default::default() })?;
    files::folder(HOME)?;
    let file = place("backing.wav");
    wav::write(&file, &r.mix, r.rate, 2, wav::Width::Float)?;
    // A plain number counts bars where there are any, and seconds elsewhere.
    let at = match at {
        None => json!(0),
        Some(t) => t.parse::<f64>().ok().filter(|_| !song.clock.musical()).map_or(json!(t), |n| json!(n)),
    };
    let from = song.clock.place(&at)?;
    let end = r.mix.len() as f64 / r.rate as f64;
    ensure!((0. ..end).contains(&from), problem("bad-time", format!("The session ends after {end:.1} s"), "Choose an earlier place"));
    let mut p = Playback { file: Some(files::show(&file)), from, length: Some(end - from), of: name, at: Some(at), ..Default::default() };
    if song.clock.musical() {
        let q = song.clock.quarter(from);
        let (beat, bar) = (song.clock.beat_length(q), song.clock.bar_length(q));
        let step = song.clock.seconds(q + beat) - song.clock.seconds(q);
        count_in(&mut p, count.unwrap_or((bar / beat).round()), step, (bar / beat).round() as usize);
        if click {
            p.beats.extend(song.clock.beats(end).into_iter().filter(|b| b.0 >= from - 1e-6).map(|(t, strong)| (t - from, strong)));
        }
    } else {
        count_in(&mut p, count.unwrap_or(3.), 1., 0);
    }
    Ok(p)
}
/// Clicks before the backing. The last bar of them is counted like any other.
pub fn count_in(p: &mut Playback, count: f64, step: f64, bar: usize) {
    let n = count.round() as usize;
    p.beats = (0..n).map(|i| (-((n - i) as f64) * step, bar > 0 && (n - i).is_multiple_of(bar))).collect();
    p.lead = n as f64 * step + 0.4;
}

/// Everything in the folder of takes, the newest first.
pub fn takes(count: usize) -> Result<Vec<Value>> {
    let mut list: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(files::TAKES)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|e| e.to_str()).is_some_and(|e| ["wav", "flac", "mp3", "m4a", "opus", "ogg", "aif", "aiff"].contains(&e.to_lowercase().as_str()))
        })
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .collect();
    list.sort_by(|a, b| b.cmp(a));
    Ok(list
        .into_iter()
        .take(count)
        .map(|(_, p)| {
            let mut o = json!({"file": files::show(&p)});
            match files::read(note_of(&p)) {
                Ok(n) => {
                    for k in ["seconds", "status", "ended", "advice", "with", "clip", "warnings"] {
                        if !n[k].is_null() {
                            o[k] = n[k].clone();
                        }
                    }
                }
                Err(_) => {
                    if let Some(s) = crate::media::probe(&p).ok().and_then(|i| i.duration) {
                        o["seconds"] = dsp::r(s, 3);
                    }
                }
            }
            o
        })
        .collect())
}

/// Prepare the window for a take and bring it to the front.
pub fn open_window(w: &Wish) -> Result<()> {
    #[cfg(all(windows, feature = "record"))]
    {
        files::folder(HOME)?;
        files::write(place("request.json"), &json!({"since": now(), "wish": serde_json::to_value(w)?}))?;
        show_window()
    }
    #[cfg(not(all(windows, feature = "record")))]
    {
        let _ = (w, WINDOW);
        Err(problem("no-window", "The recorder window exists only on Windows so far", "Use replay, or set SOUNDCLI_HEADLESS=1 before requesting a live take"))
    }
}
#[cfg(all(windows, feature = "record"))]
fn show_window() -> Result<()> {
    if window_open() {
        window::raise();
    } else {
        launch(WINDOW)?;
    }
    let begun = Instant::now();
    while !indicator_ready() {
        ensure!(begun.elapsed() < Duration::from_secs(8), problem("no-window", "The recorder window did not open", "Start soundcli-recorder by hand"));
        std::thread::sleep(Duration::from_millis(40));
    }
    Ok(())
}
/// What the window was last prepared for, and when.
pub fn request() -> Option<(u64, Wish)> {
    let v = files::read(place("request.json")).ok()?;
    Some((v["since"].as_u64()?, serde_json::from_value(v["wish"].clone()).ok()?))
}

/// Do the work of a helper process, when this is one.
pub fn helper(list: &[String]) -> Option<i32> {
    let done = match list.first()?.as_str() {
        RECORD => record(),
        #[cfg(all(windows, feature = "record"))]
        WINDOW => window::run(),
        _ => return None,
    };
    Some(done.is_err() as i32)
}
/// The program soundcli-recorder: the window by itself.
pub fn main(list: Vec<String>) -> i32 {
    if let Some(code) = helper(&list) {
        return code;
    }
    #[cfg(all(windows, feature = "record"))]
    {
        let done = files::enter(list.first().map(String::as_str)).and_then(|_| {
            if window_open() {
                window::raise();
                return Ok(());
            }
            window::run()
        });
        if let Err(e) = done {
            window::complain(&format!("{e:#}"));
            return 1;
        }
        0
    }
    #[cfg(not(all(windows, feature = "record")))]
    {
        eprintln!("The recorder window exists only on Windows so far. Use soundcli record_start and soundcli record_stop.");
        1
    }
}
