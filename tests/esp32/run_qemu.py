"""Runs the test firmware in QEMU. Used by `cargo run`, the argument is the ELF file.

This needs `espflash`, and the fork of QEMU by Espressif:
https://github.com/espressif/qemu/releases (qemu-xtensa-softmmu)
QEMU is taken from the environment variable ISSIMO_QEMU (the path of qemu-system-xtensa),
the folder `.tools/qemu` next to this file, or the PATH.
"""

import os
import shutil
import subprocess
import sys
import threading
from pathlib import Path

TIMEOUT = 180  # seconds
PASSED = "ALL TESTS PASSED"
# The last two are printed by the ROM after a crash, instead of a panic message.
FAILED = ("TESTS FAILED", "Guru Meditation", "rst:0x")


def find_qemu():
    path = os.environ.get("ISSIMO_QEMU")
    if path:
        return path
    local = Path(__file__).parent / ".tools" / "qemu" / "bin"
    path = shutil.which("qemu-system-xtensa", path=str(local)) or shutil.which("qemu-system-xtensa")
    if not path:
        sys.exit("qemu-system-xtensa not found, see README.md")
    return path


def main():
    elf = Path(sys.argv[1])
    image = elf.with_name(elf.name + "-flash.bin")
    subprocess.run(
        ["espflash", "save-image", "--chip", "esp32s3", "--merge", "--flash-size", "4mb", elf, image],
        check=True, stdout=subprocess.DEVNULL,
    )
    qemu = subprocess.Popen(
        [find_qemu(), "-machine", "esp32s3", "-m", "8M",
         "-global", "driver=ssi_psram,property=is_octal,value=true", "-display", "none", "-monitor", "none", "-nic", "none",
         "-serial", "stdio", "-no-reboot", "-drive", f"file={image},if=mtd,format=raw"],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    timer = threading.Timer(TIMEOUT, qemu.kill)
    timer.start()
    result = "no result: QEMU has stopped, or the time limit was reached"
    booted = False
    try:
        for line in qemu.stdout:
            line = line.decode("utf-8", "replace").rstrip()
            print(line, flush=True)
            if line == PASSED:
                result = None
                break
            # The first reset is the normal start.
            if line.startswith("rst:0x") and not booted:
                booted = True
            elif any(text in line for text in FAILED):
                result = "the tests have failed"
                break
    finally:
        timer.cancel()
        qemu.kill()
        qemu.wait()
    sys.exit(result)


if __name__ == "__main__":
    main()
