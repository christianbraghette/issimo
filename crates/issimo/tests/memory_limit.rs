//! Scripts that use too much memory must fail with a normal Lua error.
#![cfg(feature = "compiler")]

use issimo::{Closure, CompilerError, Executor, ExternError, Lua};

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
    ("pack", "local s = 'abcdefgh' while true do s = string.pack('s4z', s:gsub('%z', ' '), 'a') .. s end"),
    ("pack large", "string.pack('c2000000000', '')"),
    ("unpack strings", "local s, f, t = ('a'):rep(200), ('c50'):rep(4), {} while true do t[#t + 1] = { string.unpack(f, s) } end"),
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
fn endless_scripts() {
    for kb in [100, 150, 400] {
        let mut lua = Lua::core();
        let limit = lua.memory_usage() + kb * 1024;
        lua.set_memory_limit(Some(limit));
        run_endless(&mut lua);
        lua.gc_collect();
        assert!(lua.memory_usage() < limit);
    }
}

#[test]
fn uncaught_errors_are_typed() {
    let mut lua = Lua::core();
    lua.set_memory_limit(Some(lua.memory_usage() + 100_000));
    let Err(ExternError::Runtime(err)) =
        run(&mut lua, "local s = 'x' while true do s = s .. s end")
    else {
        panic!("expected a runtime error")
    };
    assert!(err.is_out_of_memory());
    run(&mut lua, "assert(1 + 1 == 2)").unwrap();
}

#[test]
fn garbage_is_not_an_error() {
    // This allocates many times more than the limit, in blocks of all sizes.
    let mut lua = Lua::core();
    let limit = lua.memory_usage() + 100_000;
    lua.set_memory_limit(Some(limit));
    run(
        &mut lua,
        r#"
            for i = 1, 300 do
                local t = {}
                for j = 1, 300 do t[j] = { j } end
                local s = "0123456789abcdef"
                for j = 1, 10 do s = s .. s end
                assert(#t == 300 and #s == 16384)
                s = string.upper(s)
                local c = coroutine.create(function(...) return select('#', ...) end)
                local ok, n = coroutine.resume(c, table.unpack(t))
                assert(ok and n == 300)
            end
        "#,
    )
    .unwrap();
}

#[test]
fn compiling_can_fail() {
    let mut lua = Lua::core();
    lua.set_memory_limit(Some(lua.memory_usage() + 50_000));
    let source = "local x = 1 ".repeat(10_000);
    let failed = lua.enter(|ctx| {
        matches!(
            Closure::load(ctx, None, source.as_bytes()),
            Err(CompilerError::OutOfMemory(_))
        )
    });
    assert!(failed);
    run(&mut lua, "assert(1 + 1 == 2)").unwrap();
}
