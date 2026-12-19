#![cfg(feature = "compiler")]

use issimo::{
    bytecode::{compile, Bytecode, CompileOptions, Import},
    Lua,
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
