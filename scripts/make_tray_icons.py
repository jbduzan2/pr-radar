"""Menu bar icons with a red dot (no dependency).

A macOS "template" icon cannot contain any color: to show the red dot, we use a normal icon in two
variants (black glyph for a light menu bar, white for a dark one).

Usage: python3 scripts/make_tray_icons.py src-tauri/icons
"""
import math
import struct
import sys
import zlib

SIZE = 44


def png(path, size, pixel):
    rows = b""
    for y in range(size):
        rows += b"\x00" + b"".join(bytes(pixel(x, y)) for x in range(size))

    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)

    data = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
    data += chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b"")
    open(path, "wb").write(data)


def radar_on(x, y, s):
    """Same radar as the base icon: three circles, a sector, a central point."""
    c = (s - 1) / 2
    dx, dy = x - c, y - c
    r = math.hypot(dx, dy) / (s / 2)
    ang = math.degrees(math.atan2(-dy, dx)) % 360
    if any(abs(r - rr) < 0.07 for rr in (0.92, 0.62, 0.32)):
        return True
    if r < 0.92 and 30 <= ang <= 75:
        return True
    return r < 0.1


def with_dot(glyph):
    # Dot at the top right, with a transparent ring around it to stay readable.
    cx, cy, radius, gap = SIZE * 0.78, SIZE * 0.22, SIZE * 0.2, SIZE * 0.07

    def pixel(x, y):
        d = math.hypot(x - cx, y - cy)
        if d <= radius:
            return (255, 59, 48, 255)  # macOS system red
        if d <= radius + gap:
            return (0, 0, 0, 0)
        return glyph + (255,) if radar_on(x, y, SIZE) else (0, 0, 0, 0)

    return pixel


out = sys.argv[1]
png(f"{out}/tray-alert-light.png", SIZE, with_dot((0, 0, 0)))  # light menu bar
png(f"{out}/tray-alert-dark.png", SIZE, with_dot((255, 255, 255)))  # dark menu bar
