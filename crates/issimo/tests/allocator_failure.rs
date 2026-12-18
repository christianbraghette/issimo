//! Scripts must fail with a normal Lua error when the global allocator runs out of memory, even if no
//! limit has been set. Any allocation which isn't checked will abort this test.
//!
//! This has to be the only test in this file, as the allocator is shared by all of them.
#![cfg(feature = "compiler")]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    ptr::null_mut,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

use issimo::{
    bytecode::{self, CompileOptions},
    Executor, ExternError, Lua,
};

struct Limited;

static USED: AtomicUsize = AtomicUsize::new(0);
static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

unsafe impl GlobalAlloc for Limited {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if USED.load(Relaxed).saturating_add(layout.size()) > LIMIT.load(Relaxed) {
            return null_mut();
        }
        USED.fetch_add(layout.size(), Relaxed);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        USED.fetch_sub(layout.size(), Relaxed);
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static ALLOCATOR: Limited = Limited;

fn run(lua: &mut Lua, source: &str) -> Result<(), ExternError> {
    let closure = lua.load(None, source.as_bytes())?;
    let executor = lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
    lua.execute(&executor)
}

/// Each one of these would never finish.
const ENDLESS: &[(&str, &str)] = &[
    ("string", "local s = 'abcdefgh' while true do s = s .. s end"),
    ("array", "local t = {} local i = 1 while true do t[i] = i i = i + 1 end"),
    ("map", "local t = {} local i = 1 while true do t['key' .. i] = i i = i + 1 end"),
    ("tables", "local t = nil while true do t = { t } end"),
    ("closures", "local f = nil while true do local g = f f = function() return g end end"),
    ("recursion", "local function f() return 1 + f() end f()"),
    ("callback recursion", "local function f() local ok, e = pcall(f) error(e, 0) end f() error('not enough memory', 0)"),
    ("metamethod", "local t = setmetatable({}, {}) getmetatable(t).__index = function(t, k) return t[k + 1] end return t[1]"),
    ("varargs", "local function f(...) return f(1, 2, 3, 4, 5, 6, 7, 8, ...) end f()"),
    ("coroutines", "local t = {} while true do local c = coroutine.create(function() coroutine.yield() end) coroutine.resume(c) t[#t + 1] = c end"),
    ("nested coroutines", "local function f() local c = coroutine.create(f) local ok, e = coroutine.resume(c) if not ok then error(e, 0) end end f()"),
    ("insert", "local t = {} while true do table.insert(t, 1.5) end"),
    ("unpack", "local t = {} while true do for i = 1, 100 do t[#t + 1] = i end local n = select('#', table.unpack(t)) end"),
    ("upper", "local s = 'abcdefgh' while true do s = string.upper(s) .. string.reverse(s) end"),
];

/// Runs all of the above in the same `Lua`, and checks that nothing else is affected.
fn run_endless(lua: &mut Lua) {
    run(
        lua,
        "keep = {} for i = 1, 50 do keep[i] = { name = 'object ' .. i, value = i } end",
    )
    .unwrap();

    for (name, source) in ENDLESS {
        let source = format!(
            r#"
                local ok, err = pcall(function() {source} end)
                assert(not ok)
                if err ~= "not enough memory" then error(err) end
                -- There must be enough memory to continue immediately
                local t = {{}}
                for i = 1, 100 do t[i] = "value " .. i end
                assert(#t == 100 and t[100] == "value 100")
                for i = 1, 50 do
                    assert(keep[i].name == "object " .. i and keep[i].value == i)
                end
            "#
        );
        if let Err(err) = run(lua, &source) {
            panic!("{name}: {err}");
        }
    }
}

#[test]
fn global_allocator_failure() {
    // The exact point of failure depends on the size
    for kb in (100..200).step_by(3).chain([500, 1000]) {
        let mut lua = Lua::core();
        LIMIT.store(USED.load(Relaxed) + kb * 1024, Relaxed);
        run_endless(&mut lua);
        LIMIT.store(usize::MAX, Relaxed);
    }

    let mut source = String::from("local t = {}\n");
    for i in 0..200 {
        source += &format!("t.field{i} = function(a) return a .. 'constant number {i}' end\n");
    }
    let options = CompileOptions::default();
    let data = bytecode::compile(source.as_bytes(), options).unwrap();
    let mut words = vec![0u32; data.len() / 4];
    for (word, bytes) in words.iter_mut().zip(data.chunks(4)) {
        *word = u32::from_le_bytes(bytes.try_into().unwrap());
    }
    let words: &'static [u32] = words.leak();
    let data = unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), data.len()) };
    let mut loaded = 0;
    for kb in 8..300 {
        let mut lua = Lua::core();
        LIMIT.store(USED.load(Relaxed) + kb * 1024, Relaxed);
        let result = lua.load_bytecode(data);
        LIMIT.store(usize::MAX, Relaxed);
        match result {
            Ok(_) => loaded += 1,
            Err(err) => assert_eq!(err.to_string(), "runtime error: not enough memory"),
        }
    }
    assert!(loaded > 0 && loaded < 292, "{loaded}");
}
