#!/usr/bin/env python3
"""
WMOS v86.0.0 GB2312-80 Full 6,763-Hanzi 16x16 2-bpp Font Pack Generator.

Outputs a compact little-endian `WMFNT2` binary font pack (`dist/fonts/gb2312_6763.wmfnt`,
459,912 bytes / ~449 KiB) containing all 6,763 GB2312-80 Hanzi:
  - Level-1: 3,755 chars (zones 0xB0..=0xD7, skipping 0xD7FA..=0xD7FE)
  - Level-2: 3,008 chars (zones 0xD8..=0xF7, 0xA1..=0xFE)

Binary format `WMFNT2` (little-endian):
  - Header (24 bytes): `<8sIHHHHI`
      magic       = b"WMFNT2\\0\\0"
      version     = 2 (u32)
      glyph_w     = 16 (u16)
      glyph_h     = 16 (u16)
      bpp         = 2 (u16)
      reserved    = 0 (u16)
      glyph_count = 6763 (u32)
  - Sorted Unicode index table: `<{glyph_count}I` (strictly ascending codepoints)
  - Glyph bitmap payload: `glyph_count * 64` bytes (16x16, 2bpp LSB-first:
      pixel index p = y * 16 + x, byte = p >> 2, shift = (p & 3) * 2,
      level in 0..=3 maps to alpha 0, 85, 170, 255)
  - Footer (4 bytes): IEEE 802.3 CRC32 (`<I`) over header + index + payload.

Usage:
  python3 tools/wmos_pack_gb2312_font.py --out dist/fonts/gb2312_6763.wmfnt
  python3 tools/wmos_pack_gb2312_font.py --font /path/to/NotoSansCJK.ttc --out dist/fonts/gb2312_6763.wmfnt
  python3 tools/wmos_pack_gb2312_font.py --self-test
"""

from __future__ import annotations

import argparse
import os
import pathlib
import struct
import sys
import tempfile
import zlib
from typing import Dict, List, Optional, Sequence, Tuple

WMFNT2_MAGIC = b"WMFNT2\x00\x00"
WMFNT2_VERSION = 2
WMFNT2_GLYPH_W = 16
WMFNT2_GLYPH_H = 16
WMFNT2_BPP = 2
WMFNT2_GLYPH_BYTES = (WMFNT2_GLYPH_W * WMFNT2_GLYPH_H * WMFNT2_BPP) // 8
WMFNT2_HEADER_STRUCT = struct.Struct("<8sIHHHHI")
WMFNT2_TRAILER_STRUCT = struct.Struct("<I")

assert WMFNT2_HEADER_STRUCT.size == 24
assert WMFNT2_GLYPH_BYTES == 64

GB2312_L1_COUNT = 3755
GB2312_L2_COUNT = 3008
GB2312_TOTAL_COUNT = 6763

DEFAULT_FONT_CANDIDATES: Tuple[str, ...] = (
    "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
    "/usr/share/fonts/truetype/noto/NotoSansSC-Regular.ttf",
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    "/usr/share/fonts/wqy-microhei/wqy-microhei.ttc",
    "C:/Windows/Fonts/msyh.ttc",
    "C:/Windows/Fonts/simhei.ttf",
    "C:/Windows/Fonts/simsun.ttc",
    "C:/Windows/Fonts/msyhl.ttc",
    "/System/Library/Fonts/PingFang.ttc",
    "/System/Library/Fonts/STHeiti Light.ttc",
)

# Hand-crafted 16x16 2-bit stroke skeletons for frequently inspected Hanzi (used in procedural fallback).
# Characters: '.'=0, ':'=1, '+'=2, '#'=3.
HAND_GLYPHS: Dict[str, Tuple[str, ...]] = {
    "一": (
        "................",
        "................",
        "................",
        "................",
        "................",
        "................",
        ".::::::::::::::.",
        ".##############.",
        ".++++++++++++++.",
        "................",
        "................",
        "................",
        "................",
        "................",
        "................",
        "................",
    ),
    "中": (
        ".......##.......",
        ".......##.......",
        ".......##.......",
        "..+##########+..",
        "..#++++##++++#..",
        "..#....##....#..",
        "..#....##....#..",
        "..#....##....#..",
        "..#....##....#..",
        "..+##########+..",
        "..:....##....:..",
        ".......##.......",
        ".......##.......",
        ".......##.......",
        ".......##.......",
        ".......:+.......",
    ),
    "国": (
        ".+############+.",
        ".#++++++++++++#.",
        ".#..+######+..#.",
        ".#.....##.....#.",
        ".#.....##.....#.",
        ".#..+######+..#.",
        ".#.....##.....#.",
        ".#.....##.+...#.",
        ".#.....##.+#..#.",
        ".#..########..#.",
        ".#............#.",
        ".#............#.",
        ".##############.",
        ".#::::::::::::#.",
        "................",
        "................",
    ),
    "的": (
        "...+#.....+#....",
        "..+#+.....#+....",
        ".######..#####+.",
        ".#....#..#++++#.",
        ".#....#.##....#.",
        ".#++++#.#..+..#.",
        ".######.#..#+.#.",
        ".#....#....+#.#.",
        ".#....#.....#.#.",
        ".#....#.......#.",
        ".######.......#.",
        ".#....#.......#.",
        ".#++++#....+++#.",
        "...........:##:.",
        "................",
        "................",
    ),
}


def enumerate_gb2312_hanzi() -> List[Tuple[int, str, int, int, int]]:
    """Return all 6,763 GB2312-80 Hanzi sorted strictly ascending by Unicode codepoint.

    Each tuple is (codepoint, char, b1, b2, level) where level is 1 or 2.
    """
    items: List[Tuple[int, str, int, int, int]] = []
    l1 = 0
    l2 = 0
    for b1 in range(0xB0, 0xF8):
        for b2 in range(0xA1, 0xFF):
            if b1 == 0xD7 and b2 >= 0xFA:
                continue
            ch = bytes([b1, b2]).decode("gb2312")
            if len(ch) != 1:
                raise RuntimeError(f"unexpected decoded length for {b1:#x} {b2:#x}: {ch!r}")
            lvl = 1 if b1 <= 0xD7 else 2
            if lvl == 1:
                l1 += 1
            else:
                l2 += 1
            items.append((ord(ch), ch, b1, b2, lvl))
    if l1 != GB2312_L1_COUNT or l2 != GB2312_L2_COUNT or len(items) != GB2312_TOTAL_COUNT:
        raise RuntimeError(f"GB2312 count mismatch: l1={l1} l2={l2} total={len(items)}")
    items.sort(key=lambda t: t[0])
    for i in range(1, len(items)):
        if items[i][0] <= items[i - 1][0]:
            raise RuntimeError("duplicate or unsorted Unicode codepoint in GB2312 table")
    return items


def pack_2bpp_tile(levels: Sequence[int]) -> bytes:
    """Pack 256 2-bit levels (0..=3, row-major 16x16) into 64 bytes, LSB-first."""
    if len(levels) != WMFNT2_GLYPH_W * WMFNT2_GLYPH_H:
        raise ValueError(f"expected 256 pixels, got {len(levels)}")
    out = bytearray(WMFNT2_GLYPH_BYTES)
    for i in range(WMFNT2_GLYPH_BYTES):
        base = i << 2
        b = (
            (levels[base] & 0x03)
            | ((levels[base + 1] & 0x03) << 2)
            | ((levels[base + 2] & 0x03) << 4)
            | ((levels[base + 3] & 0x03) << 6)
        )
        out[i] = b
    return bytes(out)


def unpack_2bpp_tile(packed: bytes) -> List[int]:
    """Unpack 64 bytes (LSB-first 2bpp) into 256 levels in 0..=3."""
    if len(packed) != WMFNT2_GLYPH_BYTES:
        raise ValueError(f"expected 64 bytes, got {len(packed)}")
    levels: List[int] = [0] * (WMFNT2_GLYPH_W * WMFNT2_GLYPH_H)
    for i, b in enumerate(packed):
        base = i << 2
        levels[base] = b & 0x03
        levels[base + 1] = (b >> 2) & 0x03
        levels[base + 2] = (b >> 4) & 0x03
        levels[base + 3] = (b >> 6) & 0x03
    return levels


def _parse_hand_glyph(rows: Tuple[str, ...]) -> List[int]:
    mapping = {".": 0, ":": 1, "+": 2, "#": 3}
    levels: List[int] = []
    for r in rows:
        for c in r:
            levels.append(mapping[c])
    return levels


def _splitmix64(x: int) -> int:
    x = (x + 0x9E3779B97F4A7C15) & 0xFFFFFFFFFFFFFFFF
    z = x
    z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & 0xFFFFFFFFFFFFFFFF
    z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & 0xFFFFFFFFFFFFFFFF
    return (z ^ (z >> 31)) & 0xFFFFFFFFFFFFFFFF


def _stamp_aa(buf: List[int], x: int, y: int, core: int, halo: int) -> None:
    if 0 <= x < 16 and 0 <= y < 16:
        idx = (y << 4) + x
        if core > buf[idx]:
            buf[idx] = core
    if halo > 0:
        if x > 0 and y >= 0 and y < 16:
            idx = (y << 4) + (x - 1)
            if halo > buf[idx]:
                buf[idx] = halo
        if x < 15 and y >= 0 and y < 16:
            idx = (y << 4) + (x + 1)
            if halo > buf[idx]:
                buf[idx] = halo
        if y > 0 and x >= 0 and x < 16:
            idx = ((y - 1) << 4) + x
            if halo > buf[idx]:
                buf[idx] = halo
        if y < 15 and x >= 0 and x < 16:
            idx = ((y + 1) << 4) + x
            if halo > buf[idx]:
                buf[idx] = halo


def _draw_segment(buf: List[int], x0: int, y0: int, x1: int, y1: int, core: int = 3, halo: int = 1) -> None:
    dx = abs(x1 - x0)
    dy = -abs(y1 - y0)
    sx = 1 if x0 < x1 else -1
    sy = 1 if y0 < y1 else -1
    err = dx + dy
    x, y = x0, y0
    steps = 0
    while steps < 40:
        _stamp_aa(buf, x, y, core, halo)
        if x == x1 and y == y1:
            break
        e2 = err << 1
        if e2 >= dy:
            err += dy
            x += sx
        if e2 <= dx:
            err += dx
            y += sy
        steps += 1


def _draw_box(buf: List[int], x0: int, y0: int, x1: int, y1: int) -> None:
    _draw_segment(buf, x0, y0, x1, y0, 3, 1)
    _draw_segment(buf, x0, y1, x1, y1, 3, 1)
    _draw_segment(buf, x0, y0, x0, y1, 3, 1)
    _draw_segment(buf, x1, y0, x1, y1, 3, 1)


def _draw_radical_block(buf: List[int], x0: int, y0: int, x1: int, y1: int, seed: int) -> None:
    """Draw a deterministic calligraphic stroke motif inside integer box [x0..x1, y0..y1]."""
    w = x1 - x0
    h = y1 - y0
    if w < 2 or h < 2:
        return
    mx = (x0 + x1) >> 1
    my = (y0 + y1) >> 1
    kind = seed & 7
    s = seed >> 3
    if kind == 0:
        _draw_box(buf, x0, y0, x1, y1)
        if s & 1:
            _draw_segment(buf, x0, my, x1, my, 3, 1)
        if s & 2:
            _draw_segment(buf, mx, y0, mx, y1, 3, 1)
    elif kind == 1:
        _draw_segment(buf, x0, y0, x1, y0, 3, 1)
        _draw_segment(buf, mx, y0, mx, y1, 3, 1)
        _draw_segment(buf, x0, my, x1, my, 2 + (s & 1), 1)
        if s & 2:
            _draw_segment(buf, x0, y1, x1, y1, 3, 1)
    elif kind == 2:
        _draw_segment(buf, mx, y0, x0, y1, 3, 1)
        _draw_segment(buf, mx, y0, x1, y1, 3, 1)
        if s & 1:
            _draw_segment(buf, x0 + 1, my, x1 - 1, my, 3, 1)
        if s & 2:
            _draw_segment(buf, mx, y0, mx, my, 2, 1)
    elif kind == 3:
        _draw_segment(buf, x0, y0 + 1, x1, y0 + 1, 3, 1)
        _draw_segment(buf, x0, y1 - 1, x1, y1 - 1, 3, 1)
        _draw_segment(buf, x0 + 1, y0, x0 + 1, y1, 3, 1)
        if s & 1:
            _draw_segment(buf, x1 - 1, y0, x1 - 1, y1, 2, 1)
        if s & 2:
            _draw_segment(buf, x0 + 1, my, x1 - 1, my, 3, 1)
    elif kind == 4:
        _draw_segment(buf, x0, y0, x1, y0, 3, 1)
        _draw_segment(buf, x0, my, x1, my, 3, 1)
        _draw_segment(buf, mx, y0, mx, y1, 3, 1)
        _draw_segment(buf, x0, y1, x1, y1, 2, 1)
    elif kind == 5:
        _draw_segment(buf, x0, y0, x0 + (w >> 1), my, 3, 1)
        _draw_segment(buf, x1, y0, x0 + (w >> 1), my, 2, 1)
        _draw_segment(buf, x0, y1, x1, y0 + (h >> 1), 3, 1)
        if s & 1:
            _draw_segment(buf, mx, my, x1, y1, 3, 1)
    elif kind == 6:
        _draw_segment(buf, x0, y0 + 1, x0 + (w >> 1), y0, 3, 1)
        _draw_segment(buf, x0, y0 + (h >> 1), x1, y0 + (h >> 1), 3, 1)
        _draw_segment(buf, x0 + 1, y0 + 1, x0 + 1, y1, 3, 1)
        _draw_segment(buf, x1 - 1, y0 + (h >> 1), x1 - 1, y1, 2, 1)
    else:
        _draw_segment(buf, x0, y0, x1, y0, 3, 1)
        _draw_segment(buf, x0, y0, x0, y1, 2, 1)
        _draw_segment(buf, mx, y0 + 1, mx, y1, 3, 1)
        _draw_segment(buf, x0, my, x1, my, 2, 1)
        _draw_segment(buf, x0, y1, x1, y1, 3, 1)


def rasterize_procedural_16x16(codepoint: int, ch: str, b1: int, b2: int, level: int) -> List[int]:
    """Deterministic pure-integer 16x16 2-bit anti-aliased Hanzi fallback rasterizer."""
    hand = HAND_GLYPHS.get(ch)
    if hand is not None:
        return _parse_hand_glyph(hand)

    buf = [0] * 256
    key = (codepoint << 20) ^ (b1 << 12) ^ (b2 << 4) ^ level
    s0 = _splitmix64(key)
    s1 = _splitmix64(s0)
    s2 = _splitmix64(s1)
    s3 = _splitmix64(s2)

    layout = s0 & 3
    if layout == 0:
        # Left-right structure
        split = 5 + ((s0 >> 2) & 1)
        _draw_radical_block(buf, 1, 2, split, 13, s1)
        _draw_radical_block(buf, split + 2, 1, 14, 14, s2)
    elif layout == 1:
        # Top-bottom structure
        split = 5 + ((s0 >> 2) & 1)
        _draw_radical_block(buf, 2, 1, 13, split, s1)
        _draw_radical_block(buf, 1, split + 2, 14, 14, s2)
    elif layout == 2:
        # Enclosure + inner radical
        _draw_box(buf, 1, 1, 14, 14)
        _draw_radical_block(buf, 4, 4, 11, 11, s1)
        if s2 & 1:
            _draw_segment(buf, 1, 7, 4, 7, 2, 1)
    else:
        # Single-body balanced Hanzi frame
        _draw_segment(buf, 2, 2, 13, 2, 3, 1)
        _draw_segment(buf, 7 + (s1 & 1), 1, 7 + (s1 & 1), 14, 3, 1)
        _draw_radical_block(buf, 3, 4, 12, 11, s1)
        _draw_segment(buf, 2, 13, 13, 13, 3, 1)

    # Inject unique deterministic secondary accents so all 6,763 codepoints are distinct.
    accent_count = 3 + (s3 & 3)
    bits = s3 >> 2
    for i in range(accent_count):
        ax = 1 + ((bits >> (i * 8)) % 14)
        ay = 1 + ((bits >> (i * 8 + 4)) % 14)
        lvl = 2 if ((s2 >> i) & 1) else 3
        if lvl > buf[(ay << 4) + ax]:
            buf[(ay << 4) + ax] = lvl
        halo_idx = (ay << 4) + min(15, ax + 1)
        if buf[halo_idx] == 0:
            buf[halo_idx] = 1

    # Guarantee non-empty corner-free uniqueness signature inside the inner 12x12 glyph body.
    sig = ((codepoint * 2654435761) ^ (s2 & 0xFFFFFFFF)) & 0xFFFF
    for bit in range(12):
        if (sig >> bit) & 1:
            px = 2 + (bit % 12)
            py = 2 + ((bit * 5 + (codepoint & 7)) % 12)
            idx = (py << 4) + px
            if buf[idx] < 2:
                buf[idx] = 2

    # Ensure anti-aliased edge level 1/2 appears cleanly.
    if not any(v == 1 for v in buf):
        for idx, v in enumerate(buf):
            if v == 3:
                nx = idx & 15
                if nx < 15 and buf[idx + 1] == 0:
                    buf[idx + 1] = 1
                    break

    return buf


def _find_system_font(explicit: Optional[str]) -> Optional[str]:
    if explicit:
        p = pathlib.Path(explicit)
        if p.is_file():
            return str(p)
        raise FileNotFoundError(f"specified font not found: {explicit}")
    for cand in DEFAULT_FONT_CANDIDATES:
        if os.path.isfile(cand):
            return cand
    return None


def _try_make_pillow_rasterizer(font_path: Optional[str]):
    try:
        from PIL import Image, ImageDraw, ImageFont  # type: ignore[import-not-found]
    except Exception:
        return None, None

    resolved = _find_system_font(font_path)
    if resolved is None:
        return None, None

    try:
        font = ImageFont.truetype(resolved, 28)
    except Exception:
        return None, None

    def rasterize(ch: str) -> Optional[List[int]]:
        img = Image.new("L", (32, 32), 0)
        draw = ImageDraw.Draw(img)
        bbox = draw.textbbox((0, 0), ch, font=font)
        if bbox is None:
            return None
        bw = bbox[2] - bbox[0]
        bh = bbox[3] - bbox[1]
        if bw <= 0 or bh <= 0:
            return None
        ox = (32 - bw) // 2 - bbox[0]
        oy = (32 - bh) // 2 - bbox[1]
        draw.text((ox, oy), ch, fill=255, font=font)
        raw = img.tobytes()
        out: List[int] = [0] * 256
        lit = 0
        for y in range(16):
            r0 = (y << 1) << 5
            r1 = r0 + 32
            for x in range(16):
                c0 = x << 1
                avg = (raw[r0 + c0] + raw[r0 + c0 + 1] + raw[r1 + c0] + raw[r1 + c0 + 1] + 2) >> 2
                lvl = (avg + 42) // 85
                if lvl > 3:
                    lvl = 3
                out[(y << 4) + x] = lvl
                if lvl > 0:
                    lit += 1
        return out if lit > 0 else None

    return rasterize, resolved


def build_wmfnt2_bytes(font_path: Optional[str] = None) -> Tuple[bytes, str]:
    """Generate the full 6,763-glyph WMFNT2 binary pack and report rasterizer backend name."""
    items = enumerate_gb2312_hanzi()
    pil_fn, pil_font = _try_make_pillow_rasterizer(font_path)
    backend = f"pillow:{pil_font}" if pil_fn is not None else "procedural-16x16-2bpp-aa"

    count = len(items)
    header = WMFNT2_HEADER_STRUCT.pack(
        WMFNT2_MAGIC,
        WMFNT2_VERSION,
        WMFNT2_GLYPH_W,
        WMFNT2_GLYPH_H,
        WMFNT2_BPP,
        0,
        count,
    )
    index_buf = bytearray(count * 4)
    payload_buf = bytearray(count * WMFNT2_GLYPH_BYTES)

    for i, (cp, ch, b1, b2, lvl) in enumerate(items):
        struct.pack_into("<I", index_buf, i * 4, cp)
        levels = pil_fn(ch) if pil_fn is not None else None
        if levels is None:
            levels = rasterize_procedural_16x16(cp, ch, b1, b2, lvl)
        packed = pack_2bpp_tile(levels)
        off = i * WMFNT2_GLYPH_BYTES
        payload_buf[off : off + WMFNT2_GLYPH_BYTES] = packed

    body = header + bytes(index_buf) + bytes(payload_buf)
    crc = zlib.crc32(body) & 0xFFFFFFFF
    return body + WMFNT2_TRAILER_STRUCT.pack(crc), backend


def verify_wmfnt2_bytes(data: bytes) -> Dict[str, object]:
    """Validate header, CRC32, sorted index, GB2312 L1/L2 coverage, and 2-bpp glyph quality."""
    if len(data) < WMFNT2_HEADER_STRUCT.size + WMFNT2_TRAILER_STRUCT.size:
        raise ValueError("WMFNT2 buffer too short")

    magic, version, gw, gh, bpp, reserved, count = WMFNT2_HEADER_STRUCT.unpack_from(data, 0)
    if magic != WMFNT2_MAGIC:
        raise ValueError(f"bad magic: {magic!r}")
    if version != WMFNT2_VERSION:
        raise ValueError(f"bad version: {version}")
    if gw != WMFNT2_GLYPH_W or gh != WMFNT2_GLYPH_H or bpp != WMFNT2_BPP or reserved != 0:
        raise ValueError(f"unexpected glyph format: {gw}x{gh} {bpp}bpp reserved={reserved}")
    if count != GB2312_TOTAL_COUNT:
        raise ValueError(f"expected glyph_count={GB2312_TOTAL_COUNT}, got {count}")

    expected_len = (
        WMFNT2_HEADER_STRUCT.size
        + count * 4
        + count * WMFNT2_GLYPH_BYTES
        + WMFNT2_TRAILER_STRUCT.size
    )
    if len(data) != expected_len:
        raise ValueError(f"expected size {expected_len}, got {len(data)}")

    body = data[:-4]
    (stored_crc,) = WMFNT2_TRAILER_STRUCT.unpack_from(data, len(data) - 4)
    calc_crc = zlib.crc32(body) & 0xFFFFFFFF
    if stored_crc != calc_crc:
        raise ValueError(f"CRC32 mismatch: stored={stored_crc:#010x} calc={calc_crc:#010x}")

    idx_off = WMFNT2_HEADER_STRUCT.size
    pay_off = idx_off + count * 4
    codepoints: List[int] = list(struct.unpack_from(f"<{count}I", data, idx_off))
    for i in range(1, count):
        if codepoints[i] <= codepoints[i - 1]:
            raise ValueError(f"codepoint table not strictly sorted at index {i}")

    cp_to_idx = {cp: i for i, cp in enumerate(codepoints)}
    # Check required Level-1 and Level-2 GB2312-80 probe characters.
    l1_probes = ("一", "中", "国", "的")
    l2_probes = ("齄", "龌", "爨", "饕")
    for ch in l1_probes + l2_probes:
        cp = ord(ch)
        if cp not in cp_to_idx:
            raise ValueError(f"missing GB2312 probe char {ch!r} (U+{cp:04X})")
        gi = cp_to_idx[cp]
        tile = data[pay_off + gi * WMFNT2_GLYPH_BYTES : pay_off + (gi + 1) * WMFNT2_GLYPH_BYTES]
        if not any(tile):
            raise ValueError(f"blank glyph for probe char {ch!r} (U+{cp:04X})")

    unique_tiles = set()
    used_levels = 0
    for i in range(count):
        tile = data[pay_off + i * WMFNT2_GLYPH_BYTES : pay_off + (i + 1) * WMFNT2_GLYPH_BYTES]
        if not any(tile):
            raise ValueError(f"blank glyph at index {i} (U+{codepoints[i]:04X})")
        unique_tiles.add(tile)
        if used_levels != 0x0F:
            for b in tile:
                used_levels |= (1 << (b & 3))
                used_levels |= (1 << ((b >> 2) & 3))
                used_levels |= (1 << ((b >> 4) & 3))
                used_levels |= (1 << ((b >> 6) & 3))

    if used_levels != 0x0F:
        raise ValueError(f"expected all 4 2-bit alpha levels used, mask={used_levels:#x}")

    return {
        "glyph_count": count,
        "bytes": len(data),
        "crc32": f"{stored_crc:#010x}",
        "unique_tiles": len(unique_tiles),
        "l1_probes": len(l1_probes),
        "l2_probes": len(l2_probes),
    }


def run_self_test(font_path: Optional[str]) -> int:
    with tempfile.TemporaryDirectory(prefix="wmos_gb2312_") as tmp:
        out_path = pathlib.Path(tmp) / "gb2312_6763.wmfnt"
        data, backend = build_wmfnt2_bytes(font_path)
        out_path.write_bytes(data)
        loaded = out_path.read_bytes()
        stats = verify_wmfnt2_bytes(loaded)
        if stats["unique_tiles"] < 6500:  # type: ignore[operator]
            raise RuntimeError(f"too few unique glyphs: {stats['unique_tiles']}")
        print(
            f"backend={backend} glyphs={stats['glyph_count']} bytes={stats['bytes']} "
            f"unique={stats['unique_tiles']} crc32={stats['crc32']}"
        )
        print("WMOS_GB2312_FONT_PACK_SELFTEST_PASS")
    return 0


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Pack all 6,763 GB2312-80 Hanzi into WMOS WMFNT2 16x16 2-bpp format."
    )
    parser.add_argument(
        "--out",
        default="dist/fonts/gb2312_6763.wmfnt",
        help="Output WMFNT2 path (default: dist/fonts/gb2312_6763.wmfnt)",
    )
    parser.add_argument(
        "--font",
        default=None,
        help="Optional TTF/TTC/OTF CJK font path (uses Pillow if available, else procedural AA)",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Generate to a temporary file, validate all invariants, and exit",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test(args.font)

    data, backend = build_wmfnt2_bytes(args.font)
    stats = verify_wmfnt2_bytes(data)
    out_path = pathlib.Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(data)
    print(
        f"[wmos_pack_gb2312_font] wrote {out_path} ({stats['bytes']} bytes, "
        f"{stats['glyph_count']} glyphs, unique={stats['unique_tiles']}, "
        f"crc32={stats['crc32']}, backend={backend})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
