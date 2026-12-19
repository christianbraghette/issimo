#![cfg(feature = "compiler")]

use issimo::{error::LuaError, Callback, Closure, Error, Executor, ExternError, Lua, Value};
use thiserror::Error;

#[test]
fn error_unwind() -> Result<(), ExternError> {
    let mut lua = Lua::core();

    let executor = lua.try_enter(|ctx| {
        let closure = Closure::load(
            ctx,
            None,
            &br#"
                function do_error()
                    error('test error')
                end

                do_error()
            "#[..],
        )?;
        Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
    })?;

    lua.finish(&executor).unwrap();
    lua.try_enter(|ctx| {
        match ctx.fetch(&executor).take_result::<()>(ctx)? {
            Err(Error::Lua(LuaError(Value::String(s)))) => {
                assert!(s == "<anonymous>:3: test error")
            }
            _ => panic!("wrong error returned"),
        }
        Ok(())
    })
}

#[test]
fn error_tostring() -> Result<(), ExternError> {
    let mut lua = Lua::core();

    #[derive(Debug, Error)]
    #[error("test error")]
    struct TestError;

    let executor = lua.try_enter(|ctx| {
        let callback = Callback::from_fn(&ctx, |_, _, _| Err(TestError.into()));
        ctx.set_global("callback", callback);

        let closure = Closure::load(
            ctx,
            None,
            &br#"
                local r, e = pcall(callback)
                assert(not r)
                assert(tostring(e) == "test error")
            "#[..],
        )?;

        Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
    })?;

    lua.execute(&executor)
}

/// The VM only stores the program counter when necessary, so every operation that can fail has to do that.
#[test]
fn position_of_errors() {
    const FAILING: &[&str] = &[
        "x = t + 1",
        "x = t - 1",
        "x = t * 1",
        "x = t / 1",
        "x = t // 1",
        "x = 1 // 0",
        "x = t % 1",
        "x = 1 % 0",
        "x = t ^ 1",
        "x = t & 1",
        "x = 1.5 | 1",
        "x = t ~ 1",
        "x = t << 1",
        "x = t >> 1",
        "x = -t",
        "x = ~t",
        "x = #n",
        "x = t .. 'a'",
        "x = t < 1",
        "x = t <= 1",
        "x = n.a",
        "x = n:a()",
        "n.a = 1",
        "t[n] = 1",
        "x = undefined.a",
        "undefined.a = 1",
        "n()",
        "undefined()",
        "for i = 1, 10, 0 do end",
        "for i = 1, t do end",
        "for k in n do end",
        "local c <close> = 1",
        "error('failed')",
        "m.x = 1",
        "x = m.x",
        "x = m + 1",
    ];
    for failing in FAILING {
        // The loop is more than one slice of the VM, and the error is in the middle of a line of other code.
        let source = format!(
            "local t, n = {{}}, nil\n\
             local function fail() error('failed', 2) end\n\
             local m = setmetatable({{}}, {{ __index = fail, __newindex = fail, __add = fail }})\n\
             local a = 0\n\
             for i = 1, 100 do a = a + i end\n\
             a = a + 1\n\
             {failing}\n\
             a = a + 1"
        );
        let mut lua = Lua::core();
        let executor = lua
            .try_enter(|ctx| {
                let closure = Closure::load(ctx, Some("test"), source.as_bytes())?;
                Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
            })
            .unwrap();
        let error = lua.execute::<()>(&executor).unwrap_err().to_string();
        assert!(error.contains("test:7: "), "{failing}: {error}");
    }
}
