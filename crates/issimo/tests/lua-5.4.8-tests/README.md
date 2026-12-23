# Tests of PUC-Rio Lua

The official tests of [Lua 5.4.8](https://www.lua.org/tests/), run by [`lua_tests.rs`](../lua_tests.rs) with
`cargo test -p issimo --test lua_tests`. Every file must run without an error and print `OK` at the end.

They run with `_port`, `_soft`, and `_nomsg`, which skip tests that are not portable, need a lot of memory or
time, or only print messages. The C library of the tests (`T`) does not exist, so its tests are skipped as
well. The runner also turns a `coroutine.yield` from the main coroutine into an error, as the tests expect.

## Changes

Lines that can't work in issimo are commented out, after a line that starts with `-- issimo:` and gives the
reason. A few lines are replaced, for example to get a line number from an error instead of
`debug.getinfo`. To see all changes, compare the files with the original ones:

```sh
grep -n -A1 -- "-- issimo:" *.lua
```

Most of them are about what is not available on purpose, see [COMPATIBILITY.md](../../../../COMPATIBILITY.md):
`io`, most of `debug`, `string.dump`, `package.path`, hooks, and limits of the C stack. The others are known
differences:

  * Error messages don't use `__name` of a metatable for the type of a value.
  * Syntax errors show the value of a token like `1.000`, and not its text.
  * In expressions with multiple lines, and in generic `for` loops, the position of an error is a different
    line.
  * Every operator in a chain like `a + b + c` is a level of nesting.
  * A string key of an entry that is removed from a weak table is only released by the next collection.
  * `table.insert` raises an error when the length is `math.maxinteger`, instead of wrapping around.

## Files that are not included

| File                                  | Reason                                                     |
| ------------------------------------- | ---------------------------------------------------------- |
| `all.lua`, `main.lua`                 | Run the standalone interpreter `lua`                       |
| `api.lua`, `code.lua`                 | Only test the C API and the opcodes of PUC-Rio Lua         |
| `big.lua`, `verybig.lua`, `heavy.lua` | Need a lot of memory, and are skipped with `_soft`         |
| `cstack.lua`                          | Tests the limits of the C stack, which issimo does not use |
| `db.lua`                              | Tests the `debug` library                                  |
| `files.lua`                           | Tests `io` and `os`                                        |
| `tracegc.lua`                         | Prints messages with `io`, it is replaced by an empty module |
