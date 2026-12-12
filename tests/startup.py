# /// script
# requires-python = ">=3.10"
# dependencies = ["unicorn==2.1.4"]
# ///
"""Check reset through the clock switch on the linked flash images."""

import struct
import sys
from pathlib import Path

from unicorn import (
    UC_ARCH_ARM,
    UC_HOOK_MEM_READ,
    UC_HOOK_MEM_WRITE,
    UC_MEM_WRITE,
    UC_MODE_ARM,
    Uc,
)

MAMCR, MAMTIM = 0xE01FC000, 0xE01FC004
PLLCON, PLLSTAT, PLLFEED = 0xE01FC080, 0xE01FC088, 0xE01FC08C
APBDIV = 0xE01FC100
FULL = [(MAMCR, 0), (MAMTIM, 3), (MAMCR, 2)]


def check(path):
    cpu = Uc(UC_ARCH_ARM, UC_MODE_ARM)
    cpu.mem_map(0, 256 * 1024)
    cpu.mem_write(0, path.read_bytes())
    cpu.mem_map(0x40000000, 32768)
    cpu.mem_map(0x7FD00000, 8192)
    cpu.mem_map(MAMCR, 4096)
    cpu.mem_write(PLLSTAT, struct.pack("<I", 1 << 10))  # PLL locked
    writes = []
    saw_ram = False

    def access(uc, kind, addr, size, value, _):
        nonlocal saw_ram
        if addr < MAMCR:
            # Both startup data copies and stack traffic require a fully
            # enabled MAM. Also catch spills during post-PLL reconfiguration.
            assert uc.mem_read(MAMCR, 8) == struct.pack("<II", 2, 3), (
                "SRAM without full MAM", hex(addr), writes
            )
            saw_ram = True
        elif kind == UC_MEM_WRITE:
            if addr in (MAMCR, MAMTIM):
                writes.append((addr, value))
            elif addr == PLLFEED and value == 0x55 and uc.mem_read(PLLCON, 1) == b"\x03":
                assert saw_ram and writes == FULL
                writes.append((PLLCON, 3))
            elif addr == APBDIV:
                writes.append((APBDIV, value))
                uc.emu_stop()

    cpu.hook_add(UC_HOOK_MEM_READ | UC_HOOK_MEM_WRITE, access, begin=0x40000000, end=APBDIV)
    cpu.emu_start(0, 0xFFFFFFFF, count=200_000)
    assert writes == FULL + [(PLLCON, 3)] + FULL + [(APBDIV, 1)], writes
    print(f"{path.stem}: full MAM before SRAM and after PLL connection verified")


if __name__ == "__main__":
    for arg in sys.argv[1:]:
        check(Path(arg))
