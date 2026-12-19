# Tests on the ESP32-S3

Firmware that tests issimo in QEMU. It is a separate workspace, because it needs the Xtensa toolchain. It tests
what can't be tested on a computer:

  * All scripts of the normal tests, as bytecode in flash memory and compiled on the device
  * Running out of memory, with a limit and with the real allocator
  * `Interrupt` and `Lua::execute_async` with the interrupt handler of a hardware timer
  * The native stack that the compiler needs for nested code

Only `scripts_with_psram` uses PSRAM, everything else runs with a heap of 200KB in the internal RAM.

## Setup

```sh
cargo install espup espflash --locked
espup install --toolchain-version 1.97.0.0 --name esp-1.97 --targets esp32s3
```

Python and the [fork of QEMU by Espressif](https://github.com/espressif/qemu/releases) are also required. Download
`qemu-xtensa-softmmu` and extract it to `.tools/`, so that `.tools/qemu/bin/qemu-system-xtensa` exists. It can
also be in the `PATH`, or set `ISSIMO_QEMU` to the path of the program.

On Windows, the linker `xtensa-esp32s3-elf-gcc` has to be in the `PATH`, `espup` takes care of this.

## Run

In this folder:

```sh
cargo run --release
```

The exit code is not 0 if a test fails, or if there is no result after three minutes.

QEMU does not emulate the timing of the CPU, caches, and flash memory, so the times are not a benchmark. To run the
same firmware on a board with octal PSRAM, like the ESP32-S3R8:

```sh
cargo build --release
espflash flash --monitor target/xtensa-esp32s3-none-elf/release/issimo-esp32-tests
```
