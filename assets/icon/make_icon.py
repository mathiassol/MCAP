#!/usr/bin/env python3
"""Generate the MCAP app icon (mcap.ico + mcap.png) with the standard library only.

The mark is an isometric cube on a near-black rounded tile. The three faces use the
monochrome palette (light top, accent-grey left, dark right) and are separated by thin
gaps; at larger sizes the top face carries off-centre contour lines, reading as terrain.

    python assets/icon/make_icon.py          # writes mcap.ico and mcap.png next to this file

Output is deterministic, so re-running it produces byte-identical files.
"""

import math
import struct
import sys
import zlib
from pathlib import Path

BG = (0x0E, 0x0F, 0x11)
BORDER = (0x26, 0x28, 0x2D)
TOP = (0xE6, 0xE6, 0xE6)
LEFT = (0x8A, 0x8E, 0x95)
RIGHT = (0x3A, 0x3D, 0x43)

ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]
PNG_SIZE = 512


def lerp(a, b, t):
    return (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t)


def inside_convex(poly, x, y):
    """True if (x, y) is inside the convex polygon (either winding)."""
    sign = 0
    n = len(poly)
    for i in range(n):
        x1, y1 = poly[i]
        x2, y2 = poly[(i + 1) % n]
        c = (x2 - x1) * (y - y1) - (y2 - y1) * (x - x1)
        if c != 0:
            s = 1 if c > 0 else -1
            if sign == 0:
                sign = s
            elif s != sign:
                return False
    return True


def segment_quad(a, b, width):
    """A thin rectangle (as a convex polygon) covering segment a-b."""
    dx, dy = b[0] - a[0], b[1] - a[1]
    length = math.hypot(dx, dy) or 1.0
    nx, ny = -dy / length * width / 2, dx / length * width / 2
    return [(a[0] + nx, a[1] + ny), (b[0] + nx, b[1] + ny), (b[0] - nx, b[1] - ny), (a[0] - nx, a[1] - ny)]


def rhombus_outline(center, half_axes_u, half_axes_v, width):
    """Four segment quads forming a rhombus outline (contour line on the top face)."""
    cx, cy = center
    (ux, uy), (vx, vy) = half_axes_u, half_axes_v
    pts = [(cx + ux, cy + uy), (cx + vx, cy + vy), (cx - ux, cy - uy), (cx - vx, cy - vy)]
    return [segment_quad(pts[i], pts[(i + 1) % 4], width) for i in range(4)]


def build_scene(size):
    """Return (tile_radius, shapes) where shapes is a painter-ordered list of (polys, color)."""
    s = float(size)
    small = size <= 24
    r = s * 0.335  # cube "radius" (centre to top vertex)
    cx, cy = s * 0.5, s * 0.515
    c30 = math.cos(math.radians(30))
    top_v = (cx, cy - r)
    ur = (cx + r * c30, cy - r / 2)
    lr = (cx + r * c30, cy + r / 2)
    bot = (cx, cy + r)
    ll = (cx - r * c30, cy + r / 2)
    ul = (cx - r * c30, cy - r / 2)
    ctr = (cx, cy)

    shapes = [
        ([[top_v, ur, ctr, ul]], TOP),
        ([[ul, ctr, bot, ll]], LEFT),
        ([[ctr, ur, lr, bot]], RIGHT),
    ]

    if not small:
        # Face separation gaps along the three inner edges.
        gap = max(1.0, s / 42.0)
        shapes.append(([segment_quad(ctr, ul, gap), segment_quad(ctr, ur, gap), segment_quad(ctr, bot, gap)], BG))

    if size >= 48:
        # Topographic contours on the top face: nested rhombi drifting toward the back corner.
        face_c = lerp(top_v, ctr, 0.5)
        hu = ((ur[0] - ul[0]) / 2, (ur[1] - ul[1]) / 2)  # half diagonal, horizontal
        hv = ((top_v[0] - ctr[0]) / 2, (top_v[1] - ctr[1]) / 2)  # half diagonal, vertical
        lw = max(1.0, s / 56.0)
        for scale, drift in ((0.64, 0.10), (0.30, 0.34)):
            c = (face_c[0], face_c[1] + hv[1] * drift)
            u = (hu[0] * scale, hu[1] * scale)
            v = (hv[0] * scale, hv[1] * scale)
            shapes.append((rhombus_outline(c, u, v, lw), BG))

    tile_radius = s * (0.24 if not small else 0.2)
    return tile_radius, shapes, (not small)


def inside_round_rect(x, y, size, rad):
    if x < 0 or y < 0 or x > size or y > size:
        return False
    qx = min(x, size - x)
    qy = min(y, size - y)
    if qx >= rad or qy >= rad:
        return True
    dx, dy = rad - qx, rad - qy
    return dx * dx + dy * dy <= rad * rad


def render(size):
    tile_r, shapes, border = build_scene(size)
    ss = 8 if size <= 48 else (4 if size <= 256 else 3)
    border_w = max(1.0, size / 64.0)
    inner_r = max(0.0, tile_r - border_w)
    pixels = bytearray(size * size * 4)
    for py in range(size):
        for px in range(size):
            acc = [0.0, 0.0, 0.0]
            cover = 0
            for sy in range(ss):
                y = py + (sy + 0.5) / ss
                for sx in range(ss):
                    x = px + (sx + 0.5) / ss
                    if not inside_round_rect(x, y, size, tile_r):
                        continue
                    cover += 1
                    color = BG
                    if border and not inside_round_rect(x - border_w, y - border_w, size - 2 * border_w, inner_r):
                        color = BORDER
                    for polys, col in shapes:
                        for poly in polys:
                            if inside_convex(poly, x, y):
                                color = col
                                break
                    acc[0] += color[0]
                    acc[1] += color[1]
                    acc[2] += color[2]
            i = (py * size + px) * 4
            if cover:
                pixels[i] = round(acc[0] / cover)
                pixels[i + 1] = round(acc[1] / cover)
                pixels[i + 2] = round(acc[2] / cover)
                pixels[i + 3] = round(255 * cover / (ss * ss))
    return pixels


def png_bytes(size, rgba):
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    raw = bytearray()
    stride = size * 4
    for y in range(size):
        raw.append(0)
        raw += rgba[y * stride:(y + 1) * stride]
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw), 9)) + chunk(b"IEND", b"")


def bmp_icon_bytes(size, rgba):
    """Classic 32bpp DIB icon entry (BGRA, bottom-up, plus 1bpp AND mask)."""
    header = struct.pack("<IiiHHIIiiII", 40, size, size * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    xor = bytearray()
    for y in range(size - 1, -1, -1):
        for x in range(size):
            i = (y * size + x) * 4
            r, g, b, a = rgba[i:i + 4]
            xor += bytes((b, g, r, a))
    mask_stride = ((size + 31) // 32) * 4
    mask = bytearray()
    for y in range(size - 1, -1, -1):
        row = bytearray(mask_stride)
        for x in range(size):
            if rgba[(y * size + x) * 4 + 3] == 0:
                row[x // 8] |= 0x80 >> (x % 8)
        mask += row
    return header + bytes(xor) + bytes(mask)


def ico_bytes(images):
    count = len(images)
    out = struct.pack("<HHH", 0, 1, count)
    offset = 6 + 16 * count
    blobs = []
    for size, rgba in images:
        blob = png_bytes(size, rgba) if size >= 128 else bmp_icon_bytes(size, rgba)
        dim = 0 if size >= 256 else size
        out += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
        blobs.append(blob)
    return out + b"".join(blobs)


def main():
    here = Path(__file__).resolve().parent
    images = []
    for size in ICO_SIZES:
        sys.stdout.write(f"render {size}\n")
        images.append((size, render(size)))
    (here / "mcap.ico").write_bytes(ico_bytes(images))
    sys.stdout.write(f"render {PNG_SIZE}\n")
    (here / "mcap.png").write_bytes(png_bytes(PNG_SIZE, render(PNG_SIZE)))
    if len(sys.argv) > 2 and sys.argv[1] == "--preview":
        # Dump every ICO size as PNG into a scratch directory for visual review.
        out = Path(sys.argv[2])
        out.mkdir(parents=True, exist_ok=True)
        for size, rgba in images:
            (out / f"mcap-{size}.png").write_bytes(png_bytes(size, rgba))
    sys.stdout.write("wrote mcap.ico, mcap.png\n")


if __name__ == "__main__":
    main()
