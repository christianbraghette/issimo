//! Precompiled Lua code, which can be executed directly from flash memory.
//!
//! Bytecode is created on a computer by `issimo-luac`, which is both a command line tool and a library for
//! build scripts. Loading it does not require the compiler, so firmware should disable the default
//! `compiler` feature. The opcodes, line numbers, and strings are used in place and not copied to RAM, see
//! [`Lua::load_bytecode`](crate::Lua::load_bytecode).
//!
//! # Safety
//!
//! Bytecode is normally checked before it is used, so that a corrupted or malicious file can't do anything
//! that the source code of a script could not do. It does not have to be trusted more than any script.
//!
//! Checking it once is enough if it can't change, for example when it is written to the flash memory. Call
//! [`Bytecode::verify`] at that time, and use
//! [`Lua::load_verified_bytecode`](crate::Lua::load_verified_bytecode) from then on.
//!
//! # Format
//!
//! Everything is made of little endian 32-bit words, without any gaps or unused parts:
//!
//! - The header: magic number, [`VERSION`], total number of words, CRC-32 of all other words, number of
//!   strings, number of functions, index of the string with the name of the chunk, total length of all
//!   strings in bytes, the length of all functions in words, the number of imports, and the length of their
//!   names in bytes.
//! - The length of every string, followed by their contents. Only the end of the last one is padded.
//! - The [imports](Import): the type (in the highest byte) and the length of the name of every one of them,
//!   followed by the names. Only the end of the last one is padded. The names of a global and its field are
//!   separated by a dot. These are never copied to RAM.
//! - The functions. Every function comes after all of the functions that it contains, so the last one is
//!   the main function. Each one of them has:
//!   - Ten words: type of function, index of the name, line number, parameters and stack size, the
//!     length of every one of the following lists, and the index of the names in the last section.
//!   - The constants (a type and a value), [opcodes](OpCode), line numbers ([`OpCodeLine`]), upvalues, and
//!     the indexes of inner functions.
//! - The names of variables, if they have not been stripped. These are only used by error messages, and are
//!   never copied to RAM. There is a zero, the number of strings and their total length in bytes, and the
//!   strings as above. After that, there are the names of every function: the number of upvalues and local
//!   variables, the index of the name of every upvalue, and three words for every local variable: the index
//!   of its name and its register (in the highest byte), and the first and last opcode where it exists.

use alloc::vec::Vec;
use core::{fmt, mem, slice, str};

use issimo_gc::{metrics::MemoryError, Gc, GcVec};
use thiserror::Error;

use crate::{
    closure::{ProtoSlice, VariableNames},
    opcode::{OpCode, Operation, RCIndex},
    types::{
        FunctionRef, LineNumber, OpCodeLine, RegisterIndex, UpValueDescriptor, UpValueIndex,
        VarCount,
    },
    Context, FunctionPrototype, Integer, Number, String, Value,
};

#[cfg(target_endian = "big")]
compile_error!("bytecode can only be used on little endian systems");

/// The version of the bytecode format, only bytecode with the same version can be loaded.
pub const VERSION: u32 = 4;

const MAGIC: u32 = u32::from_le_bytes(*b"\x1bpLc");
const HEADER_WORDS: usize = 11;
const CRC_WORD: usize = 3;
const FUNCTION_WORDS: usize = 10;

const FUNCTION_CHUNK: u32 = 0;
const FUNCTION_EXPRESSION: u32 = 1;
const FUNCTION_NAMED: u32 = 2;

const CONSTANT_NIL: u32 = 0;
const CONSTANT_BOOLEAN: u32 = 1;
const CONSTANT_INTEGER: u32 = 2;
const CONSTANT_NUMBER: u32 = 3;
const CONSTANT_STRING: u32 = 4;

const IMPORT_GLOBAL: u32 = 0;
const IMPORT_MODULE: u32 = 1;

const UPVALUE_ENVIRONMENT: u32 = 0;
const UPVALUE_PARENT_LOCAL: u32 = 1;
const UPVALUE_OUTER: u32 = 2;

/// Include a bytecode file in the program, with the alignment that is required to use it in place.
///
/// This evaluates to a `&'static [u8]`. Like with [`include_bytes!`], the path is relative to the current
/// file. Use `concat!(env!("OUT_DIR"), "/main.luac")` for a file created by a build script.
#[macro_export]
macro_rules! include_bytecode {
    ($path:expr $(,)?) => {{
        #[repr(C, align(4))]
        struct Aligned<T: ?Sized>(T);

        static BYTECODE: &Aligned<[u8]> = &Aligned(*include_bytes!($path));
        &BYTECODE.0
    }};
}

#[derive(Debug, Copy, Clone, Error)]
pub enum BytecodeError {
    #[error("bytecode must be aligned to 4 bytes, use `include_bytecode!`")]
    Misaligned,
    #[error("not a bytecode file")]
    BadMagic,
    #[error("bytecode has version {0}, but version {VERSION} is required")]
    BadVersion(u32),
    #[error("bytecode is incomplete")]
    Truncated,
    #[error("bytecode is corrupted")]
    BadChecksum,
    #[error("bytecode is malformed: {0}")]
    Malformed(&'static str),
    #[error("invalid bytecode in function {function}, opcode {opcode}: {reason}")]
    BadOpCode {
        function: usize,
        opcode: usize,
        reason: &'static str,
    },
    #[error("not enough memory")]
    OutOfMemory(#[from] MemoryError),
}

/// Bytecode that has been verified, now or at some earlier time.
#[derive(Copy, Clone)]
pub struct Bytecode<'a> {
    chunk_name: usize,
    strings: Strings<'a>,
    string_bytes: u32,
    imports: Imports<'a>,
    function_count: usize,
    functions: &'a [u32],
    names: &'a [u32],
    size: usize,
}

impl<'a> Bytecode<'a> {
    /// Check that this is valid bytecode, which can be executed without causing any panic.
    ///
    /// The data may be longer than the actual bytecode, for example if it is an entire partition of the
    /// flash memory. This temporarily needs 4 bytes of memory for every function.
    pub fn verify(data: &'a [u8]) -> Result<Self, BytecodeError> {
        let (bytecode, words) = Self::parse(data)?;
        if checksum(words) != words[CRC_WORD] {
            return Err(BytecodeError::BadChecksum);
        }

        // Every string is inside of the contents, so this can't overflow.
        let mut sum = 0;
        for &len in bytecode.strings.lengths {
            sum += len as u64;
            if sum > bytecode.string_bytes as u64 {
                return Err(BytecodeError::Malformed("bad string length"));
            }
        }
        if bytecode.chunk_name >= bytecode.strings.lengths.len() {
            return Err(BytecodeError::Malformed("bad string index"));
        }
        bytecode.imports.verify()?;
        bytecode.verify_functions()?;
        Ok(bytecode)
    }

    /// Use bytecode that has already been verified, for example when it has been installed on the device.
    ///
    /// This only looks at the header, so it takes the same short time for any size. It still returns an error
    /// if there is no bytecode at all, or if it has a different version.
    ///
    /// If the bytecode has never been verified or has changed since then, this is not unsafe, but loading
    /// and running it can panic or never end.
    pub fn assume_verified(data: &'a [u8]) -> Result<Self, BytecodeError> {
        Ok(Self::parse(data)?.0)
    }

    /// Also returns all of the words that are a part of the bytecode.
    fn parse(data: &'a [u8]) -> Result<(Self, &'a [u32]), BytecodeError> {
        // SAFETY: every bit pattern is a valid `u32`.
        let (unaligned, words, _) = unsafe { data.align_to::<u32>() };
        if !unaligned.is_empty() {
            return Err(BytecodeError::Misaligned);
        }
        if words.first().is_some_and(|&magic| magic != MAGIC) {
            return Err(BytecodeError::BadMagic);
        }
        if let Some(&version) = words.get(1).filter(|&&version| version != VERSION) {
            return Err(BytecodeError::BadVersion(version));
        }
        let &[_, _, total, _, string_count, function_count, chunk_name, string_bytes, function_words, import_count, import_bytes] =
            Reader(words).array::<HEADER_WORDS>()?;
        let words = words
            .get(..total as usize)
            .ok_or(BytecodeError::Truncated)?;
        let mut reader = Reader(words);
        reader.array::<HEADER_WORDS>()?;
        let lengths = reader.take(string_count as usize)?;
        let contents = as_bytes(reader.take((string_bytes as usize).div_ceil(4))?);

        let imports = Imports {
            items: reader.take(import_count as usize)?,
            names: as_bytes(reader.take((import_bytes as usize).div_ceil(4))?),
        };

        let bytecode = Self {
            chunk_name: chunk_name as usize,
            imports,
            strings: Strings { lengths, contents },
            string_bytes,
            function_count: function_count as usize,
            functions: reader.take(function_words as usize)?,
            names: reader.0,
            size: mem::size_of_val(words),
        };
        Ok((bytecode, words))
    }

    /// The length of the bytecode in bytes.
    pub fn size(&self) -> usize {
        self.size
    }

    /// The name that has been given to the script when it was compiled.
    pub fn chunk_name(&self) -> &'a [u8] {
        self.strings.iter().nth(self.chunk_name).unwrap_or_default()
    }

    /// Everything that the script needs from its environment, without loading or running it.
    ///
    /// See [`Import`], and [`Lua::has_import`](crate::Lua::has_import) to check if it is available.
    pub fn imports(&self) -> impl Iterator<Item = Import<'a>> {
        self.imports.iter().flatten()
    }

    fn verify_functions(&self) -> Result<(), BytecodeError> {
        if self.function_count == 0 {
            return Err(BytecodeError::Malformed("no functions"));
        }
        // This also limits the memory used by `checked`.
        if self.function_count > self.functions.len() / FUNCTION_WORDS {
            return Err(BytecodeError::Truncated);
        }

        // The position of all functions that have already been verified
        let mut checked: Vec<u32> = try_vec(self.function_count)?;
        let mut reader = Reader(self.functions);
        for index in 0..self.function_count {
            let start = self.functions.len() - reader.0.len();
            let function = Function::read(&mut reader)?;
            let is_main = index == self.function_count - 1;
            function.verify(index, self.strings.lengths.len(), is_main, |inner| {
                let start = *checked.get(inner as usize)? as usize;
                Function::read(&mut Reader(&self.functions[start..])).ok()
            })?;
            checked.push(start as u32);
        }

        if reader.0.is_empty() {
            Ok(())
        } else {
            Err(BytecodeError::Malformed("unexpected data at the end"))
        }
    }
}

/// Something that a script uses, but does not define itself. The compiler finds this in the source code.
///
/// This is information to reject a script before running it, or to show what it uses. It is not a
/// protection: only what the firmware makes available decides what a script can do. The list does not contain:
///
/// - Anything with a name that is only known at runtime, like `require(name)` or `_G[name]`. The script then
///   imports the global `require` or `_G`.
/// - Methods of values that are not global, like `s:upper()`.
/// - Globals and fields that the script assigns itself.
/// - Optional things, where the script tests if they exist: `if set_led then`, `string.pack or other`, or
///   `pcall(require, "com.acme.display")`.
/// - The imports of other modules, they are in the bytecode of these modules. Use
///   [`Lua::missing_imports`](crate::Lua::missing_imports) to also check these.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Import<'a> {
    /// `require("com.acme.bme280")`
    Module(&'a str),
    /// A global like `print`, or one of its fields like `string.format`
    Global {
        name: &'a str,
        field: Option<&'a str>,
    },
}

impl fmt::Display for Import<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Import::Module(name) => write!(f, "module '{name}'"),
            Import::Global { name, field: None } => write!(f, "global '{name}'"),
            Import::Global {
                name,
                field: Some(field),
            } => write!(f, "global '{name}.{field}'"),
        }
    }
}

/// Something that is not available to a script, see [`Lua::missing_imports`](crate::Lua::missing_imports).
#[derive(Debug)]
pub struct MissingImport<'a> {
    pub import: Import<'a>,
    /// The name of the module that needs it, or `None` if it is the script itself.
    pub needed_by: Option<&'a str>,
    /// The reason why a module can't be used, if the firmware has found it.
    pub error: Option<BytecodeError>,
}

impl fmt::Display for MissingImport<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.import)?;
        if let Some(module) = self.needed_by {
            write!(f, ", needed by module '{module}'")?;
        }
        if let Some(error) = &self.error {
            write!(f, ": {error}")?;
        }
        Ok(())
    }
}

#[derive(Copy, Clone)]
struct Imports<'a> {
    items: &'a [u32],
    names: &'a [u8],
}

impl<'a> Imports<'a> {
    /// Contains `None` for everything that is not valid.
    fn iter(&self) -> impl Iterator<Item = Option<Import<'a>>> {
        let mut rest = self.names;
        self.items.iter().map(move |&item| {
            let (name, next) = rest.split_at_checked((item & 0xff_ffff) as usize)?;
            rest = next;
            let name = str::from_utf8(name).ok()?;
            match item >> 24 {
                IMPORT_MODULE => Some(Import::Module(name)),
                IMPORT_GLOBAL => Some(match name.split_once('.') {
                    Some((name, field)) => Import::Global {
                        name,
                        field: Some(field),
                    },
                    None => Import::Global { name, field: None },
                }),
                _ => None,
            }
        })
    }

    fn verify(&self) -> Result<(), BytecodeError> {
        if self.iter().all(|import| import.is_some()) {
            Ok(())
        } else {
            Err(BytecodeError::Malformed("bad import"))
        }
    }
}

impl Bytecode<'static> {
    /// Create the main function. This only allocates memory for the things that can't be used in place.
    pub(crate) fn load<'gc>(
        &self,
        ctx: Context<'gc>,
    ) -> Result<FunctionPrototype<'gc>, MemoryError> {
        // Garbage can't be collected until this returns, so it is fine to keep pointers inside of a `Vec`.
        let mut strings: Vec<String<'gc>> = try_vec(self.strings.lengths.len())?;
        for s in self.strings.iter() {
            ctx.ensure_headroom()?;
            strings.push(ctx.interned_strings().intern_flash(&ctx, s));
        }
        let string = |i: u32| strings[i as usize];

        // Not verified if this is wrong, see `Bytecode::assume_verified`.
        assert!(self.function_count <= self.functions.len() / FUNCTION_WORDS);
        let mut prototypes: Vec<Gc<'gc, FunctionPrototype<'gc>>> = try_vec(self.function_count)?;
        let mut reader = Reader(self.functions);
        loop {
            let function = Function::read(&mut reader).expect("bytecode has been verified");
            let constants = function.constants.iter().map(|&[kind, value]| match kind {
                CONSTANT_BOOLEAN => Value::Boolean(value != 0),
                CONSTANT_INTEGER => Value::Integer(value as Integer),
                CONSTANT_NUMBER => Value::Number(Number::from_bits(value)),
                CONSTANT_STRING => Value::String(string(value)),
                _ => Value::Nil,
            });
            let upvalues = function
                .upvalues
                .iter()
                .map(|&word| read_upvalue(word).expect("bytecode has been verified"));
            let inner = function.functions.iter().map(|&i| prototypes[i as usize]);

            let prototype = FunctionPrototype {
                chunk_name: strings[self.chunk_name],
                reference: match function.kind {
                    FUNCTION_NAMED => {
                        FunctionRef::Named(string(function.name), LineNumber(function.line))
                    }
                    FUNCTION_EXPRESSION => FunctionRef::Expression(LineNumber(function.line)),
                    _ => FunctionRef::Chunk,
                },
                fixed_params: function.fixed_params,
                has_varargs: function.has_varargs,
                stack_size: function.stack_size,
                constants: try_gc_vec(ctx, constants)?,
                opcodes: ProtoSlice::Static(function.opcodes),
                opcode_line_numbers: ProtoSlice::Static(function.lines),
                upvalues: try_gc_vec(ctx, upvalues)?,
                prototypes: try_gc_vec(ctx, inner)?,
                names: if function.names == 0 {
                    VariableNames::None
                } else {
                    VariableNames::Static(StaticNames {
                        section: self.names,
                        index: function.names,
                    })
                },
            };
            if reader.0.is_empty() {
                return Ok(prototype);
            }
            ctx.ensure_headroom()?;
            prototypes.push(Gc::new(&ctx, prototype));
        }
    }
}

fn try_vec<T>(capacity: usize) -> Result<Vec<T>, MemoryError> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(capacity)?;
    Ok(vec)
}

fn try_gc_vec<'gc, T: Copy>(
    ctx: Context<'gc>,
    values: impl ExactSizeIterator<Item = T>,
) -> Result<GcVec<'gc, T>, MemoryError> {
    let mut vec = GcVec::new();
    if values.len() != 0 {
        vec.try_set_capacity(&ctx, values.len())?;
        for value in values {
            vec.push(&ctx, value);
        }
    }
    Ok(vec)
}

/// The names of the variables of a function. Nothing in here has to be valid, as this does not change what
/// the code does. Everything that is wrong is the same as a missing name.
#[derive(Debug, Copy, Clone)]
pub struct StaticNames {
    section: &'static [u32],
    index: u32,
}

impl StaticNames {
    fn string(&self, index: u32) -> Option<&'static [u8]> {
        let &[_, count, bytes, ref rest @ ..] = self.section else {
            return None;
        };
        let (lengths, rest) = rest.split_at_checked(count as usize)?;
        let contents = as_bytes(rest).get(..bytes as usize)?;
        let mut start = 0usize;
        for (i, &len) in lengths.iter().enumerate() {
            let end = start.checked_add(len as usize)?;
            if i == index as usize {
                return contents.get(start..end);
            }
            start = end;
        }
        None
    }

    /// The words for upvalues and for local variables
    fn parts(&self) -> Option<(&'static [u32], &'static [u32])> {
        let &[upvalues, locals, ref rest @ ..] = self.section.get(self.index as usize..)? else {
            return None;
        };
        let (upvalues, rest) = rest.split_at_checked(upvalues as usize)?;
        Some((upvalues, rest.get(..(locals as usize).checked_mul(3)?)?))
    }

    pub(crate) fn upvalue(&self, index: UpValueIndex) -> Option<&'static [u8]> {
        let (upvalues, _) = self.parts()?;
        self.string(*upvalues.get(index.0 as usize)?)
    }

    pub(crate) fn local(&self, register: RegisterIndex, opcode: usize) -> Option<&'static [u8]> {
        let (_, locals) = self.parts()?;
        let word = locals.rchunks_exact(3).find_map(|local| {
            let is_active = local[0] >> 24 == register.0 as u32
                && (local[1] as usize..local[2] as usize).contains(&opcode);
            is_active.then_some(local[0])
        })?;
        self.string(word & 0xff_ffff)
    }
}

struct Reader<'a>(&'a [u32]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u32], BytecodeError> {
        let (words, rest) = self
            .0
            .split_at_checked(len)
            .ok_or(BytecodeError::Truncated)?;
        self.0 = rest;
        Ok(words)
    }

    fn array<const N: usize>(&mut self) -> Result<&'a [u32; N], BytecodeError> {
        let (words, rest) = self.0.split_first_chunk().ok_or(BytecodeError::Truncated)?;
        self.0 = rest;
        Ok(words)
    }

    fn pairs(&mut self, len: usize) -> Result<&'a [[u32; 2]], BytecodeError> {
        let words = self.take(len.checked_mul(2).ok_or(BytecodeError::Truncated)?)?;
        // SAFETY: an array has the same layout as its elements, and there are `len * 2` of them.
        Ok(unsafe { slice::from_raw_parts(words.as_ptr().cast(), len) })
    }
}

fn as_bytes(words: &[u32]) -> &[u8] {
    // SAFETY: bytes don't have to be aligned, and all bytes of an integer are initialized.
    unsafe { slice::from_raw_parts(words.as_ptr().cast(), mem::size_of_val(words)) }
}

fn as_opcodes(words: &[u32]) -> &[OpCode] {
    // SAFETY: `OpCode` is a transparent wrapper of `u32`, and any value is allowed.
    unsafe { slice::from_raw_parts(words.as_ptr().cast(), words.len()) }
}

fn as_lines(words: &[[u32; 2]]) -> &[OpCodeLine] {
    const _: () = assert!(
        mem::size_of::<OpCodeLine>() == 8
            && mem::align_of::<OpCodeLine>() == mem::align_of::<u32>()
    );
    // SAFETY: `OpCodeLine` is `repr(C)`, and contains two `u32` values without any restriction.
    unsafe { slice::from_raw_parts(words.as_ptr().cast(), words.len()) }
}

/// The CRC-32 of everything, except for the word that contains it.
fn checksum(words: &[u32]) -> u32 {
    const TABLE: [u32; 16] = {
        let mut table = [0; 16];
        let mut i = 0;
        while i < 16 {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 4 {
                crc = (crc >> 1) ^ ((crc & 1) * 0xedb8_8320);
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    };

    let mut crc = !0;
    for (i, &word) in words.iter().enumerate() {
        if i != CRC_WORD {
            crc ^= word;
            for _ in 0..8 {
                crc = (crc >> 4) ^ TABLE[(crc & 0xf) as usize];
            }
        }
    }
    !crc
}

/// The sum of all lengths must not be larger than the contents.
#[derive(Copy, Clone)]
struct Strings<'a> {
    lengths: &'a [u32],
    contents: &'a [u8],
}

impl<'a> Strings<'a> {
    fn iter(&self) -> impl Iterator<Item = &'a [u8]> {
        let mut rest = self.contents;
        self.lengths.iter().map(move |&len| {
            let s;
            (s, rest) = rest.split_at(len as usize);
            s
        })
    }
}

fn read_upvalue(word: u32) -> Option<UpValueDescriptor> {
    let index = u8::try_from(word >> 8).ok()?;
    match word & 0xff {
        UPVALUE_ENVIRONMENT if index == 0 => Some(UpValueDescriptor::Environment),
        UPVALUE_PARENT_LOCAL => Some(UpValueDescriptor::ParentLocal(RegisterIndex(index))),
        UPVALUE_OUTER => Some(UpValueDescriptor::Outer(UpValueIndex(index))),
        _ => None,
    }
}

struct Function<'a> {
    kind: u32,
    name: u32,
    line: u32,
    fixed_params: u8,
    has_varargs: bool,
    stack_size: u16,
    constants: &'a [[u32; 2]],
    opcodes: &'a [OpCode],
    lines: &'a [OpCodeLine],
    upvalues: &'a [u32],
    functions: &'a [u32],
    names: u32,
}

impl<'a> Function<'a> {
    fn read(reader: &mut Reader<'a>) -> Result<Self, BytecodeError> {
        let &[kind, name, line, params, constants, opcodes, lines, upvalues, functions, names] =
            reader.array::<FUNCTION_WORDS>()?;
        let [fixed_params, has_varargs, stack_low, stack_high] = params.to_le_bytes();
        Ok(Self {
            kind,
            name,
            line,
            fixed_params,
            has_varargs: has_varargs != 0,
            stack_size: u16::from_le_bytes([stack_low, stack_high]),
            constants: reader.pairs(constants as usize)?,
            opcodes: as_opcodes(reader.take(opcodes as usize)?),
            lines: as_lines(reader.pairs(lines as usize)?),
            upvalues: reader.take(upvalues as usize)?,
            functions: reader.take(functions as usize)?,
            names,
        })
    }

    fn verify(
        &self,
        index: usize,
        string_count: usize,
        is_main: bool,
        get_inner: impl Fn(u32) -> Option<Function<'a>>,
    ) -> Result<(), BytecodeError> {
        let check = |is_valid: bool, reason| {
            if is_valid {
                Ok(())
            } else {
                Err(BytecodeError::Malformed(reason))
            }
        };

        let is_string = |i: u32| (i as usize) < string_count;
        check(
            match self.kind {
                FUNCTION_CHUNK | FUNCTION_EXPRESSION => true,
                FUNCTION_NAMED => is_string(self.name),
                _ => false,
            },
            "bad type of function",
        )?;
        check(
            self.stack_size <= 256 && self.fixed_params as u16 <= self.stack_size,
            "bad stack size",
        )?;
        check(
            self.constants.iter().all(|&[kind, value]| match kind {
                CONSTANT_NIL | CONSTANT_BOOLEAN | CONSTANT_INTEGER | CONSTANT_NUMBER => true,
                CONSTANT_STRING => is_string(value),
                _ => false,
            }),
            "bad constant",
        )?;

        // The line of any opcode is found with a binary search, and the first one must have a line.
        check(
            self.lines.first().is_none_or(|line| line.opcode == 0)
                && self.lines.windows(2).all(|l| l[0].opcode < l[1].opcode),
            "bad line numbers",
        )?;

        // Only the main function is not created by another function, so it is the only one that gets the
        // environment, and it can't get anything else.
        check(
            self.upvalues.len() <= if is_main { 1 } else { 256 }
                && self.upvalues.iter().all(|&word| {
                    read_upvalue(word)
                        .is_some_and(|u| is_main == matches!(u, UpValueDescriptor::Environment))
                }),
            "bad upvalue",
        )?;

        check(self.functions.len() <= 256, "too many inner functions")?;
        for &inner in self.functions {
            let inner = get_inner(inner).ok_or(BytecodeError::Malformed("bad inner function"))?;
            check(
                inner.upvalues.iter().all(|&word| match read_upvalue(word) {
                    Some(UpValueDescriptor::ParentLocal(r)) => (r.0 as u16) < self.stack_size,
                    Some(UpValueDescriptor::Outer(i)) => (i.0 as usize) < self.upvalues.len(),
                    _ => false,
                }),
                "bad upvalue of inner function",
            )?;
        }

        if self.opcodes.is_empty() {
            return Err(BytecodeError::Malformed("empty function"));
        }
        for opcode in 0..self.opcodes.len() {
            self.verify_opcode(opcode)
                .map_err(|reason| BytecodeError::BadOpCode {
                    function: index,
                    opcode,
                    reason,
                })?;
        }
        Ok(())
    }

    /// Check a single opcode, and which opcodes can be executed after it.
    ///
    /// Some operations produce or use a variable number of values, which are at the top of the stack. In
    /// between of them the stack does not have its normal size, so registers can't be accessed. Therefore
    /// the opcode after the one which produces them must be the one that uses them, and it must not be
    /// possible to get there in any other way.
    fn verify_opcode(&self, index: usize) -> Result<(), &'static str> {
        let check = |is_valid: bool, reason| if is_valid { Ok(()) } else { Err(reason) };

        let registers = |first: RegisterIndex, count: usize| {
            check(
                first.0 as usize + count <= self.stack_size as usize,
                "register out of bounds",
            )
        };
        let register = |r| registers(r, 1);
        let constant = |i: usize| check(i < self.constants.len(), "constant out of bounds");
        let rc = |index| match index {
            RCIndex::Register(r) => register(r),
            RCIndex::Constant(c) => constant(c.0 as usize),
        };
        let upvalue = |i: UpValueIndex| {
            check(
                (i.0 as usize) < self.upvalues.len(),
                "upvalue out of bounds",
            )
        };
        // Any opcode that can be executed next, other than the following one. The offset is relative to the
        // following one.
        let target = |offset: i16| {
            let opcode = (index + 1)
                .checked_add_signed(offset as isize)
                .and_then(|i| self.opcodes.get(i))
                .ok_or("jump out of bounds")?;
            check(
                opcode.try_decode().and_then(uses_variable).is_none(),
                "jump to an opcode that uses variable values",
            )
        };

        let op = self.opcodes[index]
            .try_decode()
            .ok_or("unknown operation")?;
        // The register of the first value, if this produces a variable number of them
        let mut variable = None;
        // Whether the following opcode can be executed after this one
        let mut has_next = true;

        match op {
            Operation::Move { dest, source }
            | Operation::Length { dest, source }
            | Operation::Not { dest, source }
            | Operation::Minus { dest, source }
            | Operation::BitNot { dest, source } => {
                register(dest)?;
                register(source)?;
            }
            Operation::LoadConstant { dest, constant: c } => {
                register(dest)?;
                constant(c.0 as usize)?;
            }
            Operation::LoadBool {
                dest, skip_next, ..
            } => {
                register(dest)?;
                if skip_next {
                    target(1)?;
                    has_next = false;
                }
            }
            Operation::LoadNil { dest, count } => registers(dest, count as usize)?,
            Operation::NewTable { dest, .. } => register(dest)?,
            Operation::GetTable { dest, table, key } => {
                register(dest)?;
                register(table)?;
                rc(key)?;
            }
            Operation::SetTable { table, key, value } => {
                register(table)?;
                rc(key)?;
                rc(value)?;
            }
            Operation::GetUpTable { dest, table, key } => {
                register(dest)?;
                upvalue(table)?;
                rc(key)?;
            }
            Operation::SetUpTable { table, key, value } => {
                upvalue(table)?;
                rc(key)?;
                rc(value)?;
            }
            Operation::SetList { base, count } => {
                registers(base, 2 + count.to_constant().unwrap_or(0) as usize)?
            }
            Operation::Call {
                func,
                args,
                returns,
            } => {
                registers(func, 1 + args.to_constant().unwrap_or(0) as usize)?;
                if returns.is_variable() {
                    variable = Some(func);
                }
            }
            Operation::TailCall { func, args } => {
                registers(func, 1 + args.to_constant().unwrap_or(0) as usize)?;
                has_next = false;
            }
            Operation::Return { start, count } => {
                registers(start, count.to_constant().unwrap_or(0) as usize)?;
                has_next = false;
            }
            Operation::VarArgs { dest, count } => {
                registers(dest, count.to_constant().unwrap_or(0) as usize)?;
                if count.is_variable() {
                    variable = Some(dest);
                }
            }
            Operation::Jump { offset, .. } => {
                target(offset)?;
                has_next = false;
            }
            Operation::Test { value, .. } => {
                register(value)?;
                target(1)?;
            }
            Operation::TestSet { dest, value, .. } => {
                register(dest)?;
                register(value)?;
                target(1)?;
            }
            Operation::Closure { dest, proto } => {
                register(dest)?;
                check(
                    (proto.0 as usize) < self.functions.len(),
                    "inner function out of bounds",
                )?;
            }
            Operation::NumericForPrep { base, jump } => {
                registers(base, 4)?;
                target(jump)?;
            }
            Operation::NumericForLoop { base, jump } => {
                registers(base, 4)?;
                target(jump)?;
            }
            Operation::MarkClose { value, name } => {
                register(value)?;
                constant(name.0 as usize)?;
            }
            Operation::GenericForCall { base, var_count } => {
                registers(base, 4)?;
                check(
                    VarCount::try_constant(var_count).is_some(),
                    "too many variables",
                )?;
            }
            Operation::GenericForLoop { base, jump } => {
                registers(base, 3)?;
                target(jump)?;
            }
            Operation::Method { base, table, key } => {
                registers(base, 2)?;
                register(table)?;
                rc(key)?;
            }
            Operation::Concat {
                dest,
                source,
                count,
            } => {
                register(dest)?;
                registers(source, count as usize)?;
            }
            Operation::GetUpValue { dest, source } => {
                register(dest)?;
                upvalue(source)?;
            }
            Operation::SetUpValue { dest, source } => {
                upvalue(dest)?;
                register(source)?;
            }
            Operation::Eq { left, right, .. }
            | Operation::Less { left, right, .. }
            | Operation::LessEq { left, right, .. } => {
                rc(left)?;
                rc(right)?;
                target(1)?;
            }
            Operation::Add { dest, left, right }
            | Operation::Sub { dest, left, right }
            | Operation::Mul { dest, left, right }
            | Operation::Div { dest, left, right }
            | Operation::IDiv { dest, left, right }
            | Operation::Mod { dest, left, right }
            | Operation::Pow { dest, left, right }
            | Operation::BitAnd { dest, left, right }
            | Operation::BitOr { dest, left, right }
            | Operation::BitXor { dest, left, right }
            | Operation::ShiftLeft { dest, left, right }
            | Operation::ShiftRight { dest, left, right } => {
                register(dest)?;
                rc(left)?;
                rc(right)?;
            }
        }

        const NO_VALUES: &str = "there are no variable values to use";
        if index == 0 && uses_variable(op).is_some() {
            return Err(NO_VALUES);
        }
        if has_next {
            let next = self
                .opcodes
                .get(index + 1)
                .ok_or("function does not end with a return")?;
            match (variable, next.try_decode().and_then(uses_variable)) {
                (None, None) => {}
                (Some(first), Some(lowest)) => check(
                    lowest <= first.0 as usize,
                    "variable values are overwritten",
                )?,
                (Some(_), None) => return Err("variable values are not used"),
                (None, Some(_)) => return Err(NO_VALUES),
            }
        }
        Ok(())
    }
}

/// If this operation uses a variable number of values, returns the lowest register where they can start.
fn uses_variable(op: Operation) -> Option<usize> {
    let (count, lowest) = match op {
        Operation::SetList { base, count } => (count, base.0 as usize + 2),
        Operation::Call { func, args, .. } | Operation::TailCall { func, args } => {
            (args, func.0 as usize + 1)
        }
        Operation::Return { start, count } => (count, start.0 as usize),
        _ => return None,
    };
    count.is_variable().then_some(lowest)
}

#[cfg(feature = "compiler")]
pub use self::write::{compile, write, CompileOptions};

#[cfg(feature = "compiler")]
mod write {
    use alloc::{rc::Rc, vec};

    use super::*;
    use crate::Constant;
    use crate::{
        compiler::{
            compile_chunk, interning::BasicInterner, parse_chunk, CompiledPrototype, HashMap,
        },
        lua::DEFAULT_MAX_NESTING,
        CompilerError,
    };

    #[derive(Debug, Copy, Clone)]
    pub struct CompileOptions<'a> {
        /// The name of the script.
        pub name: &'a str,
        /// Don't include line numbers and the names of local variables. This makes the bytecode smaller, but it does not change how much RAM
        /// is required.
        pub strip: bool,
        /// See [`Lua::set_max_nesting`](crate::Lua::set_max_nesting). This only depends on the native stack
        /// that is available to the compiler, and not on the system which runs the bytecode.
        pub max_nesting: usize,
    }

    impl Default for CompileOptions<'_> {
        fn default() -> Self {
            Self {
                name: "<anonymous>",
                strip: false,
                max_nesting: DEFAULT_MAX_NESTING,
            }
        }
    }

    /// Compile a script to bytecode.
    ///
    /// This does not need any [`Lua`](crate::Lua) instance. It is easier to use the `issimo-luac` crate inside
    /// of a build script.
    pub fn compile(source: &[u8], options: CompileOptions) -> Result<Vec<u8>, CompilerError> {
        let mut interner = BasicInterner::default();
        let chunk = parse_chunk(source, &mut interner, options.max_nesting)?;
        let prototype = compile_chunk(&chunk, &mut interner)?;
        Ok(write(&prototype, options.name, options.strip))
    }

    /// Convert a function that has already been compiled to bytecode.
    pub fn write<S: AsRef<[u8]>>(
        prototype: &CompiledPrototype<S>,
        name: &str,
        strip: bool,
    ) -> Vec<u8> {
        let mut writer = Writer::default();
        let chunk_name = writer.string(name.as_bytes());
        writer.function(prototype, strip);
        let (import_items, mut import_names) = imports::find(prototype);
        let import_bytes = import_names.len();
        import_names.resize(import_bytes.next_multiple_of(4), 0);

        let string_bytes = writer.contents.len();
        writer.contents.resize(string_bytes.next_multiple_of(4), 0);
        let contents = writer
            .contents
            .chunks_exact(4)
            .map(|word| u32::from_le_bytes(word.try_into().unwrap()));

        let mut words = vec![0; HEADER_WORDS];
        words.extend(&writer.lengths);
        words.extend(contents);
        words.extend(&import_items);
        words.extend(
            (import_names.chunks_exact(4)).map(|word| u32::from_le_bytes(word.try_into().unwrap())),
        );
        if !strip {
            // The position of the names is only known now
            let start = 3 + writer.names.lengths.len() + writer.names.contents.len().div_ceil(4);
            for &position in &writer.name_positions {
                writer.functions[position] += start as u32;
            }
        }
        words.extend(&writer.functions);
        if !strip {
            let names = &mut writer.names;
            let names_bytes = names.contents.len() as u32;
            names
                .contents
                .resize((names_bytes as usize).next_multiple_of(4), 0);
            words.extend([0, names.lengths.len() as u32, names_bytes]);
            words.extend(&names.lengths);
            words.extend(
                (names.contents.chunks_exact(4))
                    .map(|word| u32::from_le_bytes(word.try_into().unwrap())),
            );
            words.extend(&names.functions);
        }
        let total = u32::try_from(words.len()).expect("bytecode is too large");
        words[..HEADER_WORDS].copy_from_slice(&[
            MAGIC,
            VERSION,
            total,
            0,
            writer.lengths.len() as u32,
            writer.function_count,
            chunk_name,
            string_bytes as u32,
            writer.functions.len() as u32,
            import_items.len() as u32,
            import_bytes as u32,
        ]);
        words[CRC_WORD] = checksum(&words);
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    /// Update the checksum after changing the bytecode, only useful for testing.
    #[doc(hidden)]
    pub fn update_checksum(words: &mut [u32]) {
        words[CRC_WORD] = checksum(words);
    }

    #[derive(Default)]
    struct Writer {
        strings: HashMap<Rc<[u8]>, u32>,
        lengths: Vec<u32>,
        contents: Vec<u8>,
        function_count: u32,
        functions: Vec<u32>,
        /// Uses the same format for strings
        names: Names,
        /// All indexes in `functions` that contain a position in `names.functions`
        name_positions: Vec<usize>,
    }

    #[derive(Default)]
    struct Names {
        strings: HashMap<Rc<[u8]>, u32>,
        lengths: Vec<u32>,
        contents: Vec<u8>,
        functions: Vec<u32>,
    }

    impl Names {
        fn string(&mut self, s: &[u8]) -> u32 {
            if let Some(&index) = self.strings.get(s) {
                return index;
            }
            let index = self.lengths.len() as u32;
            assert!(index < 1 << 24, "too many names");
            self.strings.insert(s.into(), index);
            self.lengths.push(s.len() as u32);
            self.contents.extend(s);
            index
        }
    }

    impl Writer {
        fn string(&mut self, s: &[u8]) -> u32 {
            if let Some(&index) = self.strings.get(s) {
                return index;
            }
            let index = self.lengths.len() as u32;
            self.strings.insert(s.into(), index);
            self.lengths.push(s.len() as u32);
            self.contents.extend(s);
            index
        }

        /// Returns the index of this function.
        fn function<S: AsRef<[u8]>>(
            &mut self,
            prototype: &CompiledPrototype<S>,
            strip: bool,
        ) -> u32 {
            let inner: Vec<u32> = prototype
                .prototypes
                .iter()
                .map(|p| self.function(p, strip))
                .collect();

            let (kind, name, line) = match &prototype.reference {
                FunctionRef::Chunk => (FUNCTION_CHUNK, 0, 0),
                FunctionRef::Expression(line) => (FUNCTION_EXPRESSION, 0, line.0),
                FunctionRef::Named(name, line) => {
                    (FUNCTION_NAMED, self.string(name.as_ref()), line.0)
                }
            };
            let lines: &[OpCodeLine] = if strip {
                &[]
            } else {
                &prototype.opcode_line_numbers
            };
            let [stack_low, stack_high] = prototype.stack_size.to_le_bytes();
            let params = [
                prototype.fixed_params,
                prototype.has_varargs as u8,
                stack_low,
                stack_high,
            ];

            self.functions.extend([
                kind,
                name,
                line,
                u32::from_le_bytes(params),
                prototype.constants.len() as u32,
                prototype.opcodes.len() as u32,
                lines.len() as u32,
                prototype.upvalues.len() as u32,
                inner.len() as u32,
                self.names.functions.len() as u32,
            ]);
            if strip {
                *self.functions.last_mut().unwrap() = 0;
            } else {
                self.name_positions.push(self.functions.len() - 1);
                self.names.functions.extend([
                    prototype.upvalue_names.len() as u32,
                    prototype.locals.len() as u32,
                ]);
                for name in &prototype.upvalue_names {
                    let name = self.names.string(name.as_ref());
                    self.names.functions.push(name);
                }
                for local in &prototype.locals {
                    let name = self.names.string(local.name.as_ref());
                    self.names.functions.extend([
                        name | (local.register.0 as u32) << 24,
                        local.start,
                        local.end,
                    ]);
                }
            }
            for constant in &prototype.constants {
                let constant = match constant {
                    Constant::Nil => [CONSTANT_NIL, 0],
                    Constant::Boolean(b) => [CONSTANT_BOOLEAN, *b as u32],
                    Constant::Integer(i) => [CONSTANT_INTEGER, *i as u32],
                    Constant::Number(n) => [CONSTANT_NUMBER, n.to_bits()],
                    Constant::String(s) => [CONSTANT_STRING, self.string(s.as_ref())],
                };
                self.functions.extend(constant);
            }
            self.functions
                .extend(prototype.opcodes.iter().map(|op| op.into_raw()));
            self.functions
                .extend(lines.iter().flat_map(|l| [l.opcode, l.line_number.0]));
            self.functions
                .extend(prototype.upvalues.iter().map(|upvalue| match upvalue {
                    UpValueDescriptor::Environment => UPVALUE_ENVIRONMENT,
                    UpValueDescriptor::ParentLocal(r) => UPVALUE_PARENT_LOCAL | (r.0 as u32) << 8,
                    UpValueDescriptor::Outer(i) => UPVALUE_OUTER | (i.0 as u32) << 8,
                }));
            self.functions.extend(inner);

            self.function_count += 1;
            self.function_count - 1
        }
    }
}

#[cfg(feature = "compiler")]
mod imports;

#[cfg(feature = "compiler")]
#[doc(hidden)]
pub use self::write::update_checksum;
