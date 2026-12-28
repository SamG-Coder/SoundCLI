//! Content-addressed results. A stage is identified by what went into it, so
//! the same file with the same settings is never measured twice, a renamed
//! copy reuses its analysis, and changed settings never overwrite old results.
use super::{issues::Issue, store::Table};
use crate::{files, progress};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Instant,
};

pub const ROOT: &str = ".soundcli/audition";

/// Everything one stage produced.
#[derive(Default)]
pub struct Output {
    pub data: Value,
    pub tables: Vec<Table>,
    pub issues: Vec<Issue>,
}
/// A finished stage on disk. Tables load when asked for.
pub struct Stage {
    pub name: String,
    pub dir: PathBuf,
    pub data: Value,
    pub issues: Vec<Issue>,
    pub reused: bool,
    loaded: Mutex<BTreeMap<String, std::sync::Arc<Table>>>,
}
impl Stage {
    pub fn open(dir: &Path) -> Result<Self> {
        let doc = files::read(dir.join("stage.json")).with_context(|| format!("No finished stage at {}", dir.display()))?;
        Ok(Self {
            name: doc["stage"].as_str().unwrap_or("").into(),
            dir: dir.into(),
            issues: serde_json::from_value(doc["issues"].clone())?,
            data: doc["data"].clone(),
            reused: true,
            loaded: Mutex::default(),
        })
    }
    pub fn has(&self, table: &str) -> bool {
        self.dir.join(format!("{table}.tbl")).is_file()
    }
    pub fn table(&self, name: &str) -> Result<std::sync::Arc<Table>> {
        let mut kept = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = kept.get(name) {
            return Ok(t.clone());
        }
        let t = std::sync::Arc::new(Table::load(&self.dir.join(format!("{name}.tbl")))?);
        kept.insert(name.into(), t.clone());
        Ok(t)
    }
    pub fn tables(&self) -> Vec<String> {
        let mut v: Vec<String> =
            fs::read_dir(&self.dir).into_iter().flatten().flatten().filter_map(|e| e.path().file_name()?.to_str()?.strip_suffix(".tbl").map(str::to_owned)).collect();
        v.sort();
        v
    }
}

pub fn digest(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
    }
    format!("{:x}", h.finalize())
}
/// Return a stored stage or produce and store it. Results are written to a
/// temporary folder and moved into place, so an interrupted run leaves nothing
/// that looks finished.
pub fn cached(name: &str, key: &str, fresh: bool, make: impl FnOnce() -> Result<Output>) -> Result<Stage> {
    let root = files::folder(Path::new(ROOT).join("stages"))?;
    let dir = root.join(format!("{name}-{}", &key[..16]));
    if !fresh
        && dir.join("stage.json").is_file()
        && let Ok(stage) = Stage::open(&dir)
    {
        report(name, 1., "reused");
        return Ok(stage);
    }
    progress::check()?;
    report(name, 0., "started");
    let clock = Instant::now();
    let out = make()?;
    let temp = tempfile::Builder::new().prefix(".making-").tempdir_in(&root)?;
    for t in &out.tables {
        t.save(&temp.path().join(format!("{}.tbl", t.name)))?;
    }
    files::write(
        temp.path().join("stage.json"),
        &json!({"schema": "soundcli/audition-stage/1", "stage": name, "key": key,
            "seconds": (clock.elapsed().as_secs_f64() * 100.).round() / 100.,
            "tables": out.tables.iter().map(|t| &t.name).collect::<Vec<_>>(), "issues": out.issues, "data": out.data}),
    )?;
    if dir.exists() {
        // Only this module writes here, and only finished stages carry the key.
        fs::remove_dir_all(&dir).with_context(|| format!("Replace stage {}", dir.display()))?;
    }
    fs::rename(temp.keep(), &dir).with_context(|| format!("Store stage {}", dir.display()))?;
    report(name, 1., "finished");
    let mut stage = Stage::open(&dir)?;
    stage.reused = false;
    Ok(stage)
}

/// Share of a whole audition at which each stage begins and ends.
const PLAN: [(&str, f64, f64); 5] = [("read", 0., 0.05), ("sound", 0.05, 0.35), ("voice", 0.35, 0.6), ("stems", 0.6, 0.9), ("playback", 0.9, 1.)];
/// Say how far a stage is, from 0 to 1.
pub fn report(stage: &str, done: f64, text: &str) {
    let (_, a, b) = PLAN.iter().find(|p| p.0 == stage).copied().unwrap_or(("", 0., 1.));
    progress::say(a + (b - a) * done, &format!("{stage}: {text}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys_depend_on_every_part() {
        assert_ne!(digest(&["ab", "c"]), digest(&["a", "bc"]));
        assert_eq!(digest(&["a"]).len(), 64);
    }
}
