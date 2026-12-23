//! "Running and pausing scripts" in the README: a script that is paused with an `Interrupt`.
//!
//! On a device, the future is a task of an async executor like embassy, and `pause` is called by an interrupt
//! handler. Here the future is polled by hand, to show what happens in between.

use std::{
    cell::Cell,
    future::Future,
    pin::pin,
    rc::Rc,
    task::{Context, Poll, Waker},
};

use issimo::{Callback, CallbackReturn, Executor, Interrupt, Lua};

static COUNT: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/count.luac"));
static LUA_INTERRUPT: Interrupt = Interrupt::new();

fn main() {
    let mut lua = Lua::core();
    lua.load_print(|bytes| print!("{}", String::from_utf8_lossy(bytes)));

    // Counts how far the script has come.
    let ticks = Rc::new(Cell::new(0));
    let counter = ticks.clone();
    lua.enter(|ctx| {
        let tick = Callback::from_fn(&ctx, move |_, _, _| {
            counter.set(counter.get() + 1);
            Ok(CallbackReturn::Return)
        });
        ctx.set_global("tick", tick);
    });

    let main = lua.load_bytecode(COUNT).unwrap();
    let executor = lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&main).into(), ())));

    let mut future = pin!(lua.execute_async::<()>(&executor, &LUA_INTERRUPT));
    let mut context = Context::from_waker(Waker::noop());

    // The script gives the CPU to other tasks after every 1024 units of fuel, so the future is pending.
    while ticks.get() < 10 {
        assert!(future.as_mut().poll(&mut context).is_pending());
    }
    println!("running");

    // Normally called by an interrupt handler. A paused script does not use any CPU time.
    LUA_INTERRUPT.pause();
    let paused_at = ticks.get();
    for _ in 0..100 {
        assert!(future.as_mut().poll(&mut context).is_pending());
    }
    assert_eq!(ticks.get(), paused_at);
    println!("paused");

    LUA_INTERRUPT.resume();
    let result = loop {
        if let Poll::Ready(result) = future.as_mut().poll(&mut context) {
            break result;
        }
    };
    result.unwrap();
    println!("ticks: {}", ticks.get());
}
