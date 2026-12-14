# /// script
# requires-python = ">=3.10"
# dependencies = ["serialx==1.8.1"]
# ///
"""Test the read-only ISP transcript and backup equivalence gates without hardware."""

import binascii
import struct
import sys
import unittest
from collections import deque
from contextlib import asynccontextmanager
from hashlib import sha256
from pathlib import Path
from unittest.mock import call, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
import backup
import ram_trial
from check_image import check
from firmware_info import FirmwareTarget


class Transcript:
    def __init__(self, lines):
        self.lines = deque(lines)
        self.sent = []

    async def write(self, data):
        self.sent.append(data)
        if data.endswith(b"\r\n"):
            self.lines.appendleft(data[:-2])

    async def readline(self):
        return self.lines.popleft() + b"\r\n"


def synthetic_image(base, model, profile):
    # Two pages with a short, unaligned tail exercise chunking and padding.
    data = bytearray(b"\xff" * 4101)
    vectors = [0xe59ff018] * 8
    vectors[5] = -7 * vectors[0] & 0xffffffff
    struct.pack_into("<16I", data, 0, *vectors, *([base + 0x200] * 8))
    struct.pack_into("<8sHH40s", data, 0x100, b"TEKMARFW", model, profile, b"1" * 40)
    return bytes(data)


class BackupTest(unittest.IsolatedAsyncioTestCase):
    def test_485_board_identity_does_not_substitute_for_link_placement(self):
        for base, ram in [(0, False), (0x40001000, True)]:
            with self.subTest(ram=ram):
                image = synthetic_image(base, 485, 1)
                if not ram:
                    boot = bytearray(b"\xff" * 4096)
                    boot[:32] = image[:32]
                    struct.pack_into("<8I", boot, 32, 0x200, *range(0x1004, 0x1020, 4))
                    struct.pack_into("<8sHH", boot, 0x100, b"TN4BOOT1", 485, 1)
                    boot[-32:] = sha256(boot[:-32]).digest()
                    data = boot + synthetic_image(0x1000, 485, 1)[:4096]
                    struct.pack_into("<I", data, 0x1040, len(data) + 44)
                    image = bytes(data)
                # A valid image footer must not disguise the wrong link address.
                image += struct.pack("<8sI", b"TN4IMG01", 0)
                image += sha256(image).digest()
                check(image, ram=ram, target=(485, 1))
                with self.assertRaises(ValueError):
                    check(image, ram=not ram, target=(485, 1))
                for board in FirmwareTarget:
                    if board is FirmwareTarget.GATEWAY_485:
                        continue
                    with self.assertRaisesRegex(ValueError, "hardware target"):
                        check(image, ram=ram, target=board.value)
    def test_rom_uu_final_quartet(self):
        self.assertEqual(backup.decode_uu(b"!Y>7E"), b"\xe5")
        for bad in (b"", b"!Y>", b"!Y>7E!", b"!Y>7\x7f"):
            with self.assertRaises(ValueError):
                backup.decode_uu(bad)

    async def test_one_page(self):
        data = bytes(range(256)) * 16
        lines = [b"0"]
        for start in range(0, len(data), 900):
            block = data[start:start + 900]
            for idx in range(0, len(block), 45):
                lines.append(binascii.b2a_uu(block[idx:idx + 45]).rstrip(b"\n"))
            lines.append(str(sum(block)).encode())
        port = Transcript(lines)
        with patch.object(backup, "FLASH_SIZE", len(data)):
            self.assertEqual(await backup.read_flash(port), data)
        self.assertEqual(port.sent, [b"R 0 4096\r\n"] + [b"OK\r\n"] * 5)
        lines[-1] = b"0"
        with self.assertRaisesRegex(RuntimeError, "checksum mismatch"):
            await backup.read_flash(Transcript(lines))

    async def test_read_protected(self):
        port = Transcript([b"19"])
        with self.assertRaises(RuntimeError):
            await backup.read_flash(port)
        self.assertEqual(port.sent, [b"R 0 4096\r\n"])

    async def test_missing_echo_stops_at_command(self):
        port = Transcript([b"0"])
        with patch.object(port, "readline", return_value=b"0\r\n"):
            with self.assertRaisesRegex(RuntimeError, "echo mismatch"):
                await backup.check_part(port)
        self.assertEqual(port.sent, [b"J\r\n"])

    def test_restore_preserves_tail_and_rejects_mismatch(self):
        vendor = bytes(64) + b"v" * 448
        raw = b"r" * 64 + vendor[64:] + b"x" * (backup.FLASH_SIZE - len(vendor))
        self.assertEqual(backup.restore_image(raw, raw, vendor), vendor[:64] + raw[64:])
        for other, ref in [(raw[:-1], vendor), (raw, vendor[:-1] + b"z")]:
            with self.assertRaises(ValueError):
                backup.restore_image(raw, other, ref)

    async def test_ram_trial_requires_correct_link_and_exact_readback(self):
        ram = synthetic_image(ram_trial.BASE, 482, 2)
        untouched = Transcript([])
        with self.assertRaises(ValueError):
            await ram_trial.start_image(untouched, synthetic_image(0, 482, 2), FirmwareTarget.LATE_482.value)
        with self.assertRaises(ValueError):
            await ram_trial.start_image(untouched, ram, FirmwareTarget.EARLY_482.value)
        self.assertEqual(untouched.sent, [])

        padded = ram + bytes(-len(ram) % 4)
        rx = [b"0", str(backup.PART_ID).encode(), b"0", b"13", b"2"]
        for start in range(0, len(padded), 4096):
            size = min(4096, len(padded) - start)
            rx += [b"0"] + [b"OK"] * ((size + 899) // 900)
        for readback in (padded[:-1] + bytes([padded[-1] ^ 1]), padded):
            port = Transcript(rx + [b"0", b"0"])
            pages = [readback[i:i+4096] for i in range(0, len(readback), 4096)]
            with patch.object(ram_trial, "read_page", side_effect=pages):
                if readback != padded:
                    with self.assertRaisesRegex(RuntimeError, "readback differs"):
                        await ram_trial.start_image(port, ram, FirmwareTarget.LATE_482.value)
                    self.assertFalse(any(x.startswith((b"U ", b"G ")) for x in port.sent))
                else:
                    await ram_trial.start_image(port, ram, FirmwareTarget.LATE_482.value)
                    self.assertEqual(port.sent[-2:], [b"U 23130\r\n", b"G 1073745920 A\r\n"])

    async def test_failed_trial_verifies_restarted_dev_firmware(self):
        first, second = Transcript([b"0"]), Transcript([])
        ports = iter((first, second))
        open_now = []
        @asynccontextmanager
        async def connect(_):
            self.assertFalse(open_now)
            open_now.append(next(ports))
            try:
                yield open_now[0]
            finally:
                open_now.pop()
        with (patch.object(ram_trial, "connect", connect), patch.object(ram_trial, "check"),
              patch.object(ram_trial, "start_image"), patch.object(ram_trial, "synchronize"),
              patch.object(ram_trial.asyncio, "sleep"), patch.object(ram_trial, "request") as request):
            with self.assertRaisesRegex(ValueError, "bench failed"):
                async with ram_trial.trial("test-port", b"ram", True, FirmwareTarget.LATE_482):
                    raise ValueError("bench failed")
        self.assertEqual(request.await_args_list, [call(first, True, target=FirmwareTarget.LATE_482),
                                                 call(first, True), call(second, False)])
        self.assertEqual(first.sent, [b"U 23130\r\n", b"G 0 A\r\n"])


if __name__ == "__main__":
    unittest.main()
