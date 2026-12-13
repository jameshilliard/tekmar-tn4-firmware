"""Check the LPC2146 boot contract on the exact bytes used to make the HEX."""

import argparse
import os
import struct
from pathlib import Path

from firmware_info import (
    FIRMWARE_INFO, FIRMWARE_INFO_OFFSET, INSPECTOR_FOOTER, TARGETS_BY_NAME,
    RECOVERY_OFFSET, FirmwareInfo, FirmwareTarget, check_flash_layout, inspection_code,
)

IMAGE_TARGETS = {name: t.value for name, t in TARGETS_BY_NAME.items()}


def check(image: bytes, ram: bool = False, *, target: tuple[int, int], revision: str | None = None) -> None:
    base, capacity = (0x40001000, 0x6000) if ram else (0, 0x40000)
    if not 0x200 < len(image) <= capacity:
        raise ValueError("image outside the intended memory region")
    offset = RECOVERY_OFFSET if ram else FIRMWARE_INFO_OFFSET
    info = FirmwareInfo.decode(image[offset:offset + FIRMWARE_INFO.size])
    if target not in IMAGE_TARGETS.values() or info.target != target or (
        revision is not None and (info.revision or "unversioned") != revision
    ):
        raise ValueError("image does not match the expected hardware target and build revision")
    app_end = len(image)
    if not ram:
        code = inspection_code(image, carrier=target == FirmwareTarget.EARLY_482.value)
        app_end -= len(code) + INSPECTOR_FOOTER.size
        check_flash_layout(image, target, app_end)
        return
    vectors = struct.unpack_from("<8I", image)
    if sum(vectors) & 0xFFFFFFFF:
        raise ValueError("invalid LPC2146 vector checksum")
    if image[0x1FC:0x200] != bytes.fromhex("ff ff ff ff"):
        raise ValueError("expected an erased code read protection word")
    if any(v != 0xE59FF018 for i, v in enumerate(vectors) if i != 5):
        raise ValueError("unexpected ARM7 vector instruction")
    for entry in struct.unpack_from("<8I", image, 0x20):
        if entry % 4 or not base + 0x200 <= entry < base + app_end:
            raise ValueError(f"vector points outside ARM code: {entry:#x}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--ram", action="store_true")
    parser.add_argument("--board", required=True, choices=IMAGE_TARGETS)
    parser.add_argument("image", type=Path)
    args = parser.parse_args()
    image = args.image.read_bytes()
    check(image, args.ram, target=IMAGE_TARGETS[args.board], revision=os.getenv("TEKMAR_BUILD_REVISION", "unversioned"))
    print(f"{args.board}: {len(image)} bytes; identity, vectors, protection word and image bounds OK")
