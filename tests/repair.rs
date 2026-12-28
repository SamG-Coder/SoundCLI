//! A session with planted faults, repaired by the program itself.
use anyhow::Result;
use serde_json::{Value, json};
use soundcli::{
    audio::{self, Sound},
    files, fx, session, tools,
};

/// Sung vowels on slowly changing notes: a buzz through three formants.
fn voice(seconds: f64) -> Vec<[f32; 2]> {
    let rate = 48000.;
    let mut phase = 0f64;
    let mut x: Vec<[f32; 2]> = (0..(seconds * rate) as usize)
        .map(|i| {
            let t = i as f64 / rate;
            let note = [220., 246.9, 261.6, 196.][(t / 1.5) as usize % 4];
            phase += note * (1. + 0.004 * (std::f64::consts::TAU * 5.3 * t).sin()) / rate;
            let open = ((t % 1.5) / 0.05).min((1.3 - t % 1.5) / 0.08).clamp(0., 1.);
            let buzz: f64 = (1..=24).map(|k| (std::f64::consts::TAU * phase * k as f64).sin() / k as f64).sum();
            [(0.1 * open * buzz) as f32; 2]
        })
        .collect();
    let chain =
        fx::parse(&json!("bell freq=650 gain=9 q=3 | bell freq=1100 gain=7 q=4 | bell freq=2600 gain=8 q=5 | low-pass freq=7000"), &soundcli::clock::Clock::steady(100.))
            .unwrap();
    fx::run(&chain, &fx::Job { rate: 48000, clock: &soundcli::clock::Clock::steady(100.), scale: None, other: &fx::from_file(48000) }, &mut x).unwrap();
    x
}

#[test]
fn planted_faults_are_found_repaired_and_can_be_brought_back() -> Result<()> {
    let root = tempfile::tempdir()?;
    files::enter(root.path().to_str())?;
    // A take with mains hum and three clicks.
    let mut x = voice(12.8);
    for (i, v) in x.iter_mut().enumerate() {
        let t = i as f64 / 48000.;
        let hum: f64 = [(50., 1.), (100., 0.5), (150., 0.6), (250., 0.2)].iter().map(|(hz, a)| a * (std::f64::consts::TAU * hz * t).sin()).sum();
        *v = v.map(|s| s + (0.02 * hum) as f32);
    }
    for at in [2.31, 8.77, 11.02] {
        let i = (at * 48000.) as usize;
        x[i..i + 3].iter_mut().for_each(|v| *v = [0.5; 2]);
    }
    let take = files::output("take", "takes", "wav")?;
    audio::save(&take, &Sound::new(x, 48000), audio::Format::parse("wav", Some(24), None)?, &[])?;
    let v = json!({"soundcli": "session/1", "tempo": 150, "key": "A minor", "tracks": [
        {"name": "Voice", "role": "lead-vocal", "clips": [{"file": files::show(&take)}], "gain": -2},
        {"name": "Drums", "instrument": "drums", "gain": -8, "parts": [{"pattern": {"kick": "x.......x.......", "snare": "....x.......x...", "hat": "x.x.x.x.x.x.x.x."}, "times": 8}]},
        // The left and right channel of this bass mostly cancel.
        {"name": "Bass", "instrument": "sub-bass", "gain": -4, "parts": [{"notes": "A1:4 | F1 | C2 | G1", "times": 2}], "fx": "polarity side=right | gain db=-3 channel=left"}],
        "master": {"loudness": -16, "ceiling": -1}});
    session::save("Faults", &v, "new")?;

    let found = tools::call("audition", &json!({"input": "faults"}))?;
    let id = found["audition"].as_str().unwrap();
    let list = tools::call("audition_issues", &json!({"audition": id, "count": 50}))?;
    let named = |kind: &str| -> Vec<&Value> { list["issues"].as_array().unwrap().iter().filter(|i| i["category"] == kind).collect() };
    let (hum, click, wide) = (named("mains-hum"), named("click"), [named("mono-loss"), named("wide-bass")].concat());
    assert!(!hum.is_empty() && !click.is_empty() && !wide.is_empty(), "{list:#}");
    assert!(hum[0]["tracks"] == json!(["Voice"]) && click[0]["tracks"][0] == "Voice" && wide.iter().any(|i| i["tracks"] == json!(["Bass"])), "{list:#}");

    let shown = tools::call("session_fix", &json!({"session": "faults", "propose": true}))?;
    assert!(shown["proposals"].as_array().unwrap().len() >= 3 && session::history("faults")?.len() == 1, "{shown:#}");

    let done = tools::call("session_fix", &json!({"session": "faults"}))?;
    let kept = |effect: &str, track: &str| {
        done["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kept"] == true && c["ops"].to_string().contains(&format!("\"{effect}\"")) && c["ops"].to_string().contains(&format!("\"{track}\"")))
    };
    assert!(kept("dehum", "Voice") && kept("declick", "Voice") && (kept("mono-bass", "Bass") || kept("width", "Bass")), "{done:#}");
    assert_eq!(done["version"], 2);
    let now = session::open(Some("faults"))?.1;
    assert!(now["tracks"][0]["fx"].to_string().contains("dehum") && now["tracks"][1].get("fx").is_none(), "{now:#}");

    let left = tools::call("audition_issues", &json!({"audition": done["auditionAfter"], "count": 50}))?;
    for kind in ["mains-hum", "click", "wide-bass"] {
        assert!(!left["issues"].as_array().unwrap().iter().any(|i| i["category"] == kind), "{kind} is still there: {left:#}");
    }
    let both = tools::call("audition_compare", &json!({"before": id, "after": done["auditionAfter"]}))?;
    assert!(both["findings"]["resolved"].as_array().unwrap().len() >= 3 && both["picture"].as_str().is_some_and(|p| std::path::Path::new(p).is_file()), "{both:#}");

    session::restore("faults", Some(1))?;
    assert_eq!(session::open(Some("faults"))?.1, v);
    Ok(())
}
