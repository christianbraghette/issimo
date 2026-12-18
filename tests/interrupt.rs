#![cfg(feature = "compiler")]

use std::{
    future::Future,
    pin::pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    task::{Context, Poll, Wake, Waker},
    thread,
    time::Duration,
};

use piccolo::{Callback, CallbackReturn, Executor, Fuel, Interrupt, Lua, StashedExecutor};

fn start(lua: &mut Lua, source: &str) -> StashedExecutor {
    let closure = lua.load(None, source.as_bytes()).unwrap();
    lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())))
}

fn counter(lua: &mut Lua) -> i32 {
    lua.enter(|ctx| ctx.get_global("n").unwrap())
}

fn new_interrupt() -> &'static Interrupt {
    Box::leak(Box::new(Interrupt::new()))
}

#[derive(Default)]
struct CountWakes(AtomicUsize);

impl Wake for CountWakes {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct Unpark(thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Only polls again after being woken, so a lost wakeup would never finish.
fn block_on<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    loop {
        match future.as_mut().poll(&mut Context::from_waker(&waker)) {
            Poll::Ready(result) => return result,
            Poll::Pending => thread::park(),
        }
    }
}

#[test]
fn pause_and_resume() {
    let interrupt = new_interrupt();
    let mut lua = Lua::core();
    let executor = start(&mut lua, "n = 0 for i = 1, 5000 do n = n + 1 end return n");

    let wakes = Arc::new(CountWakes::default());
    let waker = Waker::from(wakes.clone());
    let cx = &mut Context::from_waker(&waker);
    let count = || wakes.0.load(Ordering::SeqCst);

    {
        let mut run = pin!(lua.execute_async::<i32>(&executor, interrupt));
        // Yields to other tasks, and wants to continue
        assert!(run.as_mut().poll(cx).is_pending());
        assert_eq!(count(), 1);

        // Sleeps without being woken while it is paused
        interrupt.pause();
        for _ in 0..10 {
            assert!(run.as_mut().poll(cx).is_pending());
        }
        assert_eq!(count(), 1);
        interrupt.resume();
        assert_eq!(count(), 2);
        assert!(run.as_mut().poll(cx).is_pending());
        assert_eq!(count(), 3);
    }

    // The future has been dropped, so `lua` can be used while the script is suspended
    let n = counter(&mut lua);
    assert!(n > 0 && n < 5000);
    assert_eq!(counter(&mut lua), n);

    let result: i32 = block_on(lua.execute_async(&executor, interrupt)).unwrap();
    assert_eq!(result, 5000);
}

#[test]
fn pause_is_immediate() {
    let interrupt = new_interrupt();
    let mut lua = Lua::core();
    lua.enter(|ctx| {
        ctx.set_global(
            "pause",
            Callback::from_fn(&ctx, |_, _, _| {
                interrupt.pause();
                Ok(CallbackReturn::Return)
            }),
        );
    });
    let executor = start(&mut lua, "n = 0 pause() while true do n = n + 1 end");

    let step = |lua: &mut Lua| {
        let mut fuel = Fuel::with(1_000_000).with_interrupt(interrupt);
        assert!(!lua
            .enter(|ctx| ctx.fetch(&executor).step(ctx, &mut fuel))
            .unwrap());
    };
    step(&mut lua);
    assert_eq!(counter(&mut lua), 0);
    // At most 64 instructions for every step
    step(&mut lua);
    assert!(counter(&mut lua) < 64);
}

/// Pauses and resumes from another thread, at random times.
#[test]
fn pause_from_another_thread() {
    let interrupt = new_interrupt();
    let done = Arc::new(AtomicUsize::new(0));
    let handler = {
        let done = done.clone();
        thread::spawn(move || {
            let mut count = 0;
            while done.load(Ordering::SeqCst) == 0 {
                interrupt.pause();
                if count % 3 == 0 {
                    thread::sleep(Duration::from_micros(50));
                }
                interrupt.resume();
                thread::yield_now();
                count += 1;
            }
            count
        })
    };

    let mut lua = Lua::core();
    let executor = start(
        &mut lua,
        r#"
            local t = {}
            for i = 1, 10000 do t[i % 100 + 1] = { "value " .. i % 10 } end
            local n = 0
            for i = 1, 100 do n = n + #t[i][1] end
            return n
        "#,
    );
    let result: i32 = block_on(lua.execute_async(&executor, interrupt)).unwrap();
    assert_eq!(result, 700);
    done.store(1, Ordering::SeqCst);
    assert!(handler.join().unwrap() > 1);
}

/// Other tasks run while a script never ends.
#[test]
fn shares_the_cpu() {
    let interrupt = new_interrupt();
    let mut lua = Lua::core();
    let executor = start(&mut lua, "n = 0 while true do n = n + 1 end");

    let mut ticks = 0;
    {
        let mut script = pin!(lua.execute_async::<()>(&executor, interrupt));
        block_on(std::future::poll_fn(|cx| {
            assert!(script.as_mut().poll(cx).is_pending());
            ticks += 1;
            if ticks == 100 {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }));
    }
    // About 1024 units of fuel every time
    let n = counter(&mut lua);
    assert!(n > 100 * 100 && n < 100 * 1100, "{n}");
}

#[test]
fn errors_are_returned() {
    let interrupt = new_interrupt();
    let mut lua = Lua::core();
    let executor = start(&mut lua, "error('oops', 0)");
    let result = block_on(lua.execute_async::<()>(&executor, interrupt));
    assert!(result.unwrap_err().to_string().contains("oops"));
}
