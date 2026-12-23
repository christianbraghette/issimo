//! Runs the official tests of PUC-Rio Lua 5.4.8, from https://www.lua.org/tests/.
//!
//! Some parts are changed or disabled, every change is marked with `-- issimo:` and the reason. See
//! `lua-5.4.8-tests/README.md` for the files that are not included.
#![cfg(feature = "compiler")]

use std::{cell::RefCell, fs, path::Path, rc::Rc, time::Instant};

use issimo::{
    bytecode::{compile, CompileOptions},
    Closure, Executor, ExecutorMode, Fuel, Function, IntoValue, Lua, Table, Value, Variadic,
};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/lua-5.4.8-tests");

/// About ten seconds in a debug build, no test should come close to this.
const MAX_FUEL: u64 = 2_000_000_000;

/// Compile a module, and keep it for the rest of the program as `require` needs it.
fn leak_bytecode(name: &str, source: &[u8]) -> Option<&'static [u8]> {
    let options = CompileOptions {
        name,
        ..CompileOptions::default()
    };
    let bytecode = compile(source, options).ok()?;
    let words: Vec<u32> = bytecode
        .chunks(4)
        .map(|chunk| {
            let mut bytes = [0; 4];
            bytes[..chunk.len()].copy_from_slice(chunk);
            u32::from_ne_bytes(bytes)
        })
        .collect();
    let words: &'static [u32] = words.leak();
    // SAFETY: any `u32` is also four valid bytes, and there are at least as many of them.
    Some(unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), bytecode.len()) })
}

/// Run a file in a thread with enough stack space for the compiler.
fn run(file: &'static str) {
    std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(move || run_file(file))
        .unwrap()
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

fn run_file(file: &str) {
    let output = Rc::new(RefCell::new(Vec::new()));
    let mut lua = Lua::core();
    lua.set_memory_limit(Some(256 * 1024 * 1024));
    // The tests expect that 100 levels are possible, and 500 are not. Every level needs at least two here.
    lua.set_max_nesting(300);
    let out = output.clone();
    lua.load_print(move |bytes| out.borrow_mut().extend_from_slice(bytes));
    let out = output.clone();
    lua.load_warn(move |pieces| {
        let mut out = out.borrow_mut();
        out.extend_from_slice(b"Lua warning: ");
        out.extend_from_slice(&pieces.concat());
        out.push(b'\n');
    });
    let start = Instant::now();
    lua.load_os(
        move || start.elapsed().as_micros() as u64,
        || Some(1_700_000_000),
    );
    lua.load_require(|name| {
        // It uses `io` to print messages about the garbage collector.
        if name == "tracegc" {
            return leak_bytecode(
                "tracegc.lua",
                b"return {start = function() end, stop = function() end}",
            );
        }
        let file = format!("{name}.lua");
        let source = fs::read(Path::new(DIR).join(&file)).ok()?;
        leak_bytecode(&file, &source)
    });
    lua.enter(|ctx| {
        // Skip tests that are not portable, need a lot of memory or time, or only print messages.
        ctx.set_global("_port", true);
        ctx.set_global("_soft", true);
        ctx.set_global("_nomsg", true);
    });

    let source = fs::read(Path::new(DIR).join(file)).unwrap();
    let executor = lua
        .try_enter(|ctx| {
            let closure = Closure::load(ctx, Some(file), &source)?;
            // Like `xpcall(main, debug.traceback)`, to show where an error has happened.
            let xpcall: Function = ctx.get_global("xpcall")?;
            let debug: Table = ctx.get_global("debug")?;
            let traceback: Function = debug.get(ctx, "traceback")?;
            Ok(ctx.stash(Executor::start(ctx, xpcall, (closure, traceback))))
        })
        .unwrap();

    let mut used = 0;
    let result = loop {
        let mut fuel = Fuel::with(100_000);
        let is_done = lua.enter(|ctx| ctx.fetch(&executor).step(ctx, &mut fuel).unwrap());
        used += 100_000;
        if is_done {
            let result = lua.try_enter(|ctx| {
                let executor = ctx.fetch(&executor);
                let values: Variadic<Vec<Value>> = executor.take_result(ctx)??;
                // Yielding from the main coroutine is not an error in issimo, but the tests expect it.
                if executor.mode() == ExecutorMode::Suspended {
                    let error = "attempt to yield from outside a coroutine".into_value(ctx);
                    executor.resume_err(&ctx, error.into())?;
                    return Ok(None);
                }
                let ok = values.first().is_some_and(|v| v.to_bool());
                let error = values.get(1).copied().unwrap_or_default();
                Ok(Some((!ok).then(|| error.display().to_string())))
            });
            match result {
                Ok(None) => continue,
                Ok(Some(result)) => break Ok(result),
                Err(err) => break Err(err),
            }
        }
        if used > MAX_FUEL {
            let output = String::from_utf8_lossy(&output.borrow()).into_owned();
            let tail: Vec<&str> = output.lines().rev().take(5).collect();
            panic!("{file} has not finished, last output: {tail:?}");
        }
    };

    let output = String::from_utf8_lossy(&output.borrow()).into_owned();
    if let Some(err) = result.unwrap() {
        let tail: Vec<&str> = output.lines().rev().take(10).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        panic!("{file}: {err}\n\nlast output:\n{}", tail.join("\n"));
    }
    // Every file ends with this, so that returning early can't go unnoticed.
    let last = output.lines().last().unwrap_or_default();
    assert!(
        last.trim().eq_ignore_ascii_case("ok"),
        "{file} has not printed OK at the end, but {last:?}"
    );
}

macro_rules! lua_tests {
    ($($name:ident),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                run(concat!(stringify!($name), ".lua"));
            }
        )*
    };
}

lua_tests!(
    attrib, bitwise, calls, closure, constructs, coroutine, errors, events, gc, gengc, goto,
    literals, locals, math, nextvar, pm, sort, strings, tpack, utf8, vararg,
);
