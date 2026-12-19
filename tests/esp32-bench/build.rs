use std::{env, path::Path, process::Command};

fn main() {
    issimo_luac::build("guest/bench.lua");

    println!("cargo::rerun-if-changed=guest");
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("bench.wasm");
    // The Xtensa toolchain can't build this. The memory is the same as for apps of eWOS.
    let status = Command::new("rustup")
        .args([
            "run",
            "stable",
            "rustc",
            "--edition=2021",
            "--crate-type=cdylib",
        ])
        .args([
            "--target=wasm32-unknown-unknown",
            "-Copt-level=3",
            "-Cpanic=abort",
        ])
        .args([
            "-Cstrip=symbols",
            "-Clto=fat",
            "-Clink-arg=-zstack-size=16384",
        ])
        .args(["-Clink-arg=--initial-memory=65536", "guest/guest.rs", "-o"])
        .arg(&out)
        .status()
        .expect("rustup is required");
    assert!(status.success());
}
