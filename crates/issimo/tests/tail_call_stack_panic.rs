#![cfg(feature = "compiler")]

use std::string::String as StdString;

use issimo::{Closure, Executor, Lua};

const SOURCE: &str = r#"
    -- Purposeful typo of 'tostring'
    return tosting("hello")
"#;

#[test]
fn tail_call_stack_panic() {
    let mut lua = Lua::core();

    let exec = lua.enter(|ctx| ctx.stash(Executor::new(ctx)));

    lua.try_enter(|ctx| {
        let closure = Closure::load(ctx, None, SOURCE.as_bytes())?;
        ctx.fetch(&exec).restart(ctx, closure.into(), ());
        Ok(())
    })
    .expect("load closure");

    assert!(matches!(
        lua.execute::<StdString>(&exec),
        Err(err) if err.to_string().contains("attempt to call a nil value (global 'tosting')")
    ));
}
