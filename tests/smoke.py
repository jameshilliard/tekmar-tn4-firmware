# /// script
# requires-python = ">=3.10"
# dependencies = ["unicorn==2.1.4"]
# ///
"""Run the release ARM image against binary UART, capture timers and five line transceivers."""

import argparse
import json
import os
import struct
import sys
from collections import deque
from pathlib import Path

from unicorn import UC_ARCH_ARM, UC_HOOK_CODE, UC_HOOK_MEM_WRITE, UC_MODE_ARM, Uc
from unicorn.arm_const import UC_ARM_REG_R0
from interrupts import Interrupts

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
from frames import Decoder, encode
from firmware_info import TARGETS_BY_NAME, FirmwareTarget

PORTS = [(4, 0, 1, 28), (11, 1, 1, 13), (6, 0, 2, 22), (10, 1, 0, 8), (2, 0, 0, 29)]
TRACE_BURST = 2 * len(PORTS)
UART_FIFO_BYTES = 16
CLIENT_STEP_US = 120_000
PEER_TURNAROUND_US = 30_000
BITS = "10001001000110000010000010000010000110100101000111000101111"
BODY = bytes.fromhex("12300001a5")
EDIT_KEY = bytes.fromhex("030018 0300 0000 07 03 010409 000409")
GROUP_KEY = bytes.fromhex("0300 01008000 3800 0703")
GROUP_READ = bytes.fromhex("6d70000b 3800 00 01008000 03000000")
TIMING_PORT = 3
TIMING_QUERY = bytes.fromhex("0300 00008000 0300 0000")
TIMING_STALL_US = 4_000
EDIT_READ = bytes.fromhex("6d70000b 030000 00008000 00000000")
EDIT_WRITE = bytes.fromhex("6df00007 0018 0300 000409")
TIMER_KEY = bytes.fromhex("02001f 7500 0000 03 02 0000 6801")
TIMER_WRITE = bytes.fromhex("6df00006 001f 7500 6801")
SCENE = bytes.fromhex("2ff00003 07e001")  # 483 scene 8, eight hours.
STAGE_PURGE = bytes.fromhex("39f00005 abf5018080")
STAGE_KEY = bytes.fromhex("039f03 abf5018080")
SERVICE_CYCLE = bytes.fromhex("b3f431c2 0320")
SERVICE_KEY = bytes.fromhex("03 b3f431c2 0320")
RAW_SENDS = (SCENE, bytes.fromhex("21f00002 0401"), bytes.fromhex("31f00005 1ebf100607"),
             bytes.fromhex("01000003 000102"), bytes.fromhex("20000001 01"))
RAW_READS = ((bytes.fromhex("6d70000b 100000 00008000 00000000"), bytes.fromhex("6e70060a 10007f 90020304050607")),
             (bytes.fromhex("6d70000b 380000 00008000 02000000"), bytes.fromhex("6e70060b 3800ff 7a 90020304050607")),
             (bytes.fromhex("6d70000b 090000 00008000 00000000"), bytes.fromhex("6e700608 09001f 000205070a")),
             (bytes.fromhex("17f00003 11 01 1b"), bytes.fromhex("57e250c5 19 01 1b1204")),
             (bytes.fromhex("17f00004 12 02 1922"), bytes.fromhex("57e250c8 1a 02 220006 190300")),
             (bytes.fromhex("1f600002 43a5"), bytes.fromhex("5f5250ce 43a5e7 01 410042caff00 08 3412 35")),
             (bytes.fromhex("1f400003 43a5e7"), bytes.fromhex("5f3250c6 43a5e7 08 7856")),
             (bytes.fromhex("35f00005 abf5000080"), bytes.fromhex("767ab603 ab0000")),
             (bytes.fromhex("6d70000b 260000 00008000 00000000"), bytes.fromhex("6e700605 260041 0408")),
             (bytes.fromhex("6d70000b 2e0000 00008000 00000000"), bytes.fromhex("6e700609 2e003f 3506 ca05 e404")))
TELEMETRY = ((1, bytes.fromhex("7cf25fca bc07 00c0 0000 19ff f9 ca")),
             (3, bytes.fromhex("7ce25fcb bc07 00c0 0000 19ff f9 ca35")),
             (2, bytes.fromhex("76f250c8 a4 62 2a 0000 07 0080")),
             (4, bytes.fromhex("777250cd 65 88 07 00 2c06 13 ff 00c0 e4 b005")),
             (2, bytes.fromhex("65f250c5 69 1006 0080")),
             (2, bytes.fromhex("66f250c4 81 2a 0a06")),
             (1, bytes.fromhex("723250ca 02 81 27 2206 29 2a2b 23 37")),
             (2, bytes.fromhex("64f250c9 00 06 c2 19 0a 64 56 67 e3")),
             (3, bytes.fromhex("767250c5 31 19 80 e435")),
             (1, bytes.fromhex("747250c2 cf 42")),
             (1, bytes.fromhex("74f250c7 bb 1e c3 e4 35 55 60")),
             (4, bytes.fromhex("757250c5 cb 36 3f ca 35")),
             (0, bytes.fromhex("6e7250c6 030007 07 03 05")),
             (4, bytes.fromhex("6f7250c4 65 f2 ca 35")),
             (4, bytes.fromhex("6f7250c3 68 0d ff")),
             (0, bytes.fromhex("57e250cc 19 03 220006 220106 1b1704 ca")),
             (0, bytes.fromhex("57e250c8 1a 02 22ff05 190300")),
             (2, bytes.fromhex("5f2250c7 43a5e7 08 ca35 e4")),
             (1, bytes.fromhex("410250c4 07 02 99 ca")),
             (1, bytes.fromhex("600250c1 03")),
             (1, bytes.fromhex("600250c2 f2 35")),
             (4, bytes.fromhex("60f250c3 04 10 e4")),
             (2, bytes.fromhex("6ef250c1 82")),
             (3, bytes.fromhex("6ff250c4 05 b400 ca")),
             (3, bytes.fromhex("70f250c2 91 35")),
             (0, bytes.fromhex("71f250c7 2d 63 ff ff ff 04 e4")),
             (4, bytes.fromhex("72f250c5 3205 3305 ca")),
             (4, bytes.fromhex("62f250cc bd d4 3500 ca00 00c0 e4 35 ca e4")))

def protected_bits(body):
    data = "".join(f"{byte:08b}" for byte in body)
    crc = 0x4599
    for bit in data:
        feedback = (crc >> 14) ^ int(bit)
        crc = ((crc << 1) & 0x7fff) ^ (0x4599 if feedback else 0)
    wire = ""
    for bit in "1" + data + f"{crc:015b}":
        # Stuff only between protected bits; the delimiter never takes a stuff bit.
        if wire.endswith(("00000", "11111")):
            wire += "0" if wire[-1] == "1" else "1"
        wire += bit
    return wire


def cache_request(bits):
    """Recognize only a CRC-checked, low-priority, read-only warmup frame."""
    if len(bits) < 136 or not bits.startswith("100101101"):
        return None
    plain = []
    at = 0
    while len(plain) < 1 + 15 * 8 and at < len(bits):
        if at >= 5 and bits[at-5:at] in ("00000", "11111"):
            at += 1
        if at == len(bits):
            return None
        plain.append(bits[at])
        at += 1
    body = int("".join(plain[1:]), 2).to_bytes(15, "big")
    nodes = int.from_bytes(body[7:11], "little")
    if (body[:4] == bytes.fromhex("2d70000b") and body[5] == 0 and not any(body[12:])
        and (nodes.bit_count() == 1 or nodes == 0x7fffffff and body[4] == body[11] == 0)
        and bits == protected_bits(body)):
        return body
    return None


def run(path, ram, fast=False, *, board, normal_reads=False, client_script=None, baud_trial=False, warmup=False, timer_trial=False):
    cpu = Uc(UC_ARCH_ARM, UC_MODE_ARM)
    base = 0x40001000 if ram else 0
    if not ram:
        cpu.mem_map(0, 0x40000)
    cpu.mem_map(0x40000000, 0x8000)
    cpu.mem_write(0x40000200, b"\xa5" * 0xe00)
    cpu.mem_write(base, path.read_bytes())
    for addr in (0x7FFFF000, 0xE002C000, 0xE01FC000, 0xE0014000):
        cpu.mem_map(addr, 0x1000)
    cpu.mem_write(0xE01FC088, struct.pack("<I", 1 << 10))
    timers = [{}, {}]
    irq = Interrupts(cpu, path, timers, ram)
    syms = irq.symbols
    cpu.mem_map(0x7FD00000, 8192)
    cpu.mem_write(0x7FD00000, b"\xa5" * 8192)
    def check_power(uc, access, addr, size, value, user):
        assert struct.unpack("<I", uc.mem_read(0xE01FC0C4, 4))[0] & (1 << 31)
    cpu.hook_add(UC_HOOK_MEM_WRITE, check_power,
                 begin=syms["__bss_start"], end=syms["__bss_start"])
    main, floor, top = syms["__main_start"], syms["__main_end"], syms["__stack_top"]
    if floor > main:
        cpu.mem_write(main, b"\xa5" * (floor - main))
    cpu.mem_write(floor, b"\xa5" * (top - floor))
    incoming = deque()
    burst = deque()
    next_byte = 0
    connect_at = None
    actual = []
    button, dip = 1 << 14, 1 << 7
    has_dip = board is FirmwareTarget.LATE_482
    saved_p07 = 0 if has_dip else dip
    if not has_dip:
        # Non-default direction, mask and mux must remain owned by the caller.
        cpu.mem_write(0xE002C000, struct.pack("<I", 3 << 14))
        def check_mux(uc, access, addr, size, value, user):
            assert value & (3 << 14) == 3 << 14
        cpu.hook_add(UC_HOOK_MEM_WRITE, check_mux, begin=0xE002C000, end=0xE002C000)
    gpio = {0: saved_p07, 0x10: saved_p07, 0x14: 2 | button | (dip if fast else 0),
            0x20: 0, 0x30: 0, 0x34: 0}
    boot_reporting_check = None
    pins = 0
    clock = 0
    # Warmup asserts the initial walk before independent timed verification.
    # The other scenarios cross the microsecond counter rollover at startup.
    counter_start = 0 if warmup else 0xFFFF0000
    uptime_offset = 0
    jump_at = None
    discovery_end = None
    retry_isp_at = None
    retry_mode_at = None
    edges = deque()
    panel_edges = deque()
    inventory_at = None
    queued_send_at = None
    queued_events = set()
    exchanges = [deque() for _ in PORTS]
    setting_exchange = exchanges[0]
    driven = [[] for _ in PORTS]
    external = [False] * len(PORTS)
    peers = set()
    peer_ack = [False] * len(PORTS)
    ack_prefixes = [set() for _ in PORTS]
    drive_start = [0] * len(PORTS)
    expected_rx_acks = set()
    received_rx_acks = set()
    expected_flags, observed_flags = set(), set()
    ack_seen = [False] * len(PORTS)
    raw_mode, raw_ack_mask = False, 0
    base_body = bytes.fromhex("12302025") + bytes.fromhex("ca352f") + bytes(34)
    base_echoes = set()
    raw_burst = [(1 if i % 2 == 0 else 4, bytes.fromhex("12300001") + bytes([i])) for i in range(12)]
    raw_retained = []
    base_finish_at = None
    burst_matches = 0
    worst_boundary = 0

    def match_enabled(port):
        _, t, ch, _ = PORTS[port]
        return timers[t].get(0x14, 0) & (1 << (3 * ch))

    def feed_edges():
        while edges and edges[0][0] <= clock:
            at, p, high = edges.popleft()
            external[p] = high
            level(p, high or peer_ack[p] or bool(gpio[0] & pins & 1 << PORTS[p][3]), at)

    response_stalls = set()

    def stall_response(at, ports, *, bad_crc=False):
        # Freeze the foreground before the final CRC sample. Only timer
        # interrupts may run until the last physical release.
        assert irq.before_resume is None
        observed = observed_flags if bad_crc else received_rx_acks
        targets = {(p, at) for p in ports}
        first = None

        def step():
            nonlocal clock, first
            if clock < at - 5000:
                return
            if first is None:
                first = clock
                assert first < at - 3750
            if targets <= observed:
                assert clock - first > (15000 if bad_crc else 2500)
                response_stalls.add("flag" if bad_crc else "ack")
                irq.before_resume = None
                return
            if not irq.status():
                times = [timers[t][0x18 + ch * 4] for p, (_, t, ch, _) in enumerate(PORTS)
                         if match_enabled(p)]
                if edges:
                    times.append(edges[0][0])
                assert times and clock < min(times) < at + 17000, (clock, at, times)
                clock = min(times)
                irq.advance(clock)
                feed_edges()
                assert irq.status(), (at, clock, targets - observed)

        irq.before_resume = step

    def five_line_stall():
        # During a base Raw broadcast, advance to four successive half-bit
        # deadlines while the foreground is stalled at one instruction. All
        # five matches must be pending together on each exception entry.
        nonlocal clock, burst_matches
        due = [timers[t][0x18 + 4 * ch] for p, (_, t, ch, _) in enumerate(PORTS)
               if match_enabled(p)]
        if len(due) != len(PORTS) or not all(driven):
            assert not burst_matches
            return
        assert max(due) - min(due) < 500, due
        clock = max(clock, max(due))
        irq.advance(clock)
        assert all(timers[t][0] & (1 << ch) for _, t, ch, _ in PORTS)
        burst_matches += 1
        if burst_matches == 4:
            irq.before_resume = None
    master, init = bytes.fromhex("7f700000"), bytes.fromhex("7df00000")
    line_wires = {protected_bits(body) + "0" * tail: body for body in (master, init) for tail in (3, 11)}
    probe_slots = {protected_bits(body) + "00" for body in (master, init)}
    # Independent class-zero read vectors. These do not count as a stock
    # discovery retry, and an enqueued scripted host read still gets its reply.
    sweep_bits = {protected_bits(bytes.fromhex(body)) for body in
                  ("01100000", "30700000", "31700000", "32700000", "2000000101", "3f700000")}
    # The addressed walk can now reach the cycle-read and snow-inventory
    # fixtures during foreground exchanges. Only allow those exact routes.
    addressed_sweeps = {
        protected_bits(bytes.fromhex("1f600002 0018")): {0, 3},
        protected_bits(bytes.fromhex("1f600002 2b16")): {4},
        protected_bits(bytes.fromhex("17f00003 020122")): {4},
    }
    sweep_bits.update(addressed_sweeps)
    probe_slots.update(bits + "00" for bits in sweep_bits)

    def allow_sweep(port, query):
        bits = protected_bits(query)
        addressed_sweeps.setdefault(bits, set()).add(port)
        sweep_bits.add(bits)
        probe_slots.add(bits + "00")

    line_sends = [[] for _ in PORTS]
    wire_log = deque(maxlen=12)
    cache_seen = set()
    cache_expected = {0, 2, 0x0b, 0x0f, 0x23, 0x24, 0x25}
    cache_done = None
    clock_frame = bytes.fromhex("71f00005 1b52 05190c")
    clock_ports = set()
    mode_services = []
    fault_words = []
    traces = []
    read_traces = []
    burst_traces = []
    congestion_reports = []
    trace_resume = 0
    trace_check_at = None
    miss_injected = False
    miss_released = False
    timing_modes = set()
    conflicts, interrupted, lost = {}, {}, set()
    raw_winner = bytes.fromhex("3f700000")
    backoff_after = 0
    client_output = bytearray()
    client_tick = 0
    client_done = False
    client_rx_ready = [0] * len(PORTS)
    client_replies = [deque() for _ in PORTS]

    def contend(p, loser, winner, tag):
        a, b = protected_bits(loser), protected_bits(winner)
        index = next(i for i, pair in enumerate(zip(a, b)) if pair[0] != pair[1])
        assert index >= 2 and a[index] == "0" and b[index] == "1" and p not in conflicts
        conflicts[p] = (a[:index + 1], b, tag)

    def compete(p, drive_bits):
        conflict = conflicts.get(p)
        if not conflict or len(drive_bits) != len(conflict[0]) or "".join(drive_bits) != conflict[0]:
            return
        prefix, bits, tag = conflicts.pop(p)
        at = drive_start[p]
        # Both peers drove the common prefix. The first different bit is
        # dominant at the physical input, and the gateway must relinquish TX.
        external[p] = True
        wire = bits + "0" * 18
        combined = list(edges)
        combined.extend((at + i * 2500, p, wire[i] == "1") for i in range(len(prefix), len(wire))
                        if wire[i] != wire[i - 1])
        edges.clear()
        edges.extend(sorted(combined))
        if not raw_mode or raw_ack_mask & (1 << p):
            expected_rx_acks.add((p, at + (len(bits) + 1) * 2500))
        interrupted[p] = (prefix + "0", tag)

    def line_progress():
        nonlocal phase, jump_at, discovery_end, inventory_at, connect_at
        if phase == "line-cold" and all(line_sends) and len(observed_flags) == 5:
            assert all([b for b, _ in tx] == [init] for tx in line_sends)
            if timer_trial:
                # Port 2, node 31 is outside the stock inventory. Only a
                # fresh identity and exact setting report authorize the update.
                phase = "edit-timer"
                peers.add(2)
                exchanges[2].extend((
                    (bytes.fromhex("6d70000b 0000 00 00000040 00000000"),
                     bytes.fromhex("6e7007c8 00001f 499d01 ca04")),
                    (bytes.fromhex("6d70000b 7500 00 00000040 00000000"),
                     bytes.fromhex("6e7007c5 750003 0000")),
                    (TIMER_WRITE, None),
                ))
                connect_host()
                return
            if warmup:
                phase = "offline-cache"
                # An empty 0014 report precedes identification, on a masterless line.
                inject(bytes.fromhex("6e7097c3 140000"), port=2)
                return
            if client_script is not None:
                for port, request, responses in client_script:
                    replies = []
                    for response in responses:
                        delay_ms, hex_body = (0, response) if isinstance(response, str) else response
                        replies.append((delay_ms * 1000, bytes.fromhex(hex_body)))
                    exchanges[port].append((bytes.fromhex(request), replies))
                    peers.add(port)
                phase = "client"
                return
            if normal_reads:
                # No UART input, subscriptions or trace while these frames arrive.
                assert not actual and not incoming and not training
                phase = "offline-traffic"
                end = inject(bytes.fromhex("123420c1 a5"), 1)
                connect_at = inject(bytes.fromhex("12342101 a5"), 1, after=end, bad_crc=True)
                stall_response(connect_at - 18 * 2500, [1], bad_crc=True)
                return
            if len(actual) < 4:
                return
            phase = "line-up"
            contend(1, master, bytes.fromhex("7ff05001 00"), "master")
            end = inject(bytes.fromhex("7ff00001 00"))
            inject(bytes.fromhex("7ff05000"), port=1, after=end)
        elif phase == "line-up" and all(any(b == master for b, _ in tx) for tx in line_sends[:2]):
            phase = "line-wait"
            # Only port 1 returns a usable map and suppresses its NetworkInit.
            end = inject(bytes.fromhex("7ff05001 05"), port=1)
            jump_at = inject(bytes.fromhex("7df05000"), port=1, after=end) + 20_000
        elif phase == "line-wait" and len(line_sends[0]) == 4:
            query_at, retry_at, init_at = (at for _, at in line_sends[0][1:])
            assert abs(retry_at - query_at - 30_000_000) < 250_000
            assert retry_at < init_at < retry_at + 1_000_000
            phase = "line-check"
            discovery_end = clock + 1_200_000
        elif phase == "line-backoff" and len(line_sends[2]) == 2:
            body, started = line_sends[2][-1]
            assert body == master
            idle_delay = started - uptime_offset - backoff_after
            assert 800_000 < idle_delay < 1_100_000, (idle_delay, tuple(wire_log))
            phase = "cycle-read"
            # A water-cycle announcement on port 1 is not a lock on port 3.
            end = inject(bytes.fromhex("77f05001 81"), port=1)
            end = inject(bytes.fromhex("6e700609 00003f 010000 0100 00"), port=3, after=end)
            exchanges[3].append((bytes.fromhex("6d700007 0900 00 00008000"), None))
            inject(bytes.fromhex("65f00605 0000000000"), port=3, after=end)
        elif phase == "snow-wait" and any(body == master for body, _ in line_sends[4]):
            # A snow status is the first addressed evidence on port 4.
            # Its sensor number is unrelated to header node 22.
            phase = "snow-inventory"
            exchanges[4].append((
                bytes.fromhex("6d700007 0000 2b 00002000"),
                bytes.fromhex("6e72b589 00003f 499d01 ca04 02"),
            ))
            inject(bytes.fromhex("17e2b585 0a0122 0005"), 4)

    def level(p, high, at):
        pin, t, ch, _ = PORTS[p]
        bit = 1 << pin
        if high == bool(gpio[0x14] & bit):
            return
        gpio[0x14] ^= bit
        flags = timers[t].get(0x28, 0) >> (3 * ch) & 7
        if flags & (1 if high else 2):
            timers[t][0x2C + 4 * ch] = at
            timers[t][0] = timers[t].get(0, 0) | (1 << (4 + ch))

    def gpio_write(uc, off, size, value, data):
        nonlocal pins, phase, inventory_at, jump_at, trace_resume, miss_released
        nonlocal cache_done, worst_boundary
        if not has_dip and off in (0, 0x10):
            assert value & dip
        if off in (0x18, 0x1C, 0):
            for p, exchange in enumerate(exchanges):
                tx = 1 << PORTS[p][3]
                drive_bits = driven[p]
                if off == 0 and value & tx and not gpio[0] & tx:
                    drive_start[p] = clock
                    ack_seen[p] = False
                    drive_bits.append("1" if pins & tx else "0")
                    if phase == "await-isp-flag" and p == 2:
                        assert pins & tx and any(port == p and abs(at - clock) < 625 for port, at in expected_flags)
                        phase = "isp-during-flag"
                        extension(5, update=True)
                        at_line_rate()
                    ack_prefixes[p].clear()
                    if p in peers and (not raw_mode or client_script is not None):
                        if not raw_mode:
                            ack_prefixes[p].update(probe_slots)
                        if exchange:
                            ack_prefixes[p].add(protected_bits(exchange[0][0]) + "00")
                elif off in (0x18, 0x1C) and gpio[0] & tx and value & tx:
                    if phase == "base-raw" and exchange:
                        late = clock - drive_start[p] - len(drive_bits) * 2500
                        assert 0 <= late < 625, (p, late)
                        worst_boundary = max(worst_boundary, late)
                    drive_bits.append("1" if off == 0x18 else "0")
                    prefix = "".join(drive_bits)
                    peer_ack[p] = (bool(ack_prefixes[p]) and prefix in ack_prefixes[p]) or (
                        p in peers and not raw_mode and prefix.endswith("00") and cache_request(prefix[:-2]) is not None
                    )
                    ack_seen[p] |= peer_ack[p]
                    compete(p, drive_bits)
                elif off == 0 and not value & tx and gpio[0] & tx:
                    client_rx_ready[p] = max(client_rx_ready[p], clock + PEER_TURNAROUND_US)
                    if phase == "timing-miss" and p == TIMING_PORT and miss_injected and not miss_released:
                        assert drive_bits == ["1", "0"], drive_bits
                        miss_released = True
                        drive_bits.clear()
                        continue
                    if p in interrupted:
                        expected, tag = interrupted.pop(p)
                        assert "".join(drive_bits) == expected and tag not in lost
                        lost.add(tag)
                        drive_bits.clear()
                        if tag != "master":
                            exchange.popleft()  # Raw ends here; the setting write is rebuilt.
                        continue
                    if drive_bits == ["1", "0"]:
                        if clock - drive_start[p] > 5000:
                            assert not raw_mode, "Raw mode drove a recovery flag"
                            flags = [f for f in expected_flags if f[0] == p and abs(f[1] - drive_start[p]) < 625]
                            assert len(flags) == 1, (phase, p, drive_start[p], expected_flags - observed_flags, list(wire_log))
                            flag, = flags
                            assert flag not in observed_flags and abs(clock - flag[1] - 15000) < 625
                            observed_flags.add(flag)
                            drive_bits.clear()
                            line_progress()
                            continue
                        slot, = (s for s in expected_rx_acks if s[0] == p and abs(s[1] - drive_start[p]) < 625)
                        assert slot not in received_rx_acks and abs(clock - slot[1] - 2500) < 625
                        received_rx_acks.add(slot)
                        drive_bits.clear()
                        continue
                    wire = "".join(drive_bits)
                    # A Normal sender without a peer ends at the ACK sample.
                    tail = 3 if not raw_mode and not ack_seen[p] else 11
                    if tail == 3:
                        expected_flags.add((p, drive_start[p] + (len(wire) - 1) * 2500))
                    wire_log.append((drive_start[p], "tx", p, wire[:48], len(wire)))
                    if (not raw_mode and wire[:-tail] in sweep_bits and
                        (not exchange or protected_bits(exchange[0][0]) != wire[:-tail])):
                        assert phase != "line-cold", "no status sweep without peer evidence"
                        assert p in addressed_sweeps.get(wire[:-tail], (p,)), (p, phase, wire)
                        drive_bits.clear()
                        continue
                    if not raw_mode and (req := cache_request(wire[:-tail])) is not None:
                        drive_bits.clear()
                        if warmup:
                            block = req[4]
                            assert p == 2 and req[6] == 9 and req[11:] == bytes(4)
                            assert block in cache_expected - cache_seen, req.hex()
                            cache_seen.add(block)
                            assert req[7:11] == (b"\xff\xff\xff\x7f" if block == 0 else b"\0\0\0\x40")
                            if block == 0:
                                # 420, J1122: product/J are usable even if Z is absent.
                                inject(bytes.fromhex("6e7097c8 00001f 1d8301 6204"), port=p)
                            elif block != 0x0b:  # No reply is not a reason to poll forever.
                                inject(bytes.fromhex("6e7097c3") + bytes([block,0,0]), port=p)
                            if cache_seen == cache_expected:
                                cache_done = clock + 4_000_000
                        continue
                    if wire in line_wires:
                        assert not raw_mode, "autonomous discovery in Raw mode"
                        assert wire == protected_bits(line_wires[wire]) + "0" * tail
                        line_sends[p].append((line_wires[wire], drive_start[p] + uptime_offset))
                        drive_bits.clear()
                        line_progress()
                        continue
                    if not exchange:
                        assert client_script is None, ("unscripted tN4 transmit", p, wire)
                        assert wire != protected_bits(GROUP_READ) + "0" * tail, "duplicate group read"
                        assert wire != protected_bits(EDIT_WRITE) + "0" * tail, "unexpected duplicate or stale edit"
                        assert wire != protected_bits(TIMER_WRITE) + "0" * tail, "unrequested timer edit"
                        assert wire != protected_bits(SCENE) + "0" * tail, "unrequested scene copy"
                        assert not raw_mode and not phase.startswith("line-") and phase != "cycle-read", (p, phase, wire)
                        drive_bits.clear()
                        continue
                    expected, device_reply = exchange.popleft()
                    # Ten delimiter/ACK/EOF bits, then the driver's final release.
                    assert wire == protected_bits(expected) + "0" * tail, (p, phase, expected.hex(), wire)
                    drive_bits.clear()
                    if client_script is not None:
                        client_replies[p].extend(device_reply)
                        continue
                    if phase == "cycle-read":
                        assert p == 3 and ack_seen[p] and not exchange
                        phase = "capture"
                        end = inject(bytes.fromhex("7ff09000"), port=3)  # retire this synthetic subnet
                        inventory_at = inject(bytes.fromhex("6e700609 00003f 828301 2301 04"), after=end)
                    elif phase == "normal-block":
                        assert p == 3 and ack_seen[p] and not exchange
                        end = inject(bytes.fromhex("6e700607 380003 f3 22 ca35"), port=p)
                        end = inject(bytes.fromhex("6e700e07 380003 f3 53 ca35"), port=p, after=end)
                        for _ in range(TRACE_BURST - 1):
                            end = inject(bytes.fromhex("6e700087 380003 f3 99 ca35"), port=p, after=end)
                        end = inject(bytes.fromhex("6e700047 380003 f3 11 ca35"), port=p, after=end)
                        # Hold UART TX through the last peer. Its dropped trace
                        # must be accounted for before the terminal tRPC report.
                        trace_resume = end + 40_000
                    elif phase == "normal-status":
                        assert p == 3 and ack_seen[p] and not exchange
                        end = inject(bytes.fromhex("17e00045 090108 0102"), port=p)
                        end = inject(bytes.fromhex("17e00605 090108 35ca"), port=p, after=end)
                        inject(bytes.fromhex("17e00e06 0901ff 0405 7e"), port=p, after=end)
                    elif phase in ("edit-guard", "edit-stale") and expected == EDIT_READ:
                        other = 9 if phase == "edit-guard" else 10
                        inject(bytes.fromhex("6e700606 0300 07 0104") + bytes([other]), port=p)
                    elif phase == "normal-silent":
                        assert p == 4 and ack_seen[p] and not exchange
                        jump_at = clock + 50_000
                    if device_reply:
                        end = inject(device_reply, port=p)
                        if phase == "snow-inventory":
                            assert p == 4 and ack_seen[p]
                            inventory_at = end
                        if phase in ("device-target", "setpoint-mode", "await-setpoint-setup"):
                            # Separate the background setup probe from the host's later transaction.
                            assert expected == bytes.fromhex("6d700007 2600 00 00008000")
                            inject(bytes.fromhex("62f0060b 0610 3506 1006 0000000000"), after=end)
                    if phase == "group" and not any(exchanges):
                        inject(bytes.fromhex("60f00002 0c01"), port=4)
                    if phase == "outdoor-supply" and not any(exchanges):
                        # Request a different value after the gateway heard its own TX.
                        call(0x117, bytes.fromhex("6506"), True)
                    if phase == "outdoor-refresh" and not any(exchanges):
                        inject(bytes.fromhex("72f00604 4806 0000"), port=4)
                    if phase == "outdoor-request" and not any(exchanges):
                        phase = "setback-before-status"
                        call(0x17f, bytes.fromhex("010000"))
                    if phase == "clock-during-read":
                        phase = "clock"
                        for line in exchanges:
                            line.appendleft((clock_frame, None))
                        # Two independent readers join the pending mode write's peer readback.
                        call(0x127, bytes.fromhex("0100"))
                        call(0x127, bytes.fromhex("01000000"))
                        call(0x1a7, bytes(7))  # Request is silent.
                        call(0x1a7, bytes(7), True)
                        incoming.extend(bytes.fromhex("ca0c0600a7010000dc07061a020a1be435"))
                    elif expected == clock_frame:
                        assert p not in clock_ports
                        clock_ports.add(p)
                        if len(clock_ports) == 5:
                            # Only now answer the outstanding setting read on port 0.
                            contend(0, setting_exchange[0][0], bytes.fromhex("6e700606 030007 01040a"), "write")
                            inject(bytes.fromhex("6e700606 030007 010309"))
            if off == 0:
                gpio[0] = value
            elif off == 0x18:
                pins |= value
            else:
                pins &= ~value
            for p, (_, _, _, tx) in enumerate(PORTS):
                level(p, external[p] or peer_ack[p] or bool(gpio[0] & pins & 1 << tx), clock)
        elif off in (0x38, 0x3C):
            gpio[0x34] = gpio[0x34] | value if off == 0x38 else gpio[0x34] & ~value
        else:
            gpio[off] = value

    cpu.mmio_map(0x3FFFC000, 0x1000, lambda u, o, s, d: gpio[o], None, gpio_write, None)

    def timer_read(uc, off, size, t):
        nonlocal retry_mode_at
        nonlocal trace_check_at, trace_resume, connect_at, client_tick, client_done, base_finish_at
        nonlocal clock, inventory_at, next_byte, queued_send_at, phase, jump_at, uptime_offset, discovery_end, retry_isp_at, backoff_after
        nonlocal miss_injected
        if off == 8:
            if t == 0 and timers[t].get(4) == 1:
                clock += 40
                if cache_done is not None and clock >= cache_done:
                    uc.emu_stop()
                    return clock
                if (phase == "timing-miss" and not miss_injected
                        and driven[TIMING_PORT] == ["1"] and match_enabled(TIMING_PORT)
                        and not any(p == TIMING_PORT and abs(at - drive_start[p]) < 625
                                    for p, at in expected_flags | expected_rx_acks)):
                    # A background send or recovery pulse may be finishing
                    # when the request is accepted. Stall at the next TX SOF.
                    clock += TIMING_STALL_US
                    miss_injected = True
                irq.advance(clock)
                if clock > 75_000_000:
                    raise AssertionError(("emulated bus scenario timed out", phase, actual[-4:]))
                if phase == "client" and clock >= client_tick:
                    # Step in virtual time while an external client exchanges exact UART bytes.
                    # EOF requests a clean stop; a blank line advances without input.
                    print(client_output.hex(), flush=True)
                    client_output.clear()
                    line = sys.stdin.buffer.readline()
                    if not line:
                        client_done = True
                        uc.emu_stop()
                        return clock
                    if not burst:
                        next_byte = clock + 1042
                    burst.extend(bytes.fromhex(line.decode("ascii")))
                    client_tick = clock + CLIENT_STEP_US
                if connect_at is not None and clock >= connect_at:
                    connect_at = None
                    phase = "boot-counters"
                    connect_host()
                if trace_check_at is not None and clock >= trace_check_at:
                    trace_check_at = None
                    if phase == "trace-burst":
                        extension(11, b"\0", True)
                    else:
                        call(0x107, bytes(2))
                        extension(11)
                if base_finish_at is not None and clock >= base_finish_at:
                    base_finish_at = None
                    phase = "leave-base"
                    extension(2, bytes(2), True)
                    at_line_rate()
                if retry_mode_at is not None and clock >= retry_mode_at:
                    retry_mode_at = None
                    extension(2, b"\x01\x01", True)
                if retry_isp_at is not None and clock >= retry_isp_at:
                    retry_isp_at = None
                    if phase == "isp-after-flag":
                        phase = "enter-update"
                        extension(10)
                        extension(14)
                        extension(14, b"\0")
                        extension(14, bytes.fromhex("000018"))
                        extension(14, bytes.fromhex("00ab18"))
                        for p in range(5):
                            extension(3, bytes([p]))
                    extension(0x1b, b"\x01abcdefgh", True)
                    at_line_rate()
                if jump_at is not None and clock >= jump_at:
                    jump_at = None
                    uptime_offset += 27_000_000  # PWM uptime only; preserve tN4 bit timing.
                if discovery_end is not None and clock >= discovery_end:
                    discovery_end = None
                    assert [[b for b, _ in tx] for tx in line_sends] == [
                        [init, master, master, init], [init, master], [init], [init], [init],
                    ]
                    phase = "line-backoff"
                    # The cold init already missed its ACK (+16). One framing
                    # error now crosses the shared threshold and starts backoff.
                    end = inject(BODY, 2, bad_crc=True)
                    end = inject(bytes.fromhex("7ff00001 00"), 2, after=end)
                    # More than a second of valid traffic: not backoff time.
                    backoff_after = inject(bytes.fromhex("7ff0003f") + bytes(63), 2, after=end)
                while burst and next_byte <= clock:
                    assert len(incoming) < UART_FIFO_BYTES, "LPC2146 UART RX FIFO overrun during command burst"
                    incoming.append(burst.popleft())
                    next_byte += 53 if fast else 1042  # 8N1 character time in us.
                cpu.mem_write(
                    0xE0014008, struct.pack("<I", (counter_start + clock + uptime_offset) & 0xFFFFFFFF)
                )
                if phase in ("client", "outdoor-request"):
                    start_client_replies()
                if (phase == "trace-burst-wait" and not edges and not any(driven)
                        and clock >= max(client_rx_ready)):
                    phase = "trace-burst"
                    for p in range(len(PORTS)):
                        end = inject(BODY, p, turnaround=0)
                        # Start the next peer after the 13 trailer/intermission bits,
                        # before a waiting gateway can claim the idle line.
                        end = inject(bytes.fromhex("12300001 ca"), p,
                                     after=end - (18 - 14) * 2500, turnaround=0)
                    stall_response(clock + (len(protected_bits(BODY)) + 1) * 2500, range(len(PORTS)))
                    ordered = sorted(edges)
                    edges.clear()
                    edges.extend(ordered)
                    trace_check_at, trace_resume = end + 10_000, end + 40_000
                feed_edges()
                while panel_edges and panel_edges[0][0] <= clock:
                    _, down = panel_edges.popleft()
                    gpio[0x14] = gpio[0x14] & ~button if down else gpio[0x14] | button
                if inventory_at is not None and clock >= inventory_at:
                    inventory_at = None
                    if phase == "snow-inventory":
                        call(0x167, bytes.fromhex("cf10"))
                        call(0x197, bytes.fromhex("cf10"))
                    else:
                        call(0x167, b"\0\0")
                if queued_send_at is not None and clock >= queued_send_at:
                    queued_send_at = None
                    exchanges[2].append((SCENE, None))
                    send(2, SCENE)
            return clock
        return timers[t].get(off, 0)

    missed_compare = False

    def timer_write(uc, off, size, value, t):
        nonlocal clock, missed_compare
        # Program the first invalid frame's flag release one tick too late
        # for a hardware match. Only a software wake can release it on time.
        if (phase == "offline-traffic" and not missed_compare and t == 1 and
                off == 0x1c and (1, value - 6 * 2500) in expected_flags):
            assert clock < value
            clock = value + 1
            irq.advance(clock)
            assert not timers[t].get(0, 0) & 2
            missed_compare = True
        timers[t][off] = timers[t].get(off, 0) & ~value if off == 0 else value

    for t, addr in enumerate((0xE0004000, 0xE0008000)):
        cpu.mmio_map(addr, 0x1000, timer_read, t, timer_write, t)

    def call(method, body=b"", update=False):
        incoming.extend(
            encode(6, bytes([0 if update else 1]) + struct.pack("<I", method) + body,
                   literal_header=raw_mode)
        )

    def extension(method, body=b"", update=False):
        call(0x544BF000 + method, body, update)

    def at_line_rate():
        nonlocal next_byte
        assert not burst
        burst.extend(incoming)
        incoming.clear()
        next_byte = clock + (53 if fast else 1042)

    def plant_inputs():
        start = clock + 30_000
        all_edges = []
        for p in range(5):
            wire = (
                BITS[:-1]
                + ("0" if BITS[-1] == "1" else "1")
                + "0" * 18
                + BITS
                + "0" * 18
            )
            for i, bit in enumerate(wire):
                if i == 0 or bit != wire[i - 1]:
                    all_edges.append((start + i * 2500, p, bit == "1"))
            if raw_ack_mask & (1 << p):
                # First frame has bad CRC. Only its valid successor may be ACKed.
                expected_rx_acks.add((p, start + (2 * len(BITS) + 19) * 2500))
        edges.extend(sorted(all_edges))

    def send(p, body=SCENE, *, stamp=0):
        incoming.extend(encode(1, bytes([0, p]) + struct.pack("<I", stamp) + body,
                               literal_header=raw_mode))

    corrupt = bytearray(encode(6, bytes.fromhex("0005f04b54")))
    corrupt[-2] ^= 1
    if client_script is not None or baud_trial or warmup:
        pass  # The client supplies all UART commands after power-on discovery.
    elif timer_trial:
        extension(17, TIMER_KEY, True)
    elif normal_reads:
        extension(14, b"\x01")
        extension(14, bytes.fromhex("014203"))
        extension(14, bytes.fromhex("014204"))
    else:
        incoming.extend(corrupt)
        incoming.extend(bytes.fromhex("ca0706018f01000000009e35"))
        call(0x002F35CA)
        extension(1)
        extension(4)
    decoder = Decoder()
    valid = set()
    invalid = set()
    results = set()
    reads = deque(RAW_READS)
    read_events = set()
    announced = {}
    telemetry = []
    error_reports = []
    error_reads = []
    stage_counts = []
    boot_port_checked = False
    boot_paths = {}
    error_masks = []
    uart_rx_fault = 0
    overlap = False
    phase = "baud" if baud_trial else "line-cold"

    def inject(body, port=0, *, after=None, bad_crc=False, turnaround=PEER_TURNAROUND_US):
        if not raw_mode:
            peers.add(port)
        if client_script is not None and not raw_mode and not bad_crc:
            # A long scripted transaction can cross the first status sweep.
            # Only admit addressed reads for an identity on this line. Keep
            # explicitly scripted I/O discovery strict, including duplicates.
            header = int.from_bytes(body[:4], "big")
            node = (header >> 6) & 31
            if ((header >> 20) & 0x3ff == 0x2e7 and node
                and body[4:6] == bytes(2) and len(body) >= 12 and body[6] & 31 == 31):
                subnet = (header >> 12) & 255
                discovery = bytes.fromhex("1f600002") + bytes((subnet, node))
                if not any(p == port and bytes.fromhex(q) == discovery for p, q, _ in client_script):
                    allow_sweep(port, discovery)
                if node <= 24 and body[7:12].hex() in ("c1a201d204", "8e9a01c604", "8e9a013805"):
                    allow_sweep(port, bytes.fromhex("35f00005 0000") + (1 << (node - 1)).to_bytes(3, "little"))
        protected = protected_bits(body)
        if bad_crc:
            protected = protected[:-1] + ("0" if protected[-1] == "1" else "1")
        wire = protected + "0" * 18
        start = (clock if after is None else after) + turnaround
        wire_log.append((start, "rx", port, body.hex()))
        if not bad_crc and (not raw_mode or raw_ack_mask & (1 << port)):
            expected_rx_acks.add((port, start + (len(protected) + 1) * 2500))
        if bad_crc and not raw_mode:
            expected_flags.add((port, start + len(protected) * 2500))
        for i, bit in enumerate(wire):
            if i == 0 or bit != wire[i - 1]:
                edges.append((start + i * 2500, port, bit == "1"))
        return start + len(wire) * 2500

    def start_client_replies():
        # Wait for the line before starting the reply, including autonomous
        # gateway traffic between replies to a single command.
        started = False
        for port, queue in enumerate(client_replies):
            if queue and clock >= client_rx_ready[port] + queue[0][0] and not (gpio[0] & 1 << PORTS[port][3]):
                _, reply = queue.popleft()
                end = inject(reply, port=port, turnaround=0)
                client_rx_ready[port] = end + PEER_TURNAROUND_US
                started = True
        if started:
            ordered = sorted(edges)
            edges.clear()
            edges.extend(ordered)

    def telemetry_capture():
        nonlocal phase
        phase = "telemetry"
        after = None
        for p, body in TELEMETRY:
            after = inject(body, p, after=after)

    def start_read():
        nonlocal phase
        phase = "raw-read"
        exchanges[0].append(reads[0])
        send(0, reads[0][0])
        at_line_rate()

    def read_event(event):
        nonlocal phase, queued_send_at
        assert event not in read_events
        if event == "report":
            assert "result" in read_events, ("peer reply overtook TxResult", reads[0])
        read_events.add(event)
        if read_events == {"result", "report"}:
            read_events.clear()
            reads.popleft()
            if reads:
                start_read()
            else:
                phase = "queued-rx"
                inject(BODY, 2)
                # Admit our send while the remote peer is transmitting its header.
                queued_send_at = clock + 30_000 + 12 * 2500

    def queued_event(event):
        assert event not in queued_events
        if event == "no-peer-ack":
            assert BODY in queued_events, "Rx from before bus acquisition must precede TxResult"
        queued_events.add(event)
        if queued_events == {BODY, SCENE, "no-peer-ack"}:
            telemetry_capture()

    def reply(kind, data):
        nonlocal retry_mode_at
        nonlocal boot_reporting_check
        nonlocal uart_rx_fault, boot_port_checked
        nonlocal trace_resume, trace_check_at
        nonlocal phase, overlap, raw_mode, raw_ack_mask, uptime_offset, retry_isp_at, base_finish_at
        if kind == 0xd0:
            if phase == "trace-burst-wait":
                assert data[0] == 1, ("unexpected trace before synthetic peer burst", data.hex())
                return
            if phase == "trace-burst":
                assert data[0] == 0, ("unexpected TX, invalid frame or trace loss", data.hex())
                burst_traces.append((data[1], data[6:-1]))
                return
            if normal_reads:
                assert data[1] == (8 if data[0] == 5 else 3)
                read_traces.append(data)
                return
            if data[0] == 5:
                assert phase == "trace-congested" and data == bytes.fromhex("0501 02000000")
                assert [r[-3] for k, r in traces if k == 0] == list(range(1, TRACE_BURST + 1))
                traces.append((data[0], data[1:]))
                return
            assert data[1] == 0 and int.from_bytes(data[2:6], "little") and not raw_mode
            traces.append((data[0], data[6:]))
            if phase == "trace-invalid":
                assert data[0] == 4 and data[6:9] == bytes.fromhex("02 3800")
                phase = "trace-congested"
                end = clock + 100_000
                for code in range(1, TRACE_BURST + 3):
                    end = inject(bytes.fromhex("7d700602") + bytes([code, 0]), after=end)
                trace_check_at, trace_resume = end + 10_000, end + 40_000
            return
        actual.append((kind, data))
        if kind == 6:
            method = int.from_bytes(data[1:5], "little")
            if method == 0x544BF004:
                line_progress()
                if not normal_reads:
                    boot_reporting_check = "read"
                    call(0x10f, b"\0")
            elif method == 0x10f and boot_reporting_check is not None:
                if boot_reporting_check == "read":
                    assert data[0] == 4 and data[5:] == bytes([has_dip and not fast])
                    boot_reporting_check = "enable"
                    call(0x10f, b"\x01", True)
                else:
                    assert data[0] == 3 and data[5:] == b"\x01"
                    boot_reporting_check = None
                    extension(0x14)
                    extension(12)
                    extension(12, bytes.fromhex("0584"))
                    extension(12, b"\x24", True)  # port 2 and gateway
            elif method == 0x544bf017:
                body = data[5:]
                if phase == "cache-subscribe":
                    assert data[0] == 3 and body == b"\1"
                    phase = "cache-delta"
                    inject(bytes.fromhex("6e700044 14000201"), 3)
                elif phase == "cache-delta":
                    assert data[0] == 2 and body[0] == 1
                    assert body[7:] == bytes.fromhex("030001 14000201")
                    phase = "cache-snapshot"
                    extension(0x17, body[:3])
                elif phase == "cache-snapshot":
                    previous = actual[-2][1][5:]
                    assert data[0] == 4 and body == previous[:3] + previous[1:]
                    phase = "cache-stats"
                    extension(0x17)
                elif phase == "cache-stats":
                    tag, capacity, used, generation, _, finds, history, pool, size, groups, on = struct.unpack("<BHH3IBHHBB", body)
                    assert tag == 0 and 0 < used <= capacity == 4096 and generation and history and on == 1 and not finds
                    assert 0 < size <= 15580 < pool < 24576 and not groups
                    phase = "cache-unsubscribe"
                    extension(0x17, b"\0", True)
                else:
                    assert phase == "cache-unsubscribe" and data[0] == 3 and body == b"\0"
                    phase = "presence-directory"
                    extension(0x18)
            elif method == 0x544bf018:
                assert data[0] == 4
                if phase == "presence-directory":
                    tag, capacity, used, gen, uptime, missed, evictions, rows, subscribed = struct.unpack("<BHH5IB",data[5:])
                    assert tag == 0 and 0 < used <= capacity and gen and not any((missed,evictions,rows,subscribed))
                    phase = "presence-row"
                    extension(0x18,b"\1\0\0")
                else:
                    assert phase == "presence-row" and data[5:8] == b"\1\0\0"
                    port, subnet, node, mask, last = struct.unpack("<BBBBI",data[8:])
                    assert node and mask & (1 << port)
                    phase = "normal-block"
                    peers.update((3,4))
                    extension(11, b"\x08", True)
                    exchanges[3].append((GROUP_READ, None))
                    extension(15, GROUP_KEY)
            elif method == 0x544bf01d:
                assert data[0] == 4 and data[5:] == bytes([8 if phase == "normal-block" else 0])
            elif method == 0x544bf00f:
                if phase in ("timing-query", "timing-miss"):
                    if data[0] == 4:
                        assert phase == "timing-query" and data[5:] == TIMING_QUERY
                        phase = "timing-miss"
                    else:
                        assert data[0] == 2 and data[5:] == bytes([TIMING_PORT, 3, 5]), (data.hex(), miss_injected, miss_released, list(wire_log)[-4:])
                        assert miss_injected and miss_released
                        phase = "timing-report"
                        extension(0x14, bytes([TIMING_PORT]))
                elif phase == "normal-silent":
                    if data[0] == 4:
                        assert data[5:] == bytes.fromhex("0400 01000000 3412 0000")
                    else:
                        assert data[0] == 2 and data[5:] == bytes([4,1,0])
                        phase = "trace-burst-arm"
                        extension(11, b"\x1f", True)
                elif data[0] == 4:
                    assert phase == "normal-block"
                    assert data[5:] == GROUP_KEY
                    extension(0x1d)  # Only port 3 is occupied.
                    extension(15, GROUP_KEY)  # busy, not a second query
                    extension(2, b"\x01\x01", True)  # cannot abandon the read
                elif data[5:7] == bytes([3,4]):
                    assert phase == "normal-block" and data[0] == 2 and data[7] == 0
                    assert data[12:] == bytes.fromhex("6e700607 380003 f3 22 ca35")
                else:
                    assert phase == "normal-block" and data[0] == 2 and data[5:7] == bytes([3,0])
                    assert data[7] == 0 and int.from_bytes(data[8:12], "little") > 0
                    assert data[12:] == bytes.fromhex("6e700047 380003 f3 11 ca35")
                    captured = [t[6:-1] for t in read_traces if t[0] == 0]
                    lost = sum(int.from_bytes(t[2:], "little") for t in read_traces if t[0] == 5)
                    assert captured and data[12:] not in captured and lost > 0
                    assert len(captured) + lost >= TRACE_BURST + 2
                    parts = [d for k, d in actual if k == 6 and d[:7] == bytes.fromhex("020ff04b54 0304")]
                    assert len(parts) == 1 and 0 < int.from_bytes(parts[0][8:12], "little") < int.from_bytes(data[8:12], "little")
                    assert (6, bytes.fromhex("0406f04b54 0ff04b54 01") + GROUP_KEY) in actual
                    assert (6, bytes.fromhex("0306f04b54 02f04b54 01")) in actual, (actual[-10:], list(wire_log))
                    phase = "normal-status"
                    assert (6, bytes.fromhex("041df04b54 08")) in actual
                    extension(0x1d)  # The previous terminal released port 3.
                    exchanges[3].append((bytes.fromhex("17f00004 010208ff"), None))
                    extension(16, bytes.fromhex("03010018 7f01 010208ff"))
            elif method == 0x544bf010:
                assert phase == "normal-status"
                if data[0] == 4:
                    assert data[5:] == bytes.fromhex("03010018 7f01 010208ff")
                    assert (6, bytes.fromhex("041df04b54 00")) in actual
                    extension(15, bytes.fromhex("0300 00008000 0000 0000"))
                elif data[5:7] == bytes([3,0]):
                    assert data[0] == 2
                else:
                    assert data[0] == 2 and data[5:] == bytes([3,1,0])
                    parts = [d for k, d in actual if k == 6 and d[:7] == bytes.fromhex("0210f04b54 0300")]
                    assert [d[11:] for d in parts] == [bytes.fromhex(s) for s in ("17e00605 090108 35ca","17e00e06 0901ff 0405 7e")]
                    for part in parts:
                        assert any(t[0] == 0 and t[2:6] == part[7:11] and t[6:-1] == part[11:] for t in read_traces)
                    assert 0 < int.from_bytes(parts[0][7:11],"little") < int.from_bytes(parts[1][7:11],"little")
                    assert (6, bytes.fromhex("0406f04b54 0ff04b54 01 0300 00008000 0000 0000")) in actual
                    phase = "edit-guard"
                    extension(11, b"\x00", True)
                    exchanges[3].extend(((EDIT_READ, None), (EDIT_WRITE, None)))
                    extension(17, EDIT_KEY)  # Request must never mutate.
                    extension(17, EDIT_KEY, True)
            elif method == 0x544bf011:
                if timer_trial:
                    assert phase == "edit-timer"
                    if data[0] == 3:
                        assert data[5:] == TIMER_KEY
                    else:
                        assert data[0] == 2 and data[5:] == bytes([2,0,0,0])
                        phase = "timer-complete"
                        cpu.emu_stop()
                    return
                assert phase in ("edit-guard", "edit-stale")
                if data[0] == 3:
                    assert data[5:] == EDIT_KEY
                    extension(17, EDIT_KEY, True)  # An overlapping edit cannot replace it.
                elif phase == "edit-guard":
                    assert data[0] == 2 and data[5:] == bytes([3,0,0,0])
                    assert (6, bytes.fromhex("0406f04b54 11f04b54 02") + EDIT_KEY) in actual
                    assert (6, bytes.fromhex("0306f04b54 11f04b54 01") + EDIT_KEY) in actual
                    phase = "edit-stale"
                    exchanges[3].append((EDIT_READ, None))
                    extension(17, EDIT_KEY, True)
                else:
                    assert data[0] == 2 and data[5:] == bytes([3,1,0,255])
                    phase = "normal-announce"
                    peers.discard(2)
                    extension(18, bytes.fromhex("03 ff02 07e001"))  # Request cannot send.
                    for port in (2, 3):
                        exchanges[port].append((SCENE, None))
                        extension(18, bytes([port]) + bytes.fromhex("ff02 07e001"), True)
            elif method == 0x544bf012:
                assert phase == "normal-announce"
                port = data[5]
                if data[0] == 3:
                    assert data[6:] == bytes.fromhex("ff02 07e001")
                    extension(18, data[5:], True)  # No replacement or duplicate.
                else:
                    assert data[0] == 2 and len(data) == 7 and port not in announced
                    announced[port] = data[6]
                if len(announced) == 2:
                    assert announced == {2: 1, 3: 0}  # no ACK vs. ACK
                    for p in announced:
                        assert (6, bytes.fromhex("0306f04b54 12f04b54 01") + bytes([p]) + bytes.fromhex("ff02 07e001")) in actual
                    assert (6, bytes.fromhex("0406f04b54 12f04b54 02 03 ff02 07e001")) in actual
                    phase = "normal-stage"
                    exchanges[3].append((STAGE_PURGE, None))
                    extension(11, b"\x08", True)
                    extension(21, STAGE_KEY)  # read must not send
                    extension(21, bytes.fromhex("039f03 abf5000000"), True)
                    extension(21, STAGE_KEY, True)
            elif method == 0x544bf015:
                assert phase == "normal-stage"
                if data[0] == 3:
                    assert data[5:] == STAGE_KEY
                    extension(21, bytes.fromhex("03bf03 ab00000080"), True)
                    extension(19, bytes.fromhex("0315"))  # cross-operation contention
                else:
                    assert data[0] == 2 and data[5:] == bytes([3,0])
                    assert (6, bytes.fromhex("0406f04b54 15f04b54 02") + STAGE_KEY) in actual
                    assert (6, bytes.fromhex("0306f04b54 15f04b54 02 039f03 abf5000000")) in actual
                    assert (6, bytes.fromhex("0306f04b54 15f04b54 01 03bf03 ab00000080")) in actual
                    assert (6, bytes.fromhex("0406f04b54 13f04b54 01 0315")) in actual
                    assert [t[6:] for t in read_traces if t[0] == 1 and t[-2] == 4] == [STAGE_PURGE + b"\x04\0"]
                    phase = "normal-service"
                    exchanges[3].append((SERVICE_CYCLE, None))
                    extension(22, SERVICE_KEY)  # Only the Update service may transmit.
                    extension(22, bytes.fromhex("03 b57431c4 cffe6321"), True)
                    extension(22, SERVICE_KEY, True)
            elif method == 0x544bf016:
                assert phase == "normal-service"
                if data[0] == 3:
                    assert data[5:] == SERVICE_KEY
                    extension(22, bytes.fromhex("03 687431c1 03"), True)
                else:
                    assert data[0] == 2 and data[5:] == b"\x03\0"
                    assert (6, bytes.fromhex("0406f04b54 16f04b54 02") + SERVICE_KEY) in actual
                    assert (6, bytes.fromhex("0306f04b54 16f04b54 02 03 b57431c4 cffe6321")) in actual
                    assert (6, bytes.fromhex("0306f04b54 16f04b54 01 03 687431c1 03")) in actual
                    assert [t[6:] for t in read_traces if t[0] == 1 and t[-2] == 5] == [SERVICE_CYCLE + b"\x05\0"]
                    extension(11, b"\x00", True)
                    phase = "normal-discover"
                    exchanges[3].append((bytes.fromhex("6d70000b 0000 15 ffffff7f 00000000"), None))
                    extension(19, bytes.fromhex("0315"), True)  # Only Request may probe.
                    extension(19, bytes.fromhex("031500"))
                    extension(19, bytes.fromhex("0315"))
            elif method == 0x544bf013:
                assert phase == "normal-discover" and data[5] == 3
                if data[0] == 4:
                    assert data[6:] == b"\x15"
                    extension(19, bytes.fromhex("0316"))  # Never replace an admitted probe.
                else:
                    assert data[0] == 2 and data[6:] == b"\0"
                    assert (6, bytes.fromhex("0306f04b54 13f04b54 02 0315")) in actual
                    assert (6, bytes.fromhex("0406f04b54 13f04b54 02 031500")) in actual
                    assert (6, bytes.fromhex("0406f04b54 13f04b54 01 0316")) in actual
                    phase = "normal-silent"
                    exchanges[4].append((bytes.fromhex("6d70000b 3412 00 01000000 00000000"), None))
                    extension(15, bytes.fromhex("0400 01000000 3412 0000"))
            elif method == 0x544bf00e:
                body=data[5:]
                assert data[0]==4
                if phase == "boot-counters":
                    if len(body) == 29:
                        p, rx, ack, no_ack, failed, invalid_rx, untracked, unattributed = struct.unpack("<B7I", body)
                        assert (p, rx, invalid_rx, untracked) == (1, 1, 1, 0)
                        assert no_ack >= 1 and unattributed == ack + no_ack + failed
                        boot_port_checked = True
                    else:
                        assert len(body) == 20 and body[:2] == bytes.fromhex("0142")
                        boot_paths[body[2]] = (body[3], *struct.unpack_from("<4I", body, 4))
                        if len(boot_paths) == 2:
                            # The CRC failure belongs to the port, never to a guessed peer.
                            assert boot_paths == {3: (1, 1, 0, 0, 0), 4: (0, 0, 0, 0, 0)}
                            phase = "cache-subscribe"
                            extension(0x17, b"\1", True)
                elif len(body)==8:
                    capacity,used,generation=struct.unpack("<HHI",body)
                    assert 0<used<=capacity and generation
                elif len(body)==29:
                    port,rx,acked,no_ack,failed,invalid_count,_,_=struct.unpack("<B7I",body)
                    assert port==0 and rx and acked and invalid_count
                elif body[:4] == bytes.fromhex("00ab1801"):
                    stage_counts.append(struct.unpack_from("<4I", body, 4))
                else:
                    assert len(body)==20 and body[:4]==bytes.fromhex("00001801")
                    assert sum(struct.unpack_from("<4I",body,4))>0
                actual.pop()
            elif method == 0x544bf00c:
                if data[0] == 2:
                    assert phase != "base-raw", "unsolicited extension in 485 base mode"
                    source, code, ms, count = struct.unpack("<BBII", data[5:])
                    assert source in (2, 5) and count > 0
                    error_reports.append((raw_mode, source, code, ms, count))
                    actual.pop()  # independent of the ordinary reply ordering assertions
                elif data[0] == 4 and len(data[5:]) != 1:
                    error_reads.append(struct.unpack("<BBII", data[5:]))
                else:
                    error_masks.append((data[0], data[5:]))
                    if data[0] == 3 and data[5:] == b"\x24":
                        # The next LSR read (including a TX poll) clears the flags.
                        uart_rx_fault = 0x12  # overrun and break
                        incoming.append(0)
                        incoming.extend(corrupt)
            elif method == 0x167 and data[5:] == bytes(2):
                assert actual[-2] == (6, bytes.fromhex("04670100000100")), (actual[-7:], list(wire_log))
                call(0x197, bytes.fromhex("010000000000"))
                call(0x19f, bytes.fromhex("0100"))
            elif method == 0x197 and phase == "snow-inventory":
                assert actual[-2] == (6, bytes.fromhex("0467010000 cf10"))
                assert data == bytes.fromhex("0497010000 cf10 499d0100")
                phase = "timing-query"
                extension(15, TIMING_QUERY)
            elif method == 0x544BF014:
                assert data[0] == 4
                if phase == "timing-report":
                    port, maximum, gap, lateness, ms = struct.unpack("<B4I", data[5:])
                    assert port == TIMING_PORT and maximum >= gap >= TIMING_STALL_US
                    assert 625 <= lateness < gap and ms > 0
                    phase = "normal-complete"
                    cpu.emu_stop()
                elif raw_mode:
                    port, maximum, gap, lateness, ms = struct.unpack("<B4I", data[5:])
                    assert port == TIMING_PORT and maximum > 0
                    assert (gap, lateness, ms) == (0, 0, 0)
                    timing_modes.add("raw")
                else:
                    elapsed, receive, lines, host = struct.unpack("<4I", data[5:])
                    # Virtual time advances on capture timer reads, so the
                    # cooperative host phase need not advance this clock.
                    assert elapsed and receive and lines and host <= elapsed
                    timing_modes.add("normal")
            elif method == 0x19f:
                assert actual[-2] == (6, bytes.fromhex("0497010000010082830100"))
                assert data[5:] == struct.pack("<HI", 1, 29104)
                extension(11)
            elif method == 0x544bf00b:
                if phase == "trace-burst-arm":
                    assert data[0] == 3 and data[5:] == b"\x1f"
                    phase = "trace-burst-wait"
                elif phase == "trace-burst":
                    assert data[0] == 3 and data[5:] == b"\0"
                    assert len(burst_traces) == TRACE_BURST
                    for p in range(len(PORTS)):
                        assert [b for port, b in burst_traces if port == p] == [BODY, bytes.fromhex("12300001 ca")]
                    phase = "snow-wait"
                    line_progress()
                elif normal_reads:
                    assert data[0] == 3 and (phase, data[5:]) in (
                        ("normal-block", b"\x08"), ("edit-guard", b"\x00"),
                        ("normal-stage", b"\x08"), ("normal-discover", b"\x00"),
                    )
                elif data[0] == 4 and phase == "trace-congested":
                    assert data[5:] == b"\x01" + struct.pack("<5I", 2, 0, 0, 0, 0)
                    assert (6, bytes.fromhex("0407010000 0c00")) in actual
                    assert [r[-3] for k, r in traces if k == 0] == list(range(1, TRACE_BURST + 1))
                    assert [r for k, r in traces if k == 5] == [bytes.fromhex("01 02000000")]
                    phase = "trace-reporting"
                    send(0)
                    call(0x10f, b"\x01", True)
                elif data[0] == 4:
                    assert data[5:] == bytes(21)
                    extension(11, b"\x01", True)
                elif data[5:] == b"\x01":
                    phase = "trace-invalid"
                    inject(BODY, 0, bad_crc=True)
                else:
                    assert data[5:] == b"\0" and phase == "device-target"
                    assert (0, bytes.fromhex("76f00608 20032a0a06000000 01")) in traces
                    assert (0, bytes.fromhex("7d700602 8fe1 01")) in traces
                    assert (1, bytes.fromhex("6d700007 0300 00 00008000 00 00")) in traces
                    assert (1, bytes.fromhex("6df00007 0018 0300 020309 00 02")) in traces
                    assert (1, clock_frame + bytes.fromhex("01 00")) in traces
                    assert not any(k == 0 and record[:-1] == clock_frame for k, record in traces)
                    call(0x10f, b"\x01", True)
            elif method == 0x187 and data[0] == 4:
                assert phase == "panel-request" and data[5:] == bytes(2)
                # Neither version Update produced a NullMethod or Response:Update.
                assert actual[-2][1] == bytes.fromhex("0497010000030082830100")
                phase = "panel-button"
                gpio[0x14] &= ~dip
                gpio[0x14] &= ~button
            elif method == 0x187 and data[0] == 2:
                assert phase == "panel-button" and data[5:] == bytes(2)
                gpio[0x14] |= button
                phase = "panel-dip" if has_dip else "panel-effective"
                if not has_dip:
                    call(0x10f, b"\0")
            elif method == 0x10f and data[0] == 2:
                assert phase == "panel-dip" and data[5:] == b"\x01"
                assert not gpio[0x34] & (1 << 16)  # active-low Test lamp
                phase = "panel-effective"
                call(0x10f, b"\0")
            elif method == 0x10f and phase == "panel-effective":
                assert data[0] == 4 and data[5:] == b"\0"  # host disabled push before the test
                phase = "panel-protocol"
                # Press to hold stage 1; release and press to advance to stage 2.
                panel_edges.extend((clock + dt, down) for dt, down in
                                   [(100_000, True), (200_000, False),
                                    (300_000, True), (400_000, False)])
            elif method == 0x18f and data[0] == 2:
                assert phase == "panel-protocol" and data[5:] == b"\x03\0"
                phase = "capture"
                extension(2, b"\x01\x01", True)
            elif method == 0x10f and data[5:] == b"\x01":
                if phase == "device-target":
                    setting_exchange.append((bytes.fromhex("6d700007 2600 00 00008000"),
                                             bytes.fromhex("6e700604 260001 05")))
                    inject(bytes.fromhex("62f0060b 0610 3406 1006 0000000000"))
                elif phase == "group":
                    for exchange in exchanges:
                        exchange.append((bytes.fromhex("61f00002 0c01"), None))
                    call(0x13d,b"\x0c\x01",True)
                    call(0x13d,b"\x0c\0")
                else:
                    phase = "fault-burst"
                    # Two lines finish at the same instant: the second report
                    # must not overwrite the first before UART can drain it.
                    faults = (bytes.fromhex("7d700602 8fe1"), bytes.fromhex("7d705002 0080"))
                    widths = [len(protected_bits(body)) for body in faults]
                    for port, body in enumerate(faults):
                        # Let the preceding CRC error flag and its delimiter finish.
                        inject(body, port, after=clock + 100_000 + (max(widths) - widths[port]) * 2500)
                    ordered = sorted(edges)
                    edges.clear()
                    edges.extend(ordered)
            elif method == 0x107 and data[0] == 2 and data[6:] == b"\0" and 1 <= data[5] <= TRACE_BURST + 2:
                congestion_reports.append(data[5])
            elif method == 0x107 and phase == "fault-burst":
                if data[0] == 2:
                    fault_words.append(data[5:])
                    assert fault_words == [b"\x8f\xe1", b"\x00\x80"][:len(fault_words)]
                    if len(fault_words) == 2:
                        call(0x107, bytes(2))
                else:
                    assert data == bytes.fromhex("0407010000 0080")
                    phase = "capture"
                    inject(bytes.fromhex("76f00608 20032a0a06000000"))
            elif method == 0x12f and data[0] == 2 and phase == "capture":
                assert data[5:] == bytes.fromhex("010003")
                assert (6,bytes.fromhex("023701000001000a06")) in actual
                assert (6, bytes.fromhex("021f01000001000300")) in actual
                phase = "live-cool-target"
            elif method == 0x147 and phase == "live-cool-target":
                # No block 5 or 6 read: only the member supplied this target.
                assert data == bytes.fromhex("0247010000 0100 00 2a")
                assert (6, bytes.fromhex("023f010000 0100 00 ff")) in actual
                phase = "fan-attributes"
                inject(bytes.fromhex("6e700604 09000100"))
            elif method == 0x11f and phase == "fan-attributes":
                assert data[5:] == bytes.fromhex("01000b00")
                if data[0] == 2:
                    call(0x11f, bytes.fromhex("01000000"))
                elif data[0] == 4:
                    assert encode(kind, data) == bytes.fromhex("ca0906041f01000001000b003f35")
                    call(0x11f, bytes.fromhex("0100ffff"), True)
                else:
                    assert data[0] == 3
                    phase = "settings"
                    call(0x10f,b"\0",True)
            elif method == 0x10f and data[5:] == b"\0":
                if phase == "move":
                    # Published example: node 24 to 23 = tHA address 1 to 2.
                    end = inject(bytes.fromhex("7e7005c2 0018"))
                    inject(bytes.fromhex("7e700582 0017"), after=end)
                else:
                    call(0x137,b"\x01\0\xff\xff",True)
            elif method == 0x137 and data[0] == 3:
                assert data[5:] == bytes.fromhex("01000a06")
                query = bytes.fromhex("6d700007 0300 00 00008000")
                report = bytes.fromhex("6e700606 030007 010309")
                phase = "clock-during-read"
                setting_exchange.extend([
                    (query, None),
                    (bytes.fromhex("6df00007 0018 0300 020309"), None),
                    (query, bytes.fromhex("6e700606 030007 01040a")),
                    (bytes.fromhex("6df00007 0018 0300 02040a"), None),
                    (query, report),
                ])
                call(0x127, bytes.fromhex("010002"), True)
            elif method == 0x127 and phase == "setpoint-mode":
                assert data[5:] == bytes.fromhex("0100ff")
                if data[0] == 4:
                    call(0x127, bytes.fromhex("010002"), True)
                else:
                    assert data[0] == 3
                    phase = "await-setpoint-setup"
            elif method == 0x127 and phase == "clock":
                assert not setting_exchange and data[5:] == bytes.fromhex("010001")
                mode_services.append(data[0])
                if len(mode_services) == 3:
                    assert sorted(mode_services) == [3, 4, 4]
                    phase = "hot-mode-read"
                    call(0x127, bytes.fromhex("0100"))
            elif method == 0x127 and phase == "hot-mode-read":
                # No simulated peer reply: this must come from the confirmed mode.
                assert data == bytes.fromhex("0427010000 010001")
                query = bytes.fromhex("6d700007 0700 00 00008000")
                setting_exchange.extend([
                    (bytes.fromhex("6d700007 0d00 00 00008000"),
                     bytes.fromhex("6e700605 0d0003 0102")),
                    (query, bytes.fromhex("6e700609 07003f 404142434450")),
                    (bytes.fromhex("6df0000a 0018 0700 454545454550"), None),
                    (query, bytes.fromhex("6e700609 07003f 444444444450")),
                ])
                call(0x14f, bytes.fromhex("01000745"), True)
            elif method == 0x14f and data[0] == 3:
                assert not setting_exchange and data[5:] == bytes.fromhex("01000044")
                phase = "device-target"
                extension(11, b"\0", True)
            elif method == 0x13e and data[0] == 2:
                if phase == "device-target":
                    assert data[5:] == bytes.fromhex("0100033406")
                    phase = "setpoint-mode"
                    call(0x127, bytes.fromhex("0100"))
                    return
                assert phase == "await-setpoint-setup" and data[5:] == bytes.fromhex("0100033506")
                assert not setting_exchange
                phase = "device-target-write"
                query = bytes.fromhex("6d700007 3000 00 00008000")
                setting_exchange.extend([
                    (bytes.fromhex("6d700007 2600 00 00008000"),
                     bytes.fromhex("6e700604 260001 05")),
                    (query, bytes.fromhex("6e70060b 3000ff 3406 2305 1004 2108")),
                    (bytes.fromhex("6df0000c 0018 3000 4906 4906 4906 2108"), None),
                    (query, bytes.fromhex("6e70060b 3000ff 4506 4606 4706 2108")),
                ])
                call(0x13e, bytes.fromhex("0100074906"), True)
            elif method == 0x13e and data[0] == 3:
                assert not setting_exchange and data[5:] == bytes.fromhex("0100034606")
                phase = "group"
                call(0x10f,b"\x01",True)
            elif method == 0x13d:
                assert data[0] != 3  # Not acknowledged by the gateway.
                if data[0] == 4 and phase == "group":
                    assert data[5:] == b"\x0c\0" and any(exchanges)
                elif data[0] == 2 and phase == "group":
                    assert not any(exchanges) and data[5:] == b"\x0c\0"
                    phase = "group-active"
                    inject(bytes.fromhex("60f00002 0c10"), port=4)
                elif data[0] == 2 and phase == "group-active":
                    assert data[5:] == b"\x0c\x01"
                    call(0x13d,b"\x0c\0")
                else:
                    assert data[0] == 4 and data[5:] == b"\x0c\x01"
                    phase = "outdoor"
                    call(0x117, bytes(2))
            elif method == 0x117:
                if data[0] == 4:
                    assert encode(kind, data) == bytes.fromhex("ca07060417010000ffff2735")
                    phase = "outdoor-supply"
                    for exchange in exchanges:
                        exchange.append((bytes.fromhex("72f00004 7206 7206"), None))
                    call(0x117, bytes.fromhex("7206"), True)
                elif data[0] == 3 and data[5:] == bytes.fromhex("6506"):
                    phase = "outdoor-refresh"
                    for exchange in exchanges:
                        exchange.append((bytes.fromhex("72f00004 6506 6506"), None))
                elif data[0] == 2 and data[5:] == bytes.fromhex("4806"):
                    call(0x117, bytes.fromhex("7206"), True)
                elif data[0] == 3 and data[5:] == bytes.fromhex("4806"):
                    phase = "outdoor-request"
                    for exchange in exchanges:
                        exchange.append((bytes.fromhex("72f00004 4806 4806"), None))
                    # An external master must also wait for an autonomous
                    # read to leave the line before transmitting its request.
                    client_rx_ready[3] = clock + PEER_TURNAROUND_US
                    client_replies[3].append((0, bytes.fromhex("72700000")))
                else:
                    assert data[5:] in (bytes.fromhex("7206"), bytes.fromhex("6506"))
            elif method == 0x17f and phase == "setback-before-status":
                assert encode(kind, data) == bytes.fromhex("ca0806047f0100000100009335")
                phase = "setback-member"
                inject(bytes.fromhex("6f700603 c00100"))
            elif method == 0x17f and phase == "setback-member":
                assert encode(kind, data) == bytes.fromhex("ca0806027f0100000100039435")
                phase = "setback-echo"
                call(0x17f, bytes.fromhex("0100ff"), True)
            elif method == 0x17f and phase == "setback-echo":
                assert encode(kind, data) == bytes.fromhex("ca0806037f0100000100039535")
                phase = "move"
                call(0x10f, b"\0", True)
            elif method == 0x15f and phase == "move":
                assert encode(kind, data) == bytes.fromhex(
                    "ca0906025f010000010002007435"
                )
                phase = "second-move"
            elif method == 0x15f:
                assert phase == "second-move" and data == bytes.fromhex("025f01000002000300")
                call(0x15f, data[5:])
                call(0x15f, data[5:], True)
                call(0x197, b"\x03\0")
            elif method == 0x197 and phase == "second-move":
                assert data[5:] == bytes.fromhex("030082830100")
                assert actual[-3:-1] == [(6, bytes([service]) + bytes(4)) for service in (4, 3)]
                phase = "panel-request"
                call(0x187, bytes(2), True)
                call(0x18f, bytes(2), True)
                call(0x187, b"\xff\xff")
            elif method == 0x544BF002 and data[5:] == b"\x01\x01":
                raw_mode = True
                decoder.literal_header = True
                uptime_offset += 61_000_000
                assert [pkt for k, pkt in actual if k == 6 and pkt[1:5] == bytes.fromhex("a7010000")] == [
                    bytes.fromhex("03a7010000") + b"\xff" * 7,
                    bytes.fromhex("03a7010000dc07061a020a1b"),
                ]
                assert len(clock_ports) == 5
                extension(0x14, bytes([TIMING_PORT]))
                extension(0x14, bytes([len(PORTS)]))
                extension(0x14, update=True)
                extension(12)
                incoming.extend(corrupt)
                call(0x187, bytes(2))
                extension(9, bytes([1 << 2]), True)
            elif method == 0x544BF009:
                assert raw_mode and data[0] == 3 and data[5:] == bytes([1 << 2])
                raw_ack_mask = data[5]
                plant_inputs()
            elif method == 0x544BF002 and data[5:] == b"\x01\x00":
                assert phase == "enter-base" and raw_mode and data[0] == 3
                phase = "base-raw"
                raw_ack_mask = 0
                end = inject(BODY, port=2, bad_crc=True)
                inject(BODY, port=2, after=end)
            elif method == 0x544BF002 and data[5:] == bytes(2):
                raw_mode, raw_ack_mask = False, 0
                decoder.literal_header = False
                extension(12, bytes.fromhex("0584"))
                extension(12, b"\0", True)
                extension(7)
            elif method == 0x544BF007:
                boot, inputs, presses, changes, _, _, sweep = struct.unpack("<7I", data[5:])
                assert (boot, inputs, presses, changes, sweep) == (
                    int(has_dip and not fast), int(has_dip), 4, int(has_dip and fast), 0
                ), (boot, inputs, presses, changes, sweep)
                assert (6, bytes.fromhex("0406f04b54 87010000 03")) in actual
                # Request ISP *during* the resulting flag at either UART rate.
                phase = "await-isp-flag"
                external[2] = True
                level(2, True, clock)
                expected_flags.add((2, clock + 6 * 2500))
            elif method == 0x544BF006 and phase == "capture" and data[5:] == bytes.fromhex("02f04b54 01"):
                # A real, read-only discovery may already own a line. Do not
                # interrupt the transmission to satisfy an idempotent mode switch.
                assert retry_mode_at is None and not raw_mode
                retry_mode_at = clock + 250_000
            elif (method == 0x544BF006 and data[5:] == bytes.fromhex("05f04b54 01")) or data == bytes.fromhex("031bf04b54 03") + b"abcdefgh":
                assert phase in ("isp-during-flag", "enter-update") and retry_isp_at is None
                if phase == "isp-during-flag":
                    phase = "isp-after-flag"
                retry_isp_at = clock + 25_000
            return
        assert raw_mode, ("unexpected tN4 record in Normal", data.hex())
        service, p = data[:2]
        if phase == "raw-congested":
            if service == 0:
                raw_retained.append((p, data[6:-1]))
                assert raw_retained == raw_burst[:len(raw_retained)]
                return
            missing = raw_burst[len(raw_retained):]
            assert missing and service == 5 and data == bytes([5, 0x12]) + struct.pack("<I", len(missing))
            phase = "enter-base"
            extension(2, b"\x01\x00", True)
            at_line_rate()
            return
        if phase == "base-raw":
            assert service == 0, ("unexpected 485 base service", data.hex())
            if p == 2 and data[6:] == BODY:
                # A valid peer record is still forwarded after a bad frame.
                assert not any(exchanges) and not base_echoes
                for line in exchanges:
                    line.append((base_body, None))
                send(0, stamp=1)  # 485 host TX timestamps must be zero.
                irq.before_resume = five_line_stall
                send(0x3f, base_body)
                send(0x3f)  # Busy on at least one port; do not transmit anywhere.
                at_line_rate()
                return
            assert data[6:] == base_body and p not in base_echoes, data.hex()
            base_echoes.add(p)
            if len(base_echoes) == len(PORTS):
                base_finish_at = clock + 50_000
            return
        if service == 4:
            assert data[6] == 2 and int.from_bytes(data[7:9], "little") == 56
            protected = int.from_bytes(data[9:], "big")
            assert (
                protected >> 55 == 1
                and ((protected >> 15) & ((1 << 40) - 1)).to_bytes(5, "big") == BODY
            )
            assert protected & 0x7FFF == 0x0E2E
            invalid.add(p)
        elif service == 0:
            body = data[6:-1]
            assert data[-1] & ~7 == 0
            if phase == "queued-rx":
                assert p == 2 and body in (BODY, SCENE)
                assert bool(data[-1] & 4) == (body == SCENE)
                queued_event(body)
                return
            if phase == "telemetry":
                assert (p, body) == TELEMETRY[len(telemetry)]
                assert not data[-1] & 4
                telemetry.append((p, body))
                if len(telemetry) == len(TELEMETRY):
                    phase = "raw-congested"
                    end = clock
                    for port, frame in raw_burst:
                        end = inject(frame, port, after=end)
                    trace_resume = end + 40_000
                    # Press and release entirely while UART TX is blocked.
                    # The later panel query must still count the debounced press.
                    assert clock + 300_000 < trace_resume
                    panel_edges.extend([(clock + 200_000, True), (clock + 300_000, False)])
                return
            if phase == "raw-read":
                assert body in (RAW_SENDS[p], *reads[0])
                if body == reads[0][1]:
                    assert p == 0
                    read_event("report")
                return
            assert body == (BODY if phase == "capture" else raw_winner if p == 1 else RAW_SENDS[p])
            if phase == "capture":
                assert p in invalid
                assert not data[-1] & 4
                assert data[-1] & 1 == int(p == 2), ("Raw RX ACK bit", data.hex())
                valid.add(p)
                if len(valid) == 5:
                    phase = "sending"
                    contend(1, RAW_SENDS[1], raw_winner, "raw")
                    for n, body in enumerate(RAW_SENDS):
                        exchanges[n].append((body, None))
                        send(n, body)
                    send(0)
                    extension(2, bytes(2), True)
                    at_line_rate()
            elif phase == "sending":
                # The peer that wins arbitration is not a local echo.
                assert bool(data[-1] & 4) == (p != 1)
        elif service == 3:
            assert data == bytes([3, 0, 1])
            overlap = True
        elif service == 2:
            assert data[2:] == bytes([2, 2 if phase == "sending" and p == 1 else 1]), data
            if phase == "queued-rx":
                assert p == 2
                queued_event("no-peer-ack")
                return
            if phase == "raw-read":
                assert p == 0
                read_event("result")
                return
            assert p not in results and (p != 0 or overlap)
            results.add(p)
            if len(results) == 5:
                assert not any(exchanges)
                start_read()
        else:
            raise AssertionError(data)

    queued = list(incoming)
    incoming.clear()
    training = deque()
    training_start = 0
    confirming_boot = False
    baud_packets = []
    baud_events = deque()
    if baud_trial:
        # A pause in a legitimate frame and a fault immediately followed by
        # a valid frame must not arm measurement.
        baud_events.extend([(10, "partial", 313), (55, "rest", 313), (90, "version", 313),
                            (150, "noise", 0), (160, "trace", 313)])
        def wrong_rate(at, measured=None):
            baud_events.extend([(at, "edge", 0), (at + 1, "edge", 0)])
            if measured is not None:
                baud_events.append((at + 200, "sof", measured))
        wrong_rate(220)
        # A slow host; two independent peer reports leave at the *old* rate,
        # one while waiting for SOF, one after measuring but before confirmation.
        baud_events.extend([(500, "peer", 0), (1800, "sof", 33), (2050, "peer", 0),
                            (3400, "version", 16), (3480, "peer", 0)])
        wrong_rate(3900, 625)
        baud_events.extend([(4350, "bad-update", 312), (4900, "sof", 33), (5100, "probe", 16)])
        wrong_rate(5400, 625)
        baud_events.extend([(5800, "trace", 312), (5900, "trace-mask", 312),
                            (6100, "raw", 312)])
        wrong_rate(6450, 33)
        baud_events.extend([(6850, "raw-port", 16), (6950, "probe", 16), (7100, "done", 16)])

    def connect_host():
        nonlocal training_start
        training_start = clock
        if fast:
            training.extend(clock + t for t in (10_000, 10_540, 210_000, 410_000))
        else:
            incoming.extend(queued)

    if not normal_reads and client_script is None and not baud_trial and not warmup and not timer_trial:
        connect_host()
    acr = 0
    dlab = False
    dll = dlm = draining = 0
    tx_space = 0
    entered = False

    def read(uc, off, size, user):
        nonlocal draining, acr, dll, dlm, uart_rx_fault, tx_space, confirming_boot
        if baud_events and clock >= baud_events[0][0] * 1000:
            _, op, arg = baud_events.popleft()
            if op not in {"edge", "sof", "noise", "peer"}:
                assert dll + 256 * dlm == arg, (clock, op, dll, dlm)
            if op == "edge":
                gpio[0x14] ^= 2
            elif op == "sof":
                assert acr == 3, (clock, acr)
                acr, dll, dlm = 0, arg & 255, arg >> 8
                # Measurement can miss the SOF: the remaining bytes alone must not dispatch.
                incoming.extend(bytes.fromhex("05060005f04b549f35"))
            elif op in ("partial", "rest"):
                version = bytes.fromhex("ca0706018f01000000009e35")
                incoming.extend(version[:5] if op == "partial" else version[5:])
            elif op == "version":
                call(0x18f, bytes(2))
                at_line_rate()
            elif op == "trace":
                extension(11, b"\x01", True)
            elif op == "peer":
                inject(BODY, turnaround=0)
            elif op == "probe":
                extension(1)
            elif op == "bad-update":
                incoming.extend(bytes.fromhex("ca05060005f04b549e35"))  # Damaged ISP update.
            elif op == "raw":
                extension(2, b"\x01\x01", True)
            elif op == "raw-port":
                send(5)  # Normal dispatch returns a port error without driving a line.
            elif op == "noise":
                uart_rx_fault = 8  # One framing error.
            elif op == "trace-mask":
                extension(11)
            elif op == "done":
                uc.emu_stop()
        if training and clock >= training[0]:
            at = training.popleft() - training_start
            if at < 210_000:
                gpio[0x14] ^= 2  # Ordinary wrong-speed request, no usable FIFO character.
            elif at == 210_000:
                assert acr == 3
                acr, dll, dlm = 0, 33, 0  # 2 bit periods at 187500, PCLK/16
            else:
                extension(1)
                confirming_boot = True
        if not baud_trial and acr == 3 and incoming and incoming[0] == 0xca:
            # Ordinary current-rate traffic after a framing error: the first
            # complete character can also survive the timing measurement.
            measured = 33 if fast else 626
            acr, dll, dlm = 0, measured & 255, measured >> 8
        if off == 0x20:
            return acr
        if dlab and off in (0, 4):
            return dll if off == 0 else dlm
        if off == 0x14:
            draining = max(0, draining - 1)
            flags, uart_rx_fault = uart_rx_fault, 0
            empty = draining <= 1 and clock >= trace_resume
            if empty:
                tx_space = UART_FIFO_BYTES
            return (
                (0x20 if empty else 0)
                | (0 if draining or baud_trial and 230_000 < clock < 390_000 else 0x40)
                | bool(incoming)
                | flags
            )
        assert off == 0 and not dlab
        return incoming.popleft()

    def write(uc, off, size, value, user):
        nonlocal dlab, dll, dlm, draining, acr, tx_space, raw_mode, raw_ack_mask, confirming_boot
        if off == 0x0C:
            dlab = bool(value & 128)
        elif off == 0x20:
            acr = value & 3
            if baud_trial and acr:
                assert not decoder.active and not draining
                assert clock >= 390_000  # Never change speed with TX still shifting.
        elif off == 0 and dlab:
            dll = value
        elif off == 4 and dlab:
            dlm = value
        elif off == 0:
            if not baud_trial:
                assert dll + 256 * dlm == (16 if fast else 313)
            assert tx_space, "UART TX wrote past the available 16-byte FIFO"
            tx_space -= 1
            draining = 3
            if client_script is not None:
                client_output.append(value)
                for kind, data in decoder.feed([value]):
                    if kind == 6 and data[:5] == bytes.fromhex("0302f04b54"):
                        raw_mode = decoder.literal_header = bool(data[5])
                        raw_ack_mask = 0
                    elif kind == 6 and data[:5] == bytes.fromhex("0309f04b54"):
                        raw_ack_mask = data[5]
            else:
                for packet in decoder.feed([value]):
                    if baud_trial:
                        baud_packets.append((dll + 256 * dlm, *packet))
                        if packet == (6, bytes.fromhex("0302f04b540101")):
                            raw_mode = decoder.literal_header = True
                    elif confirming_boot:
                        assert packet == (6, bytes.fromhex("0401f04b54080005bffeff01"))
                        confirming_boot = False
                        incoming.extend(queued)
                    else:
                        reply(*packet)

    def rom(uc, addr, size, user):
        nonlocal entered
        assert not draining and not incoming and not burst
        assert struct.unpack("<I", uc.mem_read(0xE01FC0C4, 4))[0] & (1 << 31)
        assert uc.mem_read(uc.reg_read(UC_ARM_REG_R0), 4) == struct.pack("<I", 57)
        assert uc.mem_read(0xE01FC080, 4) == bytes(4)
        assert uc.mem_read(0xE01FC000, 4) == bytes(4)  # MAM disabled for ISP
        assert gpio[0] == saved_p07 and not gpio[0x20]
        assert all(not t[4] and not t[0x28] for t in timers)
        entered = True
        uc.emu_stop()

    cpu.mmio_map(0xE000C000, 0x1000, read, None, write, None)
    cpu.hook_add(UC_HOOK_CODE, rom, begin=0x7FFFFFF0, end=0x7FFFFFF0)
    # The scenario runs real ARM instructions while each synthetic tN4 bit elapses.
    # This is a runaway-code guard (including a loop that never reads a timer),
    # not a bus timing limit. The timer above and the individual wire assertions
    # bound simulated time, arbitration and ACK-slot timing independently.
    cpu.emu_start(base, 0xFFFFFFFF, count=1_650_000_000)
    full_bus = not (normal_reads or timer_trial or warmup or baud_trial or client_script is not None)
    irq_free = irq.check(cpu, stopped=entered, all_timers=full_bus, rescheduled=missed_compare)
    if client_script is None:
        print(f"ARM IRQ: {irq.entries} exceptions, untouched IRQ stack {irq_free} bytes")
    painted = bytes(cpu.mem_read(floor, top - floor))
    free = len(painted) - len(painted.lstrip(b"\xa5"))
    assert free >= 256, free
    if timer_trial:
        assert phase == "timer-complete" and not any(exchanges), (phase, actual[-8:])
        assert actual.count((6, bytes.fromhex("0311f04b54") + TIMER_KEY)) == 1
        assert received_rx_acks == expected_rx_acks and observed_flags == expected_flags
        print(f"ARM Normal: model-qualified 654 timer compare and write; untouched stack {free} bytes")
        return
    if warmup:
        assert cache_done and cache_seen == cache_expected and not queued and not training
        print(f"ARM Normal: autonomous cache walk without UART, skipped cached and silent blocks; untouched stack {free} bytes")
        return
    if baud_trial:
        version = bytes.fromhex("048f0100000300")
        caps = bytes.fromhex("0401f04b54080005bffeff01")
        mask = bytes.fromhex("040bf04b5401") + bytes(20)
        responses = [(rate, data) for rate, kind, data in baud_packets if kind == 6 and data[0] != 2]
        trace_set = bytes.fromhex("030bf04b5401")
        assert responses == [(313, version), (313, version), (313, trace_set), (16, version),
                             (16, caps), (312, trace_set), (312, mask),
                             (312, bytes.fromhex("0302f04b540101")),
                             (16, bytes.fromhex("0401f04b54080105bffeff01"))], responses
        assert (16, 1, bytes.fromhex("030502")) in baud_packets
        assert [rate for rate, kind, data in baud_packets if kind == 0xd0 and data[6:-1] == BODY
                ] == [313, 313, 16], baud_packets
        assert not baud_events and not entered
        print("ARM UART: live 9600 -> 187500 -> 9600, delayed RX, confirmed-rate TX, failed candidate and Raw recovery")
        return
    if client_script is not None:
        assert client_done, "client did not advance to EOF"
        assert not any(exchanges), ("unused tN4 exchanges", exchanges)
        return
    if normal_reads:
        assert boot_port_checked
        assert missed_compare
        assert response_stalls == {"flag", "ack"}, response_stalls
        assert phase == "normal-complete" and not traces and not any(exchanges), (phase, actual[-8:])
        assert received_rx_acks == expected_rx_acks and observed_flags == expected_flags
        print("ARM IRQ: five simultaneous ACKs and bad-CRC flag through foreground stalls; missed compare rescheduled")
        print(f"ARM Normal: offline counters, addressed reads, multipart status, guarded writes, announcements, stage and service frames, silent peer, snow inventory, missed deadline; untouched stack {free} bytes")
        return
    assert entered, (clock, phase, [len(x) for x in exchanges], results, actual[-10:],
                     line_sends, expected_rx_acks - received_rx_acks, list(wire_log))
    assert actual[:4] == [
        (6, bytes.fromhex(x))
        for x in ("048f0100000300", "0400000000", "0401f04b54080005bffeff01")
    ] + [
        (
            6,
            bytes.fromhex("0404f04b54")
            + b"TEKMARFW\xe2\x01" + (b"\x02\0" if has_dip else b"\x01\0")
            + os.getenv("TEKMAR_BUILD_REVISION", "unversioned").encode().ljust(40, b"\0"),
        )
    ]
    assert (6, bytes.fromhex("0306f04b5402f04b5401")) in actual
    assert timing_modes == {"normal", "raw"}
    assert (6, bytes.fromhex("0406f04b5414f04b5402")) in actual
    assert (6, bytes.fromhex("0306f04b5414f04b5402")) in actual
    assert error_masks == [(4, b"\0"), (3, b"\x24"), (4, b"\x24"), (3, b"\0")], error_masks
    assert [(s, k, n) for s, k, _, n in error_reads] == [(5, 0x84, 1), (5, 0x84, 3)], error_reads
    assert [(raw, n) for raw, s, k, _, n in error_reports if (s,k) == (5,0x84)] == [(False,2), (True,3)]
    assert [(k,n) for _,s,k,_,n in error_reports if s == 5 and k < 0x84] == [(0x80,1), (0x83,1)]
    assert {raw for raw, s, k, _, n in error_reports if (s,k) == (2,2)} == {False,True}
    assert phase == "enter-update" and (6, bytes.fromhex("0306f04b5405f04b5401")) in actual
    for p in range(5):
        dropped = sum(port == p for port, _ in raw_burst[len(raw_retained):])
        assert (6, bytes.fromhex("0403f04b54") + struct.pack("<BII", p, dropped, 0)) in actual
    capture, = (data[5:] for kind, data in actual if kind == 6 and data[:5] == bytes.fromhex("040af04b54"))
    assert all(struct.unpack("<12I", capture)[2:7])
    assert stage_counts == [(1, 0, 1, 0)], stage_counts
    assert not reads and not read_events and actual[-1] == (6, bytes.fromhex("031bf04b54 01") + b"abcdefgh")
    assert expected_flags == observed_flags, (clock, expected_flags - observed_flags, observed_flags - expected_flags)
    assert tuple(telemetry) == TELEMETRY
    assert base_echoes == set(range(len(PORTS)))
    assert burst_matches == 4 and irq.matches == {(t, ch) for _, t, ch, _ in PORTS}
    print(f"Five concurrent TX lines: {burst_matches} simultaneous match rounds, max virtual boundary lag {worst_boundary} us")
    assert congestion_reports == list(range(1, TRACE_BURST + 3)), congestion_reports
    assert [b for b, _ in line_sends[2]] == [init, master]
    assert not conflicts and not interrupted and lost == {"master", "write", "raw"}
    assert (1, raw_winner) in [(b[1], b[6:-1]) for k, b in actual if k == 1 and b[0] == 0]
    assert expected_rx_acks and received_rx_acks == expected_rx_acks, expected_rx_acks - received_rx_acks
    print(
        f"ARM TPCK: five-port discovery, arbitration/backoff, RX/ACK, TX/overlap, ISP; untouched stack {free} bytes"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--fast", action="store_true")
    parser.add_argument("--ram", action="store_true")
    parser.add_argument("--board", choices=TARGETS_BY_NAME)
    parser.add_argument("--client-port", action="store_true", help="test UART step protocol on stdin/stdout")
    parser.add_argument("image", type=Path)
    args = parser.parse_args()
    board = TARGETS_BY_NAME.get(args.board or args.image.stem)
    if board is None:
        parser.error("specify --board for an image with a nonstandard filename")
    if args.client_port:
        if args.fast or args.ram:
            parser.error("the client port uses the Flash image at startup UART speed")
        # One JSON array of [port, transmit-body hex, [reply, ...]],
        # where reply is body hex or [additional delay in ms, body hex],
        # followed by one UART input/output hex line per virtual-time step.
        run(args.image, False, board=board, client_script=json.loads(sys.stdin.buffer.readline()))
    else:
        if not args.fast and not args.ram:
            run(args.image, False, board=board, baud_trial=True)
            run(args.image, False, board=board, warmup=True)
        run(args.image, args.ram, args.fast, board=board)
        run(args.image, args.ram, args.fast, board=board, normal_reads=True)
        run(args.image, args.ram, args.fast, board=board, timer_trial=True)
