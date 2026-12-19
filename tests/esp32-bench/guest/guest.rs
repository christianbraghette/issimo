//! The WebAssembly module.
#![no_std]

mod algorithms;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

mod host {
    #[link(wasm_import_module = "env")]
    extern "C" {
        pub fn host_add(a: i32, b: i32) -> i32;
    }
}

macro_rules! export {
    ($($name:ident)*) => {$(
        #[no_mangle]
        pub extern "C" fn $name(n: i32) -> i32 {
            algorithms::$name(n)
        }
    )*};
}
export!(fib integers floats objects sieve heapsort strings);

#[no_mangle]
pub extern "C" fn host_calls(n: i32) -> i32 {
    algorithms::host_calls(n, |a, b| unsafe { host::host_add(a, b) })
}
