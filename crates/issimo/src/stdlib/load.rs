use core::pin::Pin;

use allocator_api2::vec;
use issimo_gc::{
    allocator_api::{try_reserve, MetricsAlloc},
    Collect, Gc,
};

use crate::{
    closure::{CompilerError, UpValue, UpValueState},
    string_utils::display_utf8_lossy,
    thread::string_error,
    BoxSequence, CallbackReturn, Closure, Context, Error, Execution, Function, FunctionPrototype,
    Sequence, SequencePoll, Stack, String, TypeError, Value,
};

/// The maximum length of the displayed name of a chunk, as in PUC-Rio Lua.
const MAX_NAME: usize = 59;

/// Compile source code at runtime.
pub(super) fn load<'gc>(
    ctx: Context<'gc>,
    _exec: Execution<'gc, '_>,
    mut stack: Stack<'gc, '_>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    let chunk = stack.get(0);
    let options = Options {
        name: optional_string(&stack, 1)?,
        mode: optional_string(&stack, 2)?,
        // `nil` is also a valid environment.
        env: if stack.len() > 3 {
            stack.get(3)
        } else {
            ctx.globals().into()
        },
    };

    match chunk {
        Value::String(source) => match options.compile(ctx, source.as_bytes(), Some(source)) {
            Err(err) if err.is_out_of_memory() => Ok(CallbackReturn::Retry),
            result => {
                return_result(ctx, &mut stack, result);
                Ok(CallbackReturn::Return)
            }
        },
        Value::Function(reader) => {
            stack.clear();
            Ok(CallbackReturn::Call {
                function: reader,
                then: Some(BoxSequence::new(
                    &ctx,
                    Reader {
                        function: reader,
                        options,
                        source: vec::Vec::new_in(MetricsAlloc::new(&ctx)),
                    },
                )),
            })
        }
        _ => Err(TypeError::new("function", chunk.type_name())
            .with_argument(1)
            .into()),
    }
}

fn optional_string<'gc>(
    stack: &Stack<'gc, '_>,
    index: usize,
) -> Result<Option<String<'gc>>, TypeError> {
    match stack.get(index) {
        Value::Nil => Ok(None),
        Value::String(s) => Ok(Some(s)),
        value => Err(TypeError::new("string", value.type_name()).with_argument(index as u8 + 1)),
    }
}

fn return_result<'gc>(
    ctx: Context<'gc>,
    stack: &mut Stack<'gc, '_>,
    result: Result<Closure<'gc>, Error<'gc>>,
) {
    match result {
        Ok(closure) => stack.replace(ctx, closure),
        Err(err) => stack.replace(ctx, (Value::Nil, err)),
    }
}

#[derive(Copy, Clone, Collect)]
#[collect(no_drop)]
struct Options<'gc> {
    name: Option<String<'gc>>,
    mode: Option<String<'gc>>,
    env: Value<'gc>,
}

impl<'gc> Options<'gc> {
    /// The default name is the source code itself, if it is a string.
    fn compile(
        self,
        ctx: Context<'gc>,
        source: &[u8],
        default_name: Option<String<'gc>>,
    ) -> Result<Closure<'gc>, Error<'gc>> {
        let mode = self.mode.map_or(&b"bt"[..], |mode| mode.as_bytes());
        let is_binary = source.first() == Some(&0x1b);
        let kind = if is_binary { "binary" } else { "text" };
        if !mode.contains(&kind.as_bytes()[0]) {
            let mode = display_utf8_lossy(mode);
            return Err(string_error(
                ctx,
                format_args!("attempt to load a {kind} chunk (mode is '{mode}')"),
            ));
        } else if is_binary {
            // It would have to stay in memory for as long as it is used.
            return Err(string_error(
                ctx,
                format_args!("bytecode can only be loaded by the firmware"),
            ));
        }

        let name = self
            .name
            .or(default_name)
            .map_or(&b"=(load)"[..], |name| name.as_bytes());
        let mut buffer = [0; MAX_NAME];
        let name = alloc::format!("{}", display_utf8_lossy(chunk_name(name, &mut buffer)));

        let proto = FunctionPrototype::compile(ctx, &name, source).map_err(|err| match err {
            CompilerError::OutOfMemory(_) => ctx.memory_error(),
            CompilerError::Parsing(err) => string_error(
                ctx,
                format_args!("{name}:{}: {}", err.line_number, err.kind),
            ),
            CompilerError::Compilation(err) => string_error(
                ctx,
                format_args!("{name}:{}: {}", err.line_number, err.kind),
            ),
        })?;
        let env = (!proto.upvalues.is_empty())
            .then(|| UpValue::new(&ctx, UpValueState::Closed(self.env)));
        Ok(Closure::from_parts(
            &ctx,
            Gc::new(&ctx, proto),
            env.into_iter(),
        ))
    }
}

/// How the name of a chunk is displayed in error messages, the same as `luaO_chunkid`.
fn chunk_name<'a>(name: &'a [u8], buffer: &'a mut [u8; MAX_NAME]) -> &'a [u8] {
    match name.split_first() {
        Some((b'=', name)) => &name[..name.len().min(MAX_NAME)],
        Some((b'@', name)) if name.len() <= MAX_NAME => name,
        Some((b'@', name)) => {
            buffer[..3].copy_from_slice(b"...");
            buffer[3..].copy_from_slice(&name[name.len() - (MAX_NAME - 3)..]);
            buffer
        }
        _ => {
            const START: &[u8] = b"[string \"";
            const DOTS: &[u8] = b"...";
            const END: &[u8] = b"\"]";
            let line = name.split(|&c| c == b'\n').next().unwrap_or_default();
            let available = MAX_NAME - START.len() - DOTS.len() - END.len();
            let is_complete = line.len() == name.len() && line.len() <= available;
            let line = &line[..line.len().min(available)];

            let mut len = 0;
            for part in [START, line, if is_complete { b"" } else { DOTS }, END] {
                buffer[len..len + part.len()].copy_from_slice(part);
                len += part.len();
            }
            &buffer[..len]
        }
    }
}

/// Collects all parts of the source code from a function.
#[derive(Collect)]
#[collect(no_drop)]
struct Reader<'gc> {
    function: Function<'gc>,
    options: Options<'gc>,
    source: vec::Vec<u8, MetricsAlloc<'gc>>,
}

impl<'gc> Sequence<'gc> for Reader<'gc> {
    fn poll(
        mut self: Pin<&mut Self>,
        ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        match stack.get(0) {
            Value::String(part) if !part.as_bytes().is_empty() => {
                if try_reserve(&mut self.source, part.as_bytes().len()).is_err() {
                    return Err(ctx.memory_error());
                }
                self.source.extend_from_slice(part.as_bytes());
                stack.clear();
                Ok(SequencePoll::Call {
                    function: self.function,
                    bottom: 0,
                })
            }
            Value::Nil | Value::String(_) => {
                let result = self.options.compile(ctx, &self.source, None);
                return_result(ctx, &mut stack, result);
                Ok(SequencePoll::Return)
            }
            _ => {
                let message = ctx.intern_static(b"reader function must return a string");
                stack.replace(ctx, (Value::Nil, message));
                Ok(SequencePoll::Return)
            }
        }
    }

    fn error(
        self: Pin<&mut Self>,
        ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        error: Error<'gc>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        stack.replace(ctx, (Value::Nil, error));
        Ok(SequencePoll::Return)
    }
}
