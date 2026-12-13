#!/usr/bin/env python3
"""Generate the Tauri app icons with the standard library only.

Draws a simple rounded-square badge with an 'M' glyph (the product name)
into PNG files plus a PNG-compressed .ico. Icon artwork colours are image
pixels, not UI styling, so the design-token rule for CSS does not apply.
"""

import struct
import zlib
from pathlib import Path

BACKGROUND = (27, 26, 23, 255)  # near-black badge
ACCENT = (47, 184, 166, 255)

# 9x11 'M' glyph, '#' = filled.
GLYPH = [
    "#.......#",
    "##.....##",
    "#.#...#.#",
    "#..#.#..#",
    "#...#...#",
    "#.......#",
    "#.......#",
    "#.......#",
    "#.......#",
    "#.......#",
    "#.......#",
]


def render_png(size: int) -> bytes:
    rows = []
    cell = max(1, size // 22)
    glyph_w = len(GLYPH[0]) * cell
    glyph_h = len(GLYPH) * cell
    x0 = (size - glyph_w) // 2
    y0 = (size - glyph_h) // 2
    radius = size // 5
    for y in range(size):
        row = bytearray(b"\x00")  # filter byte: none
        for x in range(size):
            # Rounded corners: pixels outside the corner radius stay clear.
            cx = min(x, size - 1 - x)
            cy = min(y, size - 1 - y)
            inside = True
            if cx < radius and cy < radius:
                inside = (radius - cx) ** 2 + (radius - cy) ** 2 <= radius * radius
            if not inside:
                row.extend((0, 0, 0, 0))
                continue
            gx = (x - x0) // cell if x0 <= x < x0 + glyph_w else -1
            gy = (y - y0) // cell if y0 <= y < y0 + glyph_h else -1
            filled = (
                0 <= gx < len(GLYPH[0])
                and 0 <= gy < len(GLYPH)
                and GLYPH[gy][gx] == "#"
            )
            row.extend(ACCENT if filled else BACKGROUND)
        rows.append(bytes(row))
    raw = b"".join(rows)

    def chunk(kind: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(kind + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


def write_ico(path: Path, png_32: bytes, png_128: bytes) -> None:
    entries = [(32, png_32), (128, png_128)]
    header = struct.pack("<HHH", 0, 1, len(entries))
    offset = len(header) + 16 * len(entries)
    body = bytearray()
    for size, data in entries:
        body.extend(
            struct.pack(
                "<BBBBHHII",
                size if size < 256 else 0,
                size if size < 256 else 0,
                0,
                0,
                1,
                32,
                len(data),
                offset,
            )
        )
        offset += len(data)
    for _, data in entries:
        body.extend(data)
    path.write_bytes(header + bytes(body))


def main() -> None:
    icons = Path(__file__).resolve().parent.parent / "src-tauri" / "icons"
    icons.mkdir(parents=True, exist_ok=True)
    png32 = render_png(32)
    png128 = render_png(128)
    png256 = render_png(256)
    (icons / "32x32.png").write_bytes(png32)
    (icons / "128x128.png").write_bytes(png128)
    (icons / "128x128@2x.png").write_bytes(png256)
    write_ico(icons / "icon.ico", png32, png128)
    print(f"wrote icons to {icons}")


if __name__ == "__main__":
    main()
