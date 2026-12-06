"""Generates assets/app.ico for iCue Sync Connector using Python stdlib only."""
import math
import os
import struct
import zlib


def clamp_u8(v: float) -> int:
    return max(0, min(255, int(round(v))))


def lerp_color(c0, c1, t: float):
    t = max(0.0, min(1.0, t))
    return (
        c0[0] + (c1[0] - c0[0]) * t,
        c0[1] + (c1[1] - c0[1]) * t,
        c0[2] + (c1[2] - c0[2]) * t,
    )


def sample_rgb_ring(angle_rad: float):
    # Hue wheel mapped cleanly across Cyan -> Violet -> Magenta -> Amber -> Cyan
    stops = [
        (0, 229, 255),   # Cyan
        (168, 85, 247),  # Purple
        (255, 46, 147),  # Magenta
        (255, 184, 0),   # Amber
        (0, 229, 255),   # Wrap back to Cyan
    ]
    u = ((angle_rad + math.pi) / (2.0 * math.pi)) % 1.0
    scaled = u * (len(stops) - 1)
    idx = min(len(stops) - 2, int(scaled))
    return lerp_color(stops[idx], stops[idx + 1], scaled - idx)


def point_in_triangle(px, py, ax, ay, bx, by, cx, cy) -> bool:
    v0x, v0y = cx - ax, cy - ay
    v1x, v1y = bx - ax, by - ay
    v2x, v2y = px - ax, py - ay
    dot00 = v0x * v0x + v0y * v0y
    dot01 = v0x * v1x + v0y * v1y
    dot02 = v0x * v2x + v0y * v2y
    dot11 = v1x * v1x + v1y * v1y
    dot12 = v1x * v2x + v1y * v2y
    denom = dot00 * dot11 - dot01 * dot01
    if abs(denom) < 1e-9:
        return False
    inv = 1.0 / denom
    u = (dot11 * dot02 - dot01 * dot12) * inv
    v = (dot00 * dot12 - dot01 * dot02) * inv
    return u >= 0.0 and v >= 0.0 and (u + v) <= 1.0


def sd_rounded_box(px: float, py: float, bx: float, by: float, r: float) -> float:
    qx = abs(px) - bx + r
    qy = abs(py) - by + r
    dx = max(qx, 0.0)
    dy = max(qy, 0.0)
    return math.hypot(dx, dy) + min(max(qx, qy), 0.0) - r


def blend_over(dst, src):
    # src & dst are (r, g, b, a_0_1)
    sa = src[3]
    da = dst[3]
    out_a = sa + da * (1.0 - sa)
    if out_a <= 1e-6:
        return (0.0, 0.0, 0.0, 0.0)
    return (
        (src[0] * sa + dst[0] * da * (1.0 - sa)) / out_a,
        (src[1] * sa + dst[1] * da * (1.0 - sa)) / out_a,
        (src[2] * sa + dst[2] * da * (1.0 - sa)) / out_a,
        out_a,
    )


def render_pixel_sample(nx: float, ny: float):
    # Normalized coordinates [-1, 1] x [-1, 1]
    px = nx * 2.0 - 1.0
    py = ny * 2.0 - 1.0

    bg_dist = sd_rounded_box(px, py, 0.92, 0.92, 0.34)
    if bg_dist > 0.02:
        return (0.0, 0.0, 0.0, 0.0)

    # Soft outer coverage for AA
    alpha = max(0.0, min(1.0, (0.02 - bg_dist) / 0.04))
    # Subtle dark radial gradient + crisp rim border
    rad = math.hypot(px, py)
    t_bg = min(1.0, rad / 1.1)
    col = (
        28.0 - 10.0 * t_bg,
        32.0 - 12.0 * t_bg,
        44.0 - 16.0 * t_bg,
    )
    if -0.055 < bg_dist <= 0.0:
        col = lerp_color(col, (64.0, 74.0, 102.0), 0.85)
    base = (col[0], col[1], col[2], alpha)

    # Center glowing LED core + soft halo
    if rad < 0.36:
        halo_t = max(0.0, 1.0 - rad / 0.36) ** 2.2
        halo_rgb = sample_rgb_ring(math.atan2(py, px))
        base = blend_over(base, (halo_rgb[0], halo_rgb[1], halo_rgb[2], 0.35 * halo_t))
    if rad < 0.145:
        core_t = max(0.0, 1.0 - (rad / 0.145) ** 2)
        c_rgb = lerp_color((0.0, 229.0, 255.0), (255.0, 255.0, 255.0), 0.55 + 0.45 * core_t)
        core_a = max(0.0, min(1.0, (0.145 - rad) / 0.025))
        base = blend_over(base, (c_rgb[0], c_rgb[1], c_rgb[2], core_a))

    # Sync ring: two opposing curved RGB arcs + directional arrowheads
    ang = math.atan2(py, px)
    ring_r = 0.52
    half_thick = 0.105
    ring_dist = abs(rad - ring_r)

    # Normalize angle into two arcs:
    # Arc 1: -145 deg .. +15 deg (right/top-right sweep, head near +15 deg)
    # Arc 2:  +35 deg .. +195 deg (bottom-left sweep, head near -165 deg)
    deg = math.degrees(ang)
    in_arc1 = -142.0 <= deg <= 8.0
    in_arc2 = (38.0 <= deg <= 180.0) or (-180.0 <= deg <= -172.0)

    arc_rgb = sample_rgb_ring(ang)
    if (in_arc1 or in_arc2) and ring_dist <= half_thick + 0.02:
        cov = max(0.0, min(1.0, (half_thick + 0.02 - ring_dist) / 0.04))
        base = blend_over(base, (arc_rgb[0], arc_rgb[1], arc_rgb[2], cov))

    # Arrowhead 1 at +14 deg tangent (pointing clockwise down-right)
    # Center near (ring_r * cos(16 deg), ring_r * sin(16 deg))
    for head_deg, dir_sign in [(14.0, 1.0), (-166.0, 1.0)]:
        hr = math.radians(head_deg)
        # Radial unit (ux, uy) and CW tangent (-uy, ux)
        ux, uy = math.cos(hr), math.sin(hr)
        tx, ty = -uy * dir_sign, ux * dir_sign
        tip_x = ux * ring_r + tx * 0.21
        tip_y = uy * ring_r + ty * 0.21
        outer_x = ux * (ring_r + 0.21) - tx * 0.05
        outer_y = uy * (ring_r + 0.21) - ty * 0.05
        inner_x = ux * (ring_r - 0.21) - tx * 0.05
        inner_y = uy * (ring_r - 0.21) - ty * 0.05
        if point_in_triangle(px, py, tip_x, tip_y, outer_x, outer_y, inner_x, inner_y):
            h_rgb = sample_rgb_ring(hr)
            base = blend_over(base, (h_rgb[0], h_rgb[1], h_rgb[2], 1.0))

    return base


def render_rgba(size: int) -> bytes:
    ss = 4
    inv_n = 1.0 / (ss * ss)
    out = bytearray(size * size * 4)
    for y in range(size):
        for x in range(size):
            ar = ag = ab = aa = 0.0
            for sy in range(ss):
                ny = (y + (sy + 0.5) / ss) / size
                for sx in range(ss):
                    nx = (x + (sx + 0.5) / ss) / size
                    r, g, b, a = render_pixel_sample(nx, ny)
                    ar += r * a
                    ag += g * a
                    ab += b * a
                    aa += a
            aa *= inv_n
            idx = (y * size + x) * 4
            if aa > 1e-4:
                out[idx] = clamp_u8((ar * inv_n) / aa)
                out[idx + 1] = clamp_u8((ag * inv_n) / aa)
                out[idx + 2] = clamp_u8((ab * inv_n) / aa)
                out[idx + 3] = clamp_u8(aa * 255.0)
            else:
                out[idx] = out[idx + 1] = out[idx + 2] = out[idx + 3] = 0
    return bytes(out)


def encode_png(size: int, rgba: bytes) -> bytes:
    def chunk(tag: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    raw = bytearray()
    stride = size * 4
    for y in range(size):
        raw.append(0)
        raw.extend(rgba[y * stride : (y + 1) * stride])
    idat = zlib.compress(bytes(raw), 9)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b"")


def encode_ico_dib(size: int, rgba: bytes) -> bytes:
    # BITMAPINFOHEADER (40 bytes): height doubled for XOR+AND masks, bottom-up BGRA
    hdr = struct.pack(
        "<IIIHHIIIIII",
        40,
        size,
        size * 2,
        1,
        32,
        0,
        size * size * 4,
        0,
        0,
        0,
        0,
    )
    xor_bits = bytearray(size * size * 4)
    for y in range(size):
        src_y = size - 1 - y
        for x in range(size):
            si = (src_y * size + x) * 4
            di = (y * size + x) * 4
            xor_bits[di] = rgba[si + 2]      # B
            xor_bits[di + 1] = rgba[si + 1]  # G
            xor_bits[di + 2] = rgba[si]      # R
            xor_bits[di + 3] = rgba[si + 3]  # A
    and_stride = ((size + 31) // 32) * 4
    and_mask = b"\x00" * (and_stride * size)
    return hdr + bytes(xor_bits) + and_mask


def build_ico(out_path: str):
    sizes = [16, 32, 48, 64, 256]
    entries = []
    for sz in sizes:
        rgba = render_rgba(sz)
        blob = encode_ico_dib(sz, rgba) if sz <= 32 else encode_png(sz, rgba)
        entries.append((sz, blob))

    # ICONDIR (6 bytes) + ICONDIRENTRY (16 bytes each)
    header = struct.pack("<HHH", 0, 1, len(entries))
    offset = 6 + 16 * len(entries)
    dir_bytes = bytearray()
    payload = bytearray()
    for sz, blob in entries:
        w_byte = 0 if sz >= 256 else sz
        h_byte = 0 if sz >= 256 else sz
        dir_bytes.extend(struct.pack("<BBBBHHII", w_byte, h_byte, 0, 0, 1, 32, len(blob), offset))
        payload.extend(blob)
        offset += len(blob)

    os.makedirs(os.path.dirname(out_path), exist_ok=True)
    with open(out_path, "wb") as f:
        f.write(header)
        f.write(dir_bytes)
        f.write(payload)
    print(f"Generated {out_path} ({os.path.getsize(out_path)} bytes, {len(entries)} sizes)")


if __name__ == "__main__":
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    build_ico(os.path.join(root, "assets", "app.ico"))
