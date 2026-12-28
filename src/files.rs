//! The project folder and the files in it. Sound may be read from anywhere the
//! caller points to. Everything is written inside the project folder, and an
//! existing file is never replaced, except the program's own notes.
use crate::problem;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    env, fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

/// Notes and stored measurements. Deleting it costs time, never work.
pub const HOME: &str = ".soundcli";
pub const CACHE: &str = ".soundcli/cache";
/// Finished sound, reports and pictures.
pub const OUT: &str = "out";
pub const SESSIONS: &str = "sessions";
pub const TAKES: &str = "takes";

/// Where the program was started, for relative names typed there.
static CALLER: OnceLock<PathBuf> = OnceLock::new();

static STRICT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn enable_strict() {
    STRICT.store(true, std::sync::atomic::Ordering::Relaxed);
}
pub fn strict() -> bool {
    STRICT.load(std::sync::atomic::Ordering::Relaxed) || env::var("SOUNDCLI_STRICT").as_deref() == Ok("1")
}
/// Check explicit inputs, including symlinks. Additional directories are host configuration only.
pub fn check_input(path: &Path) -> Result<()> {
    if !strict() {
        return Ok(());
    }
    let real = path.canonicalize().with_context(|| format!("Cannot resolve {}", path.display()))?;
    let root = env::current_dir()?.canonicalize()?;
    let extra = env::var_os("SOUNDCLI_INPUT_DIRS").unwrap_or_default();
    ensure!(
        real.starts_with(root) || env::split_paths(&extra).any(|d| d.is_absolute() && d.is_dir() && d.canonicalize().is_ok_and(|dir| real.starts_with(dir))),
        problem("outside", "Input outside the project", "Copy the file into the project or add its directory to SOUNDCLI_INPUT_DIRS on the host")
    );
    Ok(())
}
fn check_output(path: &Path) -> Result<()> {
    let cwd = env::current_dir()?;
    let root = cwd.canonicalize()?;
    let mut dir = root.clone();
    // On Windows canonical paths may have a verbatim prefix that the working directory lacks.
    for part in path.strip_prefix(&root).or_else(|_| path.strip_prefix(&cwd)).unwrap_or(path).components() {
        match part {
            Component::Normal(p) => dir.push(p),
            Component::CurDir => continue,
            _ => return Err(problem("outside", "Invalid project directory", "Use a folder inside the project")),
        }
        if dir.exists() || dir.is_symlink() {
            ensure!(dir.canonicalize()?.starts_with(&root), problem("outside", "Directory resolves outside the project", "Use a project directory"));
        }
    }
    Ok(())
}
/// Choose the project folder: the one given, SOUNDCLI_ROOT, the nearest parent
/// that already is a project, or the current folder.
pub fn enter(chosen: Option<&str>) -> Result<PathBuf> {
    let here = env::current_dir().context("The current folder is not available")?;
    let _ = CALLER.set(here.clone());
    let root = match chosen.map(PathBuf::from).or_else(|| env::var_os("SOUNDCLI_ROOT").map(PathBuf::from)) {
        Some(p) => {
            let p = here.join(p);
            ensure!(p.is_dir(), problem("no-folder", format!("There is no folder at {}", p.display()), "Create it first, or leave out --root"));
            p
        }
        None => here.ancestors().find(|d| d.join(HOME).is_dir()).map_or_else(|| here.clone(), Path::to_path_buf),
    };
    env::set_current_dir(&root).with_context(|| format!("Cannot enter {}", root.display()))?;
    Ok(root)
}
/// Create a folder of the program. The hidden one tells Git to leave it alone.
pub fn folder(path: impl AsRef<Path>) -> Result<PathBuf> {
    let p = path.as_ref();
    if strict() {
        check_output(p)?;
    }
    fs::create_dir_all(p).with_context(|| format!("Cannot create {}", p.display()))?;
    let note = Path::new(HOME).join(".gitignore");
    if p.starts_with(HOME) && !note.exists() {
        fs::write(note, "*\n")?;
    }
    Ok(p.to_path_buf())
}

pub fn read(path: impl AsRef<Path>) -> Result<Value> {
    let p = path.as_ref();
    if p.exists() {
        check_input(p)?;
    }
    let text = fs::read_to_string(p).with_context(|| format!("Cannot read {}", p.display()))?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).with_context(|| format!("{} is not valid JSON", p.display()))
}
/// Write JSON through a temporary file, so a reader never sees half of it.
pub fn write(path: impl AsRef<Path>, value: &Value) -> Result<()> {
    let path = path.as_ref();
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    folder(dir)?;
    let mut out = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    // A reader or virus scanner on Windows can briefly hold the old file.
    for attempt in 0..=20 {
        match out.persist(path) {
            Ok(_) => break,
            Err(e) if attempt < 20 && matches!(e.error.raw_os_error(), Some(5 | 32 | 33)) => {
                out = e.file;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e.error).with_context(|| format!("Cannot write {}", path.display())),
        }
    }
    Ok(())
}
pub fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key].as_str().with_context(|| format!("Missing text in {key}"))
}

/// An existing file the caller named. Network addresses and devices are refused.
pub fn input(name: &str) -> Result<PathBuf> {
    ensure!(!name.trim().is_empty(), problem("no-file", "The file name is empty", "Name an existing sound file"));
    ensure!(
        !name.contains("://") && !name.starts_with("\\\\") && !name.starts_with("//"),
        problem("not-local", format!("{name} is not a local file"), "Copy it into the project folder first")
    );
    let given = Path::new(name);
    let caller = CALLER.get().filter(|_| !strict()).map(|d| d.join(given));
    let found = [Some(given.to_path_buf()), Some(Path::new(OUT).join(given)), caller].into_iter().flatten().find(|p| p.is_file());
    if let Some(p) = &found {
        check_input(p)?;
    }
    found.ok_or_else(|| {
        let near = suggest_file(given);
        problem(
            "no-file",
            format!("There is no file {name}"),
            near.map_or("Paths are relative to the project folder. Run doctor to see which one is used".into(), |n| format!("Did you mean {n}?")),
        )
    })
}
fn suggest_file(p: &Path) -> Option<String> {
    if strict() {
        return None;
    }
    let wanted = p.file_name()?.to_str()?;
    let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut names = Vec::new();
    for d in [dir, Path::new(OUT)] {
        names.extend(
            fs::read_dir(d)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| Some(d.join(e.file_name()).to_str()?.trim_start_matches("./").trim_start_matches(".\\").replace('\\', "/"))),
        );
    }
    let last = |n: &str| n.rsplit('/').next().unwrap_or(n).to_owned();
    names.into_iter().map(|n| (distance(&last(&n).to_lowercase(), &wanted.to_lowercase()), n)).filter(|(d, _)| *d <= 3.max(wanted.len() / 4)).min().map(|(_, n)| n)
}

/// A new file inside the project folder. A name that exists gets a number.
pub fn output(name: &str, folder_: &str, kind: &str) -> Result<PathBuf> {
    let p = Path::new(name);
    let plain = !name.trim().is_empty() && p.components().all(|c| matches!(c, Component::Normal(_))) && !name.contains(':');
    ensure!(plain, problem("outside", format!("{name:?} does not name a place inside the project folder"), "Use a plain name or a relative path without .."));
    let mut path = if p.components().count() > 1 { p.to_path_buf() } else { Path::new(folder_).join(p) };
    let has = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(kind));
    if !has {
        let mut s = path.into_os_string();
        s.push(".");
        s.push(kind);
        path = s.into();
    }
    if let Some(d) = path.parent() {
        check_output(d)?;
        folder(d)?;
        let inside = d.canonicalize()?.starts_with(env::current_dir()?.canonicalize()?);
        ensure!(inside, problem("outside", format!("{} leads out of the project folder", d.display()), "Choose another folder"));
    }
    Ok(free(&path))
}
/// The path itself, or the first numbered variant that does not exist yet.
pub fn free(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let kind = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..).map(|n| path.with_file_name(format!("{stem} ({n}){kind}"))).find(|p| !p.exists()).unwrap()
}
/// Letters, digits, dash and underscore, so a name is safe in any path.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let s = out.trim_end_matches('-').chars().take(60).collect::<String>();
    if s.is_empty() { "untitled".into() } else { s }
}
/// A path for people and programs: relative where possible, forward slashes.
pub fn show(path: &Path) -> String {
    let here = env::current_dir().ok();
    let p = here.as_deref().and_then(|h| path.strip_prefix(h).ok()).unwrap_or(path);
    p.to_string_lossy().trim_start_matches(".\\").trim_start_matches("./").replace('\\', "/")
}
/// Content hash. A renamed copy keeps its stored measurements.
pub fn hash(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    check_input(path)?;
    let mut file = fs::File::open(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let mut h = Sha256::new();
    let mut block = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        h.update(&block[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}

/// Edits needed to turn one word into the other.
pub fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut last = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let keep = last + usize::from(x != *y);
            last = row[j + 1];
            row[j + 1] = keep.min(row[j] + 1).min(last + 1);
        }
    }
    row[b.len()]
}
/// The closest of several names, when one is close enough to be a typing slip.
pub fn nearest<'a>(word: &str, list: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let plain = |s: &str| s.to_lowercase().replace(['-', '_', ' '], "");
    let w = plain(word);
    list.into_iter()
        .map(|n| {
            let p = plain(n);
            let part = w.len() >= 3 && (p.starts_with(&w) || w.starts_with(&p) && p.len() >= 3);
            (if part { 1 } else { distance(&w, &p) }, n)
        })
        .filter(|(d, n)| *d <= 1 + n.len().min(word.len()) / 4)
        .min_by_key(|(d, _)| *d)
        .map(|(_, n)| n)
}

pub(crate) fn check_output_cache() -> Result<()> {
    check_output(Path::new(CACHE))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_stay_inside_the_project() {
        for bad in ["../x.wav", "C:/x.wav", "/etc/x", "a/../../b", ""] {
            assert!(output(bad, OUT, "wav").is_err(), "{bad}");
        }
        assert!(input("https://example.com/a.wav").is_err());
        assert_eq!(slug("Night Drive – Mix (2)!"), "night-drive-mix-2");
        assert_eq!(slug("***"), "untitled");
    }
    #[test]
    fn nothing_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.wav");
        assert_eq!(free(&p), p);
        fs::write(&p, "x").unwrap();
        assert_eq!(free(&p).file_name().unwrap(), "a (2).wav");
        fs::write(free(&p), "x").unwrap();
        assert_eq!(free(&p).file_name().unwrap(), "a (3).wav");
    }
    #[test]
    fn slips_are_recognised() {
        assert_eq!(nearest("treshold", ["threshold", "ratio"]), Some("threshold"));
        assert_eq!(nearest("highpass", ["high-pass", "low-pass"]), Some("high-pass"));
        assert_eq!(nearest("banana", ["threshold", "ratio"]), None);
    }
}
