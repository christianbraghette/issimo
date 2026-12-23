//! Apps share a `Lua` instance, but must not be able to affect each other.
#![cfg(feature = "compiler")]

use std::{
    cell::RefCell,
    future::Future,
    panic::{catch_unwind, AssertUnwindSafe},
    pin::pin,
    rc::Rc,
    task::{Context, Poll, Waker},
};

use issimo::{
    bytecode::{compile, CompileOptions},
    App, Callback, CallbackReturn, ExternError, Fuel, Interrupt, Lua, Value,
};

fn new_app(lua: &mut Lua, source: &str) -> App {
    let mut app = lua.create_app();
    let main = {
        let mut scope = lua.app(&app);
        scope.load_core();
        scope.load(Some("app.lua"), source.as_bytes()).unwrap()
    };
    app.start(lua, &main);
    app
}

/// Runs the apps until all of them have finished, and returns their results.
fn run(lua: &mut Lua, apps: &mut [App]) -> Vec<Result<(), String>> {
    let mut results = vec![Ok(()); apps.len()];
    lua.run_apps(apps, |_, index, _, result| {
        results[index] = result.map_err(|err| err.to_string());
    });
    results
}

fn run_ok(lua: &mut Lua, apps: &mut [App]) {
    for (index, result) in run(lua, apps).into_iter().enumerate() {
        if let Err(err) = result {
            panic!("app {index}: {err}");
        }
    }
}

fn bytecode(source: &str) -> &'static [u8] {
    let words: Vec<u32> = compile(source.as_bytes(), CompileOptions::default())
        .unwrap()
        .chunks_exact(4)
        .map(|b| u32::from_ne_bytes(b.try_into().unwrap()))
        .collect();
    let words: &'static [u32] = words.leak();
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 4) }
}

#[test]
fn globals_and_libraries_are_separate() {
    let mut lua = Lua::core();
    lua.enter(|ctx| {
        ctx.set_global("secret", 42);
    });
    let attacker = new_app(
        &mut lua,
        r#"
        assert(secret == nil and _G.secret == nil and print == nil and package == nil)
        shared = "attacker"
        string.rep = function() return "poisoned" end
        getmetatable("").__index = { len = function() return -1 end }
        table.insert = nil
        math.randomseed(1234)
        pairs = function() error("poisoned") end
        local err = select(2, pcall(string.rep))
        if type(err) == "userdata" then getmetatable(err).__tostring = function() return "poisoned" end end
        "#,
    );
    let victim = new_app(
        &mut lua,
        r#"
        assert(shared == nil and secret == nil)
        assert(("ab"):rep(2) == "abab" and ("ab"):len() == 2 and string.rep("x", 2) == "xx")
        local t = {} table.insert(t, 1) assert(t[1] == 1)
        for k, v in pairs({ a = 1 }) do assert(k == "a") end
        assert(math.random(1000000) == expected)
        "#,
    );
    let mut apps = [attacker, victim];

    // The victim must get the same random numbers as a new instance that nobody has changed.
    let expected: i32 = {
        let mut lua = Lua::core();
        let closure = lua.load(None, b"return math.random(1000000)").unwrap();
        let executor = lua
            .enter(|ctx| ctx.stash(issimo::Executor::start(ctx, ctx.fetch(&closure).into(), ())));
        lua.execute(&executor).unwrap()
    };
    lua.app(&apps[1]).enter(|ctx| {
        ctx.set_global("expected", expected);
    });
    run_ok(&mut lua, &mut apps);

    // The main state is not changed either.
    let main = lua
        .load(
            None,
            b"assert(secret == 42 and shared == nil and ('ab'):rep(2) == 'abab')",
        )
        .unwrap();
    let executor =
        lua.enter(|ctx| ctx.stash(issimo::Executor::start(ctx, ctx.fetch(&main).into(), ())));
    lua.execute::<()>(&executor).unwrap();
}

#[test]
fn functions_are_given_to_each_app() {
    let mut lua = Lua::empty();
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut apps: Vec<App> = ["a", "b"]
        .into_iter()
        .map(|name| {
            let app = lua.create_app();
            let mut scope = lua.app(&app);
            scope.load_core();
            let log = log.clone();
            scope.load_print(move |bytes| {
                log.borrow_mut()
                    .push(format!("{name}: {}", String::from_utf8_lossy(bytes)))
            });
            drop(scope);
            app
        })
        .collect();
    let mut scope = lua.app(&apps[0]);
    scope.enter(|ctx| {
        let led = Callback::from_fn(&ctx, |_, _, _| Ok(CallbackReturn::Return));
        ctx.set_global("set_led", led);
    });
    drop(scope);
    for app in &mut apps {
        let main = lua
            .app(app)
            .load(
                None,
                b"print(set_led ~= nil, collectgarbage('count') < 100)",
            )
            .unwrap();
        app.start(&mut lua, &main);
    }
    run_ok(&mut lua, &mut apps);
    let lines: String = log.borrow().concat();
    assert_eq!(lines, "a: truea: \ta: truea: \nb: falseb: \tb: trueb: \n");
}

#[test]
fn modules_are_loaded_by_each_app() {
    static MODULE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let module = bytecode("loads = (loads or 0) + 1 return { loads = loads }");
    MODULE.get_or_init(|| module.as_ptr() as usize);

    let mut lua = Lua::empty();
    let mut apps = Vec::new();
    for allowed in [true, false] {
        let mut app = lua.create_app();
        let mut scope = lua.app(&app);
        scope.load_core();
        scope.load_require(move |name| (allowed && name == "counter").then_some(module));
        let script = bytecode(
            "local ok, counter = pcall(require, 'counter')
             if allowed then
                 assert(ok and counter.loads == 1 and require('counter') == counter)
             else
                 assert(not ok and counter:find('not found'))
             end",
        );
        let missing = scope.missing_imports(issimo::bytecode::Bytecode::verify(script).unwrap());
        assert_eq!(missing.is_empty(), allowed);
        scope.enter(|ctx| {
            ctx.set_global("allowed", allowed);
        });
        let main = scope.load_bytecode(script).unwrap();
        drop(scope);
        app.start(&mut lua, &main);
        apps.push(app);
    }
    run_ok(&mut lua, &mut apps);
}

#[test]
fn stashed_values_belong_to_one_app() {
    let mut lua = Lua::empty();
    let a = lua.create_app();
    let b = lua.create_app();
    let table = lua.app(&a).enter(|ctx| ctx.stash(issimo::Table::new(&ctx)));
    lua.app(&a).enter(|ctx| {
        ctx.fetch(&table);
    });
    for result in [
        catch_unwind(AssertUnwindSafe(|| {
            lua.app(&b).enter(|ctx| {
                ctx.fetch(&table);
            })
        })),
        catch_unwind(AssertUnwindSafe(|| {
            lua.enter(|ctx| {
                ctx.fetch(&table);
            })
        })),
    ] {
        assert!(result.is_err());
    }

    let mut other = Lua::empty();
    let result = catch_unwind(AssertUnwindSafe(|| other.app(&a).enter(|_| ())));
    assert!(result.is_err());
}

#[test]
fn errors_do_not_stop_other_apps() {
    let mut lua = Lua::empty();
    let mut apps = [
        new_app(&mut lua, "for i = 1, 1000 do end error('broken')"),
        new_app(
            &mut lua,
            "local n = 0 for i = 1, 100000 do n = n + i end assert(n == 705082704)",
        ),
        new_app(&mut lua, "local t = nil t.x = 1"),
    ];
    let results = run(&mut lua, &mut apps);
    assert_eq!(
        results[0].as_ref().unwrap_err(),
        "lua error: app.lua:1: broken"
    );
    assert!(results[1].is_ok());
    assert!(results[2]
        .as_ref()
        .unwrap_err()
        .contains("attempt to index a nil value"));
    assert!(apps.iter().all(|app| !app.is_running()));
}

#[test]
fn turns_are_fair() {
    let mut lua = Lua::empty();
    let order = Rc::new(RefCell::new(String::new()));
    let mut apps: Vec<App> = ["a", "b", "c"]
        .into_iter()
        .map(|name| {
            let source = match name {
                // Uses up its fuel with a single slow call.
                "c" => "for i = 1, 10 do mark() slow() end",
                // Gives up its turn.
                "b" => "for i = 1, 10 do mark() coroutine.yield() end",
                _ => "for i = 1, 10 do mark() for j = 1, 100 do end end",
            };
            let mut app = lua.create_app();
            let mut scope = lua.app(&app);
            scope.load_core();
            let order = order.clone();
            scope.enter(|ctx| {
                let mark = Callback::from_fn(&ctx, move |_, _, _| {
                    order.borrow_mut().push_str(name);
                    Ok(CallbackReturn::Return)
                });
                ctx.set_global("mark", mark);
                let slow = Callback::from_fn(&ctx, |_, mut exec, _| {
                    exec.fuel().consume(5000);
                    Ok(CallbackReturn::Return)
                });
                ctx.set_global("slow", slow);
            });
            let main = scope.load(None, source.as_bytes()).unwrap();
            drop(scope);
            app.start(&mut lua, &main);
            app
        })
        .collect();
    run_ok(&mut lua, &mut apps);
    let order = order.borrow();
    // `a` uses all of its fuel, `b` runs once in every turn, and `c` only in every sixth one.
    assert!(order.starts_with("aaaaaaaabcaabbbbcbbbbbc"), "{order}");
    assert_eq!(order.matches('c').count(), 10);
}

#[test]
fn memory_limit_of_an_app() {
    let mut lua = Lua::empty();
    lua.set_memory_limit(Some(2_000_000));
    let keep = "keep = {} for i = 1, 200 do keep[i] = { i } end";
    let greedy = new_app(
        &mut lua,
        &format!(
            "{keep}
            local ok, err = pcall(function() local t = {{}} while true do t[#t + 1] = {{}} end end)
            assert(not ok and err == 'not enough memory', err)
            -- The memory is available again, and nothing else has been lost.
            local t = {{}} for i = 1, 100 do t[i] = 'value ' .. i end
            for i = 1, 200 do assert(keep[i][1] == i) end
            local s = 'x' while true do s = s .. s end"
        ),
    );
    greedy.set_memory_limit(Some(100_000));
    // This one allocates a lot more in total, but most of it is garbage.
    let other = new_app(
        &mut lua,
        &format!(
            "{keep}
            for i = 1, 3000 do
                local t = {{}} for j = 1, 100 do t[j] = {{ j }} end
                if i % 2 == 0 then coroutine.yield() end
            end
            for i = 1, 200 do assert(keep[i][1] == i) end"
        ),
    );
    other.set_memory_limit(Some(100_000));
    let unlimited = new_app(&mut lua, "big = {} for i = 1, 5000 do big[i] = { i } end");

    let mut apps = [greedy, other, unlimited];
    let results = run(&mut lua, &mut apps);
    assert_eq!(
        results[0].as_ref().unwrap_err(),
        "runtime error: not enough memory"
    );
    assert_eq!(results[1], Ok(()));
    assert_eq!(results[2], Ok(()));

    lua.gc_collect();
    let usage = apps.each_ref().map(|app| app.memory_usage());
    assert!(usage[0] < 100_000 && usage[0] > 5_000, "{usage:?}");
    assert!(usage[1] < 50_000 && usage[1] > 5_000, "{usage:?}");
    assert!(usage[2] > 300_000, "{usage:?}");
}

/// Everything that an app can reach belongs to it, also what is only kept alive by a weak table or a finalizer.
#[test]
fn hidden_memory_is_counted() {
    for source in [
        "keys = setmetatable({}, { __mode = 'k' }) key = {} keys[key] = { string.rep('x', 200000) }",
        "local t = setmetatable({ string.rep('x', 200000) }, { __gc = function(t) kept = t end }) t = nil",
        "co = coroutine.wrap(function() local t = { string.rep('x', 200000) } coroutine.yield() end) co()",
        "local t = {} for i = 1, 20000 do t[i] = i end coroutine.yield() t = nil",
    ] {
        let mut lua = Lua::empty();
        let mut app = new_app(&mut lua, source);
        assert!(app.step(&mut lua, &mut Fuel::with(1_000_000)).is_some() || app.is_running());
        lua.gc_collect();
        lua.gc_collect();
        assert!(app.memory_usage() > 150_000, "{source}: {}", app.memory_usage());
    }
}

#[test]
fn finalizers_run_in_their_app() {
    let mut lua = Lua::empty();
    let mut apps = [
        new_app(
            &mut lua,
            "name = 'a'
            setmetatable({}, { __gc = function() finalized = name end })
            collectgarbage() collectgarbage()
            for i = 1, 10 do coroutine.yield() end
            assert(finalized == 'a')",
        ),
        new_app(
            &mut lua,
            "name = 'b'
            for i = 1, 10 do coroutine.yield() end
            assert(finalized == nil)",
        ),
    ];
    run_ok(&mut lua, &mut apps);
}

#[test]
fn removed_apps_release_their_memory() {
    let mut lua = Lua::empty();
    // The stdlib that is shared by all apps stays.
    let first = lua.create_app();
    lua.app(&first).load_core();
    drop(first);
    lua.gc_collect();
    let before = lua.total_memory();

    let mut app = new_app(
        &mut lua,
        "local t = {} for i = 1, 10000 do t[i] = { i } end
        weak = setmetatable({ t }, { __mode = 'v' })
        setmetatable({}, { __gc = function() error('must not run') end })
        local co = coroutine.wrap(function() local x = t coroutine.yield(function() return x end) end)
        get = co()
        coroutine.yield()",
    );
    assert!(app.step(&mut lua, &mut Fuel::with(1_000_000)).is_none());
    // A handle to a value of the app does not keep it alive, as it belongs to the registry of the app.
    let get = lua.app(&app).enter(|ctx| {
        let get: issimo::Function = ctx.get_global("get").unwrap();
        ctx.stash(get)
    });
    lua.gc_collect();
    assert!(lua.total_memory() > before + 100_000);
    drop(app);
    lua.gc_collect();
    assert!(
        lua.total_memory() < before + 2_000,
        "{} {before}",
        lua.total_memory()
    );
    drop(get);
    lua.gc_collect();
}

#[test]
fn apps_need_less_memory_than_instances() {
    let mut lua = Lua::empty();
    lua.gc_collect();
    let empty = lua.total_memory();
    let mut apps = Vec::new();
    for _ in 0..10 {
        let app = lua.create_app();
        lua.app(&app).load_core();
        apps.push(app);
    }
    lua.gc_collect();
    let per_app = (lua.total_memory() - empty) / 10;

    let mut core = Lua::core();
    core.gc_collect();
    let instance = core.total_memory();
    println!("an app needs {per_app} bytes, an instance {instance}");
    assert!(per_app * 3 < instance, "{per_app} {instance}");
    for app in &apps {
        assert!(app.memory_usage() < per_app, "{}", app.memory_usage());
    }
}

#[test]
fn values_stay_in_their_app() {
    let mut lua = Lua::empty();
    let mut apps = [
        new_app(
            &mut lua,
            "local x = load('return _G')() assert(x == _G and x.mine == nil) mine = 1",
        ),
        new_app(&mut lua, "assert(load('return mine')() == nil)"),
    ];
    run_ok(&mut lua, &mut apps);
    let value = lua
        .app(&apps[0])
        .enter(|ctx| ctx.get_global_value("mine").to_integer());
    assert_eq!(value, Some(1));
    assert!(lua
        .app(&apps[1])
        .enter(|ctx| matches!(ctx.get_global_value("mine"), Value::Nil)));
}

#[test]
fn restart_and_stop() {
    let mut lua = Lua::empty();
    let mut app = new_app(
        &mut lua,
        "runs = (runs or 0) + 1 if runs < 3 then error('again') end",
    );
    let main = lua.app(&app).load(None, b"runs = runs + 1").unwrap();
    let mut restarts = 0;
    lua.run_apps(std::slice::from_mut(&mut app), |lua, _, app, result| {
        if result.is_err() {
            restarts += 1;
            app.start(lua, &main);
        }
    });
    assert_eq!(restarts, 1);
    assert_eq!(
        lua.app(&app)
            .enter(|ctx| ctx.get_global::<i32>("runs").unwrap()),
        2
    );

    app.start(&mut lua, &main);
    assert!(app.is_running());
    app.stop();
    assert!(!app.is_running());
    assert!(app.step(&mut lua, &mut Fuel::with(1000)).is_none());
}

#[test]
fn async_apps() -> Result<(), ExternError> {
    let mut lua = Lua::empty();
    let mut apps = [
        new_app(&mut lua, "for i = 1, 10 do coroutine.yield() end"),
        new_app(&mut lua, "for i = 1, 10 do coroutine.yield() end"),
    ];
    let interrupt: &'static Interrupt = Box::leak(Box::new(Interrupt::new()));
    let mut finished = 0;
    let mut polls = 0;
    {
        let mut run = pin!(lua.run_apps_async(&mut apps, interrupt, |_, _, _, result| {
            result.unwrap();
            finished += 1;
        }));
        let waker = Waker::noop();
        while run.as_mut().poll(&mut Context::from_waker(waker)) == Poll::Pending {
            polls += 1;
        }
    }
    assert_eq!(finished, 2);
    assert!(polls >= 20, "{polls}");
    Ok(())
}
