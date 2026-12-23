# issimo

A Lua VM for microcontrollers, written in Rust. It is made for the ESP32, and works on other 32-bit
systems with little memory.

  * **No operating system required.** It is `no_std` and only needs a global allocator.
  * **Scripts run directly from flash.** They can be compiled on a computer, the firmware then contains no
    compiler and keeps opcodes and strings out of RAM.
  * **Compacting garbage collector.** Memory does not become fragmented, and collection is split into small
    steps.
  * **Scripts can't take down the firmware.** Running out of memory is a Lua error that scripts can catch,
    nested calls don't use the native stack, and bytecode is verified.
  * **Can be paused at any time.** An interrupt handler can stop a running script, which later continues from
    the same instruction. It also works as a task of any async executor, for example embassy.

issimo started as a fork of [piccolo](https://github.com/kyren/piccolo) by kyren, and still uses its design
for the VM and for the Rust API. It is not compatible with it.

## Status

This is experimental, and the API is going to change. The language is compatible with PUC-Rio Lua 5.4, and
most of the standard library is available. [COMPATIBILITY.md](COMPATIBILITY.md) lists what is missing or different.

The test suite runs on a computer, and on an ESP32-S3 that is emulated by QEMU. issimo **has not been tested on real
hardware yet**.

## Getting started

This runs a script that is compiled together with the firmware. In `Cargo.toml`:

```toml
[dependencies]
issimo = { path = "../issimo/crates/issimo" }

[build-dependencies]
issimo-luac = { path = "../issimo/crates/issimo-luac" }
```

In `build.rs`:

```rust,ignore
fn main() {
    issimo_luac::build("src/main.lua");
}
```

In the firmware:

```rust,ignore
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
```

All examples of this README are in [`examples`](examples) as programs that run on a computer, and
[`examples/esp32`](examples/esp32) is a minimal firmware for the ESP32-S3.

The firmware has to provide:

  * A global allocator.
  * An implementation of [`critical-section`](https://crates.io/crates/critical-section), usually a feature
    of the HAL.
  * On chips without atomic compare and swap, like the ESP32-C3, one of the features `critical-section` or
    `unsafe-assume-single-core` of `portable-atomic`.

## Loading scripts

| Method                       | Input                     | Use it for                                             |
| ---------------------------- | ------------------------- | ------------------------------------------------------ |
| `Lua::load_bytecode`         | Bytecode, verified        | Scripts in the firmware, or from anywhere else         |
| `Lua::load_verified_bytecode`| Bytecode, not checked     | Scripts that have been verified when installing them   |
| `Lua::load`                  | Source code               | Compiling on the device, needs the `compiler` feature  |

Without the `compiler` feature, which is not enabled by default, issimo only runs bytecode. The ESP32 test firmware
was about 90KB smaller this way (around 345KB instead of 435KB), and the stack does not need any space for the
compiler. `load` is then also not available in Lua.

To load source code only during development, add a feature to the firmware, and build it with `--features dev`:

```toml
[features]
dev = ["issimo/compiler"]
```

### Bytecode

Opcodes, line numbers, and strings are used in place. Only constants and function headers are copied to RAM.
For a script with 60 functions, this reduced the RAM in use after loading from 40KB to 21KB, and the maximum
while loading from 859KB to 26KB. The names of variables are only read from flash to create error messages.

Bytecode can be any `&'static [u8]` that is aligned to 4 bytes, so it can also be in a separate flash
partition that is mapped into memory. It must not change while the program is running. Files are created with
the command line tool:

```sh
cargo run -p issimo-luac -- main.lua          # writes main.luac
cargo run -p issimo-luac -- -s main.lua       # without line numbers and names of variables, smaller
cargo run -p issimo-luac -- --check main.luac # only verify a file
```

Corrupted, incomplete, or malicious bytecode is rejected with an error. Scripts have to be compiled again when
the version of the format changes (`bytecode::VERSION`), other versions are also an error.

To verify a script only once, when it is installed:

```rust,ignore
// After writing the script to flash.
Bytecode::verify(script)?;

// On every start.
let closure = lua.load_verified_bytecode(script)?;
```

Only do this if nothing else can change the script. Bytecode that has been changed afterwards can cause a panic
or an endless loop, but no memory unsafety.

### Compiling on the device

  * This needs a lot of memory for a short time, 168 bytes for every token of source code. Load large scripts
    first, and split them into separate parts.
  * It uses the native stack. On an ESP32 this is about 4KB, and up to 720 bytes for each level of nesting.
  * `Lua::set_max_nesting` limits the nesting, scripts beyond it fail to load with an error. The default is 64
    levels, which need at most 50KB. Every block, statement, expression, and list of arguments is a level, and
    so is every operator in a chain like `a + b + c`.

## Running and pausing scripts

`Lua::execute` blocks until the script has finished. `Lua::execute_async` shares the CPU with other tasks, and
can be paused with an `Interrupt`:

```rust,ignore
static LUA_INTERRUPT: Interrupt = Interrupt::new();

async fn run_script(lua: &mut Lua, executor: &StashedExecutor) -> Result<(), ExternError> {
    lua.execute_async(executor, &LUA_INTERRUPT).await
}

// From any interrupt handler or other task:
LUA_INTERRUPT.pause();
LUA_INTERRUPT.resume();
```

  * The script stops at most 64 VM instructions after `pause`. A Rust callback that is running has to return
    first.
  * While it is paused, it does not use any CPU time.
  * Other tasks can also run after every 1024 units of fuel, which is roughly the number of VM instructions.
  * If the future is dropped the script keeps its state. Call `execute_async` again with the same executor to
    continue.

For full control, call `Executor::step` inside of `Lua::enter` with your own `Fuel`. It returns when the script
has finished or the fuel is used up. `Fuel::with_interrupt` also works here.

## Errors

An error stops the script, and `Lua::execute` returns it. To also log where it has happened, run the script with
`xpcall` and `debug.traceback`, which is called before the stack is unwound:

```rust,ignore
let executor = lua.try_enter(|ctx| {
    let xpcall: Function = ctx.get_global("xpcall")?;
    let debug: Table = ctx.get_global("debug")?;
    let traceback: Function = debug.get(ctx, "traceback")?;
    Ok(ctx.stash(Executor::start(ctx, xpcall, (ctx.fetch(&closure), traceback))))
})?;
let (ok, message): (bool, Option<String>) = lua.execute(&executor)?;
```

```text
fail.lua:2: attempt to index a nil value (local 'sensor')
stack traceback:
	fail.lua:2: in upvalue 'read_sensor'
	fail.lua:8: in local 'update'
	fail.lua:11: in main chunk
	[C]: in ?
```

Rust code can create the same text with `Execution::traceback` and `Thread::traceback`. Warnings of scripts, from
`warn`, are given to the firmware after `Lua::load_warn`.

## Time

`Lua::load_os` adds `os.clock`, `os.time`, `os.date`, and `os.difftime`. The firmware provides the clocks:

```rust,ignore
lua.load_os(
    || timer_micros(),           // microseconds since the start, for os.clock
    || rtc_unix_time(),          // Unix time in seconds, or None if it is not known yet
);
```

There are no time zones, the local time is always UTC. As integers have 32 bits, `os.time` only works until 2038.

## Modules

Scripts can share code with `require`. Every module has a unique name, and the firmware decides where it is stored
and who can use it:

```rust,ignore
static BME280: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/bme280.luac"));

lua.load_require(|name| match name {
    "com.acme.bme280" => Some(BME280),
    _ => None,
});
```

```lua
local bme280 = require("com.acme.bme280")
```

A module is a normal script that returns a value, usually a table with functions. It runs only once. Like any other
bytecode it is executed from flash memory, and can also be in a partition that is mapped into memory. Use names
like `com.acme.bme280` to avoid conflicts between modules of different authors.

### Installing scripts

The compiler adds a list of everything that a script needs to its bytecode. This makes it possible to reject a
script when it is installed, and not after running half of it:

```rust,ignore
let bytecode = Bytecode::verify(script)?;
for missing in lua.missing_imports(bytecode) {
    println!("not available: {missing}"); // global 'i2c.read', needed by module 'com.acme.bme280'
}
```

This also checks the modules that the script needs, and the modules that they need. `Bytecode::imports` is the list
of a single script, for example to show it to the user.

`issimo-luac --imports main.luac` shows the same list on a computer. Anything that a script tests before using it is
optional and not in the list, like `if set_led then` or `pcall(require, "com.acme.display")`. Scripts can also access
globals in ways that the compiler can't see, so this does not replace a decision about what is made available.

## Apps

Several scripts can run in the same `Lua` instance, isolated from each other. Every `App` has its own global
variables, stdlib, modules, registry, and memory limit. Apps share the heap and the garbage collector, so an app
with the core stdlib needs about 5.7KB on an ESP32, instead of a separate `Lua` instance with its own heap:

```rust,ignore
let mut lua = Lua::empty();
let mut apps = Vec::new();
for script in [CLOCK, WEATHER] {
    let mut app = lua.create_app();
    app.set_memory_limit(Some(32 * 1024));

    // All methods of `Lua` now use the app.
    let mut scope = lua.app(&app);
    scope.load_core();
    scope.load_print(|bytes| uart_write(bytes));
    scope.load_require(|name| find_module(name));
    let main = scope.load_bytecode(script)?;
    drop(scope);

    app.start(&mut lua, &main);
    apps.push(app);
}

lua.run_apps(&mut apps, |lua, index, app, result| {
    // Called when an app has finished or failed, it can be started again here.
});
```

  * An app can only use what has been added to it. Changing `string`, `_G`, or the metatable of strings does not
    affect any other one.
  * An app that needs more than its limit gets the error `"not enough memory"`, while the others continue. The
    limit of the `Lua` instance still applies to all of them together, so every app should have one. The garbage
    collector counts everything that an app can reach, `App::memory_usage` returns the result.
  * `run_apps` gives turns of 1024 units of fuel to every app. A script ends its turn with `coroutine.yield()`
    outside of any coroutine, which it should do while it waits for something. If it has used more fuel in a slow
    callback then it skips turns until the others have caught up. `run_apps_async` also shares the CPU with other
    tasks, and `App::step` runs a single app.
  * Values can't be moved from one app to another, also not by Rust code: stashed values can only be fetched in the
    app that has stashed them. Create callbacks for each app separately, with `lua.app(&app).enter(...)`.
  * Dropping an `App` removes it. Its memory is released by the next collection, its `__gc` metamethods are not
    called.

## Memory

  * `Lua::set_memory_limit` sets the maximum amount of memory. Leave at least 8KB available to the allocator
    beyond the limit, because small allocations are not limited.
  * If there is not enough memory, the operation is repeated after a full garbage collection. If that does not
    help, it raises the error `"not enough memory"`, which `pcall` can catch. The same happens without a limit
    if the global allocator fails.
  * `Lua::memory_usage` is the memory taken from the global allocator, and `Lua::total_memory` only what is in
    use by Lua.
  * The garbage collector does a small amount of work each time that Lua code returns to the `Executor`, so other
    tasks don't have to wait for a full collection. While running, the memory usage is usually two to three times as
    large as the data in use, and more if a script replaces most of its data all the time.
  * `Lua::set_gc_pacing` trades CPU time for memory. The default is a good choice even if there is a lot of memory: in
    our tests, collecting less often needed up to twice the memory, and was less than 10% faster.

**Callbacks** can still run out of memory if they use methods that can't return an error. For large amounts of
data use `Context::try_build_string`, `Stack::try_reserve`, and `Table::set`. A callback can return
`CallbackReturn::Retry` to be called again after collecting garbage.

## Speed

  * Firmware is often built with `opt-level = "s"`. The VM is also fast with this, but a higher level for this crate
    alone may be worth it. It makes the firmware about 75KB larger:

    ```toml
    [profile.release.package.issimo]
    opt-level = 3
    ```
  * Local variables are much faster than global ones. Use `local` for functions that are called in a loop as well.
  * `for k, v in pairs(t)` and `ipairs` do not call a function for every iteration, so they are faster than any other
    iterator.
  * Calling a Rust function takes longer than calling a Lua function, so do as much as possible in a single call.
  * Creating tables, closures, and strings is expensive, also because of the garbage collector. Use them again if
    possible.

## Differences from other Lua implementations

  * Integers are `i32` and floats are `f32`, like PUC-Rio Lua built with `LUA_32BITS`. Floats only represent
    integers exactly up to 2^24.
  * Rust integers that don't fit into an `i32` become a float.
  * `print` does not exist until `Lua::load_print` has been called, and `require` until `Lua::load_require`.
  * `math.random` always starts with the same seed. Call `math.randomseed` with a value from a hardware RNG.

See [COMPATIBILITY.md](COMPATIBILITY.md) for the rest.

## Untrusted scripts

Scripts can't access anything that the firmware does not provide, and the memory limit and fuel bound the
resources that they use. Some things to be aware of:

  * All of this also depends on your callbacks. They have to return in a short time, and handle large inputs.
  * String hashes are not randomized, so a script can make its own table accesses slow with many collisions.
  * `tostring` of a table or function contains an address in RAM.
  * There is no protection from side channel attacks.
  * Apps are isolated from each other, but share the CPU and the memory of the instance. An app that runs in a loop
    without a limit on its memory can still use all of it.

Most of the code is safe Rust, and `unsafe` is never needed to use the API. The unsafe parts are mainly the
garbage collector, strings, userdata, and the implementation of async sequences.

## How it works

**Garbage collector.** Every Lua value is stored in an arena, which can only be accessed inside of `Lua::enter`.
Garbage is collected between those calls. The lifetime `'gc` makes sure at compile time that no pointer leaves
the arena, use `Context::stash` and `Context::fetch` to keep values outside. `Gc` pointers point to a small handle that
never moves, so objects can be moved together during the normal sweep, and empty 4KB chunks are given back to
the allocator. Objects larger than 1KB, the stacks of Lua threads, and the handles (8 bytes per object) are not
compacted. See [issimo-gc](crates/issimo-gc) for details.

**Stackless VM.** Calls between Lua and Rust are never nested on the native stack. A callback that has to call a
Lua function returns a `Sequence` instead, which the `Executor` continues when the function has returned. It is
similar to a `Future`. This is why a script can stop anywhere, even inside of `pcall` or a coroutine, and
why deep recursion in Lua does not overflow the stack of the task.

**Async sequences.** Writing a `Sequence` by hand means writing a state machine. `async_sequence` creates one from
an `async` block, which can call Lua functions and resume coroutines. Garbage collected values can't be kept in
the block itself, they are stored in the `Locals` of the sequence.

[This article by kyren](https://kyju.org/blog/piccolo-a-stackless-lua-interpreter/) explains the original design in
depth.

## Development

| Path                                                 | Content                                             |
| ---------------------------------------------------- | --------------------------------------------------- |
| [`crates/issimo`](crates/issimo)                     | The VM, the standard library, and the compiler      |
| [`crates/issimo-gc`](crates/issimo-gc)               | The garbage collector, a modified copy of gc-arena  |
| [`crates/issimo-gc-derive`](crates/issimo-gc-derive) | The `Collect` derive macro of `issimo-gc`           |
| [`crates/issimo-luac`](crates/issimo-luac)           | The command line compiler, and the one for `build.rs` |
| [`examples`](examples)                               | The examples of this README, and a firmware for the ESP32-S3 |
| [`tests/esp32`](tests/esp32)                         | Firmware that runs tests on an ESP32-S3 in QEMU     |

Lua scripts in `crates/issimo/tests/scripts` are part of the tests, and have to run without any error. So do the
official tests of PUC-Rio Lua in [`crates/issimo/tests/lua-5.4.8-tests`](crates/issimo/tests/lua-5.4.8-tests), with
the changes that are listed there.

```sh
cargo test --workspace
cargo check -p issimo # without the `compiler` feature
```

`table.sort` and `table.move` are written in Lua and included as bytecode. After changing them, or the bytecode
format, they have to be compiled again. A test fails if they are outdated:

```sh
cargo run -p issimo-luac -- crates/issimo/src/stdlib/table/sort.lua
cargo run -p issimo-luac -- crates/issimo/src/stdlib/table/move.lua
```

## License

issimo is licensed under the MIT license, see [LICENSE](LICENSE).

It is based on [piccolo](https://github.com/kyren/piccolo) and [gc-arena](https://github.com/kyren/gc-arena),
created by kyren and their contributors.
