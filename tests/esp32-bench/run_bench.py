"""Runs the benchmark and prints the number of executed instructions. Used by `cargo run`.

See README.md for the requirements.
"""

import os
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).parent.resolve()
QEMU = os.environ.get("ISSIMO_BENCH_QEMU", "~/ewos-qemu/qemu")
TIMEOUT = 300  # seconds


def linux_path(path):
    path = Path(path).resolve()
    if os.name != "nt":
        return str(path)
    return f"/mnt/{path.drive[0].lower()}{path.as_posix()[2:]}"


def main():
    elf = Path(sys.argv[1]).resolve()
    image = elf.with_name(elf.name + "-flash.bin")
    subprocess.run(["espflash", "save-image", "--chip", "esp32s3", "--merge", "--flash-size", "4mb", elf, image],
                   check=True, stdout=subprocess.DEVNULL)
    plugin = linux_path(elf.with_name("count.so"))
    # QEMU does not work with a pipe and files of Windows, so everything is in a temporary folder of Linux.
    script = f"""set -e
        dir=$(mktemp -d)
        trap 'kill $pid 2>/dev/null; rm -r $dir' EXIT
        gcc -O2 -shared -fPIC -Wall -I {QEMU}/include/qemu $(pkg-config --cflags glib-2.0) \
            '{linux_path(HERE / "count.c")}' -o $dir/count.so
        cp '{linux_path(image)}' $dir/flash.bin
        {QEMU}/build/qemu-system-xtensa -L {QEMU}/pc-bios -machine esp32s3 \
            -display none -monitor none -nic none -serial file:$dir/serial -no-reboot \
            -drive file=$dir/flash.bin,if=mtd,format=raw -plugin $dir/count.so \
            < /dev/null > /dev/null 2> $dir/counts &
        pid=$!
        for i in $(seq {TIMEOUT}); do
            sleep 1
            grep -qE 'BENCHMARK FINISHED|FAILED' $dir/serial 2>/dev/null && break
            kill -0 $pid 2>/dev/null || break
        done
        cat $dir/counts $dir/serial"""
    shell = ["wsl", "--"] if os.name == "nt" else []
    # As a file, because `wsl` would expand variables in an argument.
    output = subprocess.run([*shell, "bash", "-s"], input=script.encode(), check=True,
                            stdout=subprocess.PIPE).stdout.decode("utf-8", "replace")
    counts = [int(count) for count in re.findall(r"^COUNT (\d+)", output, re.M)]
    lines = output.replace("\r", "").split("\n")
    if "BENCHMARK FINISHED" not in lines:
        sys.exit(output + "\nthe benchmark has failed, or the time limit was reached")

    print(f"flash image: {flash_size(elf, image):,} bytes")
    results = [line for line in lines if "{}" in line or " program: " in line]
    if len(counts) != sum("{}" in line for line in results):
        sys.exit("the number of results is wrong")
    for line in results:
        if "{}" in line:
            count = counts.pop(0)
            line = line.replace("{}", f"{count:,}")
            # Check the plugin with a loop of a known length.
            expected = re.search(r"expected (\d+)", line)
            if expected and abs(count - int(expected[1])) > 100:
                sys.exit(f"the number of instructions is wrong: {line}")
        print(line)


def flash_size(elf, image):
    """Without the bootloader and the empty space"""
    app = image.with_name(elf.name + "-app.bin")
    subprocess.run(["espflash", "save-image", "--chip", "esp32s3", elf, app], check=True, stdout=subprocess.DEVNULL)
    return app.stat().st_size


if __name__ == "__main__":
    main()
