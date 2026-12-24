#!/usr/bin/env python3
"""Generate unified QnapMediaHub brand icons (favicon.ico + QPKG GIF89a set).

Pure Python stdlib (zero third-party deps) with 4x4 supersampling antialiasing,
visually aligned with web/favicon.svg:
  - Dark charcoal rounded squircle (#252b31 -> #15181b) + subtle stroke (#384049)
  - Dual-layer amber gold prism play arrow (#f7c344 -> #df9300)
Uses macOS `sips` to convert PNGs into GIF89a for QTS App Center.
"""
import math
import os
import struct
import subprocess
import tempfile
import zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def clamp(v: float, lo: float = 0.0, hi: float = 1.0) -> float:
    return lo if v < lo else hi if v > hi else v


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def blend(dst, src):
    """Alpha-composite src RGBA (0..1) over dst RGBA (0..1)."""
    sa = src[3]
    da = dst[3]
    out_a = sa + da * (1.0 - sa)
    if out_a <= 1e-6:
        return (0.0, 0.0, 0.0, 0.0)
    r = (src[0] * sa + dst[0] * da * (1.0 - sa)) / out_a
    g = (src[1] * sa + dst[1] * da * (1.0 - sa)) / out_a
    b = (src[2] * sa + dst[2] * da * (1.0 - sa)) / out_a
    return (r, g, b, out_a)


def sd_rounded_box(px: float, py: float, cx: float, cy: float, hw: float, hh: float, r: float) -> float:
    qx = abs(px - cx) - hw + r
    qy = abs(py - cy) - hh + r
    return math.hypot(max(qx, 0.0), max(qy, 0.0)) + min(max(qx, qy), 0.0) - r


def dist_point_to_seg(px: float, py: float, ax: float, ay: float, bx: float, by: float) -> float:
    dx, dy = bx - ax, by - ay
    denom = dx * dx + dy * dy
    t = 0.0 if denom == 0 else clamp(((px - ax) * dx + (py - ay) * dy) / denom)
    return math.hypot(px - (ax + t * dx), py - (ay + t * dy))


def sd_triangle(px: float, py: float, p0, p1, p2) -> float:
    verts = (p0, p1, p2)
    min_d = 1e9
    inside = True
    for i in range(3):
        a = verts[i]
        b = verts[(i + 1) % 3]
        d = dist_point_to_seg(px, py, a[0], a[1], b[0], b[1])
        if d < min_d:
            min_d = d
        cross = (b[0] - a[0]) * (py - a[1]) - (b[1] - a[1]) * (px - a[0])
        if cross < 0:
            inside = False
    return -min_d if inside else min_d


def sample_brand(u: float, v: float, grayscale: bool = False):
    """Sample normalized coordinates (0..64, 0..64)."""
    # 1. Background rounded squircle (x=2..62, y=2..62, r=15)
    d_box = sd_rounded_box(u, v, 32.0, 32.0, 30.0, 30.0, 15.0)
    col = (0.0, 0.0, 0.0, 0.0)
    if d_box <= 1.0:
        t_bg = clamp((u + v) / 128.0)
        bg_rgb = (
            lerp(0x25, 0x15, t_bg) / 255.0,
            lerp(0x2B, 0x18, t_bg) / 255.0,
            lerp(0x31, 0x1B, t_bg) / 255.0,
        )
        # Fill
        if d_box < 0.0:
            col = (bg_rgb[0], bg_rgb[1], bg_rgb[2], 1.0)
        # Subtle border stroke (centered at d_box = 0, half-width = 1.0)
        if abs(d_box) <= 1.0:
            col = blend(col, (0x38 / 255.0, 0x40 / 255.0, 0x49 / 255.0, 1.0))

        # 2. Left-back prism facet triangle (soft amber)
        d_facet = sd_triangle(u, v, (18.2, 17.5), (34.2, 26.2), (18.2, 46.5))
        if d_facet <= 0.0:
            t_f = clamp((v - 17.5) / 29.0)
            fr = lerp(0xFF, 0xE5, t_f) / 255.0
            fg = lerp(0xE0, 0xA0, t_f) / 255.0
            fb = lerp(0x82, 0x0D, t_f) / 255.0
            fa = lerp(0.72, 0.28, t_f)
            col = blend(col, (fr, fg, fb, fa))

        # 3. Main rounded play beam triangle (crisp amber gold)
        d_main = sd_triangle(u, v, (25.6, 17.0), (46.8, 30.0), (25.6, 43.0)) - 1.7
        if d_main <= 0.0:
            t_m = clamp(((u - 18.0) + (v - 14.0)) / 66.0)
            mr = lerp(0xF7, 0xDF, t_m) / 255.0
            mg = lerp(0xC3, 0x93, t_m) / 255.0
            mb = lerp(0x44, 0x00, t_m) / 255.0
            col = blend(col, (mr, mg, mb, 1.0))

            # Subtle upper highlight sheen
            d_hi = sd_triangle(u, v, (24.0, 15.0), (48.0, 29.5), (24.0, 30.2))
            if d_hi <= 0.0:
                col = blend(col, (1.0, 0xF3 / 255.0, 0xC4 / 255.0, 0.20))

    if grayscale and col[3] > 0.0:
        lum = 0.299 * col[0] + 0.587 * col[1] + 0.114 * col[2]
        # Slightly lift neutral gray for QTS disabled state clarity
        lum = clamp(lum * 0.92 + 0.04)
        col = (lum, lum, lum, col[3])

    return col


def render_rgba(size: int, grayscale: bool = False, ss: int = 4) -> bytes:
    buf = bytearray(size * size * 4)
    inv_ss = 1.0 / ss
    inv_count = 1.0 / (ss * ss)
    idx = 0
    for y in range(size):
        for x in range(size):
            ar = ag = ab = aa = 0.0
            for sy in range(ss):
                v = ((y + (sy + 0.5) * inv_ss) / size) * 64.0
                for sx in range(ss):
                    u = ((x + (sx + 0.5) * inv_ss) / size) * 64.0
                    r, g, b, a = sample_brand(u, v, grayscale=grayscale)
                    ar += r * a
                    ag += g * a
                    ab += b * a
                    aa += a
            aa *= inv_count
            if aa > 1e-6:
                r = clamp((ar * inv_count) / aa)
                g = clamp((ag * inv_count) / aa)
                b = clamp((ab * inv_count) / aa)
            else:
                r = g = b = 0.0
            buf[idx] = int(round(r * 255))
            buf[idx + 1] = int(round(g * 255))
            buf[idx + 2] = int(round(b * 255))
            buf[idx + 3] = int(round(clamp(aa) * 255))
            idx += 4
    return bytes(buf)


def write_png(path: str, size: int, rgba: bytes) -> None:
    def chunk(ctype: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(ctype + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + ctype + data + struct.pack(">I", crc)

    raw = bytearray()
    stride = size * 4
    for y in range(size):
        raw.append(0)  # filter type 0
        raw.extend(rgba[y * stride : (y + 1) * stride])

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    png = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )
    with open(path, "wb") as f:
        f.write(png)


def png_bytes_to_ico(png_bytes: bytes, size: int, out_path: str) -> None:
    # ICO header (6 bytes) + 1 directory entry (16 bytes) + PNG payload
    header = struct.pack("<HHH", 0, 1, 1)
    dim = 0 if size >= 256 else size
    entry = struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(png_bytes), 22)
    with open(out_path, "wb") as f:
        f.write(header + entry + png_bytes)


def write_gif89a(path: str, size: int, rgba: bytes) -> None:
    """Pure-Python GIF89a encoder with 128-color palette + transparency index 0."""
    # Collect RGB pixels for opaque areas, quantize to up to 127 colors via 4-bit median/freq
    color_counts = {}
    alpha_mask = bytearray(size * size)
    for i in range(size * size):
        r, g, b, a = rgba[i * 4], rgba[i * 4 + 1], rgba[i * 4 + 2], rgba[i * 4 + 3]
        if a < 128:
            alpha_mask[i] = 1
        else:
            key = (r >> 3, g >> 3, b >> 3)
            entry = color_counts.get(key)
            if entry is None:
                color_counts[key] = [1, r, g, b]
            else:
                entry[0] += 1
                entry[1] += r
                entry[2] += g
                entry[3] += b

    top = sorted(color_counts.values(), key=lambda x: x[0], reverse=True)[:127]
    palette = [(0, 0, 0)]  # index 0 = transparent
    for cnt, sr, sg, sb in top:
        palette.append((sr // cnt, sg // cnt, sb // cnt))
    while len(palette) < 128:
        palette.append((0, 0, 0))

    # Map every pixel to nearest palette index (1..127)
    nearest_cache = {}
    pixels = bytearray(size * size)
    for i in range(size * size):
        if alpha_mask[i]:
            pixels[i] = 0
            continue
        r, g, b = rgba[i * 4], rgba[i * 4 + 1], rgba[i * 4 + 2]
        ck = (r, g, b)
        idx = nearest_cache.get(ck)
        if idx is None:
            best_i = 1
            best_d = 10**9
            for pi in range(1, 1 + len(top)):
                pr, pg, pb = palette[pi]
                d = (r - pr) ** 2 + (g - pg) ** 2 + (b - pb) ** 2
                if d < best_d:
                    best_d = d
                    best_i = pi
            idx = best_i
            nearest_cache[ck] = idx
        pixels[i] = idx

    # LZW compress with min_code_size = 7 (128 colors)
    def lzw_encode(data: bytes, min_cs: int = 7) -> bytes:
        clear_code = 1 << min_cs
        eoi_code = clear_code + 1
        code_size = min_cs + 1
        next_code = eoi_code + 1
        table = {(i,): i for i in range(clear_code)}

        bit_buf = 0
        bit_cnt = 0
        out = bytearray()

        def emit(code: int) -> None:
            nonlocal bit_buf, bit_cnt
            bit_buf |= code << bit_cnt
            bit_cnt += code_size
            while bit_cnt >= 8:
                out.append(bit_buf & 0xFF)
                bit_buf >>= 8
                bit_cnt -= 8

        emit(clear_code)
        if data:
            w = (data[0],)
            for b in data[1:]:
                wk = w + (b,)
                if wk in table:
                    w = wk
                else:
                    emit(table[w])
                    if next_code < 4096:
                        table[wk] = next_code
                        next_code += 1
                        if next_code > (1 << code_size) and code_size < 12:
                            code_size += 1
                    else:
                        emit(clear_code)
                        table = {(i,): i for i in range(clear_code)}
                        code_size = min_cs + 1
                        next_code = eoi_code + 1
                    w = (b,)
            emit(table[w])
        emit(eoi_code)
        if bit_cnt > 0:
            out.append(bit_buf & 0xFF)

        # Pack into sub-blocks <= 255 bytes
        blocks = bytearray([min_cs])
        for pos in range(0, len(out), 255):
            chunk = out[pos : pos + 255]
            blocks.append(len(chunk))
            blocks.extend(chunk)
        blocks.append(0)
        return bytes(blocks)

    gct = bytearray()
    for r, g, b in palette:
        gct.extend((r, g, b))

    header = b"GIF89a"
    lsd = struct.pack("<HHBBB", size, size, 0xF6, 0, 0)  # GCT flag=1, color res=8, size=128 (2^(6+1))
    gce = struct.pack("<BBBBHBB", 0x21, 0xF9, 4, 0x05, 0, 0, 0)  # transparent color index = 0
    img_desc = struct.pack("<BHHHHB", 0x2C, 0, 0, size, size, 0)
    lzw = lzw_encode(bytes(pixels), 7)

    with open(path, "wb") as f:
        f.write(header + lsd + bytes(gct) + gce + img_desc + lzw + b";")


def main() -> None:
    ico_out = os.path.join(ROOT, "web", "favicon.ico")
    icons_dir = os.path.join(ROOT, "qpkg", "icons")
    os.makedirs(icons_dir, exist_ok=True)

    with tempfile.TemporaryDirectory() as tmp:
        # 1. favicon.ico (32x32 PNG-in-ICO)
        p32 = os.path.join(tmp, "icon_32.png")
        write_png(p32, 32, render_rgba(32, grayscale=False, ss=4))
        with open(p32, "rb") as f:
            png_bytes_to_ico(f.read(), 32, ico_out)
        print(f"Wrote {ico_out} ({os.path.getsize(ico_out)} B)")

        # 2. QPKG transparent GIF89a icons
        targets = [
            ("QnapMediaHub.gif", 64, False),
            ("QnapMediaHub_80.gif", 80, False),
            ("QnapMediaHub_gray.gif", 64, True),
        ]
        for fname, size, gray in targets:
            out_p = os.path.join(icons_dir, fname)
            write_gif89a(out_p, size, render_rgba(size, grayscale=gray, ss=4))
            with open(out_p, "rb") as f:
                hdr = f.read(10)
            sig = hdr[:6].decode("ascii", errors="ignore")
            w, h = struct.unpack("<HH", hdr[6:10])
            print(f"Wrote {out_p}: {sig} {w}x{h} ({os.path.getsize(out_p)} B)")


if __name__ == "__main__":
    main()
