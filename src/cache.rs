//! Sound that was calculated before. Everything here can be deleted at any
//! time and is made again when it is needed.
use crate::{dsp::Frame, files, wav};
use anyhow::Result;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

/// Bytes to keep. The files used longest ago go first.
const LIMIT: u64 = 6 << 30;

/// A name for everything a result depends on, the program itself included.
pub fn key(v: &Value) -> String {
    let mut h = Sha256::new();
    h.update(env!("SOUNDCLI_SOURCE"));
    h.update(v.to_string());
    format!("{:x}", h.finalize())[..32].to_owned()
}
/// Size and time of every file named anywhere in a value, so a changed file
/// is noticed.
pub fn stamps(v: &Value, out: &mut Vec<Value>) {
    match v {
        Value::String(s) if s.contains('.') && s.len() < 400 => {
            if let Ok(m) = files::input(s).and_then(|p| Ok(fs::metadata(p)?)) {
                let t = m.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_nanos().to_string());
                out.push(serde_json::json!([s, m.len(), t]));
            }
        }
        Value::Array(l) => l.iter().for_each(|x| stamps(x, out)),
        Value::Object(o) => o.values().for_each(|x| stamps(x, out)),
        _ => {}
    }
}
fn place(key: &str) -> PathBuf {
    Path::new(files::CACHE).join("sound").join(format!("{key}.wav"))
}
pub fn get(key: &str) -> Option<(Vec<Frame>, Value)> {
    let p = place(key);
    files::check_output_cache().ok()?;
    if p.is_symlink() || p.with_extension("json").is_symlink() {
        return None;
    }
    files::check_input(&p).ok()?;
    let h = wav::header(&p).ok()??;
    let x = wav::frames(&p, &h, 0, h.frames).ok()?;
    let notes = files::read(p.with_extension("json")).ok()?;
    // Used just now, so it is the last to go.
    if let Ok(f) = fs::File::options().append(true).open(&p) {
        let _ = f.set_modified(SystemTime::now());
    }
    Some((x, notes))
}
pub fn put(key: &str, x: &[Frame], rate: u32, notes: &Value) -> Result<()> {
    let p = place(key);
    files::folder(p.parent().unwrap())?;
    if !p.exists() {
        // A reader never sees half a file, and two equal tracks that are made
        // at the same moment do not write into each other's.
        static TURN: AtomicU64 = AtomicU64::new(0);
        let part = p.with_extension(format!("{}-{}.part", std::process::id(), TURN.fetch_add(1, Ordering::Relaxed)));
        wav::write(&part, x, rate, 2, wav::Width::Float)?;
        files::write(p.with_extension("json"), notes)?;
        if let Err(e) = fs::rename(&part, &p) {
            let _ = fs::remove_file(&part);
            anyhow::ensure!(p.exists(), "{} cannot be kept: {e}", p.display());
        }
    }
    Ok(())
}
/// Everything stored, with time of last use and size. The notes of the recorder
/// are not made again so easily and do not count.
fn stored() -> Vec<(SystemTime, u64, PathBuf)> {
    let mut list = Vec::new();
    let mut todo = vec![PathBuf::from(files::CACHE)];
    if files::check_output_cache().is_err() {
        return list;
    }
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            if e.path().is_symlink() {
                continue;
            }
            match e.metadata() {
                Ok(m) if m.is_dir() && e.file_name() != "record" => todo.push(e.path()),
                Ok(m) if m.is_file() => list.push((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len(), e.path())),
                _ => {}
            }
        }
    }
    list
}
/// Delete what was not used for longest until the rest fits.
pub fn trim() {
    shrink(LIMIT);
}
/// Delete everything stored. Returns how many files and bytes that freed.
pub fn clear() -> (usize, u64) {
    shrink(0)
}
fn shrink(limit: u64) -> (usize, u64) {
    let mut list = stored();
    let mut all: u64 = list.iter().map(|f| f.1).sum();
    let mut gone = (0, 0);
    list.sort();
    for (_, size, p) in list {
        if all <= limit && limit > 0 {
            break;
        }
        if fs::remove_file(&p).is_ok() {
            all -= size;
            gone = (gone.0 + 1, gone.1 + size);
        }
    }
    gone
}
/// Files and bytes in use.
pub fn size() -> (usize, u64) {
    let list = stored();
    (list.len(), list.iter().map(|f| f.1).sum())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn equal_sounds_may_be_kept_at_the_same_moment() {
        let k = key(&serde_json::json!(["cache test", std::process::id()]));
        let x = vec![[0.25f32; 2]; 20_000];
        std::thread::scope(|s| {
            let all: Vec<_> = (0..8).map(|_| s.spawn(|| put(&k, &x, 48000, &Value::Null))).collect();
            all.into_iter().for_each(|h| h.join().unwrap().unwrap());
        });
        assert_eq!(get(&k).unwrap().0, x);
        for kind in ["wav", "json"] {
            fs::remove_file(place(&k).with_extension(kind)).unwrap();
        }
    }
}
