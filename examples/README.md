# Examples

The examples of the [README](../README.md), as programs that run on a computer. Every script in
[`scripts/`](scripts) is compiled by [`build.rs`](build.rs) and included in the programs as bytecode, like in a
firmware. `issimo` is used without the `compiler` feature.

| Program                                          | Shows                                                    |
| ------------------------------------------------ | -------------------------------------------------------- |
| [`getting_started`](src/bin/getting_started.rs)  | A script with a function of the firmware                 |
| [`pause`](src/bin/pause.rs)                      | Pausing a script with an `Interrupt`                     |
| [`modules`](src/bin/modules.rs)                  | `require`, and checking the imports before installing    |
| [`apps`](src/bin/apps.rs)                        | Two isolated scripts in the same `Lua` instance          |
| [`errors`](src/bin/errors.rs)                    | A traceback of an error, and warnings                    |
| [`time`](src/bin/time.rs)                        | The `os` library, with the clocks of the firmware        |

```sh
cargo run -p issimo-examples --bin getting_started
```

`cargo test -p issimo-examples` runs all of them and checks their output.

[`esp32`](esp32) is a minimal firmware for the ESP32-S3, which runs a script that blinks an LED.
