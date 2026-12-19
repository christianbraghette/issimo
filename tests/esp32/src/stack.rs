//! Measures how much of the native stack is used.

use core::ptr::addr_of_mut;

extern "C" {
    static mut _stack_start_cpu0: u32;
    static mut _stack_end_cpu0: u32;
}

const PATTERN: u32 = 0xA5A5_5A5A;

fn start() -> *mut u32 {
    // This is the highest address, the stack grows downwards.
    addr_of_mut!(_stack_start_cpu0)
}

/// `esp-hal` stores a guard value close to the end, which must not be changed.
fn end() -> *mut u32 {
    addr_of_mut!(_stack_end_cpu0).wrapping_byte_add(256)
}

pub fn size() -> usize {
    start() as usize - addr_of_mut!(_stack_end_cpu0) as usize
}

/// Call the function, and return how many bytes of the stack it has used.
#[inline(never)]
pub fn measure<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let marker = 0u32;
    // Leave some space for the functions that are called here.
    let top = (&raw const marker).cast_mut().wrapping_byte_sub(512);
    let mut ptr = end();
    while ptr < top {
        // SAFETY: this part of the stack is not in use.
        unsafe { ptr.write_volatile(PATTERN) };
        ptr = ptr.wrapping_add(1);
    }
    let result = f();
    let mut ptr = end();
    // SAFETY: as above.
    while ptr < top && unsafe { ptr.read_volatile() } == PATTERN {
        ptr = ptr.wrapping_add(1);
    }
    assert!(ptr > end(), "stack overflow");
    (result, &raw const marker as usize - ptr as usize)
}
