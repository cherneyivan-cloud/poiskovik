"""Generates assets/icon.png, icon64.png, icon_rgba.bin and poiskovik.ico
from the attached 512x512 application icon PNG.

Usage: .venv-winuse/Scripts/python.exe scripts/make_icon_from_png.py [source.png]
"""
from __future__ import annotations

import io
import os
import struct
import sys

from PIL import Image


def main() -> None:
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    assets = os.path.join(root, "assets")
    src_path = sys.argv[1] if len(sys.argv) > 1 else os.path.join(assets, "icon.png")
    src = Image.open(src_path).convert("RGBA")
    if src.size != (512, 512):
        src = src.resize((512, 512), Image.Resampling.LANCZOS)
    src.save(os.path.join(assets, "icon.png"))
    src.resize((64, 64), Image.Resampling.LANCZOS).save(os.path.join(assets, "icon64.png"))
    icon256 = src.resize((256, 256), Image.Resampling.LANCZOS)
    with open(os.path.join(assets, "icon_rgba.bin"), "wb") as f:
        f.write(icon256.tobytes())

    sizes = [16, 24, 32, 48, 64, 128, 256]
    pngs: list[tuple[int, bytes]] = []
    for size in sizes:
        im = src.resize((size, size), Image.Resampling.LANCZOS)
        buf = io.BytesIO()
        im.save(buf, format="PNG")
        pngs.append((size, buf.getvalue()))

    out = bytearray(struct.pack("<HHH", 0, 1, len(sizes)))
    offset = 6 + 16 * len(sizes)
    for size, data in pngs:
        dim = 0 if size >= 256 else size
        out += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    for _, data in pngs:
        out += data
    with open(os.path.join(assets, "poiskovik.ico"), "wb") as f:
        f.write(out)
    print(f"icon: {assets} regenerated, ico={len(out)} bytes, sizes={sizes}")


if __name__ == "__main__":
    main()
