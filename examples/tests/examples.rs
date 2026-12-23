//! Runs the examples, so that they always work with the current API.

use std::process::Command;

fn run(exe: &str) -> String {
    let output = Command::new(exe).output().unwrap();
    assert!(
        output.status.success(),
        "{exe} has failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().replace("\r\n", "\n")
}

#[test]
fn getting_started() {
    assert_eq!(
        run(env!("CARGO_BIN_EXE_getting_started")),
        "LED on\nblink\t1\nLED off\nLED on\nblink\t2\nLED off\nLED on\nblink\t3\nLED off\n"
    );
}

#[test]
fn pause() {
    assert_eq!(
        run(env!("CARGO_BIN_EXE_pause")),
        "running\npaused\ncounted to\t200000\nticks: 200\n"
    );
}

#[test]
fn modules() {
    assert_eq!(
        run(env!("CARGO_BIN_EXE_modules")),
        "not available: global 'i2c.read', needed by module 'com.acme.bme280'\n\
         missing: 0\ntemperature\t22.5\n"
    );
}

#[test]
fn apps() {
    let output = run(env!("CARGO_BIN_EXE_apps"));
    let lines: Vec<&str> = output.lines().filter(|l| !l.contains("used")).collect();
    assert_eq!(
        lines,
        [
            "clock\t1",
            "counter\t1",
            "clock\t2",
            "counter\t2",
            "clock\t3",
            "app 1 has failed: lua error: counter.lua:6: counter has failed",
            "app 0 has finished",
        ]
    );
}

#[test]
fn errors() {
    assert_eq!(
        run(env!("CARGO_BIN_EXE_errors")),
        "warning: updating 2 sensors
error: fail.lua:2: attempt to index a nil value (local 'sensor')
stack traceback:
\tfail.lua:2: in upvalue 'read_sensor'
\tfail.lua:8: in local 'update'
\tfail.lua:11: in main chunk
\t[C]: in ?
"
    );
}

#[test]
fn time() {
    let output = run(env!("CARGO_BIN_EXE_time"));
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 4);
    // Like 2026-01-31 12:34:56.
    assert_eq!(lines[0].len(), 19);
    assert!(lines[1].starts_with("day of the year\t"));
    assert!(lines[2].starts_with("tomorrow\t"));
    assert!(lines[3].starts_with("elapsed\t"));
}
