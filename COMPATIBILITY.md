# Compatibility

This compares issimo with PUC-Rio Lua 5.4, built with `LUA_32BITS` and using the "C" locale.

Functions that are not available are `nil`, so scripts can test for them. The firmware can add its own functions
with `Context::set_global`, or `Table::set_field` for an existing library like `string`.

## Language

The whole language is available: closures, proper tail calls, varargs, coroutines, `goto`, integer division and
bitwise operators, `_ENV`, and variables with the attributes `<const>` and `<close>`.

All metamethods work, including `__close`, `__gc`, `__mode`, `__name`, and `__metatable`. Strings have methods, like
`s:upper()`.

Different:

  * **Numbers:** integers have 32 bits, and floats are single precision. `2147483648` is a float. This is the same
    as with `LUA_32BITS`.
  * **Deep recursion:** there is no "stack overflow" error. Recursion only ends when there is no more memory, with
    the error "not enough memory".
  * **`__gc`:** finalizers only run while there is Lua code running, so they are not called when the `Lua` instance is
    dropped. They only work for tables, the type of a Rust userdata can implement `Drop` instead.
  * **`__mode`:** like `__gc`, this field has to be in the metatable when `setmetatable` is called.
  * **Error messages:** messages of runtime errors are the same, like `main.lua:12: attempt to index a nil value (field
    'x')`. Syntax errors have the same form, but the text can be different. If an expression has multiple lines, the
    position is the line where the statement starts.
  * **Rust errors:** errors that are created by the Rust code of the firmware are userdata, not strings. Use
    `tostring` to get the message.
  * **Yielding:** `coroutine.yield` works everywhere, also inside of metamethods, iterators, and callbacks. Yielding
    from the main coroutine returns control to the firmware, and is not an error.
  * **Tables:** the order of iteration is different. `#t` is always a valid border, but if the table has holes it
    may be another one than in PUC-Rio Lua.
  * **Bytecode:** it has its own format, and can't be exchanged with `luac` of PUC-Rio Lua.

## Standard library

Every function which is not listed as missing is available. Unless something is mentioned here, it should work like
in PUC-Rio Lua.

### Base

| Function            | Difference                                                                        |
| ------------------- | --------------------------------------------------------------------------------- |
| `collectgarbage`    | `"stop"`, `"restart"`, and changing the mode have no effect, only the firmware can configure the garbage collector. `"step"` always does a full collection. In an app, `"count"` is only the memory of the app |
| `load`              | Only available with the `compiler` feature, and only for source code              |
| `print`             | Only available after the firmware has called `Lua::load_print`                    |
| `require`           | Only available after the firmware has called `Lua::load_require`, which finds the modules. Returns only the module, and a module that requires itself is an error |

Missing: `dofile`, `loadfile`, `warn`

### `coroutine`

Everything is available. `coroutine.close` calls `__close` metamethods in the coroutine that has called it. For a
coroutine that has already failed, it returns `true` and not the error.

There are two additional functions, which do not exist in PUC-Rio Lua:

| Function                           | Description                                                         |
| ---------------------------------- | ------------------------------------------------------------------- |
| `coroutine.continue(co, ...)`      | Resume `co` as a tail call, it returns directly to the caller of the current function |
| `coroutine.yieldto(co, ...)`       | Yield from the current coroutine, and resume `co` in its place      |

### `string`

`byte`, `char`, `find`, `format`, `gmatch`, `gsub`, `len`, `lower`, `match`, `pack`,
`packsize`, `rep`, `reverse`, `sub`, `unpack`, `upper`

Missing: `dump`

The formats of `string.pack` have the sizes of a 32-bit system on every platform: `i`, `l`, `j`, `T`, `f`, and `n` have
4 bytes, and `d` has 8. Larger integers like `i8` work if the value fits into 32 bits.

Patterns can be paused like any other code, and there is no limit for their complexity.

### `table`

`concat`, `insert`, `move`, `pack`, `remove`, `sort`, `unpack`

| Function       | Difference                                                                             |
| -------------- | -------------------------------------------------------------------------------------- |
| `table.concat` | Also uses the `__concat` metamethod                                                    |
| `table.unpack` | Returns at most 1000000 values                                                         |

### `math`

Everything is available. `math.random` always starts with the same seed, use `math.randomseed` with a value that is
provided by the firmware.

### `utf8`

Everything is available.

### Other libraries

`package` only contains `loaded`, and only exists together with `require`.

`debug`, `io`, and `os` do not exist. `io` and `os` depend on an operating system, so a
firmware should provide its own functions for files, time, and similar things.

## Not planned

  * The C API of PUC-Rio Lua, and loading libraries written in C.
  * Hooks and most other parts of the `debug` library, because the VM works differently.
  * Identical syntax errors, iteration order of tables, and details of garbage collection.
