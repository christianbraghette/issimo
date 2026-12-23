# Changelog

## 0.1.0 (unreleased)

The first version of issimo. These are all changes since it was forked from piccolo 0.3.3.

### Breaking changes

- The crate is renamed from `piccolo` to `issimo`, and `_VERSION` is `"Lua 5.4"`
- The modified garbage collector is a separate crate, `issimo-gc`, instead of `gc-arena`
- The license is only MIT, and no longer MIT or CC0
- Integers are `i32` and floats are `f32`
- The crate is always `no_std`. Remove the `std` feature, the `io` module, `Lua::full`, `Lua::load_io`,
  the examples, and the `piccolo-util` crate
- Use a compacting garbage collector. `RawTable` methods that can allocate require a `&Mutation`
- `String::from_buffer` is replaced by `String::build`, and only strings up to 40 bytes are interned
- `Table::set` and `Table::set_raw` return a `TableError`
- `OpCode` is a 32-bit integer with a documented format, `FunctionPrototype::opcodes` and
  `opcode_line_numbers` are a `ProtoSlice`
- `compiler::parse_chunk` has a `max_nesting` parameter, and `ParseErrorKind::RecursionLimit` is now
  `NestingLimit`
- The `Debug` output of a `Closure` does not contain its prototype
- `table.unpack` is limited to 1000000 values
- `Lua::load_core` also loads `debug`, which only contains `debug.traceback`
- `math.random` uses the generator of PUC-Rio Lua (xoshiro256**), so the numbers are different from before.
  `math.randomseed` returns its seeds, and only accepts integers
- `ParseErrorKind::LexError` contains a `TokenError`, with the text of the token, and `MetaOperatorError` has the
  new variant `ChainTooLong`
- `string.format` does not accept `%F`, like PUC-Rio Lua
- Errors of Lua code are strings with the position and the name of the variable, as in PUC-Rio Lua, and not a
  `RuntimeError`. This also applies to a `TypeError` in a callback, which now contains the index of the argument

### Added

- Precompiled bytecode that is executed directly from flash memory, with `Lua::load_bytecode`,
  `include_bytecode!`, and the `issimo-luac` crate. It is verified when loading it, or only once with
  `Bytecode::verify` and `Lua::load_verified_bytecode`
- The `compiler` feature, which is required to load source code and not enabled by default. Firmware that only runs
  bytecode does not need it
- `Interrupt`, to pause and resume Lua code from interrupt handlers or other tasks, and
  `Lua::execute_async` to run it as part of any async executor
- Running out of memory is a Lua error. Add `Lua::set_memory_limit`, `Lua::load`, `CallbackReturn::Retry`,
  and methods that can return a `MemoryError`
- `Lua::set_max_nesting`. The nesting of source code is limited by the stack space that is required to
  compile it, including long chains of operators, which had no limit before
- `Bytecode::imports`, `Lua::has_import`, `Lua::missing_imports`, and `issimo-luac --imports`, to check that
  everything a script and its modules need is available before running it
- `Lua::load_require`, for modules with a unique name that are provided by the firmware
- `App`, to run isolated scripts in the same `Lua` instance with their own globals, stdlib, registry, and memory
  limit. Add `Lua::create_app`, `Lua::app`, `Lua::run_apps`, and `Lua::run_apps_async`
- `Lua::load_print`, `Lua::set_gc_pacing`, `Lua::memory_usage`, and `Lua::reserved_memory`
- `debug.traceback`, `Execution::traceback`, `Thread::traceback`, and `Traceback`
- `Lua::load_warn` for `warn`, and `Lua::load_os` for `os.clock`, `os.date`, `os.difftime`, and `os.time`, with the
  clocks of the firmware
- `Sequence::message_handler` and `MessageHandler`, which let a sequence handle an error before it is unwound
- `%u` in `string.format`
- The official tests of PUC-Rio Lua 5.4.8, and the examples of the README as programs in `examples`

- Variables with the attribute `<close>`, weak tables, and `__gc`, `__close`, `__name`, and `__metatable`
- Methods of strings, `string.find`, `format`, `gmatch`, `gsub`, `match`, `pack`, `packsize`, `rep`, and `unpack`
- The `utf8` library
- `load`, `rawequal`, `xpcall`, `_G`, all options of `collectgarbage`, and `coroutine.close`, `isyieldable`, and `wrap`
- `ErrorMessage`, `Execution::error_with_position`, `Context::set_string_metatable`, and
  `Table::set_metatable_with_fields`

### Changed

- The VM is about twice as fast, and simple loops three to four times. `FunctionPrototype::constants` contains
  `Value`s
- Conditions with `and`, `or`, and `not` are compiled to jumps, and fields with a constant name are found faster. Scripts
  have to be compiled again to benefit from the first one, the format of the bytecode is the same
- Callbacks are called directly by the VM, which is about twice as fast. They have about 1KB less of the native stack
  available
- Every entry in the map part of a table needs 16 bytes instead of 20, and in the array part 5 instead of 8.
  `RawTable::array` and `array_mut` are replaced by `array_len`, `array_insert`, and `array_remove`
- `table.sort` is a quicksort as in PUC-Rio Lua. It does not need a copy of the table, and can raise the error
  `"invalid order function for sorting"`
- Large arrays in tables grow by half of their size instead of doubling it, so they need less memory
- The garbage collector needs a lot less memory and has shorter pauses. `InternedStringSet::new` is not public
- Floats are converted to strings in the same way as in PUC-Rio Lua, like `3.0` and `1e+15`
- Numeric `for` loops can't overflow, and check their values before the first iteration
- Arithmetic on strings that contain integers has an integer as the result, and shifts by a negative number of
  bits go into the other direction
- Hexadecimal integers wrap around, as in PUC-Rio Lua
- `__index` and `__newindex` chains of tables are followed without allocating memory
- The message handler of `xpcall` is called before the stack is unwound, so `debug.traceback` shows where the
  error has happened. `__close` metamethods run after it, as in PUC-Rio Lua

### Fixed

- In a multiple assignment, the tables and keys of all fields are evaluated before the values, as in PUC-Rio Lua.
  Before, `a[i], a = 1, 2` could index the new value of `a`
- `table.sort` and `table.move` don't depend on global variables like `type` anymore
- `table.concat` raises an error for values that are not strings or numbers, and for a nil value at the end of the
  range, which was returned as the result
- Chains of `__index` or `__newindex` tables that are longer than 2000 raise an error, instead of running forever
- `coroutine.close` returns the error of a coroutine that has failed, and can't close a coroutine that it is
  already closing
- `require "debug"` and `require "os"` work, and `package.loaded` contains `package`
- `assert` adds the position to its default message, errors of functions that are called by Rust code name them
  like `'table.concat'`, and variables in functions with many constants are named in error messages
- Syntax errors in tokens show the text that has been read, like `malformed number near '3.4.5'`, which is also
  an error now instead of two numbers

- Constant variables could be changed by a function inside of another function that uses them
- Labels that are already defined were not always an error, and `--[=` was always a long comment
- Keys that are strings with more than 40 bytes were sometimes not found after removing other keys
- `tonumber` accepted `"inf"` and `"nan"`
- Panics and an endless loop in the compiler, and locals not being set to nil, when a function uses all
  256 registers
- `table.insert` and `table.remove` never giving back control if `__len` returns a huge length
- Running out of memory with many nested coroutines
- Incorrect comparisons between large integers and floats, `%` overflows, and `math.floor` / `math.ceil` of
  large integers

## Before the fork

These are the original release notes of piccolo. Some of what they describe has been removed since then, like
`piccolo-util`.

### piccolo [0.3.3]
* Bugfix to not reset live threads held in upvalues of dead threads.

### piccolo [0.3.2]

* Bugfix for tail-calling uncallable values. Fixes internal panics.
* Major bugfix for finalization, make sure to transition the collector
  immediately to `Collecting` after finalization is done. Fixes lost `Thread`
  finalization and unclosed upvalues.
* Make the `type` builtin match PUC-Rio Lua by @Jengamon.
* Fix Lua stack corruption during tail calls with less arguments than expected.
* Make function statements act like local / upvalue assignment when appropriate.
* Fix `math.random` and `math.log` to better match PUC-Rio Lua by @Jengamon.
* Fix `select` to better match PUC-Rio Lua by @Jengamon.
* Implement `math.randomseed` by @Jengamon.
* Let `__index` and `__newindex` chain through `UserData` in addition to
  `Table`.
* Implement "dead keys" to make table iteration behavior match PUC-Rio Lua.
* Implement `gc_arena::Collect` for `piccolo_util::UserDataMethods` and
  `piccolo_util::StaticUserDataMethods`.
* Implement `string.sub`, `string.lower`, `string.upper`, `string.reverse` by
  @Jengamon.
* Better match PUC-Rio Lua behavior with longstring newlines.

### piccolo [0.3.1]

Small fixups from 0.3

* Actually export `ExecutorInner`
* Add a missing `#[doc(hidden)]` around an internal macro.

### piccolo [0.3]

Huge release! Much safer `Executor` API that no longer requires recursion
from Rust -> Lua -> Rust for Rust callbacks to call Lua functions, eliminating
problems with unrestricted Rust stack usage. The `Executor` API also has a
bunch more weird powers that other implementations of Lua can't have, like "tail
resuming" other coroutines and "tail yield".

There is a new `piccolo-util` crate that adds support for some very common use
cases that are not trivial to do in `piccolo` proper:

* Serde support for convenient conversion between Rust types and Lua tables.
* "Freeze" system to safely support the common case where you need to pass
  a non-'static (and non-'gc) value into Lua. Not specific to piccolo, it is
  actually a general way of safely erasing a single lifetime parameter from a
  type (and replacing it with a runtime check).
* Super quick and simple way to wrap Rust types into a Lua userdata with
  methods.

`piccolo-util` will always be an **optional** dependency, and it may contain
code that is more opinionated or limited than vanilla `piccolo` should be.
`piccolo-util` will have opionions about things, and those opinions may be
different than yours... if it is in your way or incomplete for your use, you can
always use it as a starting point for something better.

Also includes a lot of quality of life API improvements, error message
improvements, and more!

- New `Executor` API that enables safe thread recursion and "tail resume" /
  "tail yield".
- New `piccolo-util` crate with very commonly requested, useful features that
  are too opinionated or limited to belong in `piccolo` proper.
- API changes to `Stack` to support a single, unified thread stack shared
  between Lua and callbacks, similar to PUC-Rio Lua et al.
- Upvalues no longer keep entire threads alive and instead use new gc-arena
  finalization support to become closed when threads are garbage collected.
- `IntoMultiValue` / `FromMultiValue` conversion for tuples now allows every
  element to be multi-converted rather than just the last element.
- Support the `__eq` metamethod.
- Error message improvements in lexer / parser errors (they now have line
  numbers at least!).
- API changes to second callback parameter, now an `Execution` type with `Fuel`
  access *and* also calling thread information.
- Add "chunk name" information to compiled chunks for future use in runtime
  errors / tracebacks.
- Simplified `ctx` access, most methods are now directly implemented on `Context`.
- Lots of type renames for clarity, `AnyCallback` -> `Callback`, `AnyUserData`
  -> `UserData`, `AnyValue` -> `Any`, and others.
- Add line number annotations to opcodes for future tracebacks.
- Clean up general ptr handling and allow the user to access internal `Gc`
  pointers in all cases, allows for weak pointers to all pointer types.

### piccolo [0.2]
- Allow `Thread` to be forcibly reset to a stopped state.
- Improve the `Table` API, add functions that skip `IntoValue` conversion and
  simplify `Table::next`.
- Support `__newindex`.
- Auto conversion improvements, add a `Variadic` wrapper type to indicate
  variadic multi-values instead of bare arrays.
- Add `Function::compose` and `Function::bind` for easier generic function
  handling from Rust.
- Completely track used memory within interpreter instances. Tracks both
  `gc-arena` allocated `Gc` pointers as well as all normal heap allocations
  using `gc-arena` external allocation tracking.
- `Fuel` system to limit the execution time of Lua code.
- Properly handle `...` in table constructors.
- Implement `table.select('#')`, `table.pack`, and `table.unpack`.
- Fix local function declarations to be visible in their own function body.
- Guard against arbitrary recursion depth of callbacks (only ever a risk for
  Threads calling callbacks on *other* Threads, aka Lua coroutines).

### piccolo [0.1.1]
- Initial crates.io release
