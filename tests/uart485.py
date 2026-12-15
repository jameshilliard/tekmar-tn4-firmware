# /// script
# requires-python = ">=3.10"
# dependencies = ["unicorn==2.1.4"]
# ///
"""Run both host protocols and all four field transceivers on the linked 485 image."""

import argparse
import struct
import sys
from collections import defaultdict, deque
from pathlib import Path

from unicorn import UC_ARCH_ARM, UC_HOOK_CODE, UC_MODE_ARM, Uc
from unicorn.arm_const import UC_ARM_REG_R0

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
from check_image import check
from frames import Decoder, encode
from smoke import protected_bits
from interrupts import Interrupts

# Independent electrical oracle: RX, timer, capture channel, TX in terminal order.
LINES = [(4, 0, 1, 28), (11, 1, 1, 13), (6, 0, 2, 22), (10, 1, 0, 17)]
STATUS = bytes.fromhex("7f700000")
PEER = bytes.fromhex("12300001a5")
EXT = 0x544BF000
EDIT = EXT + 17
EDIT_KEY = bytes.fromhex("00 12 01 0500 00 00 1f 05 0102030405 0202030405")
BASELINE_REQUEST = bytes.fromhex("6d70000b 0500 12 01000000 00000000")
BASELINE = bytes.fromhex("6e712848 0500 1f 0102030405")
STOCK_UPDATE = bytes.fromhex("6df12089 1201 0500 0102030409")
STALE_UPDATE = bytes.fromhex("6df00009 1201 0500 0202030405")
DATE_TIME = 0x1A7
CLOCK = bytes.fromhex("e807 02 03 04 05 06")
CLOCK_FRAME = bytes.fromhex("71f00005 06 2c 01 02 18")


def rpc(service, method, body=b""):
    return struct.pack("<BI", service, method) + body


def run(path, ram, fast):
    image = path.read_bytes()
    check(image, ram=ram, target=(485, 1))
    cpu = Uc(UC_ARCH_ARM, UC_MODE_ARM)
    if not ram:
        cpu.mem_map(0, 256 * 1024)
    for a, n in [
        (0x40000000, 32768),
        (0x7FD00000, 8192),
        (0x7FFFF000, 4096),
        (0xE01FC000, 4096),
        (0xE002C000, 4096),
        (0xE0014000, 4096),
    ]:
        cpu.mem_map(a, n)
    base = 0x40001000 if ram else 0
    cpu.mem_write(base, image)
    cpu.mem_write(0xE01FC088, struct.pack("<I", 1 << 10))
    cpu.mem_write(0x7FD00000, b"\xa5" * 8192)
    now = dll = dlm = lcr = acr = 0
    armed = None
    rx, events = deque(), deque()
    serial = bytearray()
    packets = []
    decoder = Decoder(literal_header=True)
    timers = [defaultdict(int), defaultdict(int)]
    irq = Interrupts(cpu, path, timers, ram)
    gpio = defaultdict(int)
    direction, latch = 0, 0
    input_levels = [False] * 4
    drive = [[] for _ in LINES]
    waves = [[] for _ in LINES]
    raw = False
    done = False
    stage = "rate"
    entered = 0
    # Assert these roles remain untouched: unpopulated fifth line, ISP, reset.
    protected = (1 << 21) | (1 << 29) | (1 << 14) | (1 << 23)
    gpio[0x14] = (1 << 1) | (1 << 5)  # contact 0 active, polarity inputs low

    def call(method, body=b"", update=False):
        rx.extend(encode(6, rpc(0 if update else 1, method, body), literal_header=raw))

    def reply(method, body, update=False):
        return (6, rpc(3 if update else 4, method, body)) in packets

    def inject(ports, body):
        for i, bit in enumerate(protected_bits(body) + "0" * 18):
            for p in ports:
                events.append((now + (1 + i) * 2500, p, bit == "1"))

    def level(p, at):
        nonlocal gpio
        pin, t, ch, tx = LINES[p]
        high = input_levels[p] or bool(direction & latch & (1 << tx))
        if high != bool(gpio[0x14] & (1 << pin)):
            gpio[0x14] ^= 1 << pin
            if (timers[t][0x28] >> (3 * ch)) & (1 if high else 2):
                timers[t][0x2C + 4 * ch] = at
                timers[t][0] |= 1 << (4 + ch)

    def next_stage(name):
        nonlocal stage, entered
        stage, entered = name, now

    def trace_tx(port, body):
        return any(
            k == 0xD0 and v[:2] == bytes([1, port]) and v[6:-2] == body
            for k, v in packets
        )

    def mux_port_zero(busy):
        # Temporarily reserve TX (P0.28) for its alternate peripheral.
        reg, bit = 0xE002C004, 1 << 24
        mux = int.from_bytes(cpu.mem_read(reg, 4), "little")
        cpu.mem_write(reg, struct.pack("<I", mux | bit if busy else mux & ~bit))

    def advance():
        nonlocal raw
        assert now - entered < 4_000_000, (
            stage,
            [(k, v[:12].hex()) for k, v in packets[-12:]],
            (dll, dlm),
        )
        if stage in ("mode", "normal", "isp"):
            method = EXT + (0x1b if stage == "isp" else 2)
            busy = (6, rpc(3, EXT + 6, struct.pack("<IB", method, 1)))
            if stage == "isp":
                busy = (6, rpc(3, method, b"\x03abcdefgh"))
            if busy in packets:
                packets.remove(busy)
                call(
                    method,
                    {"mode": b"\1\1", "normal": bytes(2), "isp": b"\x01abcdefgh"}[stage],
                    True,
                )
        if stage == "rate" and now > 450000:
            if fast and armed is None:
                if not rx:
                    rx.append(0)
                next_stage("training")
            else:
                call(0x1002)
                next_stage("identify")
        elif stage == "training" and armed is not None and not acr and dll == 16:
            call(0x1002)
            next_stage("identify")
        elif stage == "identify" and reply(0x1002, b"\1"):
            call(EXT + 1)
            call(EXT + 4)
            call(EXT + 0x1d)
            call(0x1000, bytes([0]))
            call(EXT + 11, b"\x01", True)
            call(EXT + 11, b"\x8e", True)
            call(EXT + 11)
            next_stage("capabilities")
        elif stage == "capabilities" and reply(EXT + 11, b"\x0f" + bytes(20)):
            assert reply(EXT + 11, b"\x8e", True)
            assert reply(EXT + 0x1d, b"\x00")
            assert any(
                k == 6 and v.startswith(rpc(4, EXT + 1, b"\10\0\4")) for k, v in packets
            )
            info = 0x100 if ram else 0x1100
            assert reply(EXT + 4, image[info:info + 52]) and reply(0x1000, bytes([0, 1]))
            call(EDIT, EDIT_KEY, True)
            next_stage("guard-read")
        elif stage == "guard-read" and trace_tx(0, BASELINE_REQUEST):
            next_stage("peer-turnaround")
        elif stage == "peer-turnaround" and now - entered > 60_000:
            inject((0,), BASELINE)
            next_stage("receiving-baseline")
        elif stage == "receiving-baseline" and now - entered > 25_000:
            # The stock write is queued while the peer's baseline is on the wire.
            rx.extend(
                encode(1, bytes([0, 1]) + bytes(4) + STOCK_UPDATE, literal_header=True)
            )
            next_stage("guard-result")
        elif stage == "guard-result" and trace_tx(0, STOCK_UPDATE):
            results = [v[5:] for k, v in packets if k == 6 and v[:5] == rpc(2, EDIT)]
            if not results:
                return
            assert results == [bytes([0, 1, 1, 0xFF])], results  # Changed, never sent
            assert not any(w.startswith(protected_bits(STALE_UPDATE)) for w in waves[0])
            mux_port_zero(True)
            call(DATE_TIME, CLOCK, True)
            next_stage("broadcast-pin-busy")
        elif (
            stage == "broadcast-pin-busy"
            and reply(DATE_TIME, CLOCK, True)
            and now - entered > 100_000
        ):
            mux_port_zero(False)
            next_stage("broadcast-pin-free")
        elif stage == "broadcast-pin-free" and all(
            trace_tx(p, CLOCK_FRAME) for p in range(4)
        ):
            prefix = protected_bits(CLOCK_FRAME)
            assert all(sum(w.startswith(prefix) for w in log) == 1 for log in waves)
            next_stage("peer-gap")
        elif stage == "peer-gap" and now - entered > 60_000:
            inject(range(4), PEER)
            next_stage("stock-rx")
        elif stage == "stock-rx" and all(
            any(
                k == 1 and v[0:2] == bytes([0, 1 << p]) and v[6:] == PEER
                for k, v in packets
            )
            for p in range(4)
        ):
            if not all(
                any(
                    k == 0xD0 and v[:2] == bytes([0, p]) and v[6:-1] == PEER
                    for k, v in packets
                )
                for p in range(4)
            ):
                return  # last trace can still be in the UART queue
            # Reserved literal length (47), noncontiguous mask (buses 0 and 3).
            body = bytes([0x12, 0x30, 0, 37]) + bytes([0xCA]) * 37
            rx.extend(encode(1, bytes([0, 9]) + bytes(4) + body, literal_header=True))
            next_stage("stock-tx")
        elif stage == "stock-tx":
            body = bytes([0x12, 0x30, 0, 37]) + bytes([0xCA]) * 37
            if not all(
                any(k == 1 and v[1] == 1 << p and v[6:] == body for k, v in packets)
                for p in (0, 3)
            ):
                return
            prefix = protected_bits(body)
            assert [
                p
                for p, log in enumerate(waves)
                if any(w.startswith(prefix) for w in log)
            ] == [0, 3]
            call(EXT + 2, b"\1\1", True)
            next_stage("mode")
        elif stage == "mode" and reply(EXT + 2, b"\1\1", True):
            raw = True
            for p in range(4):
                rx.extend(
                    encode(1, bytes([0, p]) + bytes(4) + STATUS, literal_header=True)
                )
            rx.extend(encode(1, bytes([0, 4]) + bytes(4) + STATUS, literal_header=True))
            next_stage("raw-tx")
        elif stage == "raw-tx" and all(
            (1, bytes([2, p, 2, 1])) in packets for p in range(4)
        ):
            assert (1, bytes([3, 4, 2])) in packets
            assert all(
                any(w.startswith(protected_bits(STATUS)) for w in log) for log in waves
            )
            inject(range(4), PEER)
            next_stage("raw-rx")
        elif stage == "raw-rx" and all(
            any(
                k == 1 and v[:2] == bytes([0, p]) and v[6:-1] == PEER
                for k, v in packets
            )
            for p in range(4)
        ):
            call(EXT + 2, bytes(2), True)
            next_stage("normal")
        elif stage == "normal" and reply(EXT + 2, bytes(2), True):
            raw = False
            call(EXT + 0x1b, b"\x01abcdefgh", update=True)
            next_stage("isp")

    def gpio_write(_, off, size, value, data):
        nonlocal direction, latch
        if off in (0, 0x18, 0x1C):
            assert value & protected == 0, (off, value)
            for p, (*_, pin) in enumerate(LINES):
                bit = 1 << pin
                if off == 0 and (value ^ direction) & bit:
                    if value & bit:
                        drive[p].append(str(int(bool(latch & bit))))
                    else:
                        waves[p].append("".join(drive[p]))
                        drive[p].clear()
                elif off != 0 and direction & value & bit:
                    drive[p].append(str(int(off == 0x18)))
            if off == 0:
                direction = value
            elif off == 0x18:
                latch |= value
            else:
                latch &= ~value
            for p in range(4):
                level(p, now)
        if off in (0x38, 0x3C):
            gpio[0x34] = gpio[0x34] | value if off == 0x38 else gpio[0x34] & ~value
        gpio[off] = value

    cpu.mmio_map(
        0x3FFFC000, 4096, lambda _, off, *args: gpio[off], None, gpio_write, None
    )

    def timer_read(_, off, size, t):
        nonlocal now, dll, dlm, acr
        if off == 8:
            if t == 0:
                now += 48
                irq.advance(now)
                cpu.mem_write(0xE0014008, struct.pack("<I", now))
                while events and events[0][0] <= now:
                    at, p, high = events.popleft()
                    input_levels[p] = high
                    level(p, at)
                if acr and now - armed > 350000:
                    acr, dll, dlm = 0, 33, 0
                    rx.extend([6, 0x35])
                advance()
            return now
        return timers[t][off]

    def timer_write(_, off, size, value, t):
        timers[t][off] = timers[t][off] & ~value if off == 0 else value
        if off == 0x28:
            assert value & ~(0x1F8 if t == 0 else 0x3F) == 0

    for t, a in enumerate((0xE0004000, 0xE0008000)):
        cpu.mmio_map(a, 4096, timer_read, t, timer_write, t)

    def uart_read(_, off, size, data):
        if off == 0x14:
            return (
                0x60
                | bool(rx)
                | (8 if stage == "training" and rx and armed is None else 0)
            )
        if off == 0x20:
            return acr
        if lcr & 0x80:
            return dll if off == 0 else dlm
        assert off == 0
        return rx.popleft()

    def uart_write(_, off, size, v, data):
        nonlocal lcr, dll, dlm, acr, armed
        if off == 12:
            lcr = v
        elif lcr & 0x80 and off in (0, 4):
            if off == 0:
                dll = v
            else:
                dlm = v
        elif off == 0x20:
            acr = v & 7
            if acr:
                armed = now
        elif off == 0:
            serial.append(v)
            packets.extend(decoder.feed([v]))

    cpu.mmio_map(0xE000C000, 4096, uart_read, None, uart_write, None)

    def iap(uc, *_):
        nonlocal done
        assert not rx and stage == "isp" and reply(EXT + 0x1b, b"\x01abcdefgh", True)
        assert uc.mem_read(uc.reg_read(UC_ARM_REG_R0), 4) == struct.pack("<I", 57)
        assert uc.mem_read(0xE01FC080, 4) == bytes(4)  # PLL disconnected
        assert uc.mem_read(0xE01FC000, 4) == bytes(4)  # MAM disabled for ISP
        assert (dlm << 8 | dll) == (16 if fast else 313)
        assert not direction and not timers[0][4] and not timers[1][4]
        done = True
        uc.emu_stop()

    cpu.hook_add(UC_HOOK_CODE, iap, begin=0x7FFFFFF0, end=0x7FFFFFF0)
    cpu.emu_start(base, 0x7FFFFFFC, count=160_000_000)
    assert done, (stage, now)
    free = irq.check(cpu, stopped=True, all_timers=True)
    print(
        f"485 at {187500 if fast else 9600}: four physical RX/TX lines, stock masks, "
        f"Normal trace, extended Raw, absent port rejected, ROM handoff; IRQ stack free {free}"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ram", action="store_true")
    parser.add_argument("image", type=Path)
    args = parser.parse_args()
    for fast in (False, True):
        run(args.image, args.ram, fast)
