//! Recording a person: prepare the window, start, watch, stop, and find takes.
use super::{Tool, seconds};
use crate::{
    audio::Sound,
    files,
    param::{Param, Values, auto, file, flag, list, num, text},
    problem, progress,
    record::{self, Playback, Wish},
    session,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const WISH: &[Param] = &[
    text("name", "Name of the take. It becomes takes/NAME.wav, with a number when that exists"),
    text("device", "Microphone: its name, a part of the name, or its id from record_devices. Usually the one the system uses"),
    list("inputs", "Inputs of the device to keep, counted from 1, such as 2 for the second socket. Usually the first two"),
    auto("seconds", "s", 1., 10800., "Longest take. Usually one hour, or the length of the backing"),
    auto("silence", "s", 1., 120., "End by itself after this much silence, once something was heard"),
    text("with", "Backing for the headphones: a session or a sound file"),
    text("at", "Where the backing begins: a bar or beat of the session such as 9 or 9.3, or seconds in a file"),
    list("without", "Tracks of the session to leave out, such as the voice that is recorded again"),
    auto("count-in", "", 0., 32., "Beats before the backing. Usually one bar"),
    auto("tempo", "BPM", 20., 400., "Tempo of the count-in when no session gives it. Without a backing the click goes on through the take"),
    flag("click", false, "Go on clicking through the backing"),
    num("backing-gain", "dB", -60., 12., -3., "Level of the backing"),
    text("say", "Words to show in the window, such as the lyrics or how to sing them"),
    file("replay", "Take the sound of this file instead of a microphone, to try something out. No microphone is switched on"),
];

pub const LIST: &[Tool] = &[
    Tool {
        name: "record_open",
        about: "Open the recorder window for a person, prepared for one take: with a name, a backing in the headphones, a count-in and the lyrics. The microphone stays off until the person presses Record. Then wait with record_status.",
        params: WISH,
        needs: &[],
        plain: &["name"],
        example: "soundcli record_open verse --with night-drive --at 9 --say \"Second verse, softly\"",
        reads: false,
        run: open,
    },
    Tool {
        name: "record_start",
        about: "Switch the microphone on and record at once. Only do this when the person asked for it. Requires a ready Windows recorder or explicit headless configuration. Direct MCP capture requires host opt-in. The answer comes when sound arrives, the take goes on by itself.",
        params: WISH,
        needs: &[],
        plain: &["name"],
        example: "soundcli record_start idea --silence 5",
        reads: false,
        run: start,
    },
    Tool {
        name: "record_status",
        about: "Show the running take with its length, level and pitch, or the last one with its levels and advice. With wait it answers when the take is finished, also when the person still has to press Record.",
        params: &[num("wait", "s", 0., 3600., 0., "Longest time to wait for the end of the take")],
        needs: &[],
        plain: &[],
        example: "soundcli record_status --wait 600",
        reads: true,
        run: status,
    },
    Tool {
        name: "record_stop",
        about: "End the running take, wait until it is saved and answer with its length, levels and advice, and with the clip that places it in the session it was sung to.",
        params: &[],
        needs: &[],
        plain: &[],
        example: "soundcli record_stop",
        reads: false,
        run: stop,
    },
    Tool {
        name: "record_devices",
        about: "List the microphones and other inputs of this computer, the usual one first. Asking does not switch any of them on.",
        params: &[],
        needs: &[],
        plain: &[],
        example: "soundcli record_devices",
        reads: true,
        run: |_| record::devices(),
    },
    Tool {
        name: "record_takes",
        about: "List the recordings in the folder takes, the newest first, with length, advice and the clip that places each one in its session.",
        params: &[num("count", "", 1., 1000., 20., "How many to list")],
        needs: &[],
        plain: &[],
        example: "soundcli record_takes --count 5",
        reads: true,
        run: |v| Ok(json!({"takes": record::takes(v.num("count") as usize)?})),
    },
];

fn wish(v: &Values) -> Result<Wish> {
    let mut inputs = Vec::new();
    for i in v.list("inputs").iter().flat_map(|l| l.split(',')) {
        inputs.push(
            i.trim()
                .parse()
                .ok()
                .filter(|n| (1..=64).contains(n))
                .ok_or_else(|| problem("bad-value", format!("inputs cannot be {i}"), "Count from 1, such as 1 or 1,2"))?,
        );
    }
    ensure!(inputs.len() <= 2, problem("bad-value", "A take has one or two channels", "Record the others as takes of their own"));
    if let Some(n) = v.text("name") {
        // A name that leads elsewhere should fail before anybody sings.
        files::output(n, files::TAKES, "wav")?;
    }
    let replay = v.text("replay").map(|f| files::input(f).map(|p| files::show(&p))).transpose()?;
    Ok(Wish {
        name: v.text("name").map(str::to_owned),
        device: v.text("device").map(str::to_owned),
        inputs,
        seconds: v.maybe("seconds"),
        silence: v.maybe("silence"),
        playback: playback(v)?,
        say: v.text("say").map(str::to_owned),
        replay,
    })
}
fn playback(v: &Values) -> Result<Option<Playback>> {
    let (count, tempo) = (v.maybe("count-in"), v.maybe("tempo"));
    let mut p = match v.text("with") {
        Some(name) if session::names().contains(&files::slug(name)) => {
            let without: Vec<String> = v.list("without").iter().flat_map(|l| l.split(',')).map(|n| n.trim().to_owned()).collect();
            record::from_session(name, v.text("at"), &without, count, v.flag("click"))?
        }
        Some(name) => {
            let path = files::input(name)
                .map_err(|_| problem("no-file", format!("{name} is neither a session nor a sound file"), format!("Sessions are {}", session::names().join(", "))))?;
            let (_, s) = Sound::open(&path, None)?;
            let from = v.text("at").map_or(Ok(0.), |t| seconds(&json!(t)))?;
            ensure!((0. ..s.seconds()).contains(&from), problem("bad-time", format!("The file lasts {:.1} s", s.seconds()), "Choose an earlier place"));
            let length = s.seconds() - from;
            let mut p = Playback { file: Some(files::show(&path)), from, length: Some(length), of: files::show(&path), at: Some(json!(from)), ..Playback::default() };
            click(&mut p, count, tempo, v.flag("click").then_some(length));
            p
        }
        None if tempo.is_some() || v.flag("click") => {
            ensure!(tempo.is_some(), problem("missing-setting", "A click needs a tempo", "Add --tempo 96"));
            let mut p = Playback { of: format!("a click at {} BPM", tempo.unwrap_or(0.)), ..Playback::default() };
            click(&mut p, count, tempo, Some(v.maybe("seconds").unwrap_or(3600.)));
            p
        }
        None => return Ok(None),
    };
    p.gain = v.num("backing-gain");
    Ok(Some(p))
}
/// Beats for a backing without a tempo of its own. They go on for `length`.
fn click(p: &mut Playback, count: Option<f64>, tempo: Option<f64>, length: Option<f64>) {
    let step = tempo.map_or(1., |t| 60. / t);
    record::count_in(p, count.unwrap_or(if tempo.is_some() { 4. } else { 3. }), step, if tempo.is_some() { 4 } else { 0 });
    if let (Some(n), Some(_)) = (length, tempo) {
        p.beats.extend((0..(n / step).ceil() as usize).map(|i| (i as f64 * step, i % 4 == 0)));
    }
}

fn open(v: &Values) -> Result<Value> {
    let w = wish(v)?;
    ensure!(!record::active(), problem("busy", "A recording is under way", "Wait for it with record_status --wait, or end it with record_stop"));
    record::open_window(&w)?;
    Ok(
        json!({"window": "open", "microphone": "off", "prepared": prepared(&w), "next": "The person presses Record. record_status --wait 600 answers when the take is finished"}),
    )
}
fn prepared(w: &Wish) -> Value {
    let mut o = json!({"name": w.name.as_deref().unwrap_or("take")});
    if let Some(p) = &w.playback {
        o["with"] = json!(p.of);
        o["countInSeconds"] = crate::dsp::r(p.lead, 2);
    }
    o
}
fn start(v: &Values) -> Result<Value> {
    let w = wish(v)?;
    let live = w.replay.is_none();
    ensure!(
        !live || crate::mcp::microphone_permitted(),
        problem(
            "mic-permission",
            "Immediate microphone capture is disabled on this MCP server",
            "Use record_open for a person to click Record, or explicitly enable SOUNDCLI_MCP_MIC=1 on the host"
        )
    );
    let window = live && !record::headless();
    if window && !record::active() {
        record::open_window(&w)?;
    }
    let mut o = record::start(&w)?;
    o["window"] = json!(window);
    if live && !window {
        o["warnings"] = json!(["Headless microphone recording is enabled. Use record_stop to finish."]);
    }
    o["next"] = json!("record_stop ends the take, record_status --wait 600 waits for its end");
    Ok(tidy(o))
}
/// Leave out what only the recorder itself needs.
fn tidy(mut o: Value) -> Value {
    if let Some(m) = o.as_object_mut() {
        m.retain(|k, _| !["since", "short"].contains(&k.as_str()));
    }
    o
}
fn status(v: &Values) -> Result<Value> {
    let (begun, most) = (Instant::now(), v.num("wait"));
    let asked = record::request().map(|r| r.0);
    let mut told = -1.;
    loop {
        let s = record::state();
        let running = s.as_ref().is_some_and(record::busy);
        // The window is prepared, and the person has not pressed Record yet.
        let due = !running && asked.is_some_and(|a| s.as_ref().is_none_or(|s| s["since"].as_u64() < Some(a)));
        let (open, waited) = (record::window_open(), begun.elapsed().as_secs_f64());
        if waited < most && (running || due && open) {
            progress::check()?;
            if waited - told >= 1. {
                told = waited;
                progress::say(
                    waited / most,
                    &if running {
                        format!("Recording, {:.0} s", s.as_ref().and_then(|s| s["seconds"].as_f64()).unwrap_or(0.))
                    } else {
                        "Waiting for the person to press Record".into()
                    },
                );
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let mut o = match s {
            Some(s) if !due => tidy(s),
            _ if due && open => json!({"status": "waiting", "message": "The person has not pressed Record yet"}),
            _ if due => json!({"status": "nothing", "message": "The window was closed without a recording"}),
            _ => json!({"status": "nothing", "message": "Nothing was recorded in this project yet"}),
        };
        // A file that is played instead of a person needs no microphone.
        o["microphone"] = json!(if running && o["input"]["replay"] != true { "on" } else { "off" });
        o["window"] = json!(open);
        return Ok(o);
    }
}
fn stop(_: &Values) -> Result<Value> {
    let running = || record::state().filter(record::busy).is_some();
    ensure!(running(), problem("nothing-running", "No recording is under way", "record_takes lists finished ones"));
    record::ask_to_stop()?;
    let begun = Instant::now();
    while running() {
        ensure!(begun.elapsed() < Duration::from_secs(60), problem("still-saving", "The take is still being saved", "Look again with record_status"));
        progress::check()?;
        std::thread::sleep(Duration::from_millis(40));
    }
    let o = tidy(record::state().unwrap_or_default());
    ensure!(
        o["status"] == "complete" || o["status"] == "interrupted",
        problem("no-recording", o["message"].as_str().unwrap_or("The recording failed"), "Look at record_devices")
    );
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clicks_lead_into_the_backing() {
        let mut p = Playback::default();
        click(&mut p, None, Some(120.), Some(1.9));
        assert_eq!(p.beats, [(-2., true), (-1.5, false), (-1., false), (-0.5, false), (0., true), (0.5, false), (1., false), (1.5, false)]);
        assert_eq!(p.lead, 2.4);
        // Without a tempo there are three even seconds and nothing more.
        click(&mut p, None, None, Some(10.));
        assert_eq!(p.beats, [(-3., false), (-2., false), (-1., false)]);
        // A pick-up of six beats has its strong one where the bar begins.
        click(&mut p, Some(6.), Some(60.), None);
        assert_eq!(p.beats.iter().map(|b| b.1).collect::<Vec<_>>(), [false, false, true, false, false, false]);
    }
}
