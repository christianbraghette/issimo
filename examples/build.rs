//! Compiles every script in `scripts/` to `$OUT_DIR/<name>.luac`, like a firmware does.

use std::fs;

fn main() {
    println!("cargo::rerun-if-changed=scripts");
    for entry in fs::read_dir("scripts").unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "lua") {
            issimo_luac::build(&path);
        }
    }
}
