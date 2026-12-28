//! The audition: a complete check of a finished sound by measurement alone.
//! Every reading comes from decoded samples through documented signal
//! processing, so any result can be repeated, asked about by time, and checked
//! against the evidence it came from.
// Loops over channels and bins index several arrays at once, and drawing takes
// its coordinates one by one.
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]
pub(crate) use crate::{dsp, media};

pub mod balance;
pub mod charts;
pub mod clock;
pub mod compare;
pub mod defects;
pub mod engine;
pub mod evidence;
pub mod findings;
#[cfg(test)]
pub mod fixture;
pub mod harmony;
pub mod interplay;
pub mod issues;
pub mod layout;
pub mod levels;
pub mod monitor;
pub mod paint;
pub mod pumping;
pub mod query;
pub mod report;
pub mod rhythm;
pub mod settings;
pub mod space;
pub mod spectrum;
pub mod stage;
pub mod stereo;
pub mod store;
pub mod trace;
pub mod trial;
pub mod voice;
