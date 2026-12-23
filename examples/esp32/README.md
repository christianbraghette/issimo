# Example firmware for the ESP32-S3

A minimal firmware that runs [`src/main.lua`](src/main.lua) from flash memory. The script blinks an LED on GPIO 2
with `set_led` and `sleep_ms`, two functions of the firmware, and prints to the serial port. It is compiled by
[`build.rs`](build.rs), so the firmware does not contain the compiler.

It is a separate workspace, because it needs the Xtensa toolchain:

```sh
cargo install espup espflash --locked
espup install --toolchain-version 1.97.0.0 --name esp-1.97 --targets esp32s3
```

On Windows, the linker `xtensa-esp32s3-elf-gcc` has to be in the `PATH`, `espup` takes care of this.

## Run

With a board connected, in this folder:

```sh
cargo run --release
```

The output is:

```text
hello from Lua on ESP32-S3
blinked 5 times, 12540 bytes in use
script has finished
```

It also runs in QEMU, see [`tests/esp32`](../../tests/esp32) for the setup:

```sh
cargo build --release
espflash save-image --chip esp32s3 --merge --flash-size 4mb target/xtensa-esp32s3-none-elf/release/issimo-esp32-example flash.bin
qemu-system-xtensa -machine esp32s3 -display none -serial stdio -drive file=flash.bin,if=mtd,format=raw
```
