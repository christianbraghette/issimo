//! "Modules" and "Installing scripts" in the README: a script that uses a module, which needs a function of
//! the firmware.

use issimo::{bytecode::Bytecode, Callback, CallbackReturn, Executor, Integer, Lua, Table};

static WEATHER: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/weather.luac"));
static BME280: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/bme280.luac"));

fn main() {
    let mut lua = Lua::core();
    lua.load_print(|bytes| print!("{}", String::from_utf8_lossy(bytes)));
    lua.load_require(|name| match name {
        "com.acme.bme280" => Some(BME280),
        _ => None,
    });

    // Before installing the script, check that everything that it needs is available.
    let bytecode = Bytecode::verify(WEATHER).unwrap();
    for missing in lua.missing_imports(bytecode) {
        println!("not available: {missing}");
    }

    lua.enter(|ctx| {
        let i2c = Table::new(&ctx);
        let read = Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let (_address, register): (Integer, Integer) = stack.consume(ctx)?;
            // A real driver would read the register here.
            stack.replace(ctx, 2000 + register);
            Ok(CallbackReturn::Return)
        });
        i2c.set_field(ctx, "read", read);
        ctx.set_global("i2c", i2c);
    });
    println!("missing: {}", lua.missing_imports(bytecode).len());

    let main = lua.load_bytecode(WEATHER).unwrap();
    let executor = lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&main).into(), ())));
    lua.execute::<()>(&executor).unwrap();
}
