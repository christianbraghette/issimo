//! A minimal firmware that runs a Lua script, which blinks an LED on GPIO 2.
//!
//! The script is compiled by `build.rs` and runs directly from flash memory. The firmware does not contain
//! the compiler.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::rc::Rc;
use core::{cell::RefCell, panic::PanicInfo};

use esp_hal::{
    delay::Delay,
    gpio::{Level, Output, OutputConfig},
    main,
};
use esp_println::{print, println};
use issimo::{Callback, CallbackReturn, Executor, ExternError, Integer, Lua};

esp_bootloader_esp_idf::esp_app_desc!();

static MAIN: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/main.luac"));

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("{info}");
    loop {}
}

#[main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    esp_alloc::heap_allocator!(size: 96 * 1024);
    let led = Output::new(peripherals.GPIO2, Level::Low, OutputConfig::default());

    match run(led) {
        Ok(()) => println!("script has finished"),
        Err(err) => println!("script has failed: {err}"),
    }
    loop {}
}

fn run(led: Output<'static>) -> Result<(), ExternError> {
    let mut lua = Lua::core();
    // Leave some memory to the allocator beyond the limit, for small allocations.
    lua.set_memory_limit(Some(64 * 1024));
    lua.load_print(|bytes| print!("{}", core::str::from_utf8(bytes).unwrap_or("?")));

    let led = Rc::new(RefCell::new(led));
    lua.enter(|ctx| {
        ctx.set_global("board", "ESP32-S3");

        let set_led = Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            let on: bool = stack.consume(ctx)?;
            led.borrow_mut().set_level(if on { Level::High } else { Level::Low });
            Ok(CallbackReturn::Return)
        });
        ctx.set_global("set_led", set_led);

        // This blocks everything else. With an async executor like embassy, use `Lua::execute_async` and a
        // callback that yields instead.
        let sleep_ms = Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let ms: Integer = stack.consume(ctx)?;
            Delay::new().delay_millis(ms.max(0) as u32);
            Ok(CallbackReturn::Return)
        });
        ctx.set_global("sleep_ms", sleep_ms);
    });

    let closure = lua.load_bytecode(MAIN)?;
    let executor =
        lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
    lua.execute::<()>(&executor)
}
