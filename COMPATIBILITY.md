# Compatibility

This compares issimo with PUC-Rio Lua 5.4, built with `LUA_32BITS` and using the "C" locale.

Functions that are not available are `nil`, so scripts can test for them. The firmware can add its own functions
with `Context::set_global`, or `Table::set_field` for an existing library like `string`.

## Language

Available: closures, proper tail calls, varargs, coroutines, `goto`, integer division and bitwise operators,
`_ENV`, and `<const>` variables.

Metamethods: `__index`, `__newindex`, `__call`, `__len`, `__eq`, `__lt`, `__le`, `__concat`, `__pairs`,
`__tostring`, and all arithmetic and bitwise operators.

Not available:

  * `<close>` variables and `__close`, which are a compile error.
  * Finalizers (`__gc`) and weak tables (`__mode`), these fields have no effect.
  * `__metatable` and `__name`, these fields have no effect.
  * Methods of strings, like `s:len()`. Use `string.len(s)`.

Different:

  * **Numbers:** integers have 32 bits, and floats are single precision. `2147483648` is a float.
  * **Float output:** floats without a fractional part are printed without `.0`, so `print(3.0)` writes `3`. Use
    `math.type` to tell them apart. Large floats are never printed with an exponent.
  * **Error messages:** the text is different, and does not contain the position in the source code. There are
    no stack traces.
  * **Tables:** the order of iteration is different. `#t` is always a valid border, but if the table has holes it
    may be another one than in PUC-Rio Lua.
  * **Bytecode:** it has its own format, and can't be exchanged with `luac` of PUC-Rio Lua.

## Standard library

Every function which is not listed as missing is available. Unless something is mentioned here, it should work like
in PUC-Rio Lua.

### Base

`assert`, `collectgarbage`, `error`, `getmetatable`, `ipairs`, `next`, `pairs`, `pcall`, `print`, `rawget`,
`rawlen`, `rawset`, `select`, `setmetatable`, `tonumber`, `tostring`, `type`, `_VERSION`

| Function            | Difference                                                                        |
| ------------------- | --------------------------------------------------------------------------------- |
| `collectgarbage`    | Only `collectgarbage("count")` works. Without arguments it does nothing, all other options are an error |
| `error`             | The second argument, `level`, is ignored. The position is never added             |
| `getmetatable`      | Only accepts tables, everything else is an error                                  |
| `ipairs`, `pairs`   | Return two values instead of three. This makes no difference in a `for` loop      |
| `print`             | Only available after the firmware has called `Lua::load_print`                    |
| `rawlen`            | Only accepts tables, not strings                                                  |
| `_VERSION`          | Is `"issimo"`                                                                    |

Missing: `dofile`, `load`, `loadfile`, `rawequal`, `require`, `warn`, `xpcall`, `_G`

### `coroutine`

`create`, `resume`, `running`, `status`, `yield`

Missing: `close`, `isyieldable`, `wrap`

There are two additional functions, which do not exist in PUC-Rio Lua:

| Function                           | Description                                                         |
| ---------------------------------- | ------------------------------------------------------------------- |
| `coroutine.continue(co, ...)`      | Resume `co` as a tail call, it returns directly to the caller of the current function |
| `coroutine.yieldto(co, ...)`       | Yield from the current coroutine, and resume `co` in its place      |

### `string`

`byte`, `char`, `len`, `lower`, `reverse`, `sub`, `upper`

Missing: `dump`, `find`, `format`, `gmatch`, `gsub`, `match`, `pack`, `packsize`, `rep`, `unpack`

### `table`

`concat`, `insert`, `move`, `pack`, `remove`, `sort`, `unpack`

| Function       | Difference                                                                             |
| -------------- | -------------------------------------------------------------------------------------- |
| `table.concat` | Also uses the `__concat` metamethod                                                    |
| `table.sort`   | Is a merge sort, so it needs additional memory                                         |
| `table.unpack` | Returns at most 1000000 values                                                         |

### `math`

Everything is available. `math.random` always starts with the same seed, use `math.randomseed` with a value that is
provided by the firmware.

### Other libraries

`debug`, `io`, `os`, `package`, and `utf8` do not exist. `io` and `os` depend on an operating system, so a
firmware should provide its own functions for files, time, and similar things.

## Not planned

  * The C API of PUC-Rio Lua, and loading libraries written in C.
  * Hooks and most other parts of the `debug` library, because the VM works differently.
  * Identical error messages, iteration order of tables, and details of garbage collection.
