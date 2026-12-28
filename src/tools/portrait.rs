//! Model-free shot analysis and portrait framing. Times are source seconds.
use super::{Tool, call};
use crate::{
    files, media,
    param::{Values, choice, data, file, num, text},
    problem,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::Path,
    process::Stdio,
};

pub const LIST: &[Tool] = &[
    Tool {
        name: "video_trace",
        about: "Find cuts and follow motion and contrast offline. Write an editable portrait crop plan. Does not identify people.",
        params: &[file("video", "Source video"), text("out", "Name of the JSON plan")],
        needs: &["video"],
        plain: &["video"],
        example: "soundcli video_trace clip.mp4 --out shots",
        reads: false,
        run: trace,
    },
    Tool {
        name: "reframe",
        about: "Render 9:16 portrait video, tracking automatically or using a shot plan. Keep the original audio version and make a mastered copy when sound is present.",
        params: &[
            file("video", "Source video"),
            file("plan", "A video_trace or studio vision JSON file"),
            data("wide", "Keep the full width during these [start,end] ranges in seconds, for example [[0,4]]"),
            choice("encoder", &["cpu", "nvenc"], "H.264 encoder"),
            num("width", "px", 144., 2160., 1080., "Portrait width divisible by 18"),
            text("out", "Base name without extension"),
            file("sound", "Use this aligned master instead of making one"),
            num("loudness", "LUFS", -40., -5., -14., "Target for automatic mastering"),
            num("ceiling", "dBTP", -12., 0., -1.6, "Peak ceiling for automatic mastering"),
        ],
        needs: &["video"],
        plain: &["video"],
        example: "soundcli reframe clip.mp4 --plan out/shots.json --out portrait",
        reads: false,
        run: render,
    },
];

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Key {
    time: f64,
    x: f64,
    #[serde(default)]
    pan: bool,
}
#[derive(Debug, Deserialize, Serialize)]
struct Shot {
    start: f64,
    end: f64,
    frames: Vec<Key>,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    #[serde(default)]
    source_hash: Option<String>,
    shots: Vec<Shot>,
}

fn bad(msg: &str) -> anyhow::Error {
    problem("bad-framing", msg.to_owned(), "Use video_trace on this source. Check times, crop centres and output size.")
}
impl Plan {
    fn validate(&self, duration: f64, tol: f64) -> Result<()> {
        let mut end = 0.;
        for s in &self.shots {
            ensure!((s.start - end).abs() < 0.0001 && s.end > s.start && !s.frames.is_empty(), bad("Shots must cover the video in order without gaps"));
            let mut prev = -1.;
            for (i, k) in s.frames.iter().enumerate() {
                ensure!(
                    (i != 0 || (s.start - k.time).abs() < 0.0001) && k.time >= s.start && k.time < s.end && k.time > prev && (0.0..=1.0).contains(&k.x),
                    bad("Start each shot with a key at its start, then increase times. Centres must be in 0..1")
                );
                prev = k.time;
            }
            end = s.end;
        }
        ensure!(!self.shots.is_empty() && (end - duration).abs() <= tol, bad("Plan length differs from video"));
        Ok(())
    }
    fn x(&self, t: f64) -> f64 {
        let shot = &self.shots[self.shots.partition_point(|s| s.start <= t).saturating_sub(1)];
        let i = shot.frames.partition_point(|k| k.time <= t);
        let a = &shot.frames[i.saturating_sub(1)];
        if let Some(b) = shot.frames.get(i)
            && i > 0
            && b.pan
        {
            return a.x + (b.x - a.x) * (t - a.time) / (b.time - a.time);
        }
        a.x
    }
}
const W: usize = 160;
const H: usize = 90;
// Compare neighbouring frames at source cadence. A cut changes most of the
// image and has a much larger difference than surrounding motion.
fn measure(a: &[u8], b: &[u8]) -> (f64, f64) {
    let mut scores = [0.; W];
    let mut total = 0.;
    for y in 1..H - 1 {
        for (x, col) in scores.iter_mut().enumerate().take(W - 1).skip(1) {
            let i = y * W + x;
            let d = a[i].abs_diff(b[i]) as f64;
            total += d;
            let edge = (a[i - 1].abs_diff(a[i + 1]) as f64 + a[i - W].abs_diff(a[i + W]) as f64).min(100.);
            let upper = if y < H * 2 / 3 { 1. } else { 0.42 };
            *col += upper * (edge * 0.32 + (d - 4.).clamp(0., 65.));
        }
    }
    let mut best = 0.;
    let mut center = W / 2;
    for x in 10..W - 10 {
        let score =
            scores.iter().enumerate().map(|(k, v)| v * (1. - (x.abs_diff(k) as f64 / 32.).powi(2)).max(0.)).sum::<f64>() * (1. - 0.32 * ((x as f64 - 80.) / 80.).powi(2));
        if score > best {
            best = score;
            center = x
        }
    }
    (total / ((W - 2) * (H - 2)) as f64, center as f64 / W as f64)
}

fn shot(start: f64, end: f64, values: &[f64], fps: f64) -> Shot {
    let mut frames: Vec<Key> = Vec::new();
    let step = (fps * 0.32).round().max(1.) as usize;
    let mut x = 0.5;
    for i in (0..values.len()).step_by(step) {
        let mut window = values[i.saturating_sub(step)..(i + 2 * step).min(values.len())].to_vec();
        window.sort_by(f64::total_cmp);
        let target = window[window.len() / 2];
        let time = start + i as f64 / fps;
        if time >= end {
            break;
        }
        if i == 0 {
            x = target
        } else if (x - target).abs() < 0.025 {
            continue;
        } else {
            // A held shot must not slowly drift toward the next movement.
            let hold = start + (i - step) as f64 / fps;
            if frames.last().is_some_and(|k| hold > k.time + 1e-6) {
                frames.push(Key { time: hold, x, pan: false });
            }
            x += ((target - x) * 0.65).clamp(-0.085, 0.085)
        }
        frames.push(Key { time, x, pan: i != 0 });
    }
    Shot { start, end, frames }
}
fn scan(path: &Path, fps: f64, duration: f64, index: u64) -> Result<Plan> {
    let mut child = media::ffmpeg()
        .arg("-i")
        .arg(path)
        .args(["-map", &format!("0:{index}"), "-vf", "scale=160:90:flags=area,format=gray", "-fps_mode", "passthrough", "-f", "rawvideo", "-"])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| media::missing(e, "ffmpeg"))?;
    let mut stream = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut a = [0u8; W * H];
    let mut b = a;
    let mut start = 0.;
    let mut last = 0.;
    let mut shots = Vec::new();
    let mut values = Vec::new();
    let mut count = 0usize;
    while stream.read_exact(&mut a).is_ok() {
        if count.is_multiple_of(32) {
            if let Err(err) = crate::progress::check() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
            crate::progress::say((count as f64 / (fps * duration)).min(0.95), "Scanning video");
        }
        let t = count as f64 / fps;
        let (d, x) = measure(&a, if count == 0 { &a } else { &b });
        if count > 0 && d > 24. && d > last * 1.65 && t < duration {
            shots.push(shot(start, t, &values, fps));
            start = t;
            values.clear();
        }
        last = d;
        values.push(x);
        count += 1;
        std::mem::swap(&mut a, &mut b);
    }
    drop(stream);
    ensure!(child.wait()?.success() && count > 0, bad("Video decoding failed"));
    ensure!((count as f64 / fps - duration).abs() < 1.5 / fps, bad("Source needs a constant frame rate"));
    shots.push(shot(start, duration, &values, fps));
    Ok(Plan { source_hash: Some(files::hash(path)?), shots })
}
fn source(v: &Values) -> Result<(std::path::PathBuf, media::Info, f64, f64)> {
    let path = files::input(v.text("video").unwrap_or(""))?;
    let info = media::look(&path)?;
    let vid = info.video.as_ref().context("No video stream")?;
    let duration = vid.duration.or(info.duration).context("Missing video duration")?;
    let fps = vid.frame_rate;
    ensure!(fps > 0. && fps <= 240. && duration > 0. && duration * fps <= 2_000_000., bad("Expected a positive duration, up to 2 million frames and at most 240 fps"));
    ensure!(vid.height >= 4 && vid.width >= 4 && vid.width <= 16384 && vid.height <= 16384, bad("Unsupported video dimensions"));
    ensure!(
        vid.rotation == 0. && matches!(vid.pixel_aspect.as_deref(), None | Some("1:1" | "0:1" | "N/A")),
        bad("Convert rotation and non-square pixels before framing")
    );
    ensure!(vid.nominal_rate == 0. || (vid.nominal_rate - fps).abs() < 0.01, bad("Frame rates differ. Convert to a constant frame rate before framing"));
    Ok((path, info, fps, duration))
}
fn save(plan: &Plan, name: &str) -> Result<String> {
    let path = files::output(name, files::OUT, "json")?;
    files::write(&path, &serde_json::to_value(plan)?)?;
    Ok(files::show(&path))
}
fn trace(v: &Values) -> Result<Value> {
    let (path, info, fps, duration) = source(v)?;
    let plan = scan(&path, fps, duration, info.video.context("Missing video")?.index)?;
    let file = save(&plan, v.text("out").unwrap_or("portrait-shots"))?;
    Ok(
        json!({"file":file,"shots":plan.shots.len(),"seconds":duration,"framesPerSecond":fps,"method":"motion and edges","hint":"Check the plan for camera motion and multiple subjects. Set wide intervals for titles in reframe."}),
    )
}
fn render(v: &Values) -> Result<Value> {
    let (path, info, fps, duration) = source(v)?;
    let video = info.video.as_ref().context("No video stream")?;
    if let Some(f) = v.text("sound") {
        files::input(f)?;
    }
    let name = v.text("out").unwrap_or("portrait");
    let width = v.num("width");
    ensure!(width % 18. == 0., bad("Use a width divisible by 18"));
    let w = width as u32;
    let h = w / 9 * 16;
    let crop = (video.height * 9 / 32) * 2;
    ensure!(crop >= 2 && crop <= video.width, bad("Source is narrower than 9:16"));
    let mut warnings = Vec::new();
    let (plan, plan_file) = if let Some(input) = v.text("plan") {
        let file = files::input(input)?;
        let p: Plan = serde_json::from_value(files::read(&file)?).map_err(|_| bad("Invalid shot JSON"))?;
        if let Some(hash) = &p.source_hash {
            ensure!(hash == &files::hash(&path)?, bad("Different source file"));
        } else {
            warnings.push("Imported plan has no source fingerprint. Review shot alignment.");
        }
        (p, files::show(&file))
    } else {
        let p = scan(&path, fps, duration, video.index)?;
        let file = save(&p, &format!("{name}-shots"))?;
        (p, file)
    };
    plan.validate(duration, 1. / fps)?;
    let mut ranges = Vec::new();
    if v.given("wide") {
        let times: Vec<[f64; 2]> = serde_json::from_value(v.data("wide").clone()).map_err(|_| bad("Expected [[start,end],...] in seconds"))?;
        ensure!(times.len() <= 64, bad("Use at most 64 wide ranges"));
        for [a, b] in times {
            ensure!(a >= 0. && b > a && b <= duration + 0.001, bad("Wide interval outside video"));
            ranges.push(format!("gte(t,{a})*lt(t,{b})"));
        }
    }
    // The command file contains only numbers derived from validated settings.
    let mut script = tempfile::Builder::new().prefix("frame-").tempfile_in(".")?;
    let mut previous = None;
    for i in 0..(duration * fps).round() as usize {
        let t = i as f64 / fps;
        let x = ((plan.x(t + 1e-7) * video.width as f64 - crop as f64 / 2.).clamp(0., (video.width - crop) as f64) / 2.).round() as u32 * 2;
        if previous != Some(x) {
            writeln!(script, "{:.8} crop x {x};", (t - 0.25 / fps).max(0.))?;
            previous = Some(x);
        }
    }
    script.flush()?;
    let temp = script.path().file_name().unwrap().to_string_lossy();
    let follow = format!("sendcmd=f={temp},crop={crop}:ih:0:0,scale={w}:{h}:flags=lanczos,setsar=1");
    let graph = if ranges.is_empty() {
        format!("[0:v:0]{follow}[v]")
    } else {
        let fit = ((video.height as f64 * width / video.width as f64 / 2.).round() as u32 * 2).clamp(2, h);
        let y = (h - fit) / 2;
        format!(
            "[0:v:0]split=3[a][b][c];[a]{follow}[p];[b]scale={w}:{fit},setsar=1[small];[c]scale=54:96,gblur=sigma=4,eq=brightness=-0.12,scale={w}:{h},setsar=1[bg];[bg][small]overlay=0:{y}[full];[p][full]overlay=enable='{}'[v]",
            ranges.join("+")
        )
    };
    let graph = graph.replace("[0:v:0]", &format!("[0:{}]", video.index));
    let out = files::output(&format!("{name}-original"), files::OUT, "mp4")?;
    let mut ff = media::ffmpeg();
    ff.arg("-i").arg(&path).arg("-filter_complex").arg(graph).args([
        "-map",
        "[v]",
        "-map",
        "0:a:0?",
        "-map_metadata",
        "-1",
        "-fps_mode",
        "passthrough",
        "-pix_fmt",
        "yuv420p",
    ]);
    if v.word("encoder") == "nvenc" {
        ff.args(["-c:v", "h264_nvenc", "-preset", "p5", "-cq", "17", "-b:v", "0"]);
    } else {
        ff.args(["-c:v", "libx264", "-preset", "fast", "-crf", "17"]);
    }
    if info.audio.as_ref().is_some_and(|a| a.codec == "aac") {
        ff.args(["-c:a", "copy"]);
    } else {
        ff.args(["-c:a", "aac", "-b:a", "320k"]);
    }
    let done = ff.args(["-movflags", "+faststart", "-t", &duration.to_string()]).arg(&out).output().map_err(|e| media::missing(e, "ffmpeg"))?;
    ensure!(done.status.success(), problem("not-written", "Cannot render portrait video", String::from_utf8_lossy(&done.stderr).chars().take(500).collect::<String>()));
    let now = media::look(&out)?.video.context("Missing output video")?;
    ensure!(now.width == w && now.height == h && now.duration.is_some_and(|d| (d - duration).abs() < 1. / fps), bad("Unexpected output dimensions or duration"));
    let sheet = files::output(&format!("{name}-review"), files::OUT, "png")?;
    let step = ((duration * fps) / 24.).ceil().max(1.) as usize;
    let filter = format!("select='not(mod(n,{step}))',scale=126:224,tile=6x4:padding=2");
    let done = media::ffmpeg().arg("-i").arg(&out).args(["-vf", &filter, "-frames:v", "1", "-update", "1"]).arg(&sheet).output()?;
    ensure!(done.status.success() && sheet.is_file(), bad("Review sheet failed"));
    let mut result = json!({"original":files::show(&out),"plan":plan_file,"shots":plan.shots.len(),"review":files::show(&sheet),"picture":now,"warnings":warnings});
    if info.audio.is_some() || v.given("sound") {
        let (sound, at) = if let Some(f) = v.text("sound") {
            (f.to_owned(), 0.)
        } else {
            let m = call(
                "master",
                &json!({"files":[files::show(&path)],"style":"gentle","loudness":v.num("loudness"),"ceiling":v.num("ceiling"),"out":format!("{name}-master")}),
            )?;
            let master = m["file"].as_str().context("Missing mastered audio")?.to_string();
            result["master"] = m;
            (master, info.audio.as_ref().unwrap().start - video.start)
        };
        result["delivery"] = call("mux", &json!({"video":files::show(&out),"sound":sound,"at":at,"kbps":320,"out":format!("{name}-final")}))?;
        result["file"] = result["delivery"]["file"].clone();
    } else {
        result["file"] = result["original"].clone();
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Plan {
        serde_json::from_value(json!({"shots":[
            {"start":0,"end":2,"frames":[{"time":0,"x":0.2},{"time":1,"x":0.6,"pan":true}]},
            {"start":2,"end":4,"frames":[{"time":2,"x":0.8},{"time":3,"x":0.3}]}
        ]}))
        .unwrap()
    }
    #[test]
    fn interpolate_only_inside_a_pan() {
        let p = sample();
        p.validate(4., 0.04).unwrap();
        assert!((p.x(0.5) - 0.4).abs() < 1e-6);
        assert_eq!(p.x(1.999), 0.6);
        assert_eq!(p.x(2.), 0.8);
        assert_eq!(p.x(2.99), 0.8);
        assert_eq!(p.x(3.), 0.3);
    }
    #[test]
    fn refuse_broken_plans() {
        let mut p = sample();
        assert!(p.validate(5., 0.04).is_err());
        p.shots[1].frames[0].x = 1.2;
        assert!(p.validate(4., 0.04).is_err());
        p.shots[1].frames.clear();
        assert!(p.validate(4., 0.04).is_err());
    }
    #[test]
    fn hold_until_movement() {
        let mut values = [0.4; 100];
        values[75..].fill(0.9);
        let s = shot(0., 4., &values, 25.);
        assert_eq!(s.frames[1].x, 0.4);
        assert!(s.frames[1].time > 2.);
        assert!(s.frames.last().unwrap().x > 0.4);
    }
    #[test]
    fn locate_motion_and_hold_blank_frames() {
        let mut a = [0u8; W * H];
        let b = a;
        assert_eq!(measure(&a, &b), (0., 0.5));
        for y in 15..70 {
            a[y * W + 105..y * W + 125].fill(230);
        }
        let (diff, x) = measure(&a, &b);
        assert!(diff < 24. && (0.66..0.78).contains(&x));
    }
}
