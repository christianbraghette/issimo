#![cfg(feature = "compiler")]

use std::{cell::RefCell, rc::Rc};

use issimo::{
    bytecode::{compile, CompileOptions},
    Executor, ExternError, Lua,
};

const MODULES: &[(&str, &str)] = &[
    (
        "com.acme.counter",
        "count = (count or 0) + 1
         local name = ...
         return { name = name, args = select('#', ...), next = function(n) return n + 1 end }",
    ),
    ("uses", "return { counter = require('com.acme.counter') }"),
    ("no_result", "loads = (loads or 0) + 1"),
    ("sets_loaded", "package.loaded[...] = 'itself'"),
    ("returns_false", "loads = (loads or 0) + 1 return false"),
    ("circular_a", "return require('circular_b')"),
    ("circular_b", "return require('circular_a')"),
    (
        "fails",
        "if not fixed then error('broken') end return 'works'",
    ),
    (
        "yields",
        "local value = coroutine.yield('waiting') return { value = value }",
    ),
];

fn bytecode(source: &str) -> &'static [u8] {
    let options = CompileOptions {
        name: "module.lua",
        ..Default::default()
    };
    let words: Vec<u32> = compile(source.as_bytes(), options)
        .unwrap()
        .chunks_exact(4)
        .map(|b| u32::from_ne_bytes(b.try_into().unwrap()))
        .collect();
    let words: &'static [u32] = words.leak();
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 4) }
}

fn run(lua: &mut Lua, source: &str) -> Result<(), ExternError> {
    let closure = lua.load(Some("main.lua"), source.as_bytes())?;
    let executor = lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
    lua.execute(&executor)
}

/// Runs the code, and returns the names of all modules that were requested from the host.
fn test(source: &str) -> Vec<String> {
    let requested = Rc::new(RefCell::new(Vec::new()));
    let list = requested.clone();
    let mut lua = Lua::core();
    let modules: Vec<_> = MODULES.iter().map(|(n, s)| (*n, bytecode(s))).collect();
    lua.load_require(move |name| {
        list.borrow_mut().push(name.to_owned());
        if name == "invalid" {
            return Some(issimo::include_bytecode!("require.rs"));
        }
        modules.iter().find(|(n, _)| *n == name).map(|(_, b)| *b)
    });
    if let Err(err) = run(&mut lua, source) {
        panic!("{err}");
    }
    drop(lua);
    Rc::try_unwrap(requested).unwrap().into_inner()
}

#[test]
fn loaded_once() {
    let requested = test(
        "local counter = require('com.acme.counter')
         assert(counter.name == 'com.acme.counter' and counter.args == 1 and counter.next(1) == 2)
         assert(require('com.acme.counter') == counter and require('uses').counter == counter)
         assert(count == 1 and package.loaded['com.acme.counter'] == counter)
         assert(select('#', require('com.acme.counter')) == 1)
         package.loaded['com.acme.counter'] = nil
         assert(require('com.acme.counter') ~= counter and count == 2)",
    );
    assert_eq!(requested, ["com.acme.counter", "uses", "com.acme.counter"]);
}

#[test]
fn results() {
    test(
        "assert(require('no_result') == true and require('no_result') == true and loads == 1)
         assert(require('sets_loaded') == 'itself' and require('sets_loaded') == 'itself')
         loads = 0
         -- As in PUC-Rio Lua, this is loaded every time.
         assert(require('returns_false') == false and require('returns_false') == false and loads == 2)",
    );
}

#[test]
fn existing_modules() {
    let requested = test(
        "assert(require('string') == string and require('_G') == _G and require('table') == table)
         package.loaded.custom = { 1 }
         assert(require('custom')[1] == 1)",
    );
    assert!(requested.is_empty());
}

#[test]
fn errors() {
    test(
        r#"
        local function check(expected, ...)
            local ok, err = pcall(function(...) local m = require(...) return m end, ...)
            assert(not ok and tostring(err):find(expected), tostring(err))
        end
        check("^main.lua:3: module 'missing' not found$", 'missing')
        check("^main.lua:3: module '.*' not found$", '\xff')
        check("^main.lua:3: error loading module 'invalid': ", 'invalid')
        check("bad argument #1 to 'require' %(string expected, got no value%)")
        check("string expected, got table", {})
        for _ = 1, 2 do
            check("module 'circular_a' is already being loaded", 'circular_a')
            check("module 'circular_b' is already being loaded", 'circular_b')
        end
        check("^module.lua:1: broken$", 'fails')
        assert(package.loaded.fails == nil)
        fixed = true
        assert(require('fails') == 'works')
        "#,
    );
}

#[test]
fn yielding() {
    test(
        "local co = coroutine.create(function() return require('yields') end)
         local ok, value = coroutine.resume(co)
         assert(ok and value == 'waiting')
         assert(not pcall(require, 'yields'))
         local ok, module = coroutine.resume(co, 5)
         assert(ok and module.value == 5 and require('yields') == module)

         -- A thread that never continues does not block the module forever.
         package.loaded.yields = nil
         coroutine.wrap(require)('yields')
         collectgarbage()
         collectgarbage()
         assert(coroutine.wrap(require)('yields') == 'waiting')",
    );
}

#[test]
fn memory_limit() {
    let mut lua = Lua::core();
    let modules: Vec<_> = MODULES.iter().map(|(n, s)| (*n, bytecode(s))).collect();
    lua.load_require(move |name| modules.iter().find(|(n, _)| *n == name).map(|(_, b)| *b));
    let limit = lua.memory_usage() + 100 * 1024;
    lua.set_memory_limit(Some(limit));
    // Loading the same module again must not leak any memory.
    run(
        &mut lua,
        "for i = 1, 5000 do
             package.loaded['com.acme.counter'] = nil
             assert(require('com.acme.counter').next(i) == i + 1)
         end",
    )
    .unwrap();
    assert!(lua.memory_usage() <= limit);
}
