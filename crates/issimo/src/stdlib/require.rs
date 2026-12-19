use alloc::{boxed::Box, rc::Rc, vec::Vec};
use core::{cell::RefCell, pin::Pin};

use issimo_gc::Collect;

use crate::{
    string_utils::display_utf8_lossy, thread::string_error, BoxSequence, BytecodeError, Callback,
    CallbackReturn, Closure, Context, Error, Execution, FromValue, Sequence, SequencePoll, Stack,
    String, Table, TypeError, Value,
};

/// Load the `require` function and `package.loaded`, using the given function to find modules.
///
/// See [`Lua::load_require`](crate::Lua::load_require).
pub fn load_require<'gc>(
    ctx: Context<'gc>,
    find: impl Fn(&str) -> Option<&'static [u8]> + 'static,
) {
    let loaded = Table::new(&ctx);
    loaded.set_field(ctx, "_G", ctx.globals());
    for name in ["coroutine", "math", "string", "table"] {
        if let library @ Value::Table(_) = ctx.get_global_value(name) {
            loaded.set_field(ctx, name, library);
        }
    }
    let package = Table::new(&ctx);
    package.set_field(ctx, "loaded", loaded);
    ctx.set_global("package", package);

    let loading = LoadingModules::default();
    let require = Callback::from_fn_with(&ctx, loaded, move |&loaded, ctx, exec, mut stack| {
        let name = String::from_value(ctx, stack.get(0)).map_err(|err| {
            let found = if stack.is_empty() {
                "no value"
            } else {
                err.found
            };
            TypeError::new(err.expected, found).with_argument(1)
        })?;
        let module = loaded.get_value(ctx, name);
        if module.to_bool() {
            stack.replace(ctx, module);
            return Ok(CallbackReturn::Return);
        }

        let display_name = display_utf8_lossy(name.as_bytes());
        let error = |message| match string_error(ctx, message) {
            Error::Lua(err) => exec.error_with_position(ctx, err.0, 1),
            err => err,
        };
        if loading.borrow().iter().any(|n| **n == *name.as_bytes()) {
            return Err(error(format_args!(
                "module '{display_name}' is already being loaded, it may require itself"
            )));
        }
        let Some(bytecode) = name.to_str().ok().and_then(&find) else {
            return Err(error(format_args!("module '{display_name}' not found")));
        };
        let closure = match Closure::load_bytecode(ctx, bytecode) {
            Ok(closure) => closure,
            Err(BytecodeError::OutOfMemory(_)) => return Ok(CallbackReturn::Retry),
            Err(err) => {
                return Err(error(format_args!(
                    "error loading module '{display_name}': {err}"
                )))
            }
        };

        stack.replace(ctx, name);
        Ok(CallbackReturn::Call {
            function: closure.into(),
            then: Some(BoxSequence::new(
                &ctx,
                Finish {
                    name,
                    loaded,
                    guard: Some(LoadingGuard::new(&loading, name.as_bytes())),
                },
            )),
        })
    });
    ctx.set_global("require", require);
}

type LoadingModules = Rc<RefCell<Vec<Box<[u8]>>>>;

/// The module is in the list for as long as this exists, which also ends if its thread never finishes and is
/// garbage collected.
struct LoadingGuard {
    list: LoadingModules,
    name: Box<[u8]>,
}

impl LoadingGuard {
    fn new(list: &LoadingModules, name: &[u8]) -> Self {
        list.borrow_mut().push(name.into());
        Self {
            list: list.clone(),
            name: name.into(),
        }
    }
}

impl Drop for LoadingGuard {
    fn drop(&mut self) {
        self.list.borrow_mut().retain(|name| *name != self.name);
    }
}

/// Stores the result of a module.
#[derive(Collect)]
#[collect(no_drop)]
struct Finish<'gc> {
    name: String<'gc>,
    loaded: Table<'gc>,
    #[collect(require_static)]
    guard: Option<LoadingGuard>,
}

impl<'gc> Sequence<'gc> for Finish<'gc> {
    fn poll(
        mut self: Pin<&mut Self>,
        ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        self.guard = None;
        let mut module = stack.get(0);
        if module.is_nil() {
            // The module may have set this itself.
            module = self.loaded.get_value(ctx, self.name);
            if module.is_nil() {
                module = Value::Boolean(true);
            }
        }
        self.loaded.set(ctx, self.name, module)?;
        stack.replace(ctx, module);
        Ok(SequencePoll::Return)
    }

    fn error(
        mut self: Pin<&mut Self>,
        _ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        error: Error<'gc>,
        _stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        // It can be loaded again.
        self.guard = None;
        Err(error)
    }
}
