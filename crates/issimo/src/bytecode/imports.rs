//! Finds the [imports](super::Import) of a script.
//!
//! This uses the opcodes and not the source code, because they already distinguish global variables from any
//! others. It only has to know what the compiler creates for simple expressions. If it misses something, then
//! the import is less specific or not in the list, which does not change how the script works.

use alloc::{collections::BTreeSet, string::String, vec::Vec};
use core::str;

use super::{IMPORT_GLOBAL, IMPORT_MODULE};
use crate::{
    compiler::CompiledPrototype,
    opcode::{Operation, RCIndex},
    types::{RegisterIndex, UpValueDescriptor},
    Constant,
};

/// Returns the type and length of all imports, and their names.
pub(super) fn find<S: AsRef<[u8]>>(prototype: &CompiledPrototype<S>) -> (Vec<u32>, Vec<u8>) {
    let mut finder = Finder::default();
    let environment = prototype
        .upvalues
        .iter()
        .position(|u| matches!(u, UpValueDescriptor::Environment));
    finder.function(prototype, environment);

    let mut items = Vec::new();
    let mut names = Vec::new();
    let mut add = |kind: u32, name: &str| {
        // Nothing has names that are this long.
        if name.len() < 1 << 24 {
            items.push(kind << 24 | name.len() as u32);
            names.extend(name.as_bytes());
        }
    };
    for module in &finder.modules {
        add(IMPORT_MODULE, module);
    }
    for (name, field) in &finder.used {
        let is_excluded = |path: &Path| finder.excluded.contains(path);
        if is_excluded(&(name.clone(), None)) || is_excluded(&(name.clone(), field.clone())) {
            continue;
        }
        match field {
            Some(field) => add(IMPORT_GLOBAL, &alloc::format!("{name}.{field}")),
            None => add(IMPORT_GLOBAL, name),
        }
    }
    (items, names)
}

/// The name of a global and optionally one of its fields
type Path = (String, Option<String>);

#[derive(Default)]
struct Finder {
    modules: BTreeSet<String>,
    used: BTreeSet<Path>,
    /// Assigned by the script, or optional
    excluded: BTreeSet<Path>,
}

/// `_G.name` is the same as `name`.
fn path(global: &str, field: Option<&str>) -> Path {
    match field {
        Some(field) if global == "_G" => (field.into(), None),
        field => (global.into(), field.map(Into::into)),
    }
}

impl Finder {
    /// `environment` is the index of the upvalue that contains the globals.
    fn function<S: AsRef<[u8]>>(
        &mut self,
        prototype: &CompiledPrototype<S>,
        environment: Option<usize>,
    ) {
        for inner in &prototype.prototypes {
            let inner_environment = environment.and_then(|environment| {
                inner.upvalues.iter().position(
                    |u| matches!(u, UpValueDescriptor::Outer(i) if i.0 as usize == environment),
                )
            });
            self.function(inner, inner_environment);
        }

        let Some(environment) = environment else {
            return;
        };
        let code = Code(prototype);
        for index in 0..prototype.opcodes.len() {
            match code.get(index) {
                Some(Operation::GetUpTable { dest, table, key })
                    if table.0 as usize == environment =>
                {
                    if let Some(name) = code.key(index, key) {
                        self.global(code, index, dest, name);
                    }
                }
                Some(Operation::SetUpTable { table, key, .. })
                    if table.0 as usize == environment =>
                {
                    if let Some(name) = code.assigned_key(index, key) {
                        self.excluded.insert(path(name, None));
                    }
                }
                Some(Operation::SetTable { table, key, .. }) => {
                    let name = code.global_in_register(index, table, environment);
                    if let (Some(name), Some(field)) = (name, code.assigned_key(index, key)) {
                        self.excluded.insert(path(name, Some(field)));
                    }
                }
                _ => {}
            }
        }
    }

    /// The opcode at `index` loads the global `name` into the register `dest`.
    fn global<S: AsRef<[u8]>>(
        &mut self,
        code: Code<'_, S>,
        index: usize,
        dest: RegisterIndex,
        name: &str,
    ) {
        if code.is_tested(index + 1, dest) {
            self.excluded.insert(path(name, None));
            return;
        }

        // Another opcode is required to load the name of a field if there are many constants.
        for next in [index + 1, index + 2] {
            let (key, result) = match code.get(next) {
                Some(Operation::GetTable {
                    dest: result,
                    table,
                    key,
                }) if table == dest => (key, Some(result)),
                Some(Operation::Method { table, key, .. }) if table == dest => (key, None),
                Some(Operation::LoadConstant { dest: loaded, .. }) if loaded != dest => continue,
                _ => break,
            };
            let Some(field) = code.key(next, key) else {
                break;
            };
            let path = path(name, Some(field));
            if result.is_some_and(|result| code.is_tested(next + 1, result)) {
                // The table itself is still required.
                if name != "_G" {
                    self.used.insert((name.into(), None));
                }
                self.excluded.insert(path);
            } else {
                self.used.insert(path);
            }
            return;
        }

        self.used.insert((name.into(), None));
        if name == "require" {
            self.modules
                .extend(code.required_module(index, dest).map(Into::into));
        }
    }
}

struct Code<'a, S>(&'a CompiledPrototype<S>);

impl<S> Copy for Code<'_, S> {}

impl<S> Clone for Code<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, S: AsRef<[u8]>> Code<'a, S> {
    fn get(self, index: usize) -> Option<Operation> {
        self.0.opcodes.get(index).map(|opcode| opcode.decode())
    }

    fn string(self, constant: usize) -> Option<&'a str> {
        match self.0.constants.get(constant)? {
            Constant::String(s) => str::from_utf8(s.as_ref()).ok(),
            _ => None,
        }
    }

    /// The constant that is used as a key by the opcode at `index`. Dots separate names in the list.
    fn key(self, index: usize, key: RCIndex) -> Option<&'a str> {
        let constant = match key {
            RCIndex::Constant(constant) => constant.0 as usize,
            RCIndex::Register(register) => match self.get(index.checked_sub(1)?)? {
                Operation::LoadConstant { dest, constant } if dest == register => {
                    constant.0 as usize
                }
                _ => return None,
            },
        };
        self.string(constant).filter(|name| !name.contains('.'))
    }

    /// Like `key`, but the value is calculated after loading the key.
    fn assigned_key(self, index: usize, key: RCIndex) -> Option<&'a str> {
        let RCIndex::Register(register) = key else {
            return self.key(index, key);
        };
        for index in (0..index).rev() {
            match self.get(index)? {
                Operation::LoadConstant { dest, .. } if dest == register => {
                    return self.key(index + 1, key);
                }
                Operation::Move { dest, .. }
                | Operation::GetTable { dest, .. }
                | Operation::GetUpTable { dest, .. }
                | Operation::GetUpValue { dest, .. }
                | Operation::Concat { dest, .. }
                    if dest == register =>
                {
                    return None;
                }
                Operation::Call { func, .. } if func.0 <= register.0 => return None,
                _ => {}
            }
        }
        None
    }

    /// Whether this opcode only checks if there is a value in the register.
    fn is_tested(self, index: usize, register: RegisterIndex) -> bool {
        matches!(
            self.get(index),
            Some(Operation::Test { value, .. } | Operation::TestSet { value, .. })
                if value == register
        )
    }

    /// The argument, if `require` in this register is called with a constant.
    fn required_module(self, index: usize, require: RegisterIndex) -> Option<&'a str> {
        let Operation::LoadConstant { dest, constant } = self.get(index + 1)? else {
            return None;
        };
        let (Operation::Call { func, args, .. } | Operation::TailCall { func, args }) =
            self.get(index + 2)?
        else {
            return None;
        };
        let is_call = func == require
            && args.to_constant() == Some(1)
            && Some(dest.0) == require.0.checked_add(1);
        is_call.then(|| self.string(constant.0 as usize)).flatten()
    }

    /// The name of the global that was loaded into this register before the opcode at `index`.
    fn global_in_register(
        self,
        index: usize,
        register: RegisterIndex,
        environment: usize,
    ) -> Option<&'a str> {
        for index in (0..index).rev() {
            match self.get(index)? {
                Operation::GetUpTable { dest, table, key } if dest == register => {
                    return (table.0 as usize == environment)
                        .then(|| self.key(index, key))
                        .flatten();
                }
                // Everything else that usually creates tables
                Operation::Move { dest, .. }
                | Operation::NewTable { dest, .. }
                | Operation::GetTable { dest, .. }
                | Operation::GetUpValue { dest, .. }
                    if dest == register =>
                {
                    return None;
                }
                Operation::Call { func, .. } if func.0 <= register.0 => return None,
                _ => {}
            }
        }
        None
    }
}
