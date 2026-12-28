//! Word of how far a long task is. The command line prints it, the server
//! passes it on, and everyone else ignores it.
use crate::problem;
use anyhow::{Result, ensure};
use std::sync::{
    RwLock,
    atomic::{AtomicBool, Ordering},
};

type Sink = Box<dyn Fn(f64, &str) + Send + Sync>;
static SINK: RwLock<Option<Sink>> = RwLock::new(None);
static STOP: AtomicBool = AtomicBool::new(false);
/// The part of the whole that the current task fills.
static PART: RwLock<(f64, f64)> = RwLock::new((0., 1.));

/// Choose who hears about progress.
pub fn listen(sink: Option<Sink>) {
    *SINK.write().unwrap() = sink;
}
/// Ask the running task to end at the next good place, or allow the next one.
pub fn stop(now: bool) {
    STOP.store(now, Ordering::Release);
}
/// Fails when somebody asked to stop.
pub fn check() -> Result<()> {
    ensure!(!STOP.load(Ordering::Acquire), problem("cancelled", "The task was cancelled", ""));
    Ok(())
}
/// `share` runs from 0 to 1.
pub fn say(share: f64, text: &str) {
    let (a, b) = *PART.read().unwrap();
    if let Some(s) = SINK.read().unwrap().as_ref() {
        s(a + (b - a) * share.clamp(0., 1.), text);
    }
}
/// Run a task that fills only the stretch from `a` to `b` of a longer one.
pub fn within<T>(a: f64, b: f64, task: impl FnOnce() -> T) -> T {
    let old = *PART.read().unwrap();
    let at = |x: f64| old.0 + (old.1 - old.0) * x;
    *PART.write().unwrap() = (at(a), at(b));
    let out = task();
    *PART.write().unwrap() = old;
    out
}
