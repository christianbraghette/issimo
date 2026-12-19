#![cfg(feature = "compiler")]

use issimo::{
    bytecode::{compile, Bytecode, CompileOptions, Import},
    Executor, Lua,
};

fn with_imports<R>(source: &str, strip: bool, f: impl FnOnce(Vec<Import>) -> R) -> R {
    let options = CompileOptions {
        strip,
        ..Default::default()
    };
    let words: Vec<u32> = compile(source.as_bytes(), options)
        .unwrap()
        .chunks_exact(4)
        .map(|b| u32::from_ne_bytes(b.try_into().unwrap()))
        .collect();
    let data = unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 4) };
    f(Bytecode::verify(data).unwrap().imports().collect())
}

/// Modules start with `@`.
#[track_caller]
fn check(source: &str, expected: &[&str]) {
    for strip in [false, true] {
        let imports: Vec<String> = with_imports(source, strip, |imports| {
            let name = |import: &Import| match *import {
                Import::Module(name) => format!("@{name}"),
                Import::Global { name, field: None } => name.into(),
                Import::Global {
                    name,
                    field: Some(field),
                } => format!("{name}.{field}"),
            };
            imports.iter().map(name).collect()
        });
        assert_eq!(imports, expected, "{source}");
    }
}

#[test]
fn globals() {
    check("", &[]);
    check("local a = 1 return a", &[]);
    check("print(string.format('%d', 1))", &["print", "string.format"]);
    check("print(1) print(2)", &["print"]);
    check("local s = string return s.format", &["string.format"]);
    check("local string = {} return string.format", &[]);
    check(
        "return function() return function() led.set(1) end end",
        &["led.set"],
    );
    check("wifi:connect('x')", &["wifi.connect"]);
    check("local s = 'x' return s:upper()", &[]);
    check("return math[x]", &["math", "x"]);
    check("return math['pi'], math['a.b']", &["math", "math.pi"]);
    check("local _ENV = { print = print } print(1)", &["print"]);
    check("return a.b.c", &["a.b"]);
}

#[test]
fn global_table() {
    check("_G.print(1)", &["print"]);
    check("return _G[print]", &["_G", "print"]);
    check("_G.x = 1 return x", &["_G"]);
}

#[test]
fn defined_by_the_script() {
    check(
        "function f() return g() end function g() return f() end",
        &[],
    );
    check("count = (count or 0) + 1", &[]);
    check("config = {} config.a = 1 return config.b", &[]);
    check(
        "function string.trim(s) return s:gsub(' ', '') end return string.trim(string.rep('x', 2))",
        // A field can only be added if the table exists.
        &["string", "string.rep"],
    );
    // The register was used for something else before.
    check(
        "local t = string t = {} t.format = 1 return string.format",
        &["string", "string.format"],
    );
}

#[test]
fn optional() {
    check("if set_led then set_led(true) end", &[]);
    check("local pack = string.pack or function() end", &["string"]);
    check("if not print then return end", &[]);
    check("if _G.print then print(1) end", &[]);
}

#[test]
fn modules() {
    check(
        "local a = require('com.acme.b') local b = require 'com.acme.a' return function() return require('c') end",
        &["@c", "@com.acme.a", "@com.acme.b", "require"],
    );
    check("return require(name)", &["name", "require"]);
    check("return pcall(require, 'optional')", &["pcall", "require"]);
    check("local require = print require('x')", &["print"]);
    check("return require('a' .. 'b'), require('a', 1)", &["require"]);
}

#[test]
fn many_constants() {
    let mut source = String::from("local t = {");
    for i in 0..400 {
        source += &format!("'c{i}',");
    }
    source += "} print(string.format(t)) require('module') function string.x() end string.x() function global() end global()";
    check(
        &source,
        &["@module", "print", "require", "string", "string.format"],
    );
}

#[test]
fn available() {
    let mut lua = Lua::core();
    let missing = |lua: &mut Lua, source: &str| {
        with_imports(source, false, |imports| {
            let missing = imports.into_iter().filter(|i| !lua.has_import(*i));
            missing.map(|i| i.to_string()).collect::<Vec<_>>()
        })
    };
    assert_eq!(
        missing(&mut lua, "return math.abs, pcall, string.pack"),
        [""; 0]
    );
    assert_eq!(
        missing(&mut lua, "print(math.x, io.open) require('a')"),
        [
            "module 'a'",
            "global 'io.open'",
            "global 'math.x'",
            "global 'print'",
            "global 'require'"
        ],
    );

    lua.load_print(|_| {});
    lua.load_require(|name| (name == "a").then_some(&[][..]));
    assert_eq!(
        missing(
            &mut lua,
            "print(1) require('a') require('b') require('string')"
        ),
        ["module 'b'"],
    );
}

fn bytecode(source: &str) -> &'static [u8] {
    let data = compile(source.as_bytes(), CompileOptions::default()).unwrap();
    let words: Vec<u32> = data
        .chunks_exact(4)
        .map(|b| u32::from_ne_bytes(b.try_into().unwrap()))
        .collect();
    let words: &'static [u32] = words.leak();
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 4) }
}

#[test]
fn missing_in_modules() {
    let modules = [
        (
            "sensor",
            "local i2c = require('bus') return i2c.read(gpio.pin)",
        ),
        // These need each other, but not while they are loaded.
        (
            "bus",
            "return { read = function() return require('sensor'), wire.read() end }",
        ),
        (
            "display",
            "require('font') require('string') return string.format",
        ),
        ("uses_broken", "require('broken') require('old')"),
        ("fine", "require('bus2') return math.abs"),
        ("bus2", "return pcall(require, 'optional')"),
    ]
    .map(|(name, source)| (name, bytecode(source)));
    let old: &'static [u32] = vec![u32::from_le_bytes(*b"\x1bpLc"), 1].leak();

    let mut lua = Lua::core();
    let missing = |lua: &mut Lua, source: &str| {
        let script = Bytecode::verify(bytecode(source)).unwrap();
        let missing = lua.missing_imports(script);
        missing.iter().map(|m| m.to_string()).collect::<Vec<_>>()
    };
    assert_eq!(
        missing(&mut lua, "require('fine')"),
        ["module 'fine'", "global 'require'"],
    );

    lua.load_require(move |name| match name {
        "broken" => Some(issimo::include_bytecode!("imports.rs")),
        "old" => Some(unsafe { std::slice::from_raw_parts(old.as_ptr().cast(), 8) }),
        _ => modules.iter().find(|(n, _)| *n == name).map(|(_, b)| *b),
    });
    assert_eq!(missing(&mut lua, "return math.abs"), [""; 0]);
    assert_eq!(missing(&mut lua, "require('fine')"), [""; 0]);
    assert_eq!(
        missing(&mut lua, "require('sensor') require('display') led.on()"),
        [
            "global 'led.on'",
            "module 'font', needed by module 'display'",
            "global 'gpio.pin', needed by module 'sensor'",
            "global 'wire.read', needed by module 'bus'",
        ],
    );
    assert_eq!(
        missing(&mut lua, "require('uses_broken') require('broken')"),
        [
            "module 'broken': not a bytecode file",
            "module 'old', needed by module 'uses_broken': bytecode has version 1, but version 4 is required",
        ],
    );
    // Modules that were added by the firmware don't have any bytecode.
    let source = "package.loaded.font = {} package.loaded.gone = nil";
    let closure = lua.load(None, source.as_bytes()).unwrap();
    let executor = lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
    lua.execute::<()>(&executor).unwrap();
    assert_eq!(missing(&mut lua, "require('display')"), [""; 0]);
}
