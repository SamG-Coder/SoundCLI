//! soundCLI: a sound studio that programs can use. Every capability is a tool
//! with a described input and a JSON answer. The command line and the Model
//! Context Protocol server share the same list.
// Loops over channels, bins and samples index several arrays at once.
#![allow(clippy::needless_range_loop, clippy::too_many_arguments, clippy::type_complexity)]
pub mod audio;
pub mod audition;
pub mod cache;
pub mod clean;
pub mod cli;
pub mod clock;
pub mod curve;
pub mod dsp;
pub mod files;
pub mod filter;
pub mod fx;
pub mod guide;
pub mod listen;
pub mod master;
pub mod mcp;
pub mod media;
pub mod meter;
pub mod music;
pub mod param;
pub mod progress;
pub mod record;
pub mod separate;
pub mod session;
pub mod stretch;
pub mod synth;
pub mod tools;
pub mod track;
pub mod wav;

/// A failure an agent can act on: a stable code, what happened, what to try.
#[derive(Debug, Clone)]
pub struct Problem {
    pub code: &'static str,
    pub message: String,
    pub hint: String,
}
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)?;
        if !self.hint.is_empty() {
            write!(f, ". {}", self.hint)?;
        }
        Ok(())
    }
}
impl std::error::Error for Problem {}
pub fn problem(code: &'static str, message: impl Into<String>, hint: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Problem { code, message: message.into(), hint: hint.into() })
}
/// The error as JSON, with the outer context in front of the message.
pub fn explain(e: &anyhow::Error) -> serde_json::Value {
    let known = e.chain().find_map(|c| c.downcast_ref::<Problem>());
    let mut text = Vec::new();
    for c in e.chain() {
        text.push(c.downcast_ref::<Problem>().map_or_else(|| c.to_string(), |p| p.message.clone()));
    }
    let mut out = serde_json::json!({"code": known.map_or("failed", |p| p.code), "message": text.join(": ")});
    if let Some(p) = known.filter(|p| !p.hint.is_empty()) {
        out["hint"] = p.hint.clone().into();
    }
    serde_json::json!({ "error": out })
}

/// "once", "twice", "5 times".
pub fn times(n: usize) -> String {
    match n {
        1 => "once".into(),
        2 => "twice".into(),
        n => format!("{n} times"),
    }
}
/// Start another program without a console window and without our input.
pub fn command(name: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(name);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.stdin(std::process::Stdio::null());
    cmd
}
