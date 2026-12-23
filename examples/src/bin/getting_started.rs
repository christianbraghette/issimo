//! The example of "Getting started" in the README: a script that is compiled together with the firmware.

use std::io::Write;

use issimo::{Callback, CallbackReturn, Executor, ExternError, Lua};

static MAIN: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/main.luac"));

fn run() -> Result<(), ExternError> {
    let mut lua = Lua::core();
    lua.set_memory_limit(Some(64 * 1024));
    lua.load_print(|bytes| uart_write(bytes));

    // Make a Rust function available to the script.
    lua.enter(|ctx| {
        let set_led = Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let on: bool = stack.consume(ctx)?;
            led_write(on);
            Ok(CallbackReturn::Return)
        });
        ctx.set_global("set_led", set_led);
    });

    let closure = lua.load_bytecode(MAIN)?;
    let executor =
        lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
    lua.execute::<()>(&executor)
}

/// On a device, this writes to a serial port.
fn uart_write(bytes: &[u8]) {
    std::io::stdout().write_all(bytes).unwrap();
}

fn led_write(on: bool) {
    println!("LED {}", if on { "on" } else { "off" });
}

fn main() {
    run().unwrap();
}
