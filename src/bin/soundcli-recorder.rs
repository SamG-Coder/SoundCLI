//! The recorder window, for a double click. `soundcli recorder` opens the same.
#![cfg_attr(windows, windows_subsystem = "windows")]
fn main() {
    std::process::exit(soundcli::record::main(std::env::args().skip(1).collect()));
}
