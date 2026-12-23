use alloc::{boxed::Box, rc::Rc, vec::Vec};
use core::{cell::RefCell, pin::Pin};

use issimo_gc::{Collect, Rootable};

use crate::{
    bytecode::{Bytecode, Import, MissingImport},
    string_utils::display_utf8_lossy,
    thread::string_error,
    BoxSequence, BytecodeError, Callback, CallbackReturn, Closure, Context, Error, Execution,
    FromValue, Sequence, SequencePoll, Stack, String, Table, TypeError, Value,
};

/// Load the `require` function and `package.loaded`, using the given function to find modules.
///
/// See [`Lua::load_require`](crate::Lua::load_require).
pub fn load_require<'gc>(
    ctx: Context<'gc>,
    find: impl Fn(&str) -> Option<&'static [u8]> + 'static,
) {
    let find: Rc<FindModule> = Rc::new(find);
    let finder = ctx.singleton::<Rootable![ModuleFinder]>();
    *finder.0.borrow_mut() = Some(find.clone());

    let loaded = Table::new(&ctx);
    loaded.set_field(ctx, "_G", ctx.globals());
    for name in [
        "coroutine",
        "debug",
        "math",
        "os",
        "string",
        "table",
        "utf8",
    ] {
        if let library @ Value::Table(_) = ctx.get_global_value(name) {
            loaded.set_field(ctx, name, library);
        }
    }
    let package = Table::new(&ctx);
    package.set_field(ctx, "loaded", loaded);
    loaded.set_field(ctx, "package", package);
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
        let Some(bytecode) = name.to_str().ok().and_then(|name| find(name)) else {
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

type FindModule = dyn Fn(&str) -> Option<&'static [u8]>;

/// Also used to check if a module exists without loading it.
#[derive(Default, Collect)]
#[collect(require_static)]
struct ModuleFinder(RefCell<Option<Rc<FindModule>>>);

/// See [`Lua::has_import`](crate::Lua::has_import).
pub(crate) fn has_import<'gc>(ctx: Context<'gc>, import: Import) -> bool {
    let string = |s: &str| Value::String(ctx.intern(s.as_bytes()));
    let field = |table: Value<'gc>, name| match table {
        Value::Table(table) => table.get_raw(string(name)),
        _ => Value::Nil,
    };
    match import {
        Import::Global { name, field: None } => !field(ctx.globals().into(), name).is_nil(),
        Import::Global {
            name,
            field: Some(name_of_field),
        } => match field(ctx.globals().into(), name) {
            Value::Nil => false,
            Value::Table(table) => {
                !table.get_raw(string(name_of_field)).is_nil() || table.metatable().is_some()
            }
            // Only known when using it
            _ => true,
        },
        Import::Module(name) => {
            let loaded = field(ctx.get_global_value("package"), "loaded");
            let finder = ctx
                .singleton::<Rootable![ModuleFinder]>()
                .0
                .borrow()
                .clone();
            field(loaded, name).to_bool() || finder.is_some_and(|find| find(name).is_some())
        }
    }
}

/// See [`Lua::missing_imports`](crate::Lua::missing_imports).
pub(crate) fn missing_imports<'a>(
    ctx: Context<'_>,
    script: Bytecode<'a>,
) -> Vec<MissingImport<'a>> {
    let finder = ctx
        .singleton::<Rootable![ModuleFinder]>()
        .0
        .borrow()
        .clone();
    let mut missing = Vec::new();
    // All modules that were found, including those that can't be used. Every one of them is only checked once.
    let mut modules: Vec<(&'a str, Option<Bytecode<'a>>)> = Vec::new();
    let mut next = 0;
    let mut needed_by = None;
    let mut current = Some(script);
    loop {
        for import in current.iter().flat_map(|bytecode| bytecode.imports()) {
            let mut error = None;
            if let Import::Module(name) = import {
                if modules.iter().any(|(module, _)| *module == name) {
                    continue;
                }
                if let Some(data) = finder.as_ref().and_then(|find| find(name)) {
                    match Bytecode::verify(data) {
                        Ok(bytecode) => {
                            modules.push((name, Some(bytecode)));
                            continue;
                        }
                        Err(err) => {
                            modules.push((name, None));
                            error = Some(err);
                        }
                    }
                }
            }
            if error.is_some() || !has_import(ctx, import) {
                missing.push(MissingImport {
                    import,
                    needed_by,
                    error,
                });
            }
        }
        let Some(&(name, bytecode)) = modules.get(next) else {
            return missing;
        };
        next += 1;
        needed_by = Some(name);
        current = bytecode;
    }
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
