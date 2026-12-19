# issimo and wasmi on the ESP32-S3

Compares issimo with the WebAssembly interpreter [wasmi](https://github.com/wasmi-labs/wasmi) 2.0.5 in QEMU. The same
algorithms are written in Lua, and in Rust that is compiled to WebAssembly. All results are checked against native code.

QEMU does not emulate the timing of the CPU, so `count.c`, a plugin for QEMU, counts the executed instructions. This is
exact, but **not the speed on real hardware**: caches, flash memory, and instructions that take more than one cycle are
not considered. `-icount` can't be used for this, because the clock of the emulated ESP32-S3 jumps.

## Results

Millions of instructions, `opt-level = "s"`, less is better. Both count fuel.

| Benchmark  | issimo | wasmi | issimo / wasmi | Content                                         |
| ---------- | -----: | ----: | -------------: | ----------------------------------------------- |
| fib        |   48.6 |  26.0 |            1.9 | Function calls                                  |
| integers   |   48.6 |  72.5 |            0.7 | Integer arithmetic                              |
| floats     |   41.8 |  19.5 |            2.1 | Mandelbrot set                                  |
| objects    |   10.7 |   5.2 |            2.1 | 300 small tables, or structs                    |
| sieve      |   27.2 |  36.6 |            0.7 | Table, or array in linear memory                |
| heapsort   |   17.1 |  13.0 |            1.3 | The same with reads and comparisons             |
| strings    |    8.3 |  23.9 |            0.3 | Formatting, issimo does this in native code     |
| host calls |   36.0 |  14.8 |            2.4 | Calls of a Rust function                        |

With `opt-level = 3`, wasmi needs 3 to 19% less instructions. issimo needs 5 to 22% less for calls, objects, and
strings, but loops with arithmetic or arrays are not faster, or even up to 4% slower.

|                                   | issimo  | wasmi                                       |
| --------------------------------- | ------: | ------------------------------------------- |
| Added to the firmware, `"s"`      | 278KB   | 756KB                                       |
| Added to the firmware, `3`        | 379KB   | 859KB                                       |
| Heap after loading                | 19.5KB  | 78.9KB, 65.5KB of it are the linear memory  |
| Highest heap usage                | 110.8KB | 91.0KB                                      |
| Native stack                      | 2.4KB   | 6.5KB                                       |

A page of linear memory has 64KB, and all arrays of the benchmarks are part of it. Tables in Lua need a lot more memory
than arrays in Rust: 146 bytes for an object with 5 fields, and 5 bytes for each element of an array (and up to half
of that again as free space).

## Run

In addition to the requirements of [`tests/esp32`](../esp32), this needs the source code of the fork of QEMU by
Espressif, built with support for plugins, and the Rust target `wasm32-unknown-unknown` of the stable toolchain. Set
`ISSIMO_BENCH_QEMU` to the folder of QEMU, inside of WSL on Windows.

```sh
cargo run --release
# Only one of them, for its size and highest heap usage
cargo run --release --no-default-features --features lua
```
