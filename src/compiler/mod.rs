mod compiler;
pub mod interning;
pub mod lexer;
mod operators;
pub mod parser;
mod register_allocator;

/// A simple and small hasher, only used for data structures internal to the compiler.
#[derive(Default)]
pub struct Hasher(u32);

impl core::hash::Hasher for Hasher {
    fn write(&mut self, bytes: &[u8]) {
        self.write_u32(crate::string::str_hash(bytes));
    }

    fn write_u8(&mut self, i: u8) {
        self.write_u32(i as u32);
    }

    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x9e37_79b1);
    }

    fn write_usize(&mut self, i: usize) {
        self.write_u32(i as u32);
    }

    fn finish(&self) -> u64 {
        // `hashbrown` uses both the lowest and the highest bits
        let h = self.0 ^ self.0 >> 15;
        (h as u64) << 32 | h as u64
    }
}

type BuildHasher = core::hash::BuildHasherDefault<Hasher>;
pub(crate) type HashMap<K, V> = hashbrown::HashMap<K, V, BuildHasher>;
type HashSet<K> = hashbrown::HashSet<K, BuildHasher>;

pub use crate::{
    string_utils,
    types::{FunctionRef, LineNumber},
};

pub use self::{
    compiler::{compile_chunk, CompileError, CompileErrorKind, CompiledPrototype},
    interning::StringInterner,
    parser::{parse_chunk, ParseError, ParseErrorKind},
};
