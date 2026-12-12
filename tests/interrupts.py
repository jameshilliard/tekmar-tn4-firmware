"""ARM7 exceptions and the LPC2146 VIC subset used by the linked firmware."""

import subprocess

from unicorn import UC_HOOK_CODE
from unicorn.arm_const import (
    UC_ARM_REG_CPSR,
    UC_ARM_REG_LR,
    UC_ARM_REG_PC,
    UC_ARM_REG_SPSR,
)

SOFT = 1 << 1
TIMERS = (1 << 4) | (1 << 5)
MASKED = 0x80
THUMB = 0x20


class Interrupts:
    def __init__(self, cpu, path, timers, ram):
        self.enabled = self.pending = self.entries = 0
        self.sources = 0
        self.soft_entries = 0
        self.repend = False
        self.timers = timers
        self.matches = set()
        self.before_resume = None
        self.clock = 0
        syms = {
            row[2]: int(row[0], 16)
            for line in subprocess.check_output(
                ["arm-none-eabi-nm", path.with_suffix("")], text=True
            ).splitlines()
            if len(row := line.split()) == 3
        }
        self.symbols = syms
        self.start = syms["__stack_top"]
        self.size = syms["__irq_stack_top"] - self.start
        cpu.mem_write(self.start, b"\xa5" * self.size)
        self.ram = ram
        if ram:
            cpu.mem_map(0, 4096)
        cpu.mmio_map(0xFFFFF000, 4096, self.read, None, self.write, None)
        # A deterministic exception boundary in foreground Thumb code, just
        # before it would mask interrupts. Execute the real vector at 0x18.
        at = syms["__Thumbv4ABSLongBXThunk_arm7_mask_interrupts"]
        cpu.hook_add(UC_HOOK_CODE, self.interrupt, begin=at, end=at)

    def advance(self, now):
        # Unlike the capture registers, MR0..3 latch an IRQ on equality
        # even when the line never changes. Do not reset or stop either TC.
        elapsed = (now - self.clock) & 0xffffffff
        for index, regs in enumerate(self.timers):
            enabled = regs.get(0x14, 0)
            if not enabled:
                continue
            assert not enabled & ~0x249
            for channel in range(4):
                if enabled & (1 << (channel * 3)):
                    due = regs[0x18 + 4 * channel]
                    if 0 < ((due - self.clock) & 0xffffffff) <= elapsed:
                        regs[0] = regs.get(0, 0) | (1 << channel)
                        self.matches.add((index, channel))
        self.clock = now

    def status(self):
        t0, t1 = self.timers
        return self.enabled & (
            self.pending | (16 if t0.get(0) else 0) | (32 if t1.get(0) else 0)
        )

    def read(self, cpu, off, size, data):
        assert off == 0 and size == 4
        assert cpu.reg_read(UC_ARM_REG_CPSR) & MASKED
        return self.status()

    def write(self, cpu, off, size, value, data):
        assert size == 4
        if off == 0x0C:
            assert value == 0
        elif off == 0x10:
            assert value == TIMERS | SOFT and self.pending == SOFT
            assert cpu.mem_read(0xE01FC040, 4) == (2 if self.ram else 1).to_bytes(4, "little")
            if self.ram:
                cpu.mem_write(0, bytes(cpu.mem_read(0x40000000, 64)))
            self.enabled |= value
        elif off == 0x14:
            self.enabled &= ~value
        elif off == 0x18:
            assert value == SOFT
            self.pending |= value
        elif off == 0x1C:
            self.pending &= ~value
            # A second wake while handling the first must survive until
            # exception return, not reenter poll or be cleared on exit.
            if self.enabled and not self.repend:
                self.repend = True
                self.pending |= SOFT
        else:
            raise AssertionError(hex(off))

    def interrupt(self, cpu, pc, size, data):
        if self.before_resume is not None and not cpu.reg_read(UC_ARM_REG_CPSR) & MASKED:
            self.before_resume()
        sources = self.status()
        if not sources:
            return
        saved = cpu.reg_read(UC_ARM_REG_CPSR)
        if saved & MASKED:
            return
        assert saved & THUMB and saved & 31 == 0x13
        self.entries += 1
        if sources & SOFT:
            self.soft_entries += 1
        self.sources |= sources
        cpu.reg_write(UC_ARM_REG_CPSR, (saved & ~0x3F) | MASKED | 0x12)
        cpu.reg_write(UC_ARM_REG_SPSR, saved)
        cpu.reg_write(UC_ARM_REG_LR, pc + 4)
        cpu.reg_write(UC_ARM_REG_PC, 0x18)

    def check(self, cpu, *, stopped, all_timers, rescheduled=False):
        assert self.repend and self.soft_entries == 2 + int(rescheduled), self.soft_entries
        if all_timers:
            assert self.sources == TIMERS | SOFT
        if stopped:
            assert not self.enabled and not self.pending
            assert not any(timer.get(0x14) for timer in self.timers)
            assert cpu.reg_read(UC_ARM_REG_CPSR) & 0xC0 == 0xC0
        paint = bytes(cpu.mem_read(self.start, self.size))
        free = len(paint) - len(paint.lstrip(b"\xa5"))
        assert 96 <= free < self.size, free
        return free
