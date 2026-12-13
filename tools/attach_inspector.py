"""Bind the stable recovery sector and seal the application and optional inspector."""

import argparse
from hashlib import sha256
from pathlib import Path
from struct import pack, pack_into

from firmware_info import (
    FIRMWARE_INFO, IMAGE_LENGTH_OFFSET, INSPECTOR_MAGIC, RECOVERY_MAGIC,
    RECOVERY_OFFSET, RECOVERY_RECORD, RECOVERY_SEAL, RECOVERY_SIZE,
    FirmwareInfo, inspection_code,
)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("application", type=Path)
    parser.add_argument("recovery", type=Path)
    parser.add_argument("inspector", nargs="?", type=Path)
    args = parser.parse_args()
    code = args.inspector.read_bytes() if args.inspector else b""
    app = args.application.read_bytes()
    info = FirmwareInfo.decode(app[RECOVERY_OFFSET:RECOVERY_OFFSET + FIRMWARE_INFO.size])
    content = bytearray(args.recovery.read_bytes())
    if len(content) != RECOVERY_SIZE or app[64:68] != bytes(4):
        raise ValueError("unexpected recovery or application layout")
    RECOVERY_RECORD.pack_into(content, RECOVERY_OFFSET, RECOVERY_MAGIC, *info.target)
    content[RECOVERY_SEAL:] = sha256(content[:RECOVERY_SEAL]).digest()
    content += app + code + pack("<8sI", INSPECTOR_MAGIC, len(code))
    pack_into("<I", content, IMAGE_LENGTH_OFFSET, len(content) + sha256().digest_size)
    image = content + sha256(content).digest()
    inspection_code(image, carrier=args.inspector is not None)
    args.application.write_bytes(image)


if __name__ == "__main__":
    main()
