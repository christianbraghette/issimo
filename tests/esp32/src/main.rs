//! Tests that are only meaningful on the device: 32-bit pointers, the real allocator, bytecode in flash
//! memory, interrupt handlers, and the size of the native stack.
//!
//! The last line of the output is `ALL TESTS PASSED`. Every failure is a panic.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::{boxed::Box, format, rc::Rc, string::String, sync::Arc, task::Wake, vec::Vec};
use core::{
    cell::RefCell,
    future::Future,
    panic::PanicInfo,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    task::{Context, Poll, Waker},
};

use esp_hal::{
    handler, main,
    time::{Duration, Instant},
    timer::{timg::TimerGroup, PeriodicTimer},
    Blocking,
};
use esp_println::println;
use issimo::{
    bytecode::Bytecode,
    Callback, Closure, Executor, ExternError, Fuel, Interrupt, Lua, StashedClosure,
    StashedExecutor, Table, Value,
};

mod stack;

esp_bootloader_esp_idf::esp_app_desc!();

const HEAP_SIZE: usize = 200 * 1024;

pub struct Script {
    name: &'static str,
    source: &'static [u8],
    bytecode: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/scripts.rs"));

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("{info}");
    println!("TESTS FAILED");
    loop {}
}

#[main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    esp_alloc::heap_allocator!(size: HEAP_SIZE);
    let timer = PeriodicTimer::new(TimerGroup::new(peripherals.TIMG0).timer0);
    println!("heap: {HEAP_SIZE} bytes, stack: {} bytes", stack::size());

    let tests: &[(&str, &dyn Fn())] = &[
        ("sizes", &sizes),
        ("bytecode_in_flash", &bytecode_in_flash),
        ("corrupted_bytecode", &corrupted_bytecode),
        ("scripts_from_bytecode", &scripts_from_bytecode),
        ("print", &print),
        ("require_from_flash", &require_from_flash),
        ("memory_limit", &memory_limit),
        ("heap_exhausted", &heap_exhausted),
        ("apps", &apps),
        ("nesting_stack_usage", &nesting_stack_usage),
    ];
    for (name, test) in tests {
        run_test(name, test);
    }
    start_timer(timer);
    run_test(
        "pause_from_interrupt_handler",
        &pause_from_interrupt_handler,
    );
    run_test(
        "async_wake_from_interrupt_handler",
        &async_wake_from_interrupt_handler,
    );

    // All other tests only use the internal RAM.
    esp_alloc::psram_allocator!(peripherals.PSRAM, esp_hal::psram);
    println!("heap with PSRAM: {} bytes", esp_alloc::HEAP.free());
    run_test("scripts_with_psram", &scripts_with_psram);

    println!("ALL TESTS PASSED");
    loop {}
}

fn run_test(name: &str, test: &dyn Fn()) {
    let free = esp_alloc::HEAP.free();
    println!("test {name} ...");
    let start = Instant::now();
    test();
    println!("test {name} ok, {} ms", start.elapsed().as_millis());
    assert_eq!(esp_alloc::HEAP.free(), free, "{name} leaks memory");
}

fn start(lua: &mut Lua, closure: &StashedClosure) -> StashedExecutor {
    lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(closure).into(), ())))
}

fn run(lua: &mut Lua, closure: Result<StashedClosure, ExternError>) -> Result<(), ExternError> {
    let executor = start(lua, &closure?);
    lua.execute(&executor)
}

fn new_lua() -> Lua {
    let mut lua = Lua::core();
    lua.load_print(|_| {});
    lua.set_memory_limit(Some(HEAP_SIZE - 16 * 1024));
    lua
}

fn sizes() {
    assert_eq!(size_of::<Table>(), 4);
    assert_eq!(size_of::<Closure>(), 4);
    assert_eq!(size_of::<Callback>(), 4);
    assert_eq!(size_of::<Value>(), 8);
}

fn bytecode_in_flash() {
    // Flash memory is mapped here for reading data.
    const FLASH: core::ops::Range<usize> = 0x3C00_0000..0x3E00_0000;
    for script in SCRIPTS {
        assert!(FLASH.contains(&(script.bytecode.as_ptr() as usize)));
    }

    // Compiling a larger one needs more memory than there is without PSRAM.
    let small = SCRIPTS.iter().filter(|s| s.source.len() < 3000);
    let script = small.max_by_key(|s| s.bytecode.len()).unwrap();
    let mut lua = new_lua();
    let mut load = |from_source: bool| {
        lua.gc_collect();
        let before = lua.total_memory();
        let closure = if from_source {
            lua.load(None, script.source)
        } else {
            lua.load_bytecode(script.bytecode)
        };
        let _closure = closure.unwrap();
        lua.gc_collect();
        lua.total_memory() - before
    };
    let (bytecode, source) = (load(false), load(true));
    println!(
        "  {}: {bytecode} bytes from bytecode, {source} from source",
        script.name
    );
    assert!(bytecode < source);
}

fn corrupted_bytecode() {
    let original = SCRIPTS[0].bytecode;
    let words = original.len().div_ceil(4);
    let mut copy: Vec<u32> = Vec::with_capacity(words);
    copy.resize(words, 0);
    let ptr = copy.as_mut_ptr().cast::<u8>();
    let mut lua = new_lua();
    for index in (0..original.len()).step_by(7) {
        unsafe {
            ptr.copy_from_nonoverlapping(original.as_ptr(), original.len());
            *ptr.add(index) ^= 0x10;
            // SAFETY: loading always fails, so nothing keeps a reference to this.
            let bytecode = core::slice::from_raw_parts(ptr, original.len());
            assert!(lua.load_bytecode(bytecode).is_err(), "byte {index}");
        }
    }
    assert!(lua.load_bytecode(&original[..original.len() - 4]).is_err());
    assert!(lua.load_bytecode(&original[1..]).is_err());
}

/// These create tables that are larger than the internal RAM.
const NEED_PSRAM: &[&str] = &["math", "unpack"];

fn check_script(script: &Script, mut lua: Lua, from_source: bool) {
    let closure = if from_source {
        lua.load(Some(script.name), script.source)
    } else {
        lua.load_bytecode(script.bytecode)
    };
    if let Err(err) = run(&mut lua, closure) {
        panic!("{}: {err}", script.name);
    }
}

fn scripts_from_bytecode() {
    for script in SCRIPTS {
        if !NEED_PSRAM.contains(&script.name) {
            check_script(script, new_lua(), false);
        }
    }
}

fn require_from_flash() {
    let mut lua = new_lua();
    lua.load_require(|name| {
        let script = SCRIPTS.iter().find(|s| s.name == name)?;
        Some(script.bytecode)
    });
    let script = SCRIPTS.iter().find(|s| s.name == "sort").unwrap();
    let missing = lua.missing_imports(Bytecode::verify(script.bytecode).unwrap());
    assert!(missing.is_empty(), "{}", missing[0]);
    let source = "assert(require('type') == true and package.loaded.type == true)
        assert(not pcall(require, 'missing'))";
    let closure = lua.load(None, source.as_bytes());
    run(&mut lua, closure).unwrap();
}

fn scripts_with_psram() {
    let new_lua = || {
        let mut lua = Lua::core();
        lua.load_print(|_| {});
        lua
    };
    for script in SCRIPTS {
        check_script(script, new_lua(), true);
        if NEED_PSRAM.contains(&script.name) {
            check_script(script, new_lua(), false);
        }
    }
}

fn print() {
    let output = Rc::new(RefCell::new(Vec::new()));
    let mut lua = Lua::core();
    let writer = output.clone();
    lua.load_print(move |bytes| writer.borrow_mut().extend_from_slice(bytes));
    let closure = lua.load(None, b"print('hello', 1, 2.5, 1e15, -7 // 2, 7 % -3.0)");
    run(&mut lua, closure).unwrap();
    assert_eq!(
        core::str::from_utf8(&output.borrow()).unwrap(),
        "hello\t1\t2.5\t1e+15\t-4\t-2.0\n"
    );
}

const ENDLESS: &[&str] = &[
    "local s = 'abcdefgh' while true do s = s .. s end",
    "local t = {} local i = 1 while true do t[i] = i i = i + 1 end",
    "local t = {} local i = 1 while true do t['key' .. i] = i i = i + 1 end",
    "local t = nil while true do t = { t } end",
    "local function f() return 1 + f() end f()",
    "local t = {} while true do local c = coroutine.create(function() coroutine.yield() end) \
     coroutine.resume(c) t[#t + 1] = c end",
];

/// All of them must fail with an error that can be caught, and not affect anything else.
fn run_endless(lua: &mut Lua) {
    let closure = lua.load(
        None,
        b"keep = {} for i = 1, 50 do keep[i] = 'value ' .. i end",
    );
    run(lua, closure).unwrap();
    for source in ENDLESS {
        let wrapped = format!(
            "local ok, err = pcall(function() {source} end)
            assert(not ok)
            assert(err == 'not enough memory', err)
            for i = 1, 50 do assert(keep[i] == 'value ' .. i) end"
        );
        let closure = lua.load(None, wrapped.as_bytes());
        if let Err(err) = run(lua, closure) {
            panic!("{source}: {err}");
        }
    }
}

fn memory_limit() {
    let mut lua = Lua::core();
    let limit = 100 * 1024;
    lua.set_memory_limit(Some(limit));
    run_endless(&mut lua);
    assert!(lua.memory_usage() <= limit);
}

/// Every app gets its own memory limit, while another one keeps running.
fn apps() {
    let mut lua = Lua::empty();
    lua.set_memory_limit(Some(HEAP_SIZE - 16 * 1024));
    lua.gc_collect();
    let empty = lua.total_memory();
    let mut apps = Vec::new();
    for source in [
        "local t = {} while true do t[#t + 1] = { #t } end",
        "local n = 0 for i = 1, 2000 do local t = { i, tostring(i) } n = n + #t[2] coroutine.yield() end assert(n == 6893)",
        "local s = 'abcdefgh' while true do s = s .. s end",
        "local f = nil while true do local g = f f = function() return g end end",
    ] {
        let mut app = lua.create_app();
        app.set_memory_limit(Some(32 * 1024));
        let main = {
            let mut scope = lua.app(&app);
            scope.load_core();
            scope.load(None, source.as_bytes()).unwrap()
        };
        app.start(&mut lua, &main);
        apps.push(app);
    }
    lua.gc_collect();
    println!(
        "  {} bytes for each app with the core stdlib",
        (lua.total_memory() - empty) / apps.len()
    );

    let mut results = Vec::new();
    lua.run_apps(&mut apps, |_, index, _, result| {
        results.push((index, result.map_err(|err| format!("{err}"))))
    });
    results.sort_by_key(|(index, _)| *index);
    for (index, result) in results {
        match index {
            1 => assert!(result.is_ok(), "{result:?}"),
            _ => assert_eq!(result.unwrap_err(), "runtime error: not enough memory"),
        }
    }
    lua.gc_collect();
    for app in &apps {
        assert!(app.memory_usage() < 32 * 1024, "{}", app.memory_usage());
    }
}

/// Without any limit, so that the allocator itself fails.
fn heap_exhausted() {
    run_endless(&mut Lua::core());
}

/// With the default limit for nesting, the compiler must not need more stack than documented.
fn nesting_stack_usage() {
    const DOCUMENTED: usize = 50 * 1024;
    const NESTED: &[[&str; 4]] = &[
        ["return ", "(", "a", ")"],
        ["return ", "{[", "a", "]=a}"],
        ["return ", "f(a,", "a", ",a)"],
        ["return ", "a^", "a", ""],
        ["return ", "a or a and(", "a", ")"],
        ["return ", "function() return ", "a", " end"],
        ["return ", "function() a[f{", "a", "}]=1 end"],
        ["", "if a then elseif a then else ", "", " end"],
        ["", "for i=1,2 do ", "", " end"],
        ["", "for k,v in a do ", "", " end"],
        ["", "local f=function() ", "", " end"],
        ["return a", "", "", "+a"],
    ];
    let mut lua = new_lua();
    let load = lua.load(None, b"assert(load(source))").unwrap();
    let mut max = 0;
    let mut max_in_lua = 0;
    for [start, prefix, center, suffix] in NESTED {
        let mut source = |depth: usize| {
            let source: String = format!(
                "{start}{}{center}{}",
                prefix.repeat(depth),
                suffix.repeat(depth)
            );
            let (result, used) = stack::measure(|| lua.load(None, source.as_bytes()).is_ok());
            max = max.max(used);
            // Also when this is called by another script, which is running at the same time.
            lua.enter(|ctx| {
                ctx.set_global("source", ctx.intern(source.as_bytes()));
            });
            let (loaded, used) = stack::measure(|| run(&mut lua, Ok(load.clone())));
            assert_eq!(loaded.is_ok(), result);
            max_in_lua = max_in_lua.max(used);
            result
        };
        assert!(source(5), "{prefix}{suffix}");
        assert!(!source(100), "{prefix}{suffix}");
        // The deepest one that is possible
        let depth = (5..100).rev().find(|depth| source(*depth)).unwrap();
        assert!(depth >= 10, "{prefix}{suffix}: {depth}");
    }
    println!("  at most {max} bytes of stack, {max_in_lua} with `load` in Lua");
    assert!(max.max(max_in_lua) <= DOCUMENTED);
}

static TIMER: critical_section::Mutex<RefCell<Option<PeriodicTimer<'static, Blocking>>>> =
    critical_section::Mutex::new(RefCell::new(None));
static INTERRUPT: Interrupt = Interrupt::new();
static TICKS: AtomicU32 = AtomicU32::new(0);
/// Every second tick calls `resume`. Otherwise all of them call `pause`.
static TOGGLE: AtomicBool = AtomicBool::new(false);

#[handler]
fn on_timer() {
    critical_section::with(|cs| {
        if let Some(timer) = TIMER.borrow_ref_mut(cs).as_mut() {
            timer.clear_interrupt();
        }
    });
    TICKS.fetch_add(1, Ordering::Relaxed);
    if TOGGLE.load(Ordering::Relaxed) && INTERRUPT.is_paused() {
        INTERRUPT.resume();
    } else {
        INTERRUPT.pause();
    }
}

fn start_timer(mut timer: PeriodicTimer<'static, Blocking>) {
    timer.set_interrupt_handler(on_timer);
    critical_section::with(|cs| {
        let mut slot = TIMER.borrow_ref_mut(cs);
        let timer = slot.insert(timer);
        timer.listen();
        timer.start(Duration::from_millis(5)).unwrap();
    });
}

const COUNTER: &[u8] = b"n = 0 while true do n = n + 1 end";

fn counter(lua: &mut Lua) -> i32 {
    lua.enter(|ctx| ctx.get_global("n").unwrap())
}

fn pause_from_interrupt_handler() {
    INTERRUPT.resume();
    let mut lua = new_lua();
    let closure = lua.load(None, COUNTER).unwrap();
    let executor = start(&mut lua, &closure);
    let mut last = 0;
    for _ in 0..50 {
        // Only the interrupt handler can stop this.
        let mut fuel = Fuel::with(i32::MAX).with_interrupt(&INTERRUPT);
        let finished = lua.enter(|ctx| ctx.fetch(&executor).step(ctx, &mut fuel));
        assert!(!finished.unwrap());
        assert!(INTERRUPT.is_paused() && fuel.remaining() > 0);
        let n = counter(&mut lua);
        assert!(n >= last);
        last = n;
        INTERRUPT.resume();
    }
    assert!(last > 0);
}

#[derive(Default)]
struct Flag(AtomicBool);

impl Wake for Flag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Release);
    }
}

/// The task is only polled after it has been woken, so a lost wakeup would never finish.
fn async_wake_from_interrupt_handler() {
    INTERRUPT.resume();
    TOGGLE.store(true, Ordering::Relaxed);
    let mut lua = new_lua();
    let closure = lua.load(
        None,
        b"local n = 0 for i = 1, 200000 do n = n + i % 3 end return n",
    );
    let executor = start(&mut lua, &closure.unwrap());

    let flag = Arc::new(Flag(AtomicBool::new(true)));
    let waker = Waker::from(flag.clone());
    let first_tick = TICKS.load(Ordering::Relaxed);
    let mut slept = 0;
    let mut future = Box::pin(lua.execute_async::<i32>(&executor, &INTERRUPT));
    let result = loop {
        if let Poll::Ready(result) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
            break result.unwrap();
        }
        if !flag.0.load(Ordering::Acquire) {
            slept += 1;
        }
        while !flag.0.swap(false, Ordering::AcqRel) {}
    };
    assert_eq!(result, 200_001);
    let ticks = TICKS.load(Ordering::Relaxed) - first_tick;
    println!("  {ticks} ticks, paused {slept} times");
    assert!(slept > 0);
}
