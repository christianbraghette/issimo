use core::{
    fmt,
    hash::{Hash, Hasher},
    ops::Deref,
};

use issimo_gc::{lock::Lock, metrics::MemoryError, Collect, Gc, GcVec, Mutation, Tail};
use thiserror::Error;

use crate::{
    bytecode::{Bytecode, BytecodeError, StaticNames},
    opcode::OpCode,
    thread::OpenUpValue,
    types::{
        FunctionRef, LocalVariable, OpCodeLine, RegisterIndex, UpValueDescriptor, UpValueIndex,
    },
    Constant, Context, String, Table, Value,
};
#[cfg(feature = "compiler")]
use crate::{
    compiler::{self, CompiledPrototype},
    string_utils::estimate_tokens,
};

// Note: These errors must not have #[error(transparent)] so that
// anyhow::Error::root_cause and downcasting work as expected by the
// interpreter. (Even though that gives slightly cleaner error messages).
#[cfg(feature = "compiler")]
#[derive(Debug, Error)]
pub enum CompilerError {
    #[error("parse error")]
    Parsing(#[from] compiler::ParseError),
    #[error("compile error")]
    Compilation(#[from] compiler::CompileError),
    #[error("not enough memory")]
    OutOfMemory(#[from] MemoryError),
}

/// The maximum memory required to compile a chunk, for every token of source code. The measured values
/// are between 18 and 40 words, depending on the code.
#[cfg(feature = "compiler")]
const COMPILER_MEMORY_PER_TOKEN: usize = 42 * core::mem::size_of::<usize>();
#[cfg(feature = "compiler")]
const COMPILER_MEMORY_BASE: usize = 1024;

/// A part of a function which never changes. It is either stored in the garbage collected heap, or used
/// directly from flash memory.
#[derive(Debug, Collect)]
#[collect(no_drop)]
pub enum ProtoSlice<'gc, T: Copy + 'static> {
    Heap(GcVec<'gc, T>),
    Static(&'static [T]),
}

impl<'gc, T: Copy> Deref for ProtoSlice<'gc, T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        match self {
            Self::Heap(vec) => vec,
            Self::Static(slice) => slice,
        }
    }
}

/// The names of local variables and upvalues, which are only used by error messages.
#[derive(Debug, Copy, Clone, Collect)]
#[collect(no_drop)]
pub enum VariableNames<'gc> {
    /// They have been stripped.
    None,
    Heap(Gc<'gc, HeapNames<'gc>>),
    Static(#[collect(require_static)] StaticNames),
}

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub struct HeapNames<'gc> {
    pub locals: GcVec<'gc, LocalVariable<String<'gc>>>,
    pub upvalues: GcVec<'gc, String<'gc>>,
}

impl<'gc> VariableNames<'gc> {
    /// The local variable that is stored in a register when executing the given opcode.
    pub fn local(&self, register: RegisterIndex, opcode: usize) -> Option<&'gc [u8]> {
        match self {
            Self::None => None,
            Self::Heap(names) => Gc::as_ref(*names)
                .locals
                .iter()
                .rev()
                .find(|l| {
                    l.register == register && (l.start as usize..l.end as usize).contains(&opcode)
                })
                .map(|l| l.name.as_bytes()),
            Self::Static(names) => names.local(register, opcode),
        }
    }

    pub fn upvalue(&self, index: UpValueIndex) -> Option<&'gc [u8]> {
        match self {
            Self::None => None,
            Self::Heap(names) => Gc::as_ref(*names)
                .upvalues
                .get(index.0 as usize)
                .map(|name| name.as_bytes()),
            Self::Static(names) => names.upvalue(index),
        }
    }
}

/// A compiled Lua function.
///
/// In Lua jargon, a "prototype" is only executable code, it has none of its "upvalues" set and
/// cannot be called directly.
///
/// If a prototype has only an single (optional) `_ENV` upvalue, then it can be turned into an
/// executable `Closure` by binding it with its environment with [`Closure::new`].
#[derive(Debug, Collect)]
#[collect(no_drop)]
pub struct FunctionPrototype<'gc> {
    pub chunk_name: String<'gc>,
    pub reference: FunctionRef<String<'gc>>,
    pub fixed_params: u8,
    pub has_varargs: bool,
    pub stack_size: u16,
    pub constants: GcVec<'gc, Constant<String<'gc>>>,
    pub opcodes: ProtoSlice<'gc, OpCode>,
    pub opcode_line_numbers: ProtoSlice<'gc, OpCodeLine>,
    pub upvalues: GcVec<'gc, UpValueDescriptor>,
    pub prototypes: GcVec<'gc, Gc<'gc, FunctionPrototype<'gc>>>,
    pub names: VariableNames<'gc>,
}

impl<'gc> FunctionPrototype<'gc> {
    /// Returns the main function, only allocating memory for the parts that can't be used in place.
    pub fn from_bytecode(
        ctx: Context<'gc>,
        bytecode: &Bytecode<'static>,
    ) -> Result<Self, MemoryError> {
        bytecode.load(ctx)
    }
}

#[cfg(feature = "compiler")]
impl<'gc> FunctionPrototype<'gc> {
    pub fn from_compiled(
        mc: &Mutation<'gc>,
        chunk_name: String<'gc>,
        compiled_function: &CompiledPrototype<String<'gc>>,
    ) -> Self {
        Self::from_compiled_map_strings(mc, chunk_name, compiled_function, |s| *s)
    }

    pub fn from_compiled_map_strings<S>(
        mc: &Mutation<'gc>,
        chunk_name: String<'gc>,
        compiled_function: &CompiledPrototype<S>,
        map_string: impl Fn(&S) -> String<'gc>,
    ) -> Self {
        fn new<'gc, S>(
            mc: &Mutation<'gc>,
            chunk_name: String<'gc>,
            compiled_function: &CompiledPrototype<S>,
            map_string: impl Fn(&S) -> String<'gc> + Copy,
        ) -> FunctionPrototype<'gc> {
            let cf = compiled_function;
            let constants = GcVec::from_iter(
                mc,
                cf.constants
                    .iter()
                    .map(|c| c.as_string_ref().map_string(map_string)),
            );
            let prototypes = GcVec::from_iter(
                mc,
                cf.prototypes
                    .iter()
                    .map(|cf| Gc::new(mc, new(mc, chunk_name, cf, map_string))),
            );

            FunctionPrototype {
                chunk_name,
                reference: compiled_function
                    .reference
                    .as_string_ref()
                    .map_strings(map_string),
                fixed_params: compiled_function.fixed_params,
                has_varargs: compiled_function.has_varargs,
                stack_size: compiled_function.stack_size,
                constants,
                opcodes: ProtoSlice::Heap(GcVec::from_slice(mc, &cf.opcodes)),
                opcode_line_numbers: ProtoSlice::Heap(GcVec::from_slice(
                    mc,
                    &cf.opcode_line_numbers,
                )),
                upvalues: GcVec::from_slice(mc, &cf.upvalues),
                prototypes,
                names: VariableNames::Heap(Gc::new(
                    mc,
                    HeapNames {
                        locals: GcVec::from_iter(
                            mc,
                            cf.locals.iter().map(|l| LocalVariable {
                                name: map_string(&l.name),
                                register: l.register,
                                start: l.start,
                                end: l.end,
                            }),
                        ),
                        upvalues: GcVec::from_iter(mc, cf.upvalue_names.iter().map(map_string)),
                    },
                )),
            }
        }

        new(mc, chunk_name, compiled_function, &map_string)
    }

    pub fn compile(
        ctx: Context<'gc>,
        source_name: &str,
        source: &[u8],
    ) -> Result<FunctionPrototype<'gc>, CompilerError> {
        #[derive(Copy, Clone)]
        struct Interner<'gc>(Context<'gc>);

        impl<'gc> compiler::StringInterner for Interner<'gc> {
            type String = String<'gc>;

            fn intern(&mut self, s: &[u8]) -> Self::String {
                self.0.intern(s)
            }
        }

        // Individual allocations can't fail inside of the compiler, so check beforehand if there is
        // enough memory for everything.
        ctx.probe_memory(
            estimate_tokens(source)
                .saturating_mul(COMPILER_MEMORY_PER_TOKEN)
                .saturating_add(COMPILER_MEMORY_BASE),
        )?;

        let interner = Interner(ctx);

        let compiled_function = {
            // Drop the syntax tree as soon as possible, to limit the peak memory usage.
            let chunk = compiler::parse_chunk(source, interner, ctx.max_nesting())?;
            compiler::compile_chunk(&chunk, interner)?
        };

        Ok(FunctionPrototype::from_compiled(
            &ctx,
            ctx.intern(source_name.as_bytes()),
            &compiled_function,
        ))
    }
}

#[derive(Debug, Copy, Clone, Collect)]
#[collect(no_drop)]
pub enum UpValueState<'gc> {
    Open(OpenUpValue<'gc>),
    Closed(Value<'gc>),
}

pub type UpValueInner<'gc> = Lock<UpValueState<'gc>>;

#[derive(Debug, Collect, Copy, Clone)]
#[collect(no_drop)]
pub struct UpValue<'gc>(Gc<'gc, UpValueInner<'gc>>);

impl<'gc> UpValue<'gc> {
    pub fn new(mc: &Mutation<'gc>, state: UpValueState<'gc>) -> Self {
        Self(Gc::new(mc, Lock::new(state)))
    }

    pub fn from_inner(inner: Gc<'gc, UpValueInner<'gc>>) -> Self {
        Self(inner)
    }

    pub fn into_inner(self) -> Gc<'gc, UpValueInner<'gc>> {
        self.0
    }

    pub fn get(self) -> UpValueState<'gc> {
        self.0.get()
    }

    pub fn set(self, mc: &Mutation<'gc>, state: UpValueState<'gc>) {
        self.0.set(mc, state)
    }
}

#[derive(Debug, Copy, Clone, Error)]
pub enum ClosureError {
    #[error("cannot use prototype with upvalues other than _ENV to create top-level closure")]
    HasUpValues,
    #[error("closure requires _ENV upvalue but no environment was provided")]
    RequiresEnv,
}

/// A prototype, followed by its upvalues.
pub type ClosureInner<'gc> = Tail<Gc<'gc, FunctionPrototype<'gc>>, UpValue<'gc>>;

/// A garbage collected pointer to an executable Lua function.
///
/// A `Closure` represents a [`FunctionPrototype`] bound to an environment. A closure "closes over"
/// free variables that it references, and as such, calling a `Closure` may reference (and mutate!)
/// these closed over variables. In Lua jargon, these references that closures "close over" are
/// called "upvalues".
#[derive(Copy, Clone, Collect)]
#[collect(no_drop)]
pub struct Closure<'gc>(Gc<'gc, ClosureInner<'gc>>);

impl<'gc> fmt::Debug for Closure<'gc> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Don't print the prototype, as firmware which prints any value would then need the code to print
        // all of the bytecode.
        f.debug_tuple("Closure").field(&Gc::id(self.0)).finish()
    }
}

impl<'gc> PartialEq for Closure<'gc> {
    fn eq(&self, other: &Closure<'gc>) -> bool {
        Gc::ptr_eq(self.0, other.0)
    }
}

impl<'gc> Eq for Closure<'gc> {}

impl<'gc> Hash for Closure<'gc> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Gc::id(self.0).hash(state)
    }
}

impl<'gc> Closure<'gc> {
    /// Create a top-level closure, prototype must not have any upvalues besides _ENV.
    pub fn new(
        mc: &Mutation<'gc>,
        proto: FunctionPrototype<'gc>,
        environment: Option<Table<'gc>>,
    ) -> Result<Closure<'gc>, ClosureError> {
        let proto = Gc::new(mc, proto);
        let mut env = None;

        if !proto.upvalues.is_empty() {
            if proto.upvalues.len() > 1 || proto.upvalues[0] != UpValueDescriptor::Environment {
                return Err(ClosureError::HasUpValues);
            } else if let Some(environment) = environment {
                env = Some(UpValue::new(
                    mc,
                    UpValueState::Closed(Value::Table(environment)),
                ));
            } else {
                return Err(ClosureError::RequiresEnv);
            }
        }

        Ok(Self::from_parts(mc, proto, env.into_iter()))
    }

    pub fn from_parts(
        mc: &Mutation<'gc>,
        proto: Gc<'gc, FunctionPrototype<'gc>>,
        upvalues: impl ExactSizeIterator<Item = UpValue<'gc>>,
    ) -> Self {
        Self(Gc::new_tail(mc, proto, upvalues))
    }

    pub fn from_inner(inner: Gc<'gc, ClosureInner<'gc>>) -> Self {
        Self(inner)
    }

    pub fn into_inner(self) -> Gc<'gc, ClosureInner<'gc>> {
        self.0
    }

    /// Create the main function of precompiled code, using the globals table as the `_ENV` table.
    ///
    /// See [`Lua::load_bytecode`](crate::Lua::load_bytecode).
    pub fn load_bytecode(
        ctx: Context<'gc>,
        bytecode: &'static [u8],
    ) -> Result<Closure<'gc>, BytecodeError> {
        Self::from_bytecode(ctx, || Bytecode::verify(bytecode), ctx.globals())
    }

    /// Like [`Closure::load_bytecode`], but for bytecode that has already been verified.
    ///
    /// See [`Bytecode::assume_verified`].
    pub fn load_verified_bytecode(
        ctx: Context<'gc>,
        bytecode: &'static [u8],
    ) -> Result<Closure<'gc>, BytecodeError> {
        Self::from_bytecode(ctx, || Bytecode::assume_verified(bytecode), ctx.globals())
    }

    /// Create the main function of precompiled code, using the given table as the `_ENV` table.
    pub fn from_bytecode(
        ctx: Context<'gc>,
        get_bytecode: impl FnOnce() -> Result<Bytecode<'static>, BytecodeError>,
        env: Table<'gc>,
    ) -> Result<Closure<'gc>, BytecodeError> {
        let load = || {
            let proto = FunctionPrototype::from_bytecode(ctx, &get_bytecode()?)?;
            ctx.ensure_headroom()?;
            Ok(Closure::new(&ctx, proto, Some(env)).expect("invalid bytecode"))
        };
        load().inspect_err(|err| {
            if let BytecodeError::OutOfMemory(_) = err {
                // Not all allocations are part of the heap, so it may not know about this.
                ctx.metrics().out_of_memory();
            }
        })
    }

    pub fn prototype(self) -> Gc<'gc, FunctionPrototype<'gc>> {
        *self.0.head()
    }

    pub fn upvalues(self) -> &'gc [UpValue<'gc>] {
        self.0.tail()
    }
}

#[cfg(feature = "compiler")]
impl<'gc> Closure<'gc> {
    /// Compile a top-level closure from source, using the globals table as the `_ENV` table.
    pub fn load(
        ctx: Context<'gc>,
        name: Option<&str>,
        source: &[u8],
    ) -> Result<Closure<'gc>, CompilerError> {
        Self::load_with_env(ctx, name, source, ctx.globals())
    }

    /// Compile a top-level closure from source, using the given table as the `_ENV` table.
    pub fn load_with_env(
        ctx: Context<'gc>,
        name: Option<&str>,
        source: &[u8],
        env: Table<'gc>,
    ) -> Result<Closure<'gc>, CompilerError> {
        let proto = FunctionPrototype::compile(ctx, name.unwrap_or("<anonymous>"), source)?;
        Ok(Closure::new(&ctx, proto, Some(env)).unwrap())
    }
}
