//! Sound for pictures: a new sound track on a video that is itself not touched.
use super::{Tool, note, seconds};
use crate::{
    audio::{self, Sound},
    dsp, files, media, meter,
    param::{Values, auto, data, file, num, text},
    problem, wav,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

pub const LIST: &[Tool] = &[Tool {
    name: "mux",
    about: "Put a sound onto a video. The picture is copied without a new encoding, so it stays exactly as it is, and the result is checked: same picture, right length, sound at the right moment.",
    params: &[
        file("video", "The video"),
        file("sound", "The new sound"),
        data("at", "Time in the video where the sound begins. Usually 0. A negative time leaves out its beginning"),
        auto("keep", "dB", -60., 12., "Mix in the old sound of the video at this level. Usually it is replaced"),
        num("kbps", "", 64., 512., 256., "Data rate of the sound"),
        text("out", "Name of the new video"),
    ],
    needs: &["video", "sound"],
    plain: &["video", "sound"],
    example: "soundcli mux clip.mp4 out/mix.wav --out clip-final",
    reads: false,
    run: mux,
}];

const RATE: u32 = 48000;

/// Fingerprint of the picture alone, without its container.
fn picture(path: &Path) -> Result<String> {
    // Probe encoded packets directly. Some FFmpeg distributions omit the streamhash muxer.
    use sha2::{Digest, Sha256};
    let out = crate::command("ffprobe")
        .args(media::LOCAL)
        .args(["-v", "error", "-select_streams", "v:0", "-show_packets", "-show_data_hash", "sha256"])
        .args(["-show_entries", "packet=data_hash", "-of", "default=nw=1"])
        .arg("-i")
        .arg(path)
        .output()
        .map_err(|e| media::missing(e, "ffprobe"))?;
    ensure!(out.status.success(), "Cannot probe {}: {}", files::show(path), String::from_utf8_lossy(&out.stderr).trim());
    let text = String::from_utf8_lossy(&out.stdout);
    let mut packets = text.lines().filter_map(|line| line.strip_prefix("data_hash=SHA256:")).peekable();
    ensure!(packets.peek().is_some(), "No video packet hashes for {}", files::show(path));
    let mut digest = Sha256::new();
    for packet in packets {
        ensure!(packet.len() == 64 && packet.bytes().all(|b| b.is_ascii_hexdigit()), "Invalid video packet hash");
        digest.update(packet.as_bytes());
    }
    Ok(format!("{:x}", digest.finalize()))
}
/// How much later the sound of a file comes than it should, in ms, judged by
/// its loudest seconds.
fn later(want: &[dsp::Frame], got: &[dsp::Frame]) -> Option<f64> {
    let span = 3 * RATE as usize;
    let reach = RATE as usize / 5;
    let (a, b) = (audio::mono(want), audio::mono(got));
    let n = a.len().min(b.len());
    let from = (0..n.saturating_sub(span).max(1)).step_by(RATE as usize / 2).max_by(|p, q| {
        let level = |i: usize| a[i..(i + span).min(n)].iter().map(|v| (v * v) as f64).sum::<f64>();
        level(*p).total_cmp(&level(*q))
    })?;
    let (p, q) = (&a[from..(from + span).min(n)], &b[from..(from + span).min(n)]);
    if q.iter().all(|v| v.abs() < 1e-5) {
        return None;
    }
    let c = dsp::correlate(p, q, reach, false);
    let i = (0..c.len()).max_by(|i, j| c[*i].total_cmp(&c[*j]))?;
    (c[i] > 0.5).then_some((i as f64 - reach as f64) * 1000. / RATE as f64)
}
fn mux(v: &Values) -> Result<Value> {
    let (film, sound) = (files::input(v.text("video").unwrap_or(""))?, files::input(v.text("sound").unwrap_or(""))?);
    let info = media::look(&film)?;
    let old = info.video.clone().ok_or_else(|| problem("no-picture", format!("{} holds no video", files::show(&film)), "Give the video first and the sound second"))?;
    let length = old.duration.or(info.duration).context("The length of the video is unknown")?;
    let at = if v.given("at") { seconds(v.data("at"))? } else { 0. };
    let (_, new) = Sound::open(&sound, Some(RATE))?;
    let mut bed = vec![[0f32; 2]; (length * RATE as f64).round() as usize];
    let start = (at * RATE as f64).round() as isize;
    ensure!(
        start < bed.len() as isize && start + new.frames.len() as isize > 0,
        problem("bad-time", format!("A sound of {:.1} s at {at} s never plays in a video of {length:.1} s", new.seconds()), "Choose another at")
    );
    audio::add(&mut bed, &new.frames, start, 1.);
    let over = (start + new.frames.len() as isize - bed.len() as isize) as f64 / RATE as f64;
    let mut warnings = Vec::new();
    if over > 0.02 {
        audio::fade(&mut bed, 0, RATE as usize / 100);
        warnings.push(format!("The sound goes on for {over:.2} s after the picture ends. That part is left out"));
    } else if over < -0.5 {
        warnings.push(format!("The last {:.2} s of the picture have no new sound", -over));
    }
    if let Some(level) = v.maybe("keep") {
        let voice = info.audio.as_ref().ok_or_else(|| problem("no-sound", "The video has no sound to keep", "Leave out keep"))?;
        let (_, before) = Sound::open(&film, Some(RATE))?;
        audio::add(&mut bed, &before.frames, ((voice.start - old.start) * RATE as f64).round() as isize, dsp::gain(level) as f32);
    }
    let heard = meter::summary(&bed, RATE, 2);
    let peak = heard["truePeak"].as_f64().unwrap_or(-120.);
    if peak > -0.5 {
        warnings.push(format!("Peaks reach {peak} dBTP and may distort after encoding. Use master first, with a ceiling of -1"));
    }
    let kind = film.extension().and_then(|e| e.to_str()).unwrap_or("mp4").to_lowercase();
    let stem = film.file_stem().unwrap_or_default().to_string_lossy();
    let out = files::output(v.text("out").unwrap_or(&format!("{stem}-sound")), files::OUT, &kind)?;
    let track = tempfile::Builder::new().prefix("mux-").suffix(".wav").tempfile_in(files::folder(files::CACHE)?)?;
    wav::write(track.path(), &bed, RATE, 2, wav::Width::Float)?;
    let coder = if kind == "webm" { "libopus" } else { "aac" };
    let done = media::ffmpeg()
        .arg("-i")
        .arg(&film)
        .args(media::LOCAL)
        .arg("-i")
        .arg(track.path())
        .args(["-map", "0:v:0", "-map", "1:a:0", "-map_metadata", "0", "-c:v", "copy", "-c:a", coder, "-b:a", &format!("{:.0}k", v.num("kbps"))])
        .args(if ["mp4", "mov", "m4v"].contains(&kind.as_str()) { &["-movflags", "+faststart"][..] } else { &[] })
        .arg(&out)
        .output()
        .map_err(|e| media::missing(e, "ffmpeg"))?;
    if !done.status.success() {
        let _ = std::fs::remove_file(&out);
        return Err(problem(
            "not-written",
            "FFmpeg could not write the video",
            String::from_utf8_lossy(&done.stderr).trim().lines().last().unwrap_or("Try an mp4 video").to_owned(),
        ));
    }
    // Trust the file, not the program that wrote it.
    let made = media::probe(&out)?;
    let (_, back) = Sound::open(&out, Some(RATE))?;
    let now = made.video.context("The new file has no picture")?;
    let untouched = picture(&film)? == picture(&out)?;
    if !untouched {
        warnings.push("The picture differs from the original. Compare both before you use the new file".into());
    }
    let mut o = json!({"file": files::show(&out), "seconds": dsp::r(made.duration.unwrap_or(0.), 3), "picture": {"codec": now.codec, "width": now.width, "height": now.height, "framesPerSecond": dsp::r(now.frame_rate, 3), "untouched": untouched}, "sound": heard});
    if let Some(ms) = later(&bed, &back.frames) {
        o["soundLaterMs"] = dsp::r(ms, 1);
        if ms.abs() > 25. {
            warnings.push(format!("The sound comes {ms:.0} ms late"));
        }
    }
    note(&mut o, "warnings", warnings);
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_shifted_sound_is_noticed() {
        let mut d = crate::filter::Dice::new(3);
        let x: Vec<dsp::Frame> = (0..RATE * 5).map(|_| [d.normal() as f32 * 0.1; 2]).collect();
        let mut y = vec![[0f32; 2]; 480];
        y.extend(&x);
        assert_eq!(later(&x, &y), Some(10.));
        assert_eq!(later(&x, &x), Some(0.));
        assert!(later(&x, &vec![[0.; 2]; x.len()]).is_none());
    }
}
