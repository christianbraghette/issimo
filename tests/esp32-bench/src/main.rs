//! Compares issimo with wasmi. The plugin `count.c` counts the instructions, and `run_bench.py` inserts the
//! numbers into the output, in place of `{}`.

#![no_std]
#![no_main]
#![feature(asm_experimental_arch)]

use core::{arch::asm, hint::black_box, panic::PanicInfo};

use esp_hal::main;
use esp_println::println;

#[path = "../guest/algorithms.rs"]
mod algorithms;
#[allow(dead_code)]
#[path = "../../esp32/src/stack.rs"]
mod stack;

esp_bootloader_esp_idf::esp_app_desc!();

fn used() -> usize {
    esp_alloc::HEAP.used()
}

/// The maximum since the start, so it is only useful with a single engine.
fn peak() -> usize {
    esp_alloc::HEAP.stats().max_usage
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("{info}");
    println!("TESTS FAILED");
    loop {}
}

const BENCHMARKS: &[(&str, i32)] = &[
    ("fib", 22),
    ("integers", 100_000),
    ("floats", 40),
    ("objects", 20),
    ("sieve", 5),
    ("heapsort", 1000),
    ("strings", 2000),
    ("host_calls", 20_000),
];

fn measure<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: this instruction does nothing.
    unsafe { asm!("or a14, a14, a14") };
    let result = f();
    unsafe { asm!("or a14, a14, a14") };
    result
}

#[inline(never)]
extern "C" fn native_add(a: i32, b: i32) -> i32 {
    black_box(a.wrapping_add(b))
}

fn native(name: &str, n: i32) -> i32 {
    match name {
        "fib" => algorithms::fib(n),
        "integers" => algorithms::integers(n),
        "floats" => algorithms::floats(n),
        "objects" => algorithms::objects(n),
        "sieve" => algorithms::sieve(n),
        "heapsort" => algorithms::heapsort(n),
        "strings" => algorithms::strings(n),
        _ => algorithms::host_calls(n, |a, b| {
            black_box(native_add as extern "C" fn(_, _) -> _)(a, b)
        }),
    }
}

/// Load the program with `load`, and then run all benchmarks with `call`.
#[allow(dead_code)]
fn run<T>(engine: &str, load: impl FnOnce() -> T, mut call: impl FnMut(&mut T, &str, i32) -> i32) {
    let before = used();
    let (mut program, stack) = stack::measure(|| measure(load));
    println!(
        "{engine} load: {{}} instructions, heap {} (peak {}), stack {stack}",
        used() - before,
        peak() - before,
    );
    for (name, n) in BENCHMARKS {
        let (result, stack) =
            stack::measure(|| measure(|| call(&mut program, name, black_box(*n))));
        assert_eq!(result, native(name, black_box(*n)), "{name}");
        println!(
            "{engine} {name}: {{}} instructions, peak heap {}, stack {stack}",
            peak() - before
        );
    }
}

/// Prints how much memory different tables need, without any garbage.
#[cfg(feature = "lua")]
fn lua_memory(bytecode: &'static [u8]) {
    use issimo::{Executor, Function, Lua};

    let mut lua = Lua::core();
    lua.gc_collect();
    println!(
        "issimo memory: {} program: standard library",
        lua.total_memory()
    );
    let closure = lua.load_bytecode(bytecode).unwrap();
    let executor = lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
    lua.execute::<()>(&executor).unwrap();
    for name in ["keep_objects", "keep_array"] {
        lua.gc_collect();
        let before = lua.total_memory();
        let executor = lua.enter(|ctx| {
            let function: Function = ctx.get_global(name).unwrap();
            ctx.stash(Executor::start(ctx, function, ()))
        });
        lua.execute::<()>(&executor).unwrap();
        lua.gc_collect();
        println!(
            "issimo memory: {} program: {name}",
            lua.total_memory() - before
        );
    }
}

#[cfg(feature = "lua")]
fn lua() {
    use issimo::{Callback, CallbackReturn, Executor, Function, Lua};

    static BYTECODE: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/bench.luac"));
    println!("issimo program: {} bytes", BYTECODE.len());
    lua_memory(BYTECODE);
    run(
        "issimo",
        || {
            let mut lua = Lua::core();
            lua.enter(|ctx| {
                let add = Callback::from_fn(&ctx, |ctx, _, mut stack| {
                    let (a, b): (i32, i32) = stack.consume(ctx)?;
                    stack.replace(ctx, a.wrapping_add(b));
                    Ok(CallbackReturn::Return)
                });
                ctx.set_global("host_add", add);
            });
            let closure = lua.load_bytecode(BYTECODE).unwrap();
            let executor =
                lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
            lua.execute::<()>(&executor).unwrap();
            lua
        },
        |lua, name, n| {
            // `get_global` needs a static name
            let name = BENCHMARKS.iter().find(|b| b.0 == name).unwrap().0;
            let executor = lua.enter(|ctx| {
                let function: Function = ctx.get_global(name).unwrap();
                ctx.stash(Executor::start(ctx, function, n))
            });
            lua.execute::<i32>(&executor).unwrap()
        },
    );
}

#[cfg(feature = "wasm")]
fn wasm(engine_name: &str, fuel: bool) {
    use wasmi::{Config, Engine, Linker, Module, Store};

    static WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/bench.wasm"));
    println!("{engine_name} program: {} bytes", WASM.len());
    run(
        engine_name,
        || {
            let mut config = Config::default();
            config.consume_fuel(fuel);
            let engine = Engine::new(&config);
            let module = Module::new(&engine, WASM).unwrap();
            let mut linker = Linker::<()>::new(&engine);
            linker
                .func_wrap("env", "host_add", |a: i32, b: i32| a.wrapping_add(b))
                .unwrap();
            let mut store = Store::new(&engine, ());
            if fuel {
                store.set_fuel(u64::MAX / 2).unwrap();
            }
            let instance = linker.instantiate_and_start(&mut store, &module).unwrap();
            (store, instance)
        },
        |(store, instance), name, n| {
            let function = instance.get_typed_func::<i32, i32>(&*store, name).unwrap();
            function.call(store, n).unwrap()
        },
    );
}

#[main]
fn main() -> ! {
    esp_hal::init(esp_hal::Config::default());
    esp_alloc::heap_allocator!(size: 200 * 1024);
    measure(|| unsafe {
        asm!("1:", "addi {0}, {0}, -1", "bnez {0}, 1b", inout(reg) 10_000_000 => _)
    });
    println!("check: {} instructions, expected 20000000", "{}");

    for (name, n) in BENCHMARKS {
        measure(|| black_box(native(name, black_box(*n))));
        println!("native {name}: {{}} instructions");
    }
    #[cfg(feature = "lua")]
    lua();
    #[cfg(feature = "wasm")]
    {
        // issimo always counts fuel, so the first one is the fair comparison.
        wasm("wasmi", true);
        wasm("wasmi-no-fuel", false);
    }
    println!("BENCHMARK FINISHED");
    loop {}
}
