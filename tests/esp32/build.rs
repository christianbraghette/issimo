//! Compiles the scripts of the normal tests, and creates a list of them.

use std::{env, fmt::Write, fs, path::Path};

fn main() {
    let root = env::var("CARGO_MANIFEST_DIR").unwrap();
    let dir = Path::new(&root).join("../../crates/issimo/tests/scripts");
    println!("cargo::rerun-if-changed={}", dir.display());

    let mut paths: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "lua"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty());

    let mut list = String::from("pub static SCRIPTS: &[Script] = &[\n");
    for path in &paths {
        issimo_luac::build(path);
        let name = path.file_stem().unwrap().to_str().unwrap();
        writeln!(
            list,
            "Script {{ name: {name:?}, source: include_bytes!({path:?}), \
             bytecode: issimo::include_bytecode!(concat!(env!(\"OUT_DIR\"), \"/{name}.luac\")) }},"
        )
        .unwrap();
    }
    list.push_str("];\n");
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("scripts.rs");
    fs::write(out, list).unwrap();
}
