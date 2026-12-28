//! Gives every state of the source a name, so that sound and readings stored by
//! an older state are never taken for results of a newer one.
use std::{
    fs,
    path::{Path, PathBuf},
};

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { collect(&p, out) } else { out.push(p) }
    }
}
fn main() {
    let mut list = vec![PathBuf::from("Cargo.lock")];
    collect(Path::new("src"), &mut list);
    list.sort();
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for p in list {
        let name = p.to_string_lossy().replace('\\', "/").into_bytes();
        // Line ends differ between systems, the program does not.
        for b in name.into_iter().chain(fs::read(&p).unwrap_or_default()).filter(|b| *b != b'\r') {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
    }
    println!("cargo:rustc-env=SOUNDCLI_SOURCE={h:016x}");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.lock");
}
