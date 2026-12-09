#!/usr/bin/env python3
"""Draw Duet's placeholder app icon with the Python standard library only.

A dark rounded square with two overlapping circles, clay (#d77757) and purple (#af87ff):
"Duet" is two voices. Writes an RGBA PNG (default packaging/icon.png, 1024 px).

    python3 scripts/make-icon.py [out.png] [size]
"""
import math
import struct
import sys
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
out = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "packaging" / "icon.png"
N = int(sys.argv[2]) if len(sys.argv) > 2 else 1024
s = N / 1024  # all geometry is laid out on a 1024 grid

BG_TOP, BG_BOTTOM = (0x2A, 0x28, 0x33), (0x17, 0x16, 0x1C)
CLAY, PURPLE = (0xD7, 0x77, 0x57), (0xAF, 0x87, 0xFF)
# macOS icon grid: an 824 px rounded square centred on the 1024 canvas.
BOX_LO, BOX_HI, RADIUS = 100 * s, 924 * s, 185 * s
CIRCLE_R = 205 * s
A = (412 * s, 512 * s)  # clay, left
B = (612 * s, 512 * s)  # purple, right


def clamp(x):
    return 0.0 if x < 0 else 1.0 if x > 1 else x


def lerp(c0, c1, t):
    return tuple(a + (b - a) * t for a, b in zip(c0, c1))


def box_coverage(x, y):
    c = (BOX_LO + BOX_HI) / 2
    half = (BOX_HI - BOX_LO) / 2 - RADIUS
    qx, qy = abs(x - c) - half, abs(y - c) - half
    outside = math.hypot(max(qx, 0), max(qy, 0))
    sdf = outside + min(max(qx, qy), 0) - RADIUS
    return clamp(0.5 - sdf)


def circle_coverage(x, y, centre):
    return clamp(CIRCLE_R - math.hypot(x - centre[0], y - centre[1]) + 0.5)


rows = []
for j in range(N):
    y = j + 0.5
    bg = lerp(BG_TOP, BG_BOTTOM, j / (N - 1))
    row = bytearray([0])  # PNG filter: none
    for i in range(N):
        x = i + 0.5
        alpha = box_coverage(x, y)
        if alpha == 0:
            row += b"\0\0\0\0"
            continue
        col = bg
        ca, cb = circle_coverage(x, y, A), circle_coverage(x, y, B)
        if ca:
            col = lerp(col, CLAY, ca)
        if cb:
            # The second voice is slightly translucent, so the overlap reads as a blend of both.
            col = lerp(col, PURPLE, cb * (1 - 0.28 * ca))
        row += bytes((round(col[0]), round(col[1]), round(col[2]), round(alpha * 255)))
    rows.append(bytes(row))


def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)


png = b"\x89PNG\r\n\x1a\n"
png += chunk(b"IHDR", struct.pack(">IIBBBBB", N, N, 8, 6, 0, 0, 0))
png += chunk(b"IDAT", zlib.compress(b"".join(rows), 9))
png += chunk(b"IEND", b"")
out.parent.mkdir(parents=True, exist_ok=True)
out.write_bytes(png)
print(f"wrote {out} ({N}x{N})")
