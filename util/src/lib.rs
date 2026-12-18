#![no_std]

extern crate alloc;
#[cfg(any(feature = "std", test))]
extern crate std;

pub mod freeze;
pub mod user_methods;

#[cfg(feature = "serde")]
pub mod serde;
