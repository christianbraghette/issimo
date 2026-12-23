//! "Apps" in the README: two scripts that run in the same `Lua` instance, isolated from each other.

use issimo::{ExternError, Lua};

static CLOCK: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/clock.luac"));
static COUNTER: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/counter.luac"));

fn main() -> Result<(), ExternError> {
    let mut lua = Lua::empty();
    let mut apps = Vec::new();
    for script in [CLOCK, COUNTER] {
        let mut app = lua.create_app();
        app.set_memory_limit(Some(32 * 1024));

        // All methods of `Lua` now use the app.
        let mut scope = lua.app(&app);
        scope.load_core();
        scope.load_print(|bytes| print!("{}", String::from_utf8_lossy(bytes)));
        let main = scope.load_bytecode(script)?;
        drop(scope);

        app.start(&mut lua, &main);
        apps.push(app);
    }

    lua.run_apps(&mut apps, |_lua, index, app, result| {
        // Called when an app has finished or failed, it can be started again here.
        match result {
            Ok(()) => println!("app {index} has finished"),
            Err(err) => println!("app {index} has failed: {err}"),
        }
        println!("app {index} used {}KB", app.memory_usage().div_ceil(1024));
    });
    Ok(())
}
