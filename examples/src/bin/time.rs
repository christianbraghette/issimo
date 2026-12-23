//! The `os` library, with the clocks of the firmware.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use issimo::{Executor, Lua};

static TIME: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/time.luac"));

fn main() {
    let start = Instant::now();
    let mut lua = Lua::core();
    lua.load_print(|bytes| print!("{}", String::from_utf8_lossy(bytes)));
    lua.load_os(
        // Microseconds since the start, from a hardware timer.
        move || start.elapsed().as_micros() as u64,
        // The Unix time, from a real-time clock or the network. `None` while it is not known.
        || {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
            Some(now.as_secs() as i64)
        },
    );

    let main = lua.load_bytecode(TIME).unwrap();
    let executor = lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&main).into(), ())));
    lua.execute::<()>(&executor).unwrap();
}
