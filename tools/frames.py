"""TPCK binary capture decoding and replay for the board utilities."""

import argparse
from pathlib import Path

SOF, EOF, ESC = 0xCA, 0x35, 0x2F
LOCAL_ECHO = 1 << 2
TRAILER_FAILURE = 0x40
TRAILER_ACK = 1 << 3
TRAILER_POSITION = 7


def encode(kind, payload, *, literal_header=False):
    interior = bytes((len(payload), kind)) + payload
    out = bytearray([SOF])
    for index, b in enumerate(interior + bytes([sum(interior) & 255])):
        if b in (SOF, EOF, ESC) and not (literal_header and index < 2):
            out.append(ESC)
        out.append(b)
    out.append(EOF)
    return bytes(out)


class Decoder:
    def __init__(self, *, literal_header=False):
        self.literal_header = literal_header
        self.strict = True
        self.active = self.escaped = False
        self.length_prefix = None
        self.buf = bytearray()

    def feed(self, chunk):
        for b in chunk:
            if self.length_prefix is not None:
                prefix, self.length_prefix = self.length_prefix, None
                if b == 1:
                    self.buf.append(prefix)  # stock 485 literal length followed by type 1
                elif prefix == ESC and b in (SOF, EOF, ESC):
                    self.escaped = True
                else:
                    self.active = False
            elif self.active and not self.literal_header and not self.buf and b in (ESC, EOF):
                self.length_prefix = b
                continue
            if self.active and self.literal_header and len(self.buf) < 2:
                self.buf.append(b)
            elif not self.escaped and b == SOF:
                self.active = True
                self.buf.clear()
            elif not self.active:
                continue
            elif not self.escaped and b == ESC:
                self.escaped = True
            elif not self.escaped and b == EOF:
                self.active = False
                if (
                    len(self.buf) < 3
                    or self.buf[0] + 3 != len(self.buf)
                    or sum(self.buf[:-1]) & 255 != self.buf[-1]
                ):
                    if self.strict:
                        raise ValueError("invalid TPCK length or checksum")
                    continue
                yield self.buf[1], bytes(self.buf[2:-1])
            else:
                self.escaped = False
                self.buf.append(b)
                if len(self.buf) > 258:
                    self.active = False
                    self.buf.clear()
                    if self.strict:
                        raise ValueError("oversized TPCK packet")


def describe(data):
    if data[:1] == b"\x05" and len(data) == 6 and 0 < data[1] < 32:
        mask = data[1]
        lost = int.from_bytes(data[2:], "little")
        if lost >= mask.bit_count():
            return f"capture_gap port_mask=0x{mask:02x} dropped={lost}"
    if len(data) < 2 or data[1] >= 5:
        raise ValueError("invalid raw port or header")
    kind, port = data[:2]
    if kind == 0:
        body = data[6:]
        if len(body) < 4:
            raise ValueError("invalid raw frame length")
        end = 4 + (body[3] & 63)
        if len(body) not in (end, end + 1):
            raise ValueError("invalid raw frame length")
        flags = f" flags=0x{body[end]:02x}" if len(body) > end else ""
        if len(body) > end and body[end] & LOCAL_ECHO:
            flags += " local_echo"
        body = body[:end]
        header = int.from_bytes(body[:4], "big")
        mid = (header >> 20) & 1023
        return (
            f"port={port} end_ms={int.from_bytes(data[2:6], 'little')} "
            f"id=0x{mid:03x} subnet={(header >> 12) & 255} node={(header >> 6) & 63} "
            f"body={body.hex()}{flags}"
        )
    if kind == 4 and len(data) >= 9:
        count = int.from_bytes(data[7:9], "little")
        if len(data) != 9 + (count + 7) // 8 or (
            count % 8 and data[-1] & ((1 << (8 - count % 8)) - 1)
        ):
            raise ValueError("invalid captured bit count or padding")
        reason = data[6]
        trailer = ""
        if reason & 0xF0 == TRAILER_FAILURE:
            index = reason & TRAILER_POSITION
            position = f"eof_{index}" if index else "ack_delimiter"
            trailer = f"trailer={position} ack_sampled={int(bool(reason & TRAILER_ACK))} "
        return (
            f"port={port} end_ms={int.from_bytes(data[2:6], 'little')} invalid={reason} {trailer}"
            f"bit_count={count} bits={data[9:].hex()}"
        )
    if kind == 2 and (data[2:] == b"\x00" or (len(data) == 4 and data[2] in (1, 2))):
        return f"port={port} tx_result={data[2:].hex()}"
    if kind == 3 and len(data) == 3:
        return f"port={port} port_error={data[2]}"
    raise ValueError("unknown or malformed raw service")


def replay(chunks):
    parser = Decoder(literal_header=True)
    for chunk in chunks:
        for kind, payload in parser.feed(chunk):
            if kind == 1:
                yield describe(payload)
    if parser.active:
        raise ValueError("incomplete TPCK capture")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("capture", type=Path)
    with parser.parse_args().capture.open("rb") as stream:
        for row in replay(iter(lambda: stream.read(4096), b"")):
            print(row)
