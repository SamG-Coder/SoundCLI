//! What the recorder window shows: a state, a time, a meter, one button and,
//! when somebody sent them, the words to sing. This part decides what stands
//! where. The window puts it on the screen.
use super::Wish;
use crate::audition::paint::{Align, Canvas, Color};
use anyhow::Result;
use serde_json::Value;

/// Size without words, in units of a screen with 96 dots per inch.
pub const WIDTH: i32 = 336;
pub const HEIGHT: i32 = 202;
/// The button, and the box for words with its text inside.
pub const BUTTON: [i32; 4] = [18, 108, 300, 49];
pub const WORDS: [i32; 2] = [WIDTH - 28, 14];

const NAVY: Color = [16, 26, 41];
const BOX: Color = [24, 38, 57];
const WHITE: Color = [255, 255, 255];
const SOFT: Color = [196, 210, 223];
const TEAL: Color = [51, 226, 202];
const AMBER: Color = [255, 202, 122];
const RED: Color = [197, 48, 67];
const PINK: Color = [255, 136, 144];
const CELL: Color = [53, 69, 88];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Phase {
    /// Looking for microphones.
    #[default]
    Looking,
    NoInput,
    Ready,
    Starting,
    Counting,
    Recording,
    Saving,
    Saved,
}
impl Phase {
    /// The microphone is on, or about to be.
    pub fn live(self) -> bool {
        matches!(self, Phase::Starting | Phase::Counting | Phase::Recording | Phase::Saving)
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub phase: Phase,
    pub seconds: f64,
    /// Highest value of the last moment in dBFS, and the mark that stays longer.
    pub peak: f64,
    pub hold: f64,
    pub pitch: String,
    pub count: usize,
    /// The line at the bottom, red when something is wrong.
    pub line: String,
    pub wrong: bool,
    pub words: String,
}
/// The view of a take, of a prepared request or of nothing yet.
pub fn view(take: Option<&Value>, wish: &Wish, input: Option<&str>) -> View {
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_owned();
    let mut o = View { peak: -120., hold: -120., words: wish.say.clone().unwrap_or_default(), ..View::default() };
    let Some(v) = take else {
        (o.phase, o.line) = match (input, &wish.name) {
            (None, _) => (Phase::Looking, "Looking for a microphone…".into()),
            (Some(""), _) => (Phase::NoInput, "Connect a microphone".into()),
            (_, Some(n)) => (Phase::Ready, format!("Ready for {n}")),
            (Some(i), None) => (Phase::Ready, i.into()),
        };
        return o;
    };
    let file = text(v, "file");
    let file = file.rsplit('/').next().unwrap_or_default();
    // The count-in is on the tape, but the clock belongs to the person.
    let whole = v["seconds"].as_f64().unwrap_or(0.);
    o.seconds = v["backing"].as_f64().unwrap_or(whole - v["clip"]["from"].as_f64().unwrap_or(0.));
    o.peak = v["peak"].as_f64().unwrap_or(-120.);
    o.pitch = text(v, "pitch");
    o.count = v["count"].as_u64().unwrap_or(0) as usize;
    (o.phase, o.line) = match v["status"].as_str().unwrap_or_default() {
        "starting" if wish.playback.is_some() => (Phase::Starting, "Preparing the backing…".into()),
        "starting" => (Phase::Starting, "Switching the microphone on…".into()),
        "counting" => (Phase::Counting, "Headphones on, it is about to start".into()),
        "recording" => {
            let end = wish.silence.map(|s| format!("Ends by itself after {s:.0} s of silence"));
            (Phase::Recording, end.unwrap_or_else(|| format!("Saving to {file}")))
        }
        "saving" => (Phase::Saving, "Saving…".into()),
        "complete" => (Phase::Saved, format!("{file} · {}", text(v, "short"))),
        _ => {
            o.wrong = true;
            (Phase::Ready, text(v, "message"))
        }
    };
    o
}
impl View {
    /// Label of the button and whether it can be pressed.
    pub fn button(&self) -> (&'static str, bool) {
        match self.phase {
            Phase::Starting | Phase::Counting | Phase::Recording => ("Stop", true),
            Phase::Saving => ("Saving…", false),
            Phase::Ready | Phase::Saved => ("Record", true),
            Phase::Looking | Phase::NoInput => ("Record", false),
        }
    }
    fn state(&self) -> (&'static str, Color) {
        match self.phase {
            Phase::Looking => ("LOOKING", AMBER),
            Phase::NoInput => ("NO MICROPHONE", PINK),
            Phase::Ready if self.wrong => ("NOT RECORDED", PINK),
            Phase::Ready => ("READY", TEAL),
            Phase::Starting => ("STARTING", AMBER),
            Phase::Counting => ("COUNT IN", AMBER),
            Phase::Recording => ("RECORDING", PINK),
            Phase::Saving => ("SAVING", AMBER),
            Phase::Saved => ("SAVED", TEAL),
        }
    }
}

/// How the button is touched right now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Touch {
    pub pressed: bool,
    pub focus: bool,
}
/// Everything except the texts. `words` is the height of the words.
pub fn shapes(v: &View, touch: Touch, scale: f32, words: i32) -> Result<Canvas> {
    let px = |n: f32| (n * scale).round();
    let mut c = Canvas::new(px(WIDTH as f32) as u32, px(height(words) as f32) as u32)?;
    let mut round = |x: f32, y: f32, w: f32, h: f32, r: f32, color: Color| c.round(x * scale, y * scale, w * scale, h * scale, r * scale, color);
    round(-20., -20., WIDTH as f32 + 40., height(words) as f32 + 40., 0., NAVY);
    let (_, accent) = v.state();
    round(19., 18., 8., 8., 4., accent);
    // Fifty steps of 1.2 dB, from -60 to 0 dBFS.
    for i in 0..50 {
        let db = -60. + (i + 1) as f64 * 1.2;
        let lit = v.peak >= db || (v.hold >= db && v.hold < db + 1.2);
        round(
            19. + i as f32 * 6.,
            82.,
            4.,
            11.,
            2.,
            if !lit {
                CELL
            } else if db > -3. {
                [255, 119, 116]
            } else if db > -10. {
                [255, 191, 85]
            } else {
                TEAL
            },
        );
    }
    let [x, y, w, h] = BUTTON.map(|n| n as f32);
    let (label, enabled) = v.button();
    let live = v.phase.live();
    let back = match (enabled, live, touch.pressed) {
        (false, ..) => [40, 56, 77],
        (_, true, false) => RED,
        (_, true, true) => [158, 38, 52],
        (_, false, false) => TEAL,
        (_, false, true) => [32, 187, 168],
    };
    if touch.focus {
        round(x - 3., y - 3., w + 6., h + 6., 14., [120, 150, 180]);
        round(x - 1.5, y - 1.5, w + 3., h + 3., 12.5, NAVY);
    }
    round(x, y, w, h, 11., back);
    let sign = if !enabled {
        [154, 171, 189]
    } else if live {
        WHITE
    } else {
        [179, 31, 54]
    };
    let left = x + w / 2. - if label == "Stop" { 32. } else { 43. };
    round(left, y + h / 2. - 7., 14., 14., if live { 2.5 } else { 7. }, sign);
    if words > 0 {
        round(14., HEIGHT as f32, WORDS[0] as f32, words as f32 + 2. * WORDS[1] as f32, 9., BOX);
    }
    Ok(c)
}
/// Height of the window for words of this height.
pub fn height(words: i32) -> i32 {
    if words > 0 { HEIGHT + words + 2 * WORDS[1] + 14 } else { HEIGHT }
}
pub struct Text {
    pub area: [i32; 4],
    pub text: String,
    pub size: i32,
    pub bold: bool,
    pub color: Color,
    pub align: Align,
    /// More than one line.
    pub wrap: bool,
}
/// All texts with their places. `words` as in `shapes`, `size` is their size.
pub fn texts(v: &View, words: i32, size: i32) -> Vec<Text> {
    let line = |area, text: String, size, bold, color, align| Text { area, text, size, bold, color, align, wrap: false };
    let (name, accent) = v.state();
    let (label, enabled) = v.button();
    let s = v.seconds.max(0.).floor() as u64;
    let clock = if v.phase == Phase::Counting { v.count.max(1).to_string() } else { format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) };
    let level = if v.hold > -100. { format!("{:.0} dB", v.hold) } else { String::new() };
    let on = if !enabled {
        [154, 171, 189]
    } else if v.phase.live() {
        WHITE
    } else {
        NAVY
    };
    let [x, y, w, h] = BUTTON;
    let mut out = vec![
        line([34, 10, 190, 23], name.into(), 12, true, accent, Align::Left),
        line([16, 29, 194, 49], clock, 36, true, WHITE, Align::Left),
        line([210, 45, 107, 26], level, 14, false, [186, 202, 220], Align::Right),
        line([x + 12, y, w, h], label.into(), 18, true, on, Align::Middle),
        line([14, 163, WIDTH - 28, 28], v.line.clone(), 14, false, if v.wrong { [255, 157, 163] } else { SOFT }, Align::Middle),
    ];
    if v.phase == Phase::Recording && !v.pitch.is_empty() {
        out.push(line([212, 9, 105, 24], v.pitch.clone(), 15, true, TEAL, Align::Right));
    }
    if words > 0 {
        out.push(Text {
            area: [14 + WORDS[1], HEIGHT + WORDS[1], WORDS[0] - 2 * WORDS[1], words],
            text: v.words.clone(),
            size,
            bold: false,
            color: WHITE,
            align: Align::Left,
            wrap: true,
        });
    }
    out
}
/// Move the meter like a needle: up at once, down slowly. The mark waits
/// before it falls.
#[derive(Clone, Copy, Debug)]
pub struct Needle {
    peak: f64,
    hold: f64,
    rested: f64,
}
impl Default for Needle {
    fn default() -> Self {
        Self { peak: -120., hold: -120., rested: 0. }
    }
}
impl Needle {
    pub fn follow(&mut self, v: &mut View, seconds: f64) {
        if !matches!(v.phase, Phase::Recording | Phase::Counting) {
            *self = Self::default();
            return;
        }
        self.peak = v.peak.max(self.peak - 30. * seconds);
        self.rested += seconds;
        if self.peak >= self.hold {
            (self.hold, self.rested) = (self.peak, 0.);
        } else if self.rested > 1.5 {
            self.hold = self.peak.max(self.hold - 40. * seconds);
        }
        (v.peak, v.hold) = (self.peak, self.hold);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn wish() -> Wish {
        Wish { name: Some("verse 2".into()), say: Some("Morning comes in over the harbour\nand nobody is awake but you".into()), silence: Some(4.), ..Wish::default() }
    }
    #[test]
    fn the_button_follows_the_take() {
        let plain = Wish::default();
        let see = |s: Value| view(Some(&s), &plain, Some("Microphone"));
        assert_eq!(view(None, &plain, None).button(), ("Record", false));
        assert_eq!(view(None, &plain, Some("")).phase, Phase::NoInput);
        assert_eq!(view(None, &plain, Some("Microphone")).line, "Microphone");
        assert_eq!(view(None, &wish(), Some("Microphone")).line, "Ready for verse 2");
        let v = see(json!({"file": "takes/a.wav", "status": "recording", "seconds": 3725.4, "peak": -12.2, "pitch": "A3"}));
        assert_eq!((v.button(), v.line.as_str()), (("Stop", true), "Saving to a.wav"));
        assert!(texts(&v, 0, 0).iter().any(|t| t.text == "01:02:05") && texts(&v, 0, 0).iter().any(|t| t.text == "A3"));
        assert_eq!(see(json!({"status": "saving"})).button(), ("Saving…", false));
        let v = see(json!({"file": "takes/a.wav", "status": "complete", "seconds": 4.2, "short": "good level"}));
        assert_eq!((v.button(), v.line.as_str(), v.phase.live()), (("Record", true), "a.wav · good level", false));
        // With a backing the time starts where the backing does, before and after.
        let v = see(json!({"status": "recording", "seconds": 7.9, "backing": 5.}));
        let w = see(json!({"status": "complete", "seconds": 8., "clip": {"from": 2.9}}));
        assert_eq!((v.seconds, (w.seconds * 10.).round()), (5., 51.));
        let v = see(json!({"status": "failed", "message": "There is no microphone"}));
        assert!(v.wrong && v.button().1 && v.line == "There is no microphone");
        let v = see(json!({"status": "counting", "count": 3, "seconds": 2., "backing": 0.}));
        assert!(texts(&v, 0, 0).iter().any(|t| t.text == "3"));
    }
    #[test]
    fn the_needle_jumps_up_and_falls_slowly() {
        let mut n = Needle::default();
        let mut v = View { phase: Phase::Recording, peak: -6., ..View::default() };
        n.follow(&mut v, 0.08);
        assert_eq!((v.peak, v.hold), (-6., -6.));
        for _ in 0..10 {
            v.peak = -50.;
            n.follow(&mut v, 0.08);
        }
        assert!((v.peak + 30.).abs() < 0.1 && v.hold == -6., "{v:?}");
        for _ in 0..30 {
            v.peak = -50.;
            n.follow(&mut v, 0.08);
        }
        assert_eq!((v.peak, v.hold), (-50., -50.));
    }
    /// Set SOUNDCLI_PICTURES to a folder to look at the results.
    #[test]
    fn every_state_can_be_drawn() -> Result<()> {
        let states = [
            ("ready", None),
            ("count", Some(json!({"status": "counting", "count": 2}))),
            ("recording", Some(json!({"file": "takes/verse 2.wav", "status": "recording", "seconds": 73.2, "peak": -8.4, "pitch": "F#4"}))),
            ("saved", Some(json!({"file": "takes/verse 2.wav", "status": "complete", "seconds": 95.1, "short": "good level"}))),
            ("failed", Some(json!({"status": "failed", "message": "The microphone sent nothing for five seconds"}))),
        ];
        for (name, state) in states {
            let mut v = view(state.as_ref(), &wish(), Some("Microphone"));
            v.hold = v.peak + 3.;
            let words = 48;
            let mut c = shapes(&v, Touch { focus: name == "ready", pressed: false }, 2., words)?;
            assert_eq!(c.size(), (2 * WIDTH, 2 * height(words)));
            for t in texts(&v, words, 17) {
                let [x, y, w, h] = t.area.map(|n| 2 * n);
                let size = 2. * t.size as f32;
                assert!(t.wrap || c.width(&t.text, size, t.bold) <= w as f32, "{name}: {} does not fit", t.text);
                let left = match t.align {
                    Align::Left => x,
                    Align::Middle => x + w / 2,
                    Align::Right => x + w,
                };
                for (i, l) in t.text.lines().enumerate() {
                    let base = if t.wrap { y + size as i32 + i as i32 * (size * 1.3) as i32 } else { y + h / 2 + (size * 0.35) as i32 };
                    c.text(left, base, l, size, t.bold, t.color, t.align);
                }
            }
            if let Some(d) = std::env::var_os("SOUNDCLI_PICTURES") {
                c.save(&std::path::Path::new(&d).join(format!("panel-{name}.png")))?;
            }
        }
        Ok(())
    }
}
