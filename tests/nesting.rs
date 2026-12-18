//! Compiling a deeply nested script must fail with an error, and never overflow the native stack.
#![cfg(feature = "compiler")]

use std::thread;

use piccolo::{
    compiler::{CompileErrorKind, ParseError, ParseErrorKind},
    Closure, CompilerError, Executor, Lua,
};

/// Returns false if the source is too deeply nested.
fn compile(lua: &mut Lua, source: &str) -> bool {
    lua.enter(|ctx| match Closure::load(ctx, None, source.as_bytes()) {
        Ok(_) => true,
        Err(CompilerError::Parsing(ParseError {
            kind: ParseErrorKind::NestingLimit,
            ..
        })) => false,
        Err(err) => panic!("{err:?} in {:.100}", source),
    })
}

/// The start, the repeated prefix, the center, the repeated suffix, and the end of a script.
const NESTED: &[[&str; 5]] = &[
    // Deeper syntax trees
    ["return ", "(", "a", ")", ""],
    ["return ", "- ", "a", "", ""],
    ["return ", "not ", "a", "", ""],
    ["return ", "{", "", "}", ""],
    ["return ", "{[", "a", "]=a}", ""],
    ["return ", "{a,b=", "a", "}", ""],
    ["return ", "f(", "a", ")", ""],
    ["return ", "f(a,", "a", ",a)", ""],
    ["return ", "a:f(", "a", ")", ""],
    ["return ", "f{", "a", "}", ""],
    ["return ", "a[", "a", "]", ""],
    ["return ", "a..", "a", "", ""],
    ["return ", "a^", "a", "", ""],
    ["return ", "a+(", "a", ")", ""],
    ["return ", "a or a and(", "a", ")", ""],
    ["return ", "function() return ", "a", " end", ""],
    ["return ", "function() f{", "a", "} end", ""],
    ["return ", "function() a[f{", "a", "}]=1 end", ""],
    ["", "do ", "", " end", ""],
    ["", "if a then ", "", " end", ""],
    ["", "if a then elseif a then else ", "", " end", ""],
    ["", "while a do ", "", " end", ""],
    ["", "repeat ", "", " until a", ""],
    ["", "for i=1,2 do ", "", " end", ""],
    ["", "for k,v in a do ", "", " end", ""],
    ["", "function f() ", "", " end", ""],
    ["", "local function f() ", "", " end", ""],
    ["", "local f=function() ", "", " end", ""],
    ["", "f(function() ", "", " end)", ""],
    // Without any nesting in the source code, but compiled as a tree
    ["return a", "", "", "+a", ""],
    ["return a", "", "", " or a", ""],
    ["return a", "", "", " and a", ""],
    ["return a", "", "", "<a", ""],
    ["return a", "", "", ".a", ""],
    ["return a", "", "", "[a]", ""],
    ["return a", "", "", "()", ""],
    ["return a", "", "", "''", ""],
    ["return a", "", "", "{}", ""],
    ["return a", "", "", ":a()", ""],
    ["a", "", "", ".a", "=1"],
    ["a", "", "", "()", ""],
    // The operators after the parentheses are always added to the depth of what is inside of them
    ["return ", "a+(", "a", ")+a+a+a+a+a+a+a+a", ""],
    ["return ", "f(", "a", ").a.a.a.a.a.a.a.a", ""],
    ["return ", "{", "a", "}+a+a+a+a+a+a+a+a", ""],
];

fn nested([start, prefix, center, suffix, end]: &[&str; 5], n: usize) -> String {
    [start, &*prefix.repeat(n), center, &*suffix.repeat(n), end].concat()
}

fn with_stack(size: usize, f: impl FnOnce() + Send + 'static) {
    thread::Builder::new()
        .stack_size(size)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn nesting_limit() {
    // The default limit has to be safe in the main thread on Windows, even without optimizations.
    with_stack(1024 * 1024, || {
        let mut lua = Lua::core();
        for script in NESTED {
            assert!(compile(&mut lua, &nested(script, 6)), "{script:?}");
            assert!(!compile(&mut lua, &nested(script, 200)), "{script:?}");
            assert!(!compile(&mut lua, &nested(script, 20_000)), "{script:?}");

            // Everything right below the limit must compile without overflowing the stack.
            let (mut ok, mut too_deep) = (6, 200);
            while too_deep - ok > 1 {
                let n = (ok + too_deep) / 2;
                if compile(&mut lua, &nested(script, n)) {
                    ok = n;
                } else {
                    too_deep = n;
                }
            }
        }
    });
}

#[test]
fn set_max_nesting() {
    let mut lua = Lua::core();
    let script = nested(&["return ", "(", "1", ")", ""], 20);
    assert!(compile(&mut lua, &script));
    lua.set_max_nesting(20);
    assert!(!compile(&mut lua, &script));
    // Still usable after an error
    assert!(compile(&mut lua, "return (1)"));
    lua.set_max_nesting(40);
    assert!(compile(&mut lua, &script));
}

#[test]
fn only_nesting_is_limited() {
    let mut lua = Lua::core();
    lua.set_max_nesting(16);
    let mut source = "local a = 0\n".to_owned();
    for _ in 0..1000 {
        source += "a = a + (1 + 2 * 3) - #{ 1, 2, { 3 } }\n";
        source += "if a < 0 then a = -a elseif a == 1 then do a = 2 end end\n";
    }
    source += "local t = { 0";
    source += &", (1)".repeat(1000);
    source += " } if a == 0 then a = 1 ";
    source += &"elseif a == 0 then a = 2 ".repeat(1000);
    source += "end return #t";

    let executor = lua.enter(|ctx| {
        let closure = Closure::load(ctx, None, source.as_bytes()).unwrap();
        ctx.stash(Executor::start(ctx, closure.into(), ()))
    });
    assert_eq!(lua.execute::<i32>(&executor).unwrap(), 1001);
}

#[test]
fn register_limit() {
    const STATEMENTS: &[&str] = &[
        "return",
        "return v1",
        "return f()",
        "return v1, f()",
        "return a:f(v1)",
        "return ...",
        "return v1 .. v1 .. v1 .. v1",
        "return { v1, a = v1, f() }",
        "f(v1, ...)",
        "a.b.c = a.d + a.e * 2",
        "a, b = f()",
        "a, b = ...",
        "local x <const>, y = f()",
        "local x, y, z = ...",
        "local function g() return v1, g end",
        "for i = 1, 2 do v1 = i end",
        "for k, v in f do v1 = k end",
        "if a < f() or a then v1 = not a end",
        "while a.b do break end",
        "repeat local x = f() until x",
    ];

    let mut lua = Lua::core();
    let mut locals = String::new();
    for n in 1..=257 {
        locals += &format!("local v{n} = {n} ");
        if n < 245 {
            continue;
        }
        for statement in STATEMENTS {
            // There may not be enough registers, but this must be a normal error.
            let source = format!("{locals} {statement}");
            let is_ok = lua.enter(|ctx| match Closure::load(ctx, None, source.as_bytes()) {
                Ok(_) => true,
                Err(CompilerError::Compilation(err)) => {
                    assert!(matches!(err.kind, CompileErrorKind::Registers), "{err:?}");
                    false
                }
                Err(err) => panic!("{err:?}"),
            });
            assert!(is_ok || n > 245, "{statement}");
            assert!(!is_ok || n <= 256, "{statement}");
        }
    }
}
