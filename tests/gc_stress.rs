//! Run all of the test scripts while collecting garbage (and moving objects) as often as possible.
#![cfg(feature = "compiler")]

use std::fs::{read, read_dir};

use gc_arena::metrics::Pacing;
use piccolo::{Closure, Executor, ExternError, Fuel, Lua};

fn run(source: &[u8], name: &str, fuel_per_step: i32, pacing: Pacing) -> Result<(), ExternError> {
    let mut lua = Lua::core();
    lua.load_print(|_| {});
    lua.set_gc_pacing(pacing);
    // The new pacing is used starting from the next cycle
    lua.gc_collect();

    let executor = lua.try_enter(|ctx| {
        let closure = Closure::load(ctx, Some(name), source)?;
        Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
    })?;

    // Doing this for the entire length of every script would take too long.
    for _ in 0..20_000 {
        let mut fuel = Fuel::with(fuel_per_step);
        if lua
            .enter(|ctx| ctx.fetch(&executor).step(ctx, &mut fuel))
            .unwrap()
        {
            return lua.try_enter(|ctx| ctx.fetch(&executor).take_result::<()>(ctx)?);
        }
    }
    lua.execute::<()>(&executor)
}

fn run_all(fuel_per_step: i32, pacing: Pacing) {
    for entry in read_dir("./tests/scripts").unwrap() {
        let path = entry.unwrap().path();
        let name = path.to_string_lossy();
        if let Err(err) = run(&read(&path).unwrap(), &name, fuel_per_step, pacing) {
            panic!("{name}: {err}");
        }
    }
}

#[test]
fn full_collection_after_every_step() {
    run_all(
        16,
        Pacing::default()
            .with_pause_factor(0.0)
            .with_timing_factor(0.0)
            .with_min_sleep(0),
    );
}

#[test]
fn always_in_the_middle_of_a_cycle() {
    run_all(
        4,
        Pacing::default()
            .with_pause_factor(0.0)
            .with_timing_factor(4.0)
            .with_min_sleep(0),
    );
}
