//! Firmware can load only some parts of the stdlib.
#![cfg(feature = "compiler")]

use issimo::{stdlib, Executor, Lua};

#[test]
fn table_without_math() {
    let mut lua = Lua::empty();
    lua.enter(|ctx| {
        stdlib::load_base(ctx);
        stdlib::load_table(ctx);
    });
    let source = "
        assert(math == nil)
        local t = { 3, 1, 2 }
        table.sort(t)
        assert(t[1] == 1 and t[2] == 2 and t[3] == 3)
        table.move(t, 1, 3, 2)
        assert(#t == 4 and t[2] == 1 and t[4] == 3)
        assert(not pcall(table.move, t, 1, 2.5, 1))";
    let closure = lua.load(None, source.as_bytes()).unwrap();
    let executor = lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
    lua.execute::<()>(&executor).unwrap();
}
