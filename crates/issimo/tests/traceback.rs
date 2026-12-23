#![cfg(feature = "compiler")]

use issimo::{Closure, Executor, Lua};

/// Run a script and return the string that it returns.
fn run(source: &str) -> String {
    let mut lua = Lua::core();
    let executor = lua
        .try_enter(|ctx| {
            let closure = Closure::load(ctx, Some("main.lua"), source.as_bytes())?;
            Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
        })
        .unwrap();
    lua.execute::<String>(&executor).unwrap()
}

#[test]
fn traceback_of_functions() {
    let traceback = run(r#"
local function inner()
    return debug.traceback("message")
end
function outer()
    local result = inner()
    return result
end
local t = {}
function t.field() return (outer()) end
function t:method() return (t.field()) end
return (t:method())
"#);
    assert_eq!(
        traceback,
        "message
stack traceback:
\tmain.lua:3: in upvalue 'inner'
\tmain.lua:6: in function 'outer'
\tmain.lua:10: in field 'field'
\tmain.lua:11: in method 'method'
\tmain.lua:12: in main chunk"
    );
}

#[test]
fn traceback_levels() {
    let traceback = run(r#"
local function f(level) return debug.traceback(nil, level) end
local function g(level) return (f(level)) end
return g(2) .. "|" .. g(0)
"#);
    assert_eq!(
        traceback,
        "stack traceback:
\tmain.lua:3: in local 'g'
\tmain.lua:4: in main chunk|stack traceback:
\t[C]: in field 'traceback'
\tmain.lua:2: in upvalue 'f'
\tmain.lua:3: in local 'g'
\tmain.lua:4: in main chunk"
    );
}

#[test]
fn traceback_of_tail_calls() {
    let traceback = run(r#"
local function f() return (debug.traceback()) end
local function g() return f() end
return (g())
"#);
    assert_eq!(
        traceback,
        "stack traceback:
\tmain.lua:2: in function <main.lua:2>
\t(...tail calls...)
\tmain.lua:4: in main chunk"
    );
}

#[test]
fn traceback_in_message_handler() {
    // The handler runs before the frames are unwound, so it can see where the error happened.
    let traceback = run(r#"
local function fail(x)
    local y = x + nil
end
local function call() fail(1) end
local function raise() error("raised") end
local _, a = xpcall(call, debug.traceback)
local _, b = xpcall(raise, debug.traceback)
return a .. "|" .. b
"#);
    assert_eq!(
        traceback,
        "main.lua:3: attempt to perform arithmetic on a nil value
stack traceback:
\tmain.lua:3: in upvalue 'fail'
\tmain.lua:5: in function <main.lua:5>
\t[C]: in function 'xpcall'
\tmain.lua:7: in main chunk|main.lua:6: raised
stack traceback:
\t[C]: in function 'error'
\tmain.lua:6: in function <main.lua:6>
\t[C]: in function 'xpcall'
\tmain.lua:8: in main chunk"
    );
}

#[test]
fn traceback_through_rust_functions() {
    // Functions like `table.sort` only pass errors on, so the handler still sees the comparator. It is
    // written in Lua.
    let traceback = run(r#"
local function compare(a, b) error("compare") end
local _, message = xpcall(function() table.sort({3, 2, 1}, compare) end, debug.traceback)
return message
"#);
    assert_eq!(
        traceback,
        "main.lua:2: compare
stack traceback:
\t[C]: in function 'error'
\tmain.lua:2: in function <main.lua:2>
\t(...tail calls...)
\tsort.lua:23: in local 'sort'
\tsort.lua:130: in field 'sort'
\tmain.lua:3: in function <main.lua:3>
\t[C]: in function 'xpcall'
\tmain.lua:3: in main chunk"
    );
}

#[test]
fn traceback_of_coroutine() {
    let traceback = run(r#"
local co = coroutine.create(function()
    local function wait() coroutine.yield() end
    wait()
end)
coroutine.resume(co)
return debug.traceback(co, "co")
"#);
    assert_eq!(
        traceback,
        "co
stack traceback:
\t[C]: in field 'yield'
\tmain.lua:3: in local 'wait'
\tmain.lua:4: in function <main.lua:2>"
    );
}

#[test]
fn long_traceback_is_shortened() {
    let traceback = run(r#"
local function f(n)
    if n == 0 then return debug.traceback() end
    return (f(n - 1))
end
return (f(30))
"#);
    let lines: Vec<&str> = traceback.lines().collect();
    assert_eq!(lines.len(), 1 + 10 + 1 + 11);
    assert_eq!(lines[11], "\t...\t(skipping 11 levels)");
    assert_eq!(lines[22], "\tmain.lua:6: in main chunk");
}

#[test]
fn message_handler() {
    let result = run(r#"
local results = {}
-- The result of the handler replaces the error.
local ok, value = xpcall(error, function(e) return "handled " .. e end, "x", 0)
results[#results + 1] = tostring(ok) .. " " .. value
-- An error in the handler is returned instead, without calling the handler again.
local calls = 0
ok, value = xpcall(error, function(e) calls = calls + 1; error("again", 0) end, "x", 0)
results[#results + 1] = tostring(ok) .. " " .. value .. " " .. calls
-- `pcall` inside of `xpcall` handles its own errors.
calls = 0
ok, value = xpcall(function() return pcall(error, "inner") end, function() calls = calls + 1 end)
results[#results + 1] = tostring(ok) .. " " .. tostring(value) .. " " .. calls
-- Variables are closed after calling the handler.
local order = {}
xpcall(function()
    local v <close> = setmetatable({}, {__close = function() order[#order + 1] = "close" end})
    error("x")
end, function(e) order[#order + 1] = "handler"; return e end)
results[#results + 1] = table.concat(order, ",")
-- Other values than strings are not changed by traceback.
local t = {}
ok, value = xpcall(error, debug.traceback, t)
results[#results + 1] = tostring(value == t)
return table.concat(results, "|")
"#);
    assert_eq!(
        result,
        "false handled x|false again 1|true false 0|handler,close|true"
    );
}
