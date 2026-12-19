#![cfg(feature = "compiler")]

use std::{cell::Cell, pin::Pin};

use issimo::{
    BoxSequence, Callback, CallbackReturn, Closure, Context, Error, Execution, Executor,
    ExternError, Fuel, Function, Interrupt, IntoValue, Lua, Sequence, SequencePoll, Stack, String,
    Thread, Value,
};
use issimo_gc::Collect;

#[test]
fn callback() -> Result<(), ExternError> {
    let mut lua = Lua::core();

    lua.try_enter(|ctx| {
        let callback = Callback::from_fn(&ctx, |_, _, mut stack| {
            stack.push_back(Value::Integer(42));
            Ok(CallbackReturn::Return)
        });
        ctx.set_global("callback", callback);
        Ok(())
    })?;

    let executor = lua.try_enter(|ctx| {
        let closure = Closure::load(
            ctx,
            None,
            &br#"
                local a, b, c = callback(1, 2)
                assert(a == 1 and b == 2 and c == 42)
                local d, e, f = callback(3, 4)
                assert(d == 3 and e == 4 and f == 42)
            "#[..],
        )?;

        Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
    })?;

    lua.execute::<()>(&executor)?;
    Ok(())
}

#[test]
fn tail_call_trivial_callback() -> Result<(), ExternError> {
    let mut lua = Lua::core();

    lua.try_enter(|ctx| {
        let callback = Callback::from_fn(&ctx, |_, _, mut stack| {
            stack.push_back(Value::Integer(3));
            Ok(CallbackReturn::Return)
        });
        ctx.set_global("callback", callback);
        Ok(())
    })?;

    let executor = lua.try_enter(|ctx| {
        let closure = Closure::load(
            ctx,
            None,
            &br#"
                return callback(1, 2)
            "#[..],
        )?;

        Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
    })?;

    assert_eq!(lua.execute::<(i32, i32, i32)>(&executor)?, (1, 2, 3));
    Ok(())
}

#[test]
fn loopy_callback() -> Result<(), ExternError> {
    let mut lua = Lua::core();

    lua.try_enter(|ctx| {
        let callback = Callback::from_fn(&ctx, |ctx, _, _| {
            #[derive(Collect)]
            #[collect(require_static)]
            struct Cont(i32);

            impl<'gc> Sequence<'gc> for Cont {
                fn poll(
                    mut self: Pin<&mut Self>,
                    _ctx: Context<'gc>,
                    _exec: Execution<'gc, '_>,
                    mut stack: Stack<'gc, '_>,
                ) -> Result<SequencePoll<'gc>, Error<'gc>> {
                    stack.push_back(self.0.into());
                    self.0 += 1;
                    if self.0 > 6 {
                        Ok(SequencePoll::Return)
                    } else {
                        Ok(SequencePoll::Pending)
                    }
                }
            }

            Ok(CallbackReturn::Call {
                function: Callback::from_fn(&ctx, |_, _, mut stack| {
                    stack.push_back(3.into());
                    Ok(CallbackReturn::Yield {
                        to_thread: None,
                        then: None,
                    })
                })
                .into(),
                then: Some(BoxSequence::new(&ctx, Cont(4))),
            })
        });
        ctx.set_global("callback", callback);
        Ok(())
    })?;

    let executor = lua.try_enter(|ctx| {
        let closure = Closure::load(
            ctx,
            None,
            &br#"
                local function cotest()
                    return callback(1, 2)
                end

                local co = coroutine.create(cotest)

                local e1, r1, r2, r3 = coroutine.resume(co)
                local s1 = coroutine.status(co)
                local e2, r4, r5, r6, r7, r8, r9 = coroutine.resume(co, r1, r2, r3)
                local s2 = coroutine.status(co)

                return
                    e1 == true and
                    r1 == 1 and r2 == 2 and r3 == 3 and
                    s1 == "suspended" and
                    e2 == true and
                    r4 == 1 and r5 == 2 and r6 == 3 and r7 == 4 and r8 == 5 and r9 == 6 and
                    s2 == "dead"
            "#[..],
        )?;

        Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
    })?;

    assert!(lua.execute::<bool>(&executor)?);
    Ok(())
}

#[test]
fn yield_sequence() -> Result<(), ExternError> {
    let mut lua = Lua::core();

    lua.try_enter(|ctx| {
        let callback = Callback::from_fn(&ctx, |ctx, _, mut stack| {
            #[derive(Collect)]
            #[collect(require_static)]
            struct Cont(i8);

            impl<'gc> Sequence<'gc> for Cont {
                fn poll(
                    mut self: Pin<&mut Self>,
                    ctx: Context<'gc>,
                    _exec: Execution<'gc, '_>,
                    mut stack: Stack<'gc, '_>,
                ) -> Result<SequencePoll<'gc>, Error<'gc>> {
                    match self.0 {
                        0 => {
                            let (a, b): (i32, i32) = stack.consume(ctx)?;
                            assert_eq!((a, b), (5, 6));
                            stack.extend([
                                Value::Integer(5),
                                Value::Integer(6),
                                Value::Integer(7),
                                Value::Integer(8),
                            ]);
                            self.0 = 1;
                            Ok(SequencePoll::Yield {
                                to_thread: None,
                                bottom: 2,
                            })
                        }
                        1 => {
                            let (a, b, c, d): (i32, i32, i32, i32) = stack.consume(ctx)?;
                            assert_eq!((a, b, c, d), (5, 6, 9, 10));
                            stack.extend([Value::Integer(11), Value::Integer(12)]);
                            self.0 = 2;
                            Ok(SequencePoll::Return)
                        }
                        _ => unreachable!(),
                    }
                }
            }

            let (a, b): (i32, i32) = stack.consume(ctx)?;
            assert_eq!((a, b), (1, 2));
            stack.extend([Value::Integer(3), Value::Integer(4)]);
            Ok(CallbackReturn::Yield {
                to_thread: None,
                then: Some(BoxSequence::new(&ctx, Cont(0))),
            })
        });
        ctx.set_global("callback", callback);
        Ok(())
    })?;

    let executor = lua.try_enter(|ctx| {
        let closure = Closure::load(
            ctx,
            None,
            &br#"
                local co = coroutine.create(callback)

                local e, r1, r2 = coroutine.resume(co, 1, 2)
                assert(e == true and r1 == 3 and r2 == 4)
                assert(coroutine.status(co) == "suspended")

                local e, r1, r2 = coroutine.resume(co, 5, 6)
                assert(e == true and r1 == 7 and r2 == 8)
                assert(coroutine.status(co) == "suspended")

                local e, r1, r2 = coroutine.resume(co, 9, 10)
                assert(e == true and r1 == 11 and r2 == 12)
                assert(coroutine.status(co) == "dead")
            "#[..],
        )?;

        Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
    })?;

    lua.execute(&executor)
}

#[test]
fn resume_with_err() {
    let mut lua = Lua::core();

    let executor = lua.enter(|ctx| {
        let callback = Callback::from_fn(&ctx, |ctx, _, mut stack| {
            #[derive(Collect)]
            #[collect(require_static)]
            struct Cont;

            impl<'gc> Sequence<'gc> for Cont {
                fn poll(
                    self: Pin<&mut Self>,
                    ctx: Context<'gc>,
                    _exec: Execution<'gc, '_>,
                    mut stack: Stack<'gc, '_>,
                ) -> Result<SequencePoll<'gc>, Error<'gc>> {
                    stack.replace(ctx, 12);
                    Ok(SequencePoll::Call {
                        function: Callback::from_fn(&ctx, |ctx, _, _| {
                            Err("an error".into_value(ctx).into())
                        })
                        .into(),
                        bottom: 1,
                    })
                }

                fn error(
                    self: Pin<&mut Self>,
                    ctx: Context<'gc>,
                    _exec: Execution<'gc, '_>,
                    error: Error<'gc>,
                    mut stack: Stack<'gc, '_>,
                ) -> Result<SequencePoll<'gc>, Error<'gc>> {
                    assert_eq!(stack.consume::<i32>(ctx).unwrap(), 12);
                    Err(error)
                }
            }

            assert!(stack.len() == 1);
            assert_eq!(stack.consume::<String>(ctx)?, "resume");
            stack.replace(ctx, "return");
            Ok(CallbackReturn::Yield {
                to_thread: None,
                then: Some(BoxSequence::new(&ctx, Cont)),
            })
        });

        let thread = Thread::new(ctx);
        thread
            .start_suspended(&ctx, Function::Callback(callback))
            .unwrap();

        thread.resume(ctx, "resume").unwrap();

        ctx.stash(Executor::run(&ctx, thread).unwrap())
    });

    lua.finish(&executor).unwrap();

    lua.enter(|ctx| {
        let executor = ctx.fetch(&executor);
        assert!(executor.take_result::<String>(ctx).unwrap().unwrap() == "return");
        executor.resume(ctx, ()).unwrap();
    });

    lua.finish(&executor).unwrap();

    lua.enter(
        |ctx| match ctx.fetch(&executor).take_result::<()>(ctx).unwrap() {
            Err(Error::Lua(val)) => {
                assert!(matches!(val.0, Value::String(s) if s == "an error"))
            }
            _ => panic!("wrong error returned"),
        },
    );
}

fn run(lua: &mut Lua, source: &str) -> Result<(), ExternError> {
    let closure = lua.load(Some("test"), source.as_bytes())?;
    let executor = lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
    lua.execute(&executor)
}

/// The VM calls callbacks directly, but has to leave everything except for a normal return to the `Executor`.
#[test]
fn results_of_callbacks() {
    let mut lua = Lua::core();
    lua.enter(|ctx| {
        // Returns all arguments, and the line that it has been called from.
        let echo = Callback::from_fn(&ctx, |_, exec, mut stack| {
            let line = exec.upper_lua_frame().unwrap().current_line;
            stack.push_back(Value::Integer(line.0 as i32 + 1));
            Ok(CallbackReturn::Return)
        });
        ctx.set_global("echo", echo);

        let calls = Cell::new(0);
        let retry = Callback::from_fn(&ctx, move |_, _, stack| {
            assert_eq!(stack.len(), 2);
            calls.set(calls.get() + 1);
            if calls.get() % 2 == 1 {
                Ok(CallbackReturn::Retry)
            } else {
                Ok(CallbackReturn::Return)
            }
        });
        ctx.set_global("retry", retry);

        let call = Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let function = stack.from_front(ctx)?;
            Ok(CallbackReturn::Call {
                function,
                then: None,
            })
        });
        ctx.set_global("call", call);

        let fail = Callback::from_fn(&ctx, |ctx, _, _| {
            Err(Value::String(ctx.intern(b"failed")).into())
        });
        ctx.set_global("fail", fail);
    });

    run(
        &mut lua,
        r##"
            local a, b, c, d = echo(1, 2)
            assert(a == 1 and b == 2 and c == 2 and d == nil)
            local a = echo(1, 2)
            assert(a == 1)
            echo(1, 2)
            assert(select("#", echo()) == 1 and select("#", echo(nil, nil)) == 3)
            local t = { echo(echo(echo(1))) }
            assert(#t == 4 and t[1] == 1 and t[4] == 8)
            local t = { echo(table.unpack({ 1, 2, 3 })) }
            assert(#t == 4 and t[3] == 3)
            local a, b, c, d, e, f, g, h, i, j, k, l = echo(1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
            assert(a == 1 and j == 10 and k == 12 and l == nil)
            local a, b, c, d, e, f, g, h, i, j, k, l = echo()
            assert(a == 14 and b == nil and l == nil)

            for i = 1, 10 do
                local a, b, c = retry(i, "x")
                assert(a == i and b == "x" and c == nil)
                local a, b = call(function(x, y) return y, x end, 1, i)
                assert(a == i and b == 1)
                assert(call(call, call, echo, i) == i)
                local ok, err = pcall(fail)
                assert(not ok and err == "failed")
                local ok, err = pcall(function() local x = fail(i) return x end)
                assert(not ok and err == "failed")
                local co = coroutine.wrap(function(...)
                    local x = coroutine.yield(...)
                    return x + 1
                end)
                assert(co(i) == i and co(5) == 6)
            end
        "##,
    )
    .unwrap();
}

/// After a callback has asked to stop, not a single instruction may be executed.
#[test]
fn stop_after_callback() {
    static INTERRUPT: Interrupt = Interrupt::new();

    let mut lua = Lua::core();
    lua.enter(|ctx| {
        let pause = Callback::from_fn(&ctx, |_, _, _| {
            INTERRUPT.pause();
            Ok(CallbackReturn::Return)
        });
        ctx.set_global("pause", pause);
        let interrupt = Callback::from_fn(&ctx, |_, mut exec, _| {
            exec.fuel().interrupt();
            Ok(CallbackReturn::Return)
        });
        ctx.set_global("interrupt", interrupt);
    });
    let closure = lua
        .load(
            None,
            b"n = 0 while n < 20 do pause() n = n + 1 interrupt() n = n + 1 end",
        )
        .unwrap();
    let executor = lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
    for expected in 0..20 {
        let mut fuel = Fuel::with(i32::MAX).with_interrupt(&INTERRUPT);
        lua.enter(|ctx| {
            assert!(!ctx.fetch(&executor).step(ctx, &mut fuel).unwrap());
            assert_eq!(ctx.get_global::<i32>("n").unwrap(), expected);
        });
        INTERRUPT.resume();
    }
    lua.execute::<()>(&executor).unwrap();
}

/// A loop that only calls callbacks has to use as much fuel as it always did.
#[test]
fn fuel_of_callbacks() {
    let mut lua = Lua::core();
    lua.enter(|ctx| {
        let nothing = Callback::from_fn(&ctx, |_, _, _| Ok(CallbackReturn::Return));
        ctx.set_global("nothing", nothing);
    });
    let closure = lua
        .load(None, b"local f = nothing for i = 1, 1000 do f() end")
        .unwrap();
    let executor = lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
    let mut fuel = Fuel::with(1_000_000);
    assert!(lua
        .enter(|ctx| ctx.fetch(&executor).step(ctx, &mut fuel))
        .unwrap());
    let used = (1_000_000 - fuel.remaining()) / 1000;
    assert!((22..=25).contains(&used), "{used}");
}
