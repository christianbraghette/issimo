#![cfg(feature = "compiler")]

use piccolo::{Callback, CallbackReturn, Closure, Executor, ExecutorMode, ExternError, Fuel, Lua};

#[test]
fn test_interrupt() -> Result<(), ExternError> {
    let mut lua = Lua::core();

    lua.try_enter(|ctx| {
        let callback = Callback::from_fn(&ctx, |_, mut exec, _| {
            exec.fuel().interrupt();
            Ok(CallbackReturn::Return)
        });
        ctx.set_global("callback", callback);
        Ok(())
    })?;

    let executor = lua.try_enter(|ctx| {
        let closure = Closure::load(ctx, None, &b"callback(); abort()"[..])?;
        Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
    })?;

    lua.enter(|ctx| {
        let executor = ctx.fetch(&executor);
        let mut fuel = Fuel::with(i32::MAX);
        assert!(!executor.step(ctx, &mut fuel).unwrap());
        assert!(fuel.is_interrupted());
        assert!(executor.mode() == ExecutorMode::Normal)
    });

    Ok(())
}

/// These would take minutes, but every step must still be short.
#[test]
fn slow_table_functions() -> Result<(), ExternError> {
    for call in ["table.insert(t, 1, 5)", "table.remove(t, 1)"] {
        let mut lua = Lua::core();
        let source = format!(
            "local t = setmetatable({{ 1, 2, 3 }}, {{ __len = function() return math.maxinteger - 1 end }}) {call}"
        );
        let closure = lua.load(None, source.as_bytes())?;
        let executor =
            lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
        for _ in 0..100 {
            let mut fuel = Fuel::with(1000);
            assert!(!lua
                .enter(|ctx| ctx.fetch(&executor).step(ctx, &mut fuel))
                .unwrap());
        }
    }
    Ok(())
}
