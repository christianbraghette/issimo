//! "Errors" in the README: running a script with `xpcall`, to log where an error has happened, and
//! warnings.

use issimo::{Executor, Function, Lua, Table};

static FAIL: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/fail.luac"));

fn main() {
    let mut lua = Lua::core();
    lua.load_warn(|pieces| {
        let message: Vec<u8> = pieces.concat();
        println!("warning: {}", String::from_utf8_lossy(&message));
    });

    let main = lua.load_bytecode(FAIL).unwrap();
    // Like `xpcall(main, debug.traceback)`. The traceback is created before the error is unwound.
    let executor = lua
        .try_enter(|ctx| {
            let xpcall: Function = ctx.get_global("xpcall")?;
            let debug: Table = ctx.get_global("debug")?;
            let traceback: Function = debug.get(ctx, "traceback")?;
            let main = ctx.fetch(&main);
            Ok(ctx.stash(Executor::start(ctx, xpcall, (main, traceback))))
        })
        .unwrap();
    let (ok, message): (bool, Option<String>) = lua.execute(&executor).unwrap();
    if !ok {
        println!("error: {}", message.unwrap_or_default());
    }
}
