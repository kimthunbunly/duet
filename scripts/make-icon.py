#!/usr/bin/env python3
"""Draw Duet's app icon (needs Pillow: `pip install pillow`).

A dark rounded square with a clay `<` and a purple `>` and a text cursor between them: code,
written by two voices (you in clay, the AI in purple). Drawn at 4x and scaled down so the edges
are smooth. Writes an RGBA PNG (default packaging/icon.png, 1024 px).

    python3 scripts/make-icon.py [out.png] [size]
"""
import sys
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
out = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "packaging" / "icon.png"
size = int(sys.argv[2]) if len(sys.argv) > 2 else 1024

SS = 4
N = 1024 * SS
CLAY = (0xD7, 0x77, 0x57)
PURPLE = (0xAF, 0x87, 0xFF)
CURSOR = (0xEC, 0xE8, 0xE1)
BG_TOP, BG_BOTTOM = (0x2B, 0x29, 0x33), (0x15, 0x14, 0x19)


def p(v):
    """A coordinate on the 1024 grid, at drawing scale."""
    return int(v * SS)


img = Image.new("RGBA", (N, N), (0, 0, 0, 0))

# macOS icon grid: an 824 px rounded square centred on the 1024 canvas, lit from the top.
grad = Image.new("RGBA", (N, N))
g = ImageDraw.Draw(grad)
for y in range(N):
    t = y / N
    g.line([(0, y), (N, y)], fill=tuple(int(BG_TOP[i] + (BG_BOTTOM[i] - BG_TOP[i]) * t) for i in range(3)) + (255,))
box = [p(100), p(100), p(924), p(924)]
mask = Image.new("L", (N, N), 0)
ImageDraw.Draw(mask).rounded_rectangle(box, radius=p(185), fill=255)
img.paste(grad, (0, 0), mask)
d = ImageDraw.Draw(img)
d.rounded_rectangle(box, radius=p(185), outline=(255, 255, 255, 28), width=p(4))

# The brackets, with round caps and joins.
W = 84
for color, pts in ((CLAY, [(420, 330), (250, 512), (420, 694)]), (PURPLE, [(604, 330), (774, 512), (604, 694)])):
    d.line([(p(x), p(y)) for x, y in pts], fill=color + (255,), width=p(W), joint="curve")
    for x, y in pts:
        d.ellipse([p(x - W / 2), p(y - W / 2), p(x + W / 2), p(y + W / 2)], fill=color + (255,))

# The cursor.
d.rounded_rectangle([p(492), p(380), p(532), p(644)], radius=p(20), fill=CURSOR + (255,))

out.parent.mkdir(parents=True, exist_ok=True)
img.resize((size, size), Image.LANCZOS).save(out)
print(f"wrote {out} ({size} px)")
