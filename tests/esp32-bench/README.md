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
| fib        |   66.4 |  26.0 |            2.6 | Function calls                                  |
| integers   |   69.0 |  72.5 |           0.95 | Integer arithmetic                              |
| floats     |   50.6 |  19.5 |            2.6 | Mandelbrot set                                  |
| sieve      |   37.6 |  36.6 |            1.0 | Table, or array in linear memory                |
| heapsort   |   20.4 |  13.0 |            1.6 | The same with reads and comparisons             |
| strings    |    8.3 |  23.9 |            0.3 | Formatting, issimo does this in native code     |
| host calls |   37.0 |  14.8 |            2.5 | Calls of a Rust function                        |

With `opt-level = 3`, issimo needs 3 to 23% less instructions, and wasmi 3 to 19%.

|                                   | issimo  | wasmi                                       |
| --------------------------------- | ------: | ------------------------------------------- |
| Added to the firmware, `"s"`      | 278KB   | 756KB                                       |
| Added to the firmware, `3`        | 379KB   | 859KB                                       |
| Heap after loading                | 19.5KB  | 78.9KB, 65.5KB of it are the linear memory  |
| Highest heap usage                | 104.4KB | 91.0KB                                      |
| Native stack                      | 2.4KB   | 6.5KB                                       |

A page of linear memory has 64KB, and all arrays of the benchmarks are part of it. Tables in Lua need a lot more memory
than arrays in Rust.

## Run

In addition to the requirements of [`tests/esp32`](../esp32), this needs the source code of the fork of QEMU by
Espressif, built with support for plugins, and the Rust target `wasm32-unknown-unknown` of the stable toolchain. Set
`ISSIMO_BENCH_QEMU` to the folder of QEMU, inside of WSL on Windows.

```sh
cargo run --release
# Only one of them, for its size and highest heap usage
cargo run --release --no-default-features --features lua
```
