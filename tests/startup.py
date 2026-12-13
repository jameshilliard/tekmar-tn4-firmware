# /// script
# requires-python = ">=3.10"
# dependencies = ["unicorn==2.1.4"]
# ///
"""Check reset through the clock switch on the linked flash images."""

import hashlib
import struct
import sys
from pathlib import Path

from unicorn import (
    UC_ARCH_ARM,
    UC_HOOK_BLOCK,
    UC_HOOK_CODE,
    UC_HOOK_MEM_READ,
    UC_HOOK_MEM_WRITE,
    UC_MEM_WRITE,
    UC_MODE_ARM,
    Uc,
)
from unicorn.arm_const import UC_ARM_REG_CPSR, UC_ARM_REG_R0

MAMCR, MAMTIM = 0xE01FC000, 0xE01FC004
PLLCON, PLLSTAT, PLLFEED = 0xE01FC080, 0xE01FC088, 0xE01FC08C
APBDIV = 0xE01FC100
FULL = [(MAMCR, 0), (MAMTIM, 3), (MAMCR, 2)]
APP = 4096
IAP = 0x7FFFFFF0
FLASH = 256 * 1024


def check_rejected(image, case):
    cpu = Uc(UC_ARCH_ARM, UC_MODE_ARM)
    cpu.mem_map(0, FLASH)
    cpu.mem_write(0, bytes(image).ljust(FLASH, b"\xff"))
    cpu.mem_map(0x40000000, 32768)
    cpu.mem_map(MAMCR, 4096)
    cpu.mem_map(0x7FFFF000, 4096)
    returned = False

    def outside_boot(uc, addr, size, _):
        nonlocal returned
        assert addr == IAP, (case, "executed unverified code", hex(addr))
        assert uc.reg_read(UC_ARM_REG_CPSR) & 0xC0 == 0xC0
        assert uc.mem_read(uc.reg_read(UC_ARM_REG_R0), 4) == struct.pack("<I", 57)
        assert uc.mem_read(MAMCR, 4) == uc.mem_read(PLLCON, 4) == bytes(4)
        returned = True
        uc.emu_stop()

    cpu.hook_add(UC_HOOK_BLOCK, outside_boot, begin=APP, end=0xFFFFFFFF)
    cpu.emu_start(0, 0xFFFFFFFF, timeout=10_000_000)
    assert returned, (case, "did not invoke ROM ISP")


def check_corruption(path):
    image = path.read_bytes()
    check_rejected(image[:APP], "erased application")
    check_rejected(image[:len(image) // 2], "partial application")
    bad = bytearray(image)
    bad[APP:2 * APP] = b"\xff" * APP
    check_rejected(bad, "missing commit page")
    for pos in (APP, 0x1200, len(image) // 2, len(image) - 1):
        bad = bytearray(image)
        bad[pos] ^= 1
        check_rejected(bad, hex(pos))
    for size in (0, APP, len(image) - 1, FLASH + 4, 0xFFFFFFFF):
        bad = bytearray(image)
        struct.pack_into("<I", bad, 0x1040, size)
        check_rejected(bad, f"length {size}")
    for pos in (0x1100, 0x1108, 0x110A):
        bad = bytearray(image)
        bad[pos] ^= 1
        bad[-32:] = hashlib.sha256(bad[:-32]).digest()
        check_rejected(bad, f"resealed identity {pos:#x}")
    print(f"{path.stem}: interrupted writes, corruption and mismatched identity entered ROM ISP")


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
            if not saw_ram:
                uc.hook_del(first_ram)
            saw_ram = True
        elif kind == UC_MEM_WRITE:
            if addr in (MAMCR, MAMTIM):
                writes.append((addr, value))
            elif addr == PLLFEED and value == 0x55 and uc.mem_read(PLLCON, 1) == b"\x03":
                assert saw_ram and writes == FULL * 2
                writes.append((PLLCON, 3))
            elif addr == APBDIV:
                writes.append((APBDIV, value))
                uc.emu_stop()

    # Check the first recovery stack access, then resume full RAM checks
    # after the digest loop to avoid millions of Python callbacks per boot.
    def watch_ram():
        return cpu.hook_add(UC_HOOK_MEM_READ | UC_HOOK_MEM_WRITE, access,
                            begin=0x40000000, end=MAMCR - 1)

    first_ram = watch_ram()
    cpu.hook_add(UC_HOOK_MEM_WRITE, access, begin=MAMCR, end=APBDIV)
    cpu.hook_add(UC_HOOK_CODE, lambda *_: watch_ram(), begin=APP, end=APP)
    cpu.emu_start(0, 0xFFFFFFFF, timeout=10_000_000)
    assert writes == FULL * 2 + [(PLLCON, 3)] + FULL + [(APBDIV, 1)], writes
    print(f"{path.stem}: full MAM before SRAM and after PLL connection verified")


if __name__ == "__main__":
    for arg in sys.argv[1:]:
        check(Path(arg))
        check_corruption(Path(arg))
