#!/usr/bin/env python3
"""
WMOS Cross-Platform Developer Toolchain — Declarative Visual UI Layout Compiler
& SVG Wireframe Previewer (`tools/wmos_ui_designer.py`).

Pure Python 3 standard-library compiler that reads a declarative JSON UI layout
schema (window title, size, dark/light theme, and child widgets: `card`,
`button`, `slider`, `progress`, `textbox`, `list`, `toast`, plus optional
`label` and `tabs`) and emits:
  1. Compilable pure-integer ISO C99 source targeting `#include "wmos_ui.h"`
     (`compile-c <in.json> <out.c>`)
  2. Crisp standalone Sequoia-styled SVG visual preview validated via
     `xml.etree.ElementTree.fromstring` (`preview-svg <in.json> <out.svg>`)
  3. End-to-end self-test (`--self-test`) printing `WMOS_UI_DESIGNER_SELFTEST_PASS`.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple


SVG_NS = "http://www.w3.org/2000/svg"
TITLEBAR_HEIGHT = 28
MIN_WIN_W = 64
MAX_WIN_W = 3840
MIN_WIN_H = 64
MAX_WIN_H = 2160
SLIDER_HEIGHT = 14
LIST_ROW_HEIGHT = 20
TABS_HEIGHT = 22
TAB_WIDTH = 74
TAB_GAP = 6


# ---------------------------------------------------------------------------
# Theme & Color Palette Matching `user/sdk/include/wmos_ui.h`
# ---------------------------------------------------------------------------

@dataclasses.dataclass(frozen=True)
class ThemePalette:
    name: str
    c_symbol: str
    bg: str
    surface: str
    surface_alt: str
    border: str
    accent: str
    accent_border: str
    text: str
    text_muted: str
    text_on_accent: str
    menubar_bg: str
    toast_bg: str
    shadow: str
    is_dark: bool


THEMES: Dict[str, ThemePalette] = {
    "dark": ThemePalette(
        name="dark",
        c_symbol="WMOS_THEME_DARK",
        bg="#131722",
        surface="#1C2233",
        surface_alt="#263047",
        border="#2F3952",
        accent="#3B82F6",
        accent_border="#60A5FA",
        text="#F1F5F9",
        text_muted="#94A3B8",
        text_on_accent="#FFFFFF",
        menubar_bg="#111827",
        toast_bg="#1E293B",
        shadow="#02040A",
        is_dark=True,
    ),
    "light": ThemePalette(
        name="light",
        c_symbol="WMOS_THEME_LIGHT",
        bg="#F3F5F9",
        surface="#FFFFFF",
        surface_alt="#E5EAF2",
        border="#CBD5E1",
        accent="#2563EB",
        accent_border="#60A5FA",
        text="#0F172A",
        text_muted="#64748B",
        text_on_accent="#FFFFFF",
        menubar_bg="#E8EDF5",
        toast_bg="#FFFFFF",
        shadow="#334155",
        is_dark=False,
    ),
}

# Semantic colors matching `WMOS_COL_*` constants in `user/sdk/include/wmos_ui.h`
NAMED_COLORS: Dict[str, Tuple[str, str]] = {
    "bg": ("WMOS_COL_BG", "#131722"),
    "card": ("WMOS_COL_CARD", "#1C2233"),
    "border": ("WMOS_COL_BORDER", "#2F3952"),
    "accent": ("WMOS_COL_ACCENT", "#3B82F6"),
    "blue": ("WMOS_COL_ACCENT", "#3B82F6"),
    "green": ("WMOS_COL_GREEN", "#10B981"),
    "amber": ("WMOS_COL_AMBER", "#F59E0B"),
    "text": ("WMOS_COL_TEXT", "#F1F5F9"),
    "muted": ("WMOS_COL_MUTED", "#94A3B8"),
}

_HEX_COLOR_RE = re.compile(r"^(?:#|0[xX])([0-9a-fA-F]{6})$")


# ---------------------------------------------------------------------------
# Pure Validation & Escaping Utilities
# ---------------------------------------------------------------------------

class LayoutValidationError(ValueError):
    """Raised when a declarative WMOS UI JSON schema violates structural or bounds rules."""


def _require_int(obj: Dict[str, Any], key: str, ctx: str, default: Optional[int] = None) -> int:
    if key not in obj:
        if default is not None:
            return default
        raise LayoutValidationError(f"{ctx}: missing required integer field '{key}'")
    val = obj[key]
    if isinstance(val, bool) or not isinstance(val, int):
        raise LayoutValidationError(f"{ctx}: field '{key}' must be an integer, got {val!r}")
    return val


def _require_str(obj: Dict[str, Any], key: str, ctx: str, default: Optional[str] = None) -> str:
    if key not in obj:
        if default is not None:
            return default
        raise LayoutValidationError(f"{ctx}: missing required string field '{key}'")
    val = obj[key]
    if not isinstance(val, str):
        raise LayoutValidationError(f"{ctx}: field '{key}' must be a string, got {val!r}")
    return val


def _require_bool(obj: Dict[str, Any], key: str, ctx: str, default: bool = False) -> bool:
    if key not in obj:
        return default
    val = obj[key]
    if not isinstance(val, bool):
        raise LayoutValidationError(f"{ctx}: field '{key}' must be a boolean, got {val!r}")
    return val


def parse_color_token(raw: Any, default_name: str, ctx: str) -> Tuple[str, str]:
    """
    Resolves a named WMOS color or `#RRGGBB` / `0xRRGGBB` literal into
    `(c_expression, svg_hex_color)`.
    """
    if raw is None:
        return NAMED_COLORS[default_name]
    if not isinstance(raw, str):
        raise LayoutValidationError(f"{ctx}: color must be a string, got {raw!r}")
    token = raw.strip()
    lower = token.lower()
    if lower in NAMED_COLORS:
        return NAMED_COLORS[lower]
    m = _HEX_COLOR_RE.match(token)
    if m:
        digits = m.group(1).upper()
        return f"0x{digits}u", f"#{digits}"
    raise LayoutValidationError(f"{ctx}: invalid color '{raw}'")


def escape_c_string(text: str) -> str:
    """Escapes `text` into a safe ISO C99 string literal body (without surrounding quotes)."""
    out: List[str] = []
    prev_q = False
    for ch in text:
        code = ord(ch)
        if ch == "\\":
            out.append("\\\\")
            prev_q = False
        elif ch == '"':
            out.append('\\"')
            prev_q = False
        elif ch == "\n":
            out.append("\\n")
            prev_q = False
        elif ch == "\r":
            out.append("\\r")
            prev_q = False
        elif ch == "\t":
            out.append("\\t")
            prev_q = False
        elif ch == "?" and prev_q:
            # Break ISO C trigraph sequences (`??=`, `??/`, etc.)
            out.append("\\?")
            prev_q = False
        elif 0x20 <= code <= 0x7E:
            out.append(ch)
            prev_q = ch == "?"
        else:
            for b in ch.encode("utf-8"):
                out.append(f"\\{b:03o}")
            prev_q = False
    return "".join(out)


def _check_rect_bounds(
    x: int,
    y: int,
    w: int,
    h: int,
    min_w: int,
    min_h: int,
    max_x: int,
    max_y: int,
    ctx: str,
) -> None:
    if w < min_w or h < min_h:
        raise LayoutValidationError(
            f"{ctx}: size {w}x{h} below minimum {min_w}x{min_h}"
        )
    if x < 0 or y < 0 or x + w > max_x or y + h > max_y:
        raise LayoutValidationError(
            f"{ctx}: bounds ({x},{y},{w},{h}) exceed container {max_x}x{max_y}"
        )


# ---------------------------------------------------------------------------
# Typed Domain Model & Widget Registry
# ---------------------------------------------------------------------------

@dataclasses.dataclass(frozen=True)
class WidgetNode:
    kind: str
    widget_id: str
    x: int
    y: int
    w: int
    h: int
    props: Dict[str, Any]


@dataclasses.dataclass(frozen=True)
class WindowSpec:
    title: str
    width: int
    height: int
    theme: ThemePalette
    widgets: Tuple[WidgetNode, ...]


ParseWidgetFn = Callable[[Dict[str, Any], int, int, int, int, str], WidgetNode]
EmitCFn = Callable[[WidgetNode, int, List[str]], None]
EmitSvgFn = Callable[[WidgetNode, ThemePalette, int, int, ET.Element], None]


@dataclasses.dataclass(frozen=True)
class WidgetHandler:
    parse: ParseWidgetFn
    emit_c: EmitCFn
    emit_svg: EmitSvgFn


def _parse_card(
    raw: Dict[str, Any], ox: int, oy: int, win_w: int, win_h: int, ctx: str
) -> WidgetNode:
    x = ox + _require_int(raw, "x", ctx)
    y = oy + _require_int(raw, "y", ctx)
    w = _require_int(raw, "w", ctx)
    h = _require_int(raw, "h", ctx)
    _check_rect_bounds(x, y, w, h, 4, 4, win_w, win_h, ctx)
    title = _require_str(raw, "title", ctx, default="")
    wid = _require_str(raw, "id", ctx, default="")
    return WidgetNode("card", wid, x, y, w, h, {"title": title})


def _emit_c_card(node: WidgetNode, idx: int, lines: List[str]) -> None:
    _ = idx
    lines.append(f"    wmos_ui_card(cv, {node.x}, {node.y}, {node.w}, {node.h});")
    title = node.props["title"]
    if title:
        esc = escape_c_string(title)
        lines.append(
            f'    wmos_ui_text(cv, {node.x + 10}, {node.y + 8}, "{esc}", th->text);'
        )


def _emit_svg_card(
    node: WidgetNode, theme: ThemePalette, win_w: int, win_h: int, group: ET.Element
) -> None:
    _ = (win_w, win_h)
    fill = theme.surface
    border = theme.border
    ET.SubElement(
        group,
        "rect",
        {
            "x": str(node.x),
            "y": str(node.y),
            "width": str(node.w),
            "height": str(node.h),
            "rx": "4",
            "fill": fill,
            "stroke": border,
            "stroke-width": "1",
        },
    )
    title = node.props["title"]
    if title:
        t = ET.SubElement(
            group,
            "text",
            {
                "x": str(node.x + 10),
                "y": str(node.y + 15),
                "fill": theme.text,
                "font-size": "10",
                "font-weight": "600",
                "font-family": "ui-monospace, Consolas, monospace",
            },
        )
        t.text = title


def _parse_button(
    raw: Dict[str, Any], ox: int, oy: int, win_w: int, win_h: int, ctx: str
) -> WidgetNode:
    x = ox + _require_int(raw, "x", ctx)
    y = oy + _require_int(raw, "y", ctx)
    w = _require_int(raw, "w", ctx)
    h = _require_int(raw, "h", ctx)
    _check_rect_bounds(x, y, w, h, 16, 12, win_w, win_h, ctx)
    label = _require_str(raw, "label", ctx)
    primary = _require_bool(raw, "primary", ctx, default=True)
    wid = _require_str(raw, "id", ctx, default="")
    return WidgetNode("button", wid, x, y, w, h, {"label": label, "primary": primary})


def _emit_c_button(node: WidgetNode, idx: int, lines: List[str]) -> None:
    _ = idx
    esc = escape_c_string(node.props["label"])
    prim = 1 if node.props["primary"] else 0
    lines.append(
        f'    wmos_ui_button(cv, {node.x}, {node.y}, {node.w}, {node.h}, "{esc}", {prim});'
    )


def _emit_svg_button(
    node: WidgetNode, theme: ThemePalette, win_w: int, win_h: int, group: ET.Element
) -> None:
    _ = (win_w, win_h)
    primary = bool(node.props["primary"])
    fill = theme.accent if primary else theme.surface_alt
    stroke = theme.accent_border if primary else theme.border
    txt_col = theme.text_on_accent if primary else theme.text
    ET.SubElement(
        group,
        "rect",
        {
            "x": str(node.x),
            "y": str(node.y),
            "width": str(node.w),
            "height": str(node.h),
            "rx": "4",
            "fill": fill,
            "stroke": stroke,
            "stroke-width": "1",
        },
    )
    t = ET.SubElement(
        group,
        "text",
        {
            "x": str(node.x + 10),
            "y": str(node.y + (node.h // 2) + 4),
            "fill": txt_col,
            "font-size": "10",
            "font-weight": "600",
            "font-family": "ui-monospace, Consolas, monospace",
        },
    )
    t.text = node.props["label"]


def _parse_slider(
    raw: Dict[str, Any], ox: int, oy: int, win_w: int, win_h: int, ctx: str
) -> WidgetNode:
    x = ox + _require_int(raw, "x", ctx)
    y = oy + _require_int(raw, "y", ctx)
    w = _require_int(raw, "w", ctx)
    pct_key = "pct" if "pct" in raw else "value"
    pct = _require_int(raw, pct_key, ctx, default=50)
    if pct < 0 or pct > 100:
        raise LayoutValidationError(f"{ctx}: slider pct must be in 0..100, got {pct}")
    _check_rect_bounds(x, y, w, SLIDER_HEIGHT, 16, SLIDER_HEIGHT, win_w, win_h, ctx)
    wid = _require_str(raw, "id", ctx, default="")
    return WidgetNode("slider", wid, x, y, w, SLIDER_HEIGHT, {"pct": pct})


def _emit_c_slider(node: WidgetNode, idx: int, lines: List[str]) -> None:
    _ = idx
    lines.append(
        f"    wmos_ui_slider(cv, {node.x}, {node.y}, {node.w}, {node.props['pct']});"
    )


def _emit_svg_slider(
    node: WidgetNode, theme: ThemePalette, win_w: int, win_h: int, group: ET.Element
) -> None:
    _ = (win_w, win_h)
    pct = int(node.props["pct"])
    track_y = node.y + 4
    fill_w = ((node.w - 2) * pct) // 100
    knob_x = node.x + ((node.w - 10) * pct) // 100
    ET.SubElement(
        group,
        "rect",
        {
            "x": str(node.x),
            "y": str(track_y),
            "width": str(node.w),
            "height": "6",
            "rx": "3",
            "fill": "#0F172A" if theme.is_dark else theme.surface_alt,
            "stroke": theme.border,
            "stroke-width": "1",
        },
    )
    if fill_w > 0:
        ET.SubElement(
            group,
            "rect",
            {
                "x": str(node.x + 1),
                "y": str(track_y + 1),
                "width": str(fill_w),
                "height": "4",
                "rx": "2",
                "fill": theme.accent,
            },
        )
    ET.SubElement(
        group,
        "rect",
        {
            "x": str(knob_x),
            "y": str(node.y),
            "width": "10",
            "height": "14",
            "rx": "3",
            "fill": theme.text,
            "stroke": theme.border,
            "stroke-width": "1",
        },
    )


def _parse_progress(
    raw: Dict[str, Any], ox: int, oy: int, win_w: int, win_h: int, ctx: str
) -> WidgetNode:
    x = ox + _require_int(raw, "x", ctx)
    y = oy + _require_int(raw, "y", ctx)
    w = _require_int(raw, "w", ctx)
    h = _require_int(raw, "h", ctx, default=14)
    pct_key = "pct" if "pct" in raw else "value"
    pct = _require_int(raw, pct_key, ctx, default=0)
    if pct < 0 or pct > 100:
        raise LayoutValidationError(f"{ctx}: progress pct must be in 0..100, got {pct}")
    _check_rect_bounds(x, y, w, h, 8, 4, win_w, win_h, ctx)
    c_col, svg_col = parse_color_token(raw.get("color"), "green", ctx)
    wid = _require_str(raw, "id", ctx, default="")
    return WidgetNode(
        "progress",
        wid,
        x,
        y,
        w,
        h,
        {"pct": pct, "c_color": c_col, "svg_color": svg_col},
    )


def _emit_c_progress(node: WidgetNode, idx: int, lines: List[str]) -> None:
    _ = idx
    lines.append(
        f"    wmos_ui_progress(cv, {node.x}, {node.y}, {node.w}, {node.h}, "
        f"{node.props['pct']}, {node.props['c_color']});"
    )


def _emit_svg_progress(
    node: WidgetNode, theme: ThemePalette, win_w: int, win_h: int, group: ET.Element
) -> None:
    _ = (win_w, win_h)
    pct = int(node.props["pct"])
    fill_w = ((node.w - 2) * pct) // 100
    ET.SubElement(
        group,
        "rect",
        {
            "x": str(node.x),
            "y": str(node.y),
            "width": str(node.w),
            "height": str(node.h),
            "rx": "3",
            "fill": "#0F172A" if theme.is_dark else theme.surface_alt,
            "stroke": theme.border,
            "stroke-width": "1",
        },
    )
    if fill_w > 0:
        ET.SubElement(
            group,
            "rect",
            {
                "x": str(node.x + 1),
                "y": str(node.y + 1),
                "width": str(fill_w),
                "height": str(max(1, node.h - 2)),
                "rx": "2",
                "fill": node.props["svg_color"],
            },
        )


def _parse_textbox(
    raw: Dict[str, Any], ox: int, oy: int, win_w: int, win_h: int, ctx: str
) -> WidgetNode:
    x = ox + _require_int(raw, "x", ctx)
    y = oy + _require_int(raw, "y", ctx)
    w = _require_int(raw, "w", ctx)
    h = _require_int(raw, "h", ctx, default=24)
    _check_rect_bounds(x, y, w, h, 16, 12, win_w, win_h, ctx)
    val_key = "value" if "value" in raw else "text"
    value = _require_str(raw, val_key, ctx, default="")
    wid = _require_str(raw, "id", ctx, default="")
    return WidgetNode("textbox", wid, x, y, w, h, {"value": value})


def _emit_c_textbox(node: WidgetNode, idx: int, lines: List[str]) -> None:
    _ = idx
    esc = escape_c_string(node.props["value"])
    lines.append(
        f'    wmos_ui_textbox(cv, {node.x}, {node.y}, {node.w}, {node.h}, "{esc}");'
    )


def _emit_svg_textbox(
    node: WidgetNode, theme: ThemePalette, win_w: int, win_h: int, group: ET.Element
) -> None:
    _ = (win_w, win_h)
    ET.SubElement(
        group,
        "rect",
        {
            "x": str(node.x),
            "y": str(node.y),
            "width": str(node.w),
            "height": str(node.h),
            "rx": "3",
            "fill": "#0B1020" if theme.is_dark else "#FFFFFF",
            "stroke": theme.accent,
            "stroke-width": "1",
        },
    )
    t = ET.SubElement(
        group,
        "text",
        {
            "x": str(node.x + 8),
            "y": str(node.y + (node.h // 2) + 4),
            "fill": theme.text,
            "font-size": "10",
            "font-family": "ui-monospace, Consolas, monospace",
        },
    )
    t.text = node.props["value"]


def _parse_list(
    raw: Dict[str, Any], ox: int, oy: int, win_w: int, win_h: int, ctx: str
) -> WidgetNode:
    x = ox + _require_int(raw, "x", ctx)
    y = oy + _require_int(raw, "y", ctx)
    w = _require_int(raw, "w", ctx)
    items = raw.get("items")
    if not isinstance(items, list) or not items or not all(isinstance(s, str) for s in items):
        raise LayoutValidationError(f"{ctx}: list 'items' must be a non-empty array of strings")
    selected = _require_int(raw, "selected", ctx, default=0)
    if selected < -1 or selected >= len(items):
        raise LayoutValidationError(
            f"{ctx}: list 'selected' ({selected}) out of range -1..{len(items) - 1}"
        )
    total_h = len(items) * LIST_ROW_HEIGHT
    _check_rect_bounds(x, y, w, total_h, 16, LIST_ROW_HEIGHT, win_w, win_h, ctx)
    wid = _require_str(raw, "id", ctx, default="")
    return WidgetNode(
        "list",
        wid,
        x,
        y,
        w,
        total_h,
        {"items": tuple(items), "selected": selected},
    )


def _emit_c_list(node: WidgetNode, idx: int, lines: List[str]) -> None:
    items: Tuple[str, ...] = node.props["items"]
    arr_name = f"list_items_{idx}"
    escaped = ", ".join(f'"{escape_c_string(item)}"' for item in items)
    lines.append(f"    static const char *{arr_name}[{len(items)}] = {{ {escaped} }};")
    lines.append(
        f"    wmos_ui_list(cv, {node.x}, {node.y}, {node.w}, "
        f"{arr_name}, {len(items)}, {node.props['selected']});"
    )


def _emit_svg_list(
    node: WidgetNode, theme: ThemePalette, win_w: int, win_h: int, group: ET.Element
) -> None:
    _ = (win_w, win_h)
    items: Tuple[str, ...] = node.props["items"]
    selected = int(node.props["selected"])
    row_bg = "#151B2B" if theme.is_dark else theme.surface
    sel_bg = "#253555" if theme.is_dark else "#DBEAFE"
    for row_idx, label in enumerate(items):
        ry = node.y + row_idx * LIST_ROW_HEIGHT
        is_sel = row_idx == selected
        ET.SubElement(
            group,
            "rect",
            {
                "x": str(node.x),
                "y": str(ry),
                "width": str(node.w),
                "height": str(LIST_ROW_HEIGHT - 1),
                "fill": sel_bg if is_sel else row_bg,
            },
        )
        t = ET.SubElement(
            group,
            "text",
            {
                "x": str(node.x + 8),
                "y": str(ry + 13),
                "fill": theme.text if is_sel else theme.text_muted,
                "font-size": "10",
                "font-family": "ui-monospace, Consolas, monospace",
            },
        )
        t.text = label
    ET.SubElement(
        group,
        "rect",
        {
            "x": str(node.x),
            "y": str(node.y),
            "width": str(node.w),
            "height": str(node.h),
            "fill": "none",
            "stroke": theme.border,
            "stroke-width": "1",
        },
    )


def _parse_toast(
    raw: Dict[str, Any], ox: int, oy: int, win_w: int, win_h: int, ctx: str
) -> WidgetNode:
    _ = (ox, oy)
    msg_key = "message" if "message" in raw else "text"
    message = _require_str(raw, msg_key, ctx)
    col_raw = raw.get("color", raw.get("accent"))
    c_col, svg_col = parse_color_token(col_raw, "green", ctx)

    # Exact geometry from `wmos_ui.h::wmos_ui_toast` (lines 506-515)
    tw = len(message) * 6 + 28
    if tw < 120:
        tw = 120
    if tw > win_w - 20:
        tw = win_w - 20
    th_h = 28
    if th_h > win_h - 8:
        th_h = win_h - 8
    tx = (win_w - tw) // 2
    ty = win_h - th_h - 12
    if ty < 4:
        ty = 4
    if tw <= 0 or th_h <= 0:
        raise LayoutValidationError(f"{ctx}: window too small for toast banner")
    wid = _require_str(raw, "id", ctx, default="")
    return WidgetNode(
        "toast",
        wid,
        tx,
        ty,
        tw,
        th_h,
        {"message": message, "c_color": c_col, "svg_color": svg_col},
    )


def _emit_c_toast(node: WidgetNode, idx: int, lines: List[str]) -> None:
    _ = idx
    esc = escape_c_string(node.props["message"])
    lines.append(f'    wmos_ui_toast(cv, "{esc}", {node.props["c_color"]});')


def _emit_svg_toast(
    node: WidgetNode, theme: ThemePalette, win_w: int, win_h: int, group: ET.Element
) -> None:
    _ = (win_w, win_h)
    ET.SubElement(
        group,
        "rect",
        {
            "x": str(node.x + 2),
            "y": str(node.y + 3),
            "width": str(node.w),
            "height": str(node.h),
            "rx": "4",
            "fill": theme.shadow,
            "fill-opacity": "0.38",
        },
    )
    ET.SubElement(
        group,
        "rect",
        {
            "x": str(node.x),
            "y": str(node.y),
            "width": str(node.w),
            "height": str(node.h),
            "rx": "4",
            "fill": theme.toast_bg,
            "fill-opacity": "0.88",
            "stroke": theme.border,
            "stroke-width": "1",
        },
    )
    ET.SubElement(
        group,
        "rect",
        {
            "x": str(node.x + 1),
            "y": str(node.y + 1),
            "width": "4",
            "height": str(max(1, node.h - 2)),
            "fill": node.props["svg_color"],
        },
    )
    t = ET.SubElement(
        group,
        "text",
        {
            "x": str(node.x + 12),
            "y": str(node.y + (node.h // 2) + 4),
            "fill": theme.text,
            "font-size": "10",
            "font-family": "ui-monospace, Consolas, monospace",
        },
    )
    t.text = node.props["message"]


def _parse_label(
    raw: Dict[str, Any], ox: int, oy: int, win_w: int, win_h: int, ctx: str
) -> WidgetNode:
    x = ox + _require_int(raw, "x", ctx)
    y = oy + _require_int(raw, "y", ctx)
    text = _require_str(raw, "text", ctx)
    w = max(6, len(text) * 6)
    h = 10
    if x < 0 or y < 0 or x >= win_w or y + 7 > win_h:
        raise LayoutValidationError(f"{ctx}: label position ({x},{y}) out of bounds {win_w}x{win_h}")
    c_col, svg_col = parse_color_token(raw.get("color"), "text", ctx)
    wid = _require_str(raw, "id", ctx, default="")
    return WidgetNode(
        "label",
        wid,
        x,
        y,
        min(w, win_w - x),
        h,
        {"text": text, "c_color": c_col, "svg_color": svg_col},
    )


def _emit_c_label(node: WidgetNode, idx: int, lines: List[str]) -> None:
    _ = idx
    esc = escape_c_string(node.props["text"])
    lines.append(
        f'    wmos_ui_text(cv, {node.x}, {node.y}, "{esc}", {node.props["c_color"]});'
    )


def _emit_svg_label(
    node: WidgetNode, theme: ThemePalette, win_w: int, win_h: int, group: ET.Element
) -> None:
    _ = (theme, win_w, win_h)
    t = ET.SubElement(
        group,
        "text",
        {
            "x": str(node.x),
            "y": str(node.y + 8),
            "fill": node.props["svg_color"],
            "font-size": "10",
            "font-family": "ui-monospace, Consolas, monospace",
        },
    )
    t.text = node.props["text"]


def _parse_tabs(
    raw: Dict[str, Any], ox: int, oy: int, win_w: int, win_h: int, ctx: str
) -> WidgetNode:
    x = ox + _require_int(raw, "x", ctx)
    y = oy + _require_int(raw, "y", ctx)
    labels = raw.get("labels", raw.get("items"))
    if not isinstance(labels, list) or not labels or not all(isinstance(s, str) for s in labels):
        raise LayoutValidationError(f"{ctx}: tabs 'labels' must be a non-empty array of strings")
    active = _require_int(raw, "active", ctx, default=0)
    if active < 0 or active >= len(labels):
        raise LayoutValidationError(f"{ctx}: tabs 'active' ({active}) out of range")
    total_w = len(labels) * TAB_WIDTH + (len(labels) - 1) * TAB_GAP
    _check_rect_bounds(x, y, total_w, TABS_HEIGHT, TAB_WIDTH, TABS_HEIGHT, win_w, win_h, ctx)
    wid = _require_str(raw, "id", ctx, default="")
    return WidgetNode(
        "tabs",
        wid,
        x,
        y,
        total_w,
        TABS_HEIGHT,
        {"labels": tuple(labels), "active": active},
    )


def _emit_c_tabs(node: WidgetNode, idx: int, lines: List[str]) -> None:
    labels: Tuple[str, ...] = node.props["labels"]
    arr_name = f"tab_labels_{idx}"
    escaped = ", ".join(f'"{escape_c_string(lb)}"' for lb in labels)
    lines.append(f"    static const char *{arr_name}[{len(labels)}] = {{ {escaped} }};")
    lines.append(
        f"    wmos_ui_tabs(cv, {node.x}, {node.y}, {arr_name}, "
        f"{len(labels)}, {node.props['active']});"
    )


def _emit_svg_tabs(
    node: WidgetNode, theme: ThemePalette, win_w: int, win_h: int, group: ET.Element
) -> None:
    _ = (win_w, win_h)
    labels: Tuple[str, ...] = node.props["labels"]
    active = int(node.props["active"])
    cx = node.x
    for i, lb in enumerate(labels):
        is_act = i == active
        ET.SubElement(
            group,
            "rect",
            {
                "x": str(cx),
                "y": str(node.y),
                "width": str(TAB_WIDTH),
                "height": str(TABS_HEIGHT),
                "rx": "3",
                "fill": theme.accent if is_act else theme.surface_alt,
            },
        )
        t = ET.SubElement(
            group,
            "text",
            {
                "x": str(cx + 8),
                "y": str(node.y + 14),
                "fill": theme.text_on_accent if is_act else theme.text,
                "font-size": "10",
                "font-family": "ui-monospace, Consolas, monospace",
            },
        )
        t.text = lb
        cx += TAB_WIDTH + TAB_GAP


WIDGET_REGISTRY: Dict[str, WidgetHandler] = {
    "card": WidgetHandler(_parse_card, _emit_c_card, _emit_svg_card),
    "button": WidgetHandler(_parse_button, _emit_c_button, _emit_svg_button),
    "slider": WidgetHandler(_parse_slider, _emit_c_slider, _emit_svg_slider),
    "progress": WidgetHandler(_parse_progress, _emit_c_progress, _emit_svg_progress),
    "textbox": WidgetHandler(_parse_textbox, _emit_c_textbox, _emit_svg_textbox),
    "list": WidgetHandler(_parse_list, _emit_c_list, _emit_svg_list),
    "toast": WidgetHandler(_parse_toast, _emit_c_toast, _emit_svg_toast),
    "label": WidgetHandler(_parse_label, _emit_c_label, _emit_svg_label),
    "tabs": WidgetHandler(_parse_tabs, _emit_c_tabs, _emit_svg_tabs),
}


# ---------------------------------------------------------------------------
# Schema Boundary Parser
# ---------------------------------------------------------------------------

def _parse_window_dimensions(raw: Dict[str, Any]) -> Tuple[int, int]:
    if "size" in raw:
        sz = raw["size"]
        if isinstance(sz, list) and len(sz) == 2:
            w, h = sz[0], sz[1]
            if isinstance(w, bool) or isinstance(h, bool) or not isinstance(w, int) or not isinstance(h, int):
                raise LayoutValidationError("window.size array must contain two integers")
        elif isinstance(sz, dict):
            w = _require_int(sz, "width", "window.size", default=sz.get("w"))
            h = _require_int(sz, "height", "window.size", default=sz.get("h"))
        else:
            raise LayoutValidationError("window.size must be [width, height] or {width, height}")
    else:
        w = _require_int(raw, "width", "window")
        h = _require_int(raw, "height", "window")

    if not (MIN_WIN_W <= w <= MAX_WIN_W) or not (MIN_WIN_H <= h <= MAX_WIN_H):
        raise LayoutValidationError(
            f"window dimensions {w}x{h} outside allowed range "
            f"{MIN_WIN_W}..{MAX_WIN_W} x {MIN_WIN_H}..{MAX_WIN_H}"
        )
    return w, h


def _parse_widget_list(
    raw_widgets: List[Any],
    ox: int,
    oy: int,
    bound_w: int,
    bound_h: int,
    win_w: int,
    win_h: int,
    path_prefix: str,
) -> List[WidgetNode]:
    nodes: List[WidgetNode] = []
    for idx, entry in enumerate(raw_widgets):
        ctx = f"{path_prefix}[{idx}]"
        if not isinstance(entry, dict):
            raise LayoutValidationError(f"{ctx}: widget entry must be a JSON object")
        kind = _require_str(entry, "type", ctx).strip().lower()
        handler = WIDGET_REGISTRY.get(kind)
        if handler is None:
            supported = ", ".join(sorted(WIDGET_REGISTRY.keys()))
            raise LayoutValidationError(f"{ctx}: unsupported widget type '{kind}' (valid: {supported})")
        use_abs = _require_bool(entry, "absolute", ctx, default=False)
        node_ox = 0 if use_abs else ox
        node_oy = 0 if use_abs else oy
        node = handler.parse(entry, node_ox, node_oy, win_w, win_h, ctx)
        if not use_abs and kind != "toast" and (ox != 0 or oy != 0):
            if node.x + node.w > ox + bound_w or node.y + node.h > oy + bound_h:
                raise LayoutValidationError(
                    f"{ctx}: child widget exceeds parent container bounds"
                )
        nodes.append(node)

        # Optional nested children inside a card container
        if kind == "card" and "children" in entry:
            children = entry["children"]
            if not isinstance(children, list):
                raise LayoutValidationError(f"{ctx}.children must be a JSON array")
            nodes.extend(
                _parse_widget_list(
                    children,
                    ox=node.x,
                    oy=node.y,
                    bound_w=node.w,
                    bound_h=node.h,
                    win_w=win_w,
                    win_h=win_h,
                    path_prefix=f"{ctx}.children",
                )
            )
    return nodes


def parse_layout_schema(raw: Any) -> WindowSpec:
    """Validates and lowers raw JSON schema object into an immutable `WindowSpec`."""
    if not isinstance(raw, dict):
        raise LayoutValidationError("Top-level layout schema must be a JSON object")
    title = _require_str(raw, "title", "window").strip()
    if not title:
        raise LayoutValidationError("window.title must be a non-empty string")
    width, height = _parse_window_dimensions(raw)
    theme_name = _require_str(raw, "theme", "window", default="dark").strip().lower()
    theme = THEMES.get(theme_name)
    if theme is None:
        raise LayoutValidationError(f"window.theme must be 'dark' or 'light', got '{theme_name}'")

    raw_widgets = raw.get("widgets")
    if not isinstance(raw_widgets, list):
        raise LayoutValidationError("window.widgets must be a JSON array")

    widgets = _parse_widget_list(
        raw_widgets,
        ox=0,
        oy=0,
        bound_w=width,
        bound_h=height,
        win_w=width,
        win_h=height,
        path_prefix="widgets",
    )
    return WindowSpec(
        title=title,
        width=width,
        height=height,
        theme=theme,
        widgets=tuple(widgets),
    )


# ---------------------------------------------------------------------------
# Pure ISO C99 Code Generator (`compile-c`)
# ---------------------------------------------------------------------------

def compile_to_c99(spec: WindowSpec) -> str:
    """Generates compilable pure-integer ISO C99 source targeting `#include \"wmos_ui.h\"`."""
    esc_title = escape_c_string(spec.title)
    body_lines: List[str] = [
        f"    wmos_ui_set_theme(&{spec.theme.c_symbol});",
        "    const wmos_ui_theme_t *th = wmos_ui_get_theme();",
        "    wmos_ui_clear(cv, th->bg);",
    ]
    for idx, node in enumerate(spec.widgets):
        WIDGET_REGISTRY[node.kind].emit_c(node, idx, body_lines)

    rendered_body = "\n".join(body_lines)
    return (
        "/*\n"
        f" * Auto-generated by WMOS Visual UI Layout Compiler (`tools/wmos_ui_designer.py`)\n"
        f" * Window: {spec.title} ({spec.width}x{spec.height}, theme={spec.theme.name})\n"
        " * Pure-integer ISO C99 targeting Ring-3 <wmos_ui.h> / <wmos_gui.h>.\n"
        " */\n"
        "#include <stdint.h>\n"
        "#include <stdio.h>\n"
        '#include "wmos_ui.h"\n'
        "\n"
        f"#define WMOS_APP_WIN_W {spec.width}\n"
        f"#define WMOS_APP_WIN_H {spec.height}\n"
        "\n"
        "static uint32_t g_wmos_fb[WMOS_APP_WIN_W * WMOS_APP_WIN_H];\n"
        "\n"
        "static void wmos_render_layout(wmos_ui_canvas_t *cv) {\n"
        f"{rendered_body}\n"
        "}\n"
        "\n"
        "int main(void) {\n"
        f'    int win = wmos_win_open("{esc_title}", WMOS_APP_WIN_W, WMOS_APP_WIN_H);\n'
        "    if (win < 0) {\n"
        '        printf("wmos_win_open failed (%d)\\n", win);\n'
        "        return 1;\n"
        "    }\n"
        "\n"
        "    wmos_ui_canvas_t cv = { g_wmos_fb, WMOS_APP_WIN_W, WMOS_APP_WIN_H };\n"
        "    wmos_render_layout(&cv);\n"
        "\n"
        "    int presented = wmos_win_present(win, g_wmos_fb, WMOS_APP_WIN_W * WMOS_APP_WIN_H);\n"
        "    wmos_win_event_t ev;\n"
        "    if (wmos_win_poll(win, &ev) > 0 && ev.kind == WMOS_EV_CLOSE) {\n"
        "        (void)wmos_win_close(win);\n"
        "    }\n"
        '    printf("WMOS UI layout rendered: %dx%d widgets=%d presented=%d\\n",\n'
        f"           WMOS_APP_WIN_W, WMOS_APP_WIN_H, {len(spec.widgets)}, presented);\n"
        "    return presented > 0 ? 0 : 2;\n"
        "}\n"
    )


# ---------------------------------------------------------------------------
# Pure Standalone SVG Wireframe Previewer (`preview-svg`)
# ---------------------------------------------------------------------------

def render_preview_svg(spec: WindowSpec) -> str:
    """Renders a crisp standalone Sequoia-framed SVG wireframe preview of `spec`."""
    total_w = spec.width
    total_h = spec.height + TITLEBAR_HEIGHT
    theme = spec.theme

    root = ET.Element(
        "svg",
        {
            "xmlns": SVG_NS,
            "width": str(total_w),
            "height": str(total_h),
            "viewBox": f"0 0 {total_w} {total_h}",
            "role": "img",
            "aria-label": spec.title,
        },
    )

    title_el = ET.SubElement(root, "title")
    title_el.text = f"WMOS UI Preview: {spec.title}"

    # Outer window frame + Sequoia titlebar
    ET.SubElement(
        root,
        "rect",
        {
            "x": "0",
            "y": "0",
            "width": str(total_w),
            "height": str(total_h),
            "rx": "8",
            "fill": theme.bg,
            "stroke": theme.border,
            "stroke-width": "1",
        },
    )
    ET.SubElement(
        root,
        "rect",
        {
            "x": "1",
            "y": "1",
            "width": str(total_w - 2),
            "height": str(TITLEBAR_HEIGHT - 1),
            "rx": "7",
            "fill": theme.menubar_bg,
        },
    )
    ET.SubElement(
        root,
        "line",
        {
            "x1": "0",
            "y1": str(TITLEBAR_HEIGHT),
            "x2": str(total_w),
            "y2": str(TITLEBAR_HEIGHT),
            "stroke": theme.border,
            "stroke-width": "1",
        },
    )

    # Traffic-light window controls
    for cx, col in ((14, "#EF4444"), (30, "#F59E0B"), (46, "#10B981")):
        ET.SubElement(
            root,
            "circle",
            {"cx": str(cx), "cy": str(TITLEBAR_HEIGHT // 2), "r": "5", "fill": col},
        )

    tb_title = ET.SubElement(
        root,
        "text",
        {
            "x": str(total_w // 2),
            "y": str((TITLEBAR_HEIGHT // 2) + 4),
            "text-anchor": "middle",
            "fill": theme.text,
            "font-size": "11",
            "font-weight": "600",
            "font-family": "-apple-system, BlinkMacSystemFont, Segoe UI, sans-serif",
        },
    )
    tb_title.text = spec.title

    # Client canvas translated below titlebar
    canvas_g = ET.SubElement(
        root,
        "g",
        {
            "id": "wmos-client-canvas",
            "transform": f"translate(0,{TITLEBAR_HEIGHT})",
        },
    )
    ET.SubElement(
        canvas_g,
        "rect",
        {
            "x": "1",
            "y": "0",
            "width": str(spec.width - 2),
            "height": str(spec.height - 1),
            "fill": theme.bg,
        },
    )

    for idx, node in enumerate(spec.widgets):
        attrs = {
            "data-widget": node.kind,
            "id": node.widget_id or f"wmos-{node.kind}-{idx}",
        }
        wg = ET.SubElement(canvas_g, "g", attrs)
        WIDGET_REGISTRY[node.kind].emit_svg(node, theme, spec.width, spec.height, wg)

    if hasattr(ET, "indent"):
        ET.indent(root, space="  ")
    svg_body = ET.tostring(root, encoding="unicode")
    svg_doc = '<?xml version="1.0" encoding="UTF-8"?>\n' + svg_body + "\n"
    # Validate XML well-formedness on every generated output
    ET.fromstring(svg_doc)
    return svg_doc


# ---------------------------------------------------------------------------
# Built-in Demo Schema & Self-Test Suite (`--self-test`)
# ---------------------------------------------------------------------------

def builtin_demo_schema() -> Dict[str, Any]:
    """Complete multi-widget WMOS app schema exercising all 7 required widgets + escaping."""
    return {
        "title": 'WMOS "Sequoia" Telemetry & Control <v45>',
        "width": 480,
        "height": 320,
        "theme": "dark",
        "widgets": [
            {
                "id": "main_card",
                "type": "card",
                "x": 12,
                "y": 12,
                "w": 456,
                "h": 248,
                "title": "SYSTEM TELEMETRY",
            },
            {
                "id": "host_input",
                "type": "textbox",
                "x": 24,
                "y": 42,
                "w": 292,
                "h": 24,
                "value": 'node\\01 "prod" <A&B>',
            },
            {
                "id": "apply_btn",
                "type": "button",
                "x": 328,
                "y": 42,
                "w": 124,
                "h": 24,
                "label": "APPLY CONFIG",
                "primary": True,
            },
            {
                "id": "fan_slider",
                "type": "slider",
                "x": 24,
                "y": 80,
                "w": 292,
                "pct": 68,
            },
            {
                "id": "reset_btn",
                "type": "button",
                "x": 328,
                "y": 75,
                "w": 124,
                "h": 24,
                "label": "RESET",
                "primary": False,
            },
            {
                "id": "cpu_bar",
                "type": "progress",
                "x": 24,
                "y": 110,
                "w": 428,
                "h": 14,
                "pct": 82,
                "color": "green",
            },
            {
                "id": "service_list",
                "type": "list",
                "x": 24,
                "y": 138,
                "w": 428,
                "items": [
                    "GDB RSP STUB :1234",
                    "WINDOWSERVER IPC 510..515",
                    "ED25519 WAPP VERIFIER",
                    "TLS 1.3 & QUIC STACK",
                ],
                "selected": 1,
            },
            {
                "id": "status_toast",
                "type": "toast",
                "message": "LAYOUT COMPILED & VERIFIED",
                "color": "amber",
            },
        ],
    }


def _repo_sdk_include() -> pathlib.Path:
    return pathlib.Path(__file__).resolve().parent.parent / "user" / "sdk" / "include"


def run_self_test() -> bool:
    demo = builtin_demo_schema()

    # 1. Validate bounds rejection on invalid schemas
    bad_cases = [
        # Widget overflowing right edge
        {
            "title": "Overflow",
            "width": 200,
            "height": 200,
            "widgets": [{"type": "card", "x": 150, "y": 10, "w": 80, "h": 40}],
        },
        # Slider percentage out of range
        {
            "title": "BadSlider",
            "width": 200,
            "height": 200,
            "widgets": [{"type": "slider", "x": 10, "y": 10, "w": 100, "pct": 120}],
        },
        # Empty list
        {
            "title": "EmptyList",
            "width": 200,
            "height": 200,
            "widgets": [{"type": "list", "x": 10, "y": 10, "w": 100, "items": []}],
        },
        # Boolean disguised as integer
        {
            "title": "BoolCoord",
            "width": 200,
            "height": 200,
            "widgets": [{"type": "card", "x": True, "y": 10, "w": 50, "h": 50}],
        },
    ]
    for bad in bad_cases:
        rejected = False
        try:
            parse_layout_schema(bad)
        except LayoutValidationError:
            rejected = True
        assert rejected, f"Expected LayoutValidationError for {bad['title']}"

    # 2. Generate C99 and SVG in an isolated temp dir for dark & light themes
    with tempfile.TemporaryDirectory(prefix="wmos_ui_selftest_") as tmp:
        tmp_dir = pathlib.Path(tmp)
        in_json = tmp_dir / "demo.json"
        out_c = tmp_dir / "demo_app.c"
        out_svg = tmp_dir / "demo_preview.svg"

        in_json.write_text(json.dumps(demo, indent=2), encoding="utf-8")
        spec = parse_layout_schema(json.loads(in_json.read_text(encoding="utf-8")))

        c_src = compile_to_c99(spec)
        out_c.write_text(c_src, encoding="utf-8")

        svg_src = render_preview_svg(spec)
        out_svg.write_text(svg_src, encoding="utf-8")

        # Verify pure-integer C99 invariants and all 7 widget API calls
        assert '#include "wmos_ui.h"' in c_src
        for fn_name in (
            "wmos_ui_card(",
            "wmos_ui_button(",
            "wmos_ui_slider(",
            "wmos_ui_progress(",
            "wmos_ui_textbox(",
            "wmos_ui_list(",
            "wmos_ui_toast(",
        ):
            assert fn_name in c_src, f"Missing {fn_name} in generated C99"
        assert "float" not in c_src and "double" not in c_src
        # Verify C string escaping for quotes & backslashes
        assert r'node\\01 \"prod\" <A&B>' in c_src
        assert r'WMOS \"Sequoia\" Telemetry & Control <v45>' in c_src

        # Verify SVG XML well-formedness & widget DOM structure
        parsed_svg = ET.fromstring(svg_src)
        assert parsed_svg.tag == f"{{{SVG_NS}}}svg"
        assert parsed_svg.attrib["width"] == "480"
        assert parsed_svg.attrib["height"] == str(320 + TITLEBAR_HEIGHT)
        widget_kinds = {
            el.attrib["data-widget"]
            for el in parsed_svg.iter()
            if "data-widget" in el.attrib
        }
        expected_kinds = {"card", "button", "slider", "progress", "textbox", "list", "toast"}
        assert expected_kinds.issubset(widget_kinds), (
            f"Missing SVG widget groups: {expected_kinds - widget_kinds}"
        )
        # Verify XML escaping preserved special characters cleanly
        assert "&lt;A&amp;B&gt;" in svg_src
        assert "&lt;v45&gt;" in svg_src

        # Also validate light theme SVG & C99 emission
        light_demo = dict(demo, theme="light")
        light_spec = parse_layout_schema(light_demo)
        light_c = compile_to_c99(light_spec)
        light_svg = render_preview_svg(light_spec)
        assert "&WMOS_THEME_LIGHT" in light_c
        assert ET.fromstring(light_svg).tag == f"{{{SVG_NS}}}svg"

        # If host C compiler and WMOS SDK header are available, syntax-check C99!
        sdk_inc = _repo_sdk_include()
        host_cc = shutil.which("gcc") or shutil.which("clang")
        cc_verified = "skipped"
        if host_cc and (sdk_inc / "wmos_ui.h").exists():
            inc_flags = (
                ["-idirafter", str(sdk_inc), "-Wno-pointer-to-int-cast"]
                if sys.platform == "win32"
                else [f"-I{sdk_inc}"]
            )
            proc = subprocess.run(
                [host_cc, "-std=c99", "-fsyntax-only", "-Wall", "-Wextra", *inc_flags, str(out_c)],
                capture_output=True,
                text=True,
                check=False,
            )
            if proc.returncode != 0:
                raise RuntimeError(
                    f"Generated C99 failed syntax check ({host_cc}):\n{proc.stderr}"
                )
            cc_verified = pathlib.Path(host_cc).name

    print(
        f"WMOS_UI_DESIGNER_SELFTEST_PASS "
        f"widgets={len(spec.widgets)} themes=2 svg_xml=ok c99_check={cc_verified}"
    )
    return True


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------

def _load_spec_from_file(path: pathlib.Path) -> WindowSpec:
    raw = json.loads(path.read_text(encoding="utf-8"))
    return parse_layout_schema(raw)


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="wmos_ui_designer.py",
        description="WMOS Declarative Visual UI Layout Compiler -> C99 & SVG",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in multi-widget C99 + SVG generation and validation self-test",
    )
    sub = parser.add_subparsers(dest="subcommand")

    p_c = sub.add_parser("compile-c", help="Compile JSON UI schema into pure-integer ISO C99")
    p_c.add_argument("input_json", help="Input declarative UI layout JSON file")
    p_c.add_argument("output_c", help="Output C99 source file (.c)")

    p_svg = sub.add_parser("preview-svg", help="Render standalone Sequoia SVG visual preview")
    p_svg.add_argument("input_json", help="Input declarative UI layout JSON file")
    p_svg.add_argument("output_svg", help="Output standalone SVG file (.svg)")

    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.subcommand == "compile-c":
        spec = _load_spec_from_file(pathlib.Path(args.input_json))
        out_path = pathlib.Path(args.output_c)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(compile_to_c99(spec), encoding="utf-8")
        print(f"Wrote C99 layout ({len(spec.widgets)} widgets) -> {out_path}")
        return 0

    if args.subcommand == "preview-svg":
        spec = _load_spec_from_file(pathlib.Path(args.input_json))
        out_path = pathlib.Path(args.output_svg)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(render_preview_svg(spec), encoding="utf-8")
        print(f"Wrote SVG preview ({spec.width}x{spec.height + TITLEBAR_HEIGHT}) -> {out_path}")
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
