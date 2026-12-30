#!/usr/bin/env python3
"""Deterministic offline HTML corpus, PNG asset, control group, and assertion generator.

Generates all assets under `fixtures/html/` using ONLY the Python 3 standard library.
Specifications:
  - docs/verification/windows-benchmark.md
  - docs/architecture/directory-structure.md
  - docs/design/native-rendering.md
  - docs/design/quickjs-interactive.md
  - docs/design/security-and-resources.md
"""

from __future__ import annotations

import argparse
import hashlib
import html
import json
import random
import struct
import sys
import zlib
from pathlib import Path
from typing import Any

# Exact minimal smoke test HTML required verbatim by docs/verification/windows-benchmark.md
SMOKE_INTERACTIVE_HTML = """<!doctype html>
<html lang="zh-CN">
<meta charset="utf-8">
<title>交互预览检查</title>
<style>
  main { display: grid; gap: 12px; padding: 16px; }
  .changed { color: #147a52; font-weight: 700; }
</style>
<main>
  <p id="status">静态预览</p>
  <button id="inc" type="button">增加一次</button>
  <span id="n">0</span>
</main>
<script>
  const statusNode = document.getElementById("status");
  const countNode = document.getElementById("n");
  let count = 0;
  statusNode.textContent = "交互已启用";
  document.getElementById("inc").addEventListener("click", () => {
    countNode.textContent = String(++count);
    countNode.classList.add("changed");
  });
</script>
</html>
"""

# Minimal 5x7 ASCII bitmap font for crisp deterministic labels in procedural 1600x900 PNGs.
FONT_5X7: dict[str, tuple[str, ...]] = {
    " ": (".....", ".....", ".....", ".....", ".....", ".....", "....."),
    "-": (".....", ".....", ".....", "#####", ".....", ".....", "....."),
    ":": (".....", "..#..", "..#..", ".....", "..#..", "..#..", "....."),
    ".": (".....", ".....", ".....", ".....", ".....", "..#..", "..#.."),
    "/": ("....#", "...#.", "...#.", "..#..", ".#...", ".#...", "#...."),
    "_": (".....", ".....", ".....", ".....", ".....", ".....", "#####"),
    "(": ("...#.", "..#..", ".#...", ".#...", ".#...", "..#..", "...#."),
    ")": (".#...", "..#..", "...#.", "...#.", "...#.", "..#..", ".#..."),
    "%": ("##..#", "##.#.", "..#..", "..#..", ".#.##", "#..##", "....."),
    "#": (".#.#.", ".#.#.", "#####", ".#.#.", "#####", ".#.#.", ".#.#."),
    "0": (".###.", "#..##", "#.#.#", "#.#.#", "##..#", "#...#", ".###."),
    "1": ("..#..", ".##..", "..#..", "..#..", "..#..", "..#..", ".###."),
    "2": (".###.", "#...#", "....#", "..##.", ".#...", "#....", "#####"),
    "3": ("####.", "....#", "....#", ".###.", "....#", "....#", "####."),
    "4": ("...#.", "..##.", ".#.#.", "#..#.", "#####", "...#.", "...#."),
    "5": ("#####", "#....", "####.", "....#", "....#", "#...#", ".###."),
    "6": (".###.", "#....", "####.", "#...#", "#...#", "#...#", ".###."),
    "7": ("#####", "....#", "...#.", "..#..", ".#...", ".#...", ".#..."),
    "8": (".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###."),
    "9": (".###.", "#...#", "#...#", ".####", "....#", "...#.", ".##.."),
    "A": ("..#..", ".#.#.", "#...#", "#...#", "#####", "#...#", "#...#"),
    "B": ("####.", "#...#", "#...#", "####.", "#...#", "#...#", "####."),
    "C": (".###.", "#...#", "#....", "#....", "#....", "#...#", ".###."),
    "D": ("####.", "#...#", "#...#", "#...#", "#...#", "#...#", "####."),
    "E": ("#####", "#....", "#....", "####.", "#....", "#....", "#####"),
    "F": ("#####", "#....", "#....", "####.", "#....", "#....", "#...."),
    "G": (".###.", "#...#", "#....", "#.###", "#...#", "#...#", ".###."),
    "H": ("#...#", "#...#", "#...#", "#####", "#...#", "#...#", "#...#"),
    "I": (".###.", "..#..", "..#..", "..#..", "..#..", "..#..", ".###."),
    "J": ("..###", "...#.", "...#.", "...#.", "#..#.", "#..#.", ".##.."),
    "K": ("#...#", "#..#.", "#.#..", "##...", "#.#..", "#..#.", "#...#"),
    "L": ("#....", "#....", "#....", "#....", "#....", "#....", "#####"),
    "M": ("#...#", "##.##", "#.#.#", "#.#.#", "#...#", "#...#", "#...#"),
    "N": ("#...#", "##..#", "#.#.#", "#..##", "#...#", "#...#", "#...#"),
    "O": (".###.", "#...#", "#...#", "#...#", "#...#", "#...#", ".###."),
    "P": ("####.", "#...#", "#...#", "####.", "#....", "#....", "#...."),
    "Q": (".###.", "#...#", "#...#", "#...#", "#.#.#", "#..#.", ".##.#"),
    "R": ("####.", "#...#", "#...#", "####.", "#.#..", "#..#.", "#...#"),
    "S": (".####", "#....", "#....", ".###.", "....#", "....#", "####."),
    "T": ("#####", "..#..", "..#..", "..#..", "..#..", "..#..", "..#.."),
    "U": ("#...#", "#...#", "#...#", "#...#", "#...#", "#...#", ".###."),
    "V": ("#...#", "#...#", "#...#", "#...#", "#...#", ".#.#.", "..#.."),
    "W": ("#...#", "#...#", "#...#", "#.#.#", "#.#.#", "##.##", "#...#"),
    "X": ("#...#", "#...#", ".#.#.", "..#..", ".#.#.", "#...#", "#...#"),
    "Y": ("#...#", "#...#", ".#.#.", "..#..", "..#..", "..#..", "..#.."),
    "Z": ("#####", "....#", "...#.", "..#..", ".#...", "#....", "#####"),
}

BROKEN_IMAGE_BYTES = (
    b"GPUI_HTML_INTENTIONALLY_BROKEN_IMAGE_FIXTURE_V1\n"
    b"NOT_A_VALID_PNG_STREAM\n"
)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def utf16_len(text: str) -> int:
    return len(text.encode("utf-16-le")) // 2


def collapse_ws(text: str) -> str:
    return " ".join(text.split())


def media_type_for(rel_path: str) -> str:
    suffix = Path(rel_path).suffix.lower()
    return {
        ".html": "text/html; charset=utf-8",
        ".css": "text/css; charset=utf-8",
        ".png": "image/png",
        ".json": "application/json; charset=utf-8",
        ".txt": "text/plain; charset=utf-8",
        ".md": "text/markdown; charset=utf-8",
        ".py": "text/x-python; charset=utf-8",
    }.get(suffix, "application/octet-stream")


class ArtifactWriter:
    """Writes deterministic UTF-8/binary files and enforces document-defined size limits."""

    def __init__(self, root: Path, limits: dict[str, int]) -> None:
        self.root = root
        self.limits = limits
        self.records: dict[str, dict[str, Any]] = {}

    def _validate_size(self, rel_path: str, size_bytes: int, category: str) -> None:
        suffix = Path(rel_path).suffix.lower()
        max_single = self.limits["max_single_resource_bytes"]
        if size_bytes > max_single:
            raise ValueError(
                f"Asset '{rel_path}' size {size_bytes} exceeds max_single_resource_bytes ({max_single})"
            )
        if suffix == ".html":
            max_html = self.limits["max_html_bytes"]
            if size_bytes > max_html:
                raise ValueError(
                    f"HTML '{rel_path}' size {size_bytes} exceeds max_html_bytes ({max_html})"
                )
        elif suffix == ".css":
            max_css = self.limits["max_css_bytes"]
            if size_bytes > max_css:
                raise ValueError(
                    f"CSS '{rel_path}' size {size_bytes} exceeds max_css_bytes ({max_css})"
                )
        if size_bytes == 0 and category != "blank":
            raise ValueError(f"Asset '{rel_path}' must not be empty")

    def write_bytes(self, rel_path: str, data: bytes, category: str) -> dict[str, Any]:
        norm = Path(rel_path).as_posix()
        self._validate_size(norm, len(data), category)
        full_path = self.root / norm
        full_path.parent.mkdir(parents=True, exist_ok=True)
        full_path.write_bytes(data)
        record = {
            "path": norm,
            "size_bytes": len(data),
            "sha256": sha256_bytes(data),
            "media_type": media_type_for(norm),
            "category": category,
        }
        self.records[norm] = record
        return record

    def write_text(self, rel_path: str, content: str, category: str) -> dict[str, Any]:
        normalized = content.replace("\r\n", "\n").replace("\r", "\n")
        return self.write_bytes(rel_path, normalized.encode("utf-8"), category)

    def write_json(self, rel_path: str, payload: Any, category: str) -> dict[str, Any]:
        rendered = json.dumps(payload, indent=2, ensure_ascii=False) + "\n"
        return self.write_text(rel_path, rendered, category)


# ---------------------------------------------------------------------------
# Pure Python stdlib PNG encoder and fast row-slice drawing primitives
# ---------------------------------------------------------------------------

class RgbCanvas:
    """Fast row-slice RGB framebuffer for deterministic procedural PNG generation."""

    def __init__(self, width: int, height: int, bg: tuple[int, int, int]) -> None:
        if width <= 0 or height <= 0:
            raise ValueError(f"Invalid PNG dimensions: {width}x{height}")
        self.width = width
        self.height = height
        row_template = bytes(bg) * width
        self.rows: list[bytearray] = [bytearray(row_template) for _ in range(height)]

    def fill_rect(self, x: int, y: int, w: int, h: int, rgb: tuple[int, int, int]) -> None:
        x0 = max(0, x)
        y0 = max(0, y)
        x1 = min(self.width, x + w)
        y1 = min(self.height, y + h)
        if x0 >= x1 or y0 >= y1:
            return
        span = bytes(rgb) * (x1 - x0)
        b0 = x0 * 3
        b1 = x1 * 3
        rows = self.rows
        for yy in range(y0, y1):
            rows[yy][b0:b1] = span

    def draw_rect_border(
        self, x: int, y: int, w: int, h: int, thickness: int, rgb: tuple[int, int, int]
    ) -> None:
        self.fill_rect(x, y, w, thickness, rgb)
        self.fill_rect(x, y + h - thickness, w, thickness, rgb)
        self.fill_rect(x, y, thickness, h, rgb)
        self.fill_rect(x + w - thickness, y, thickness, h, rgb)

    def fill_h_gradient(
        self,
        x: int,
        y: int,
        w: int,
        h: int,
        c0: tuple[int, int, int],
        c1: tuple[int, int, int],
    ) -> None:
        x0 = max(0, x)
        y0 = max(0, y)
        x1 = min(self.width, x + w)
        y1 = min(self.height, y + h)
        if x0 >= x1 or y0 >= y1:
            return
        span = bytearray((x1 - x0) * 3)
        denom = max(1, w - 1)
        for ix in range(x0, x1):
            t = (ix - x) / denom
            off = (ix - x0) * 3
            span[off] = int(c0[0] + (c1[0] - c0[0]) * t)
            span[off + 1] = int(c0[1] + (c1[1] - c0[1]) * t)
            span[off + 2] = int(c0[2] + (c1[2] - c0[2]) * t)
        b0 = x0 * 3
        b1 = x1 * 3
        rows = self.rows
        for yy in range(y0, y1):
            rows[yy][b0:b1] = span

    def fill_v_gradient(
        self,
        x: int,
        y: int,
        w: int,
        h: int,
        c0: tuple[int, int, int],
        c1: tuple[int, int, int],
    ) -> None:
        x0 = max(0, x)
        y0 = max(0, y)
        x1 = min(self.width, x + w)
        y1 = min(self.height, y + h)
        if x0 >= x1 or y0 >= y1:
            return
        cw = x1 - x0
        b0 = x0 * 3
        b1 = x1 * 3
        denom = max(1, h - 1)
        rows = self.rows
        for yy in range(y0, y1):
            t = (yy - y) / denom
            r = int(c0[0] + (c1[0] - c0[0]) * t)
            g = int(c0[1] + (c1[1] - c0[1]) * t)
            b = int(c0[2] + (c1[2] - c0[2]) * t)
            rows[yy][b0:b1] = bytes((r, g, b)) * cw

    def fill_checkerboard(
        self,
        x: int,
        y: int,
        w: int,
        h: int,
        cell: int,
        ca: tuple[int, int, int],
        cb: tuple[int, int, int],
    ) -> None:
        x0 = max(0, x)
        y0 = max(0, y)
        x1 = min(self.width, x + w)
        y1 = min(self.height, y + h)
        if x0 >= x1 or y0 >= y1 or cell <= 0:
            return
        cw = x1 - x0
        pat0 = bytearray(cw * 3)
        pat1 = bytearray(cw * 3)
        for ix in range(cw):
            block = ((x0 + ix - x) // cell) & 1
            rgb0 = ca if block == 0 else cb
            rgb1 = cb if block == 0 else ca
            off = ix * 3
            pat0[off : off + 3] = rgb0
            pat1[off : off + 3] = rgb1
        b0 = x0 * 3
        b1 = x1 * 3
        rows = self.rows
        for yy in range(y0, y1):
            row_block = ((yy - y) // cell) & 1
            rows[yy][b0:b1] = pat0 if row_block == 0 else pat1

    def draw_text(
        self, x: int, y: int, text: str, scale: int, rgb: tuple[int, int, int]
    ) -> None:
        cursor = x
        advance = 6 * scale
        for ch in text.upper():
            glyph = FONT_5X7.get(ch, FONT_5X7[" "])
            for gy, line in enumerate(glyph):
                for gx, pixel in enumerate(line):
                    if pixel == "#":
                        self.fill_rect(cursor + gx * scale, y + gy * scale, scale, scale, rgb)
            cursor += advance

    def draw_corner_crosshairs(self, rgb: tuple[int, int, int]) -> None:
        for cx, cy in ((28, 28), (self.width - 28, 28), (28, self.height - 28), (self.width - 28, self.height - 28)):
            self.fill_rect(cx - 16, cy - 1, 33, 3, rgb)
            self.fill_rect(cx - 1, cy - 16, 3, 33, rgb)
            self.draw_rect_border(cx - 10, cy - 10, 21, 21, 2, rgb)

    def draw_seed_stamp(self, seed: int, index: int) -> None:
        # 16-cell deterministic binary visual signature derived from seed + image index
        bits = hashlib.sha256(f"{seed}:{index}".encode("ascii")).digest()
        base_x = self.width - 210
        base_y = 32
        self.fill_rect(base_x - 6, base_y - 6, 172, 44, (14, 18, 26))
        self.draw_rect_border(base_x - 6, base_y - 6, 172, 44, 2, (120, 140, 165))
        for i in range(16):
            bval = bits[i]
            col = (60 + (bval & 0x3F) * 3, 80 + ((bval >> 2) & 0x3F) * 2, 100 + ((bval >> 4) & 0x0F) * 10)
            gx = base_x + (i % 8) * 20
            gy = base_y + (i // 8) * 18
            self.fill_rect(gx, gy, 16, 14, col)

    def draw_rgb_calibration_bar(self, y: int) -> None:
        swatches = [
            (220, 48, 48),
            (44, 180, 96),
            (48, 122, 232),
            (236, 186, 40),
            (172, 84, 224),
            (42, 192, 206),
            (245, 247, 250),
            (128, 134, 144),
            (28, 32, 40),
        ]
        x = 80
        sw = 152
        for col in swatches:
            self.fill_rect(x, y, sw, 26, col)
            x += sw + 8

    def encode_png(self) -> bytes:
        def make_chunk(chunk_type: bytes, data: bytes) -> bytes:
            crc = zlib.crc32(chunk_type)
            crc = zlib.crc32(data, crc) & 0xFFFFFFFF
            return struct.pack(">I", len(data)) + chunk_type + data + struct.pack(">I", crc)

        ihdr = struct.pack(">IIBBBBB", self.width, self.height, 8, 2, 0, 0, 0)
        # Filter type 0 (None) prefixed to every RGB scanline
        stride = 1 + self.width * 3
        raw = bytearray(stride * self.height)
        for idx, row in enumerate(self.rows):
            offset = idx * stride
            raw[offset] = 0
            raw[offset + 1 : offset + stride] = row
        compressed = zlib.compress(bytes(raw), level=6)
        return (
            b"\x89PNG\r\n\x1a\n"
            + make_chunk(b"IHDR", ihdr)
            + make_chunk(b"IDAT", compressed)
            + make_chunk(b"IEND", b"")
        )


def generate_six_pngs(seed: int) -> list[dict[str, Any]]:
    width, height = 1600, 900
    specs = [
        ("assets/img-01-architecture.png", "IMG-01 ARCHITECTURE 1600X900", "分层架构示意（L0 协议 / L1 引擎 / L2 组件 / 可选脚本进程）"),
        ("assets/img-02-memory-budget.png", "IMG-02 MEMORY BUDGET 1600X900", "六标签内存预算池分布（Source/Scene/Images/Scratch/Thumb/GPU）"),
        ("assets/img-03-pipeline.png", "IMG-03 RENDER PIPELINE 1600X900", "原生绘制五阶段链路（Parse → Layout → Extract → Upload → Paint）"),
        ("assets/img-04-typography.png", "IMG-04 TYPOGRAPHY 1600X900", "中英字形度量与基线对齐参考图（Ascent/Baseline/Descent/Grapheme）"),
        ("assets/img-05-dpi-grid.png", "IMG-05 DPI GRID 1600X900", "多 DPI 与页面缩放校准网格（100%/125%/150%/200% DPI 标尺）"),
        ("assets/img-06-tab-lifecycle.png", "IMG-06 TAB LIFECYCLE 1600X900", "多标签一热一温冷存状态机示意图（Cold/Loading/Active/Warm/Paused/Closing）"),
    ]
    results: list[dict[str, Any]] = []

    for idx, (rel_src, label, caption) in enumerate(specs, start=1):
        if idx == 1:
            c = RgbCanvas(width, height, (16, 24, 39))
            c.fill_v_gradient(0, 0, width, 118, (24, 38, 66), (16, 24, 39))
            c.draw_text(80, 38, label, 5, (238, 244, 255))
            layers = [
                ("L2 GPUI-HTML COMPONENT / KIT ADAPTER", (38, 102, 196), (225, 240, 255)),
                ("L1 GPUI-HTML-ENGINE / BLITZ LAYOUT + SCENE", (30, 140, 122), (225, 252, 245)),
                ("L0 GPUI-HTML-PROTOCOL / VALUE TYPES + IPC", (118, 86, 198), (242, 234, 255)),
                ("L2-OPT SCRIPT-HOST / QUICKJS HELPER PROCESS", (196, 114, 38), (255, 242, 224)),
            ]
            for li, (lname, fill, txt) in enumerate(layers):
                ly = 158 + li * 155
                c.fill_rect(100, ly, 1400, 122, fill)
                c.draw_rect_border(100, ly, 1400, 122, 4, (230, 238, 248))
                c.draw_text(136, ly + 42, lname, 4, txt)
                if li < 3:
                    c.fill_rect(792, ly + 122, 16, 33, (215, 224, 236))
            c.draw_rgb_calibration_bar(826)
            c.draw_corner_crosshairs((120, 175, 255))
            c.draw_seed_stamp(seed, idx)

        elif idx == 2:
            c = RgbCanvas(width, height, (13, 30, 32))
            c.fill_h_gradient(0, 0, width, 115, (18, 66, 70), (14, 38, 44))
            c.draw_text(80, 38, label, 5, (230, 252, 248))
            # Vertical grid ruler lines
            for gx in range(420, 1460, 128):
                c.fill_rect(gx, 150, 2, 620, (34, 72, 76))
            bars = [
                ("SOURCE 8MIB", 8, (54, 162, 214)),
                ("SCENE 8MIB", 8, (46, 192, 146)),
                ("IMAGES 24MIB", 24, (235, 166, 48)),
                ("SCRATCH 8MIB", 8, (156, 112, 224)),
                ("THUMB 2MIB", 2, (224, 96, 134)),
                ("GPU 32MIB", 32, (62, 206, 218)),
            ]
            for bi, (bname, mib, col) in enumerate(bars):
                by = 172 + bi * 98
                c.draw_text(80, by + 20, bname, 4, (220, 242, 240))
                bw = int((mib / 32.0) * 1020)
                c.fill_rect(420, by + 6, 1020, 56, (22, 46, 50))
                c.fill_h_gradient(420, by + 6, bw, 56, col, (min(255, col[0] + 35), min(255, col[1] + 35), min(255, col[2] + 35)))
                c.draw_rect_border(420, by + 6, 1020, 56, 2, (92, 140, 144))
            c.draw_rgb_calibration_bar(826)
            c.draw_corner_crosshairs((80, 228, 204))
            c.draw_seed_stamp(seed, idx)

        elif idx == 3:
            c = RgbCanvas(width, height, (34, 22, 18))
            c.fill_h_gradient(0, 0, width, 118, (124, 58, 28), (58, 32, 22))
            c.draw_text(80, 38, label, 5, (255, 244, 232))
            stages = [
                ("01 PARSE", (198, 86, 46)),
                ("02 LAYOUT", (214, 128, 40)),
                ("03 EXTRACT", (192, 162, 36)),
                ("04 UPLOAD", (62, 152, 114)),
                ("05 PAINT", (52, 126, 204)),
            ]
            for si, (sname, col) in enumerate(stages):
                sx = 74 + si * 296
                c.fill_rect(sx, 210, 260, 260, col)
                c.draw_rect_border(sx, 210, 260, 260, 4, (255, 244, 232))
                c.draw_text(sx + 22, 320, sname, 4, (255, 252, 246))
                if si < 4:
                    c.fill_rect(sx + 260, 330, 36, 20, (242, 218, 190))
            c.fill_h_gradient(80, 540, 1440, 96, (198, 86, 46), (52, 126, 204))
            c.draw_rect_border(80, 540, 1440, 96, 3, (248, 234, 216))
            c.draw_text(120, 574, "ZERO FULL-VIEWPORT READBACKS / BOUNDED SCENE SLOT = 1", 4, (255, 252, 248))
            c.fill_checkerboard(80, 680, 1440, 84, 24, (64, 42, 34), (92, 62, 48))
            c.draw_rgb_calibration_bar(826)
            c.draw_corner_crosshairs((246, 178, 92))
            c.draw_seed_stamp(seed, idx)

        elif idx == 4:
            c = RgbCanvas(width, height, (26, 18, 42))
            c.fill_v_gradient(0, 0, width, 118, (64, 38, 112), (26, 18, 42))
            c.draw_text(80, 38, label, 5, (244, 236, 255))
            # Typography metric horizontal bands
            guides = [
                (210, "ASCENT LINE", (128, 202, 255)),
                (310, "CAP HEIGHT", (166, 232, 160)),
                (410, "X-HEIGHT", (245, 216, 112)),
                (530, "BASELINE 0.0PX", (255, 112, 132)),
                (630, "DESCENT LINE", (196, 152, 255)),
            ]
            for gy, gname, col in guides:
                c.fill_rect(80, gy, 1440, 4, col)
                c.draw_text(90, gy - 34, gname, 3, col)
            # Sample glyph bounding boxes aligned strictly to baseline=530
            box_specs = [
                (460, 210, 140, 320, (82, 138, 224), "CJK"),
                (630, 310, 120, 220, (66, 174, 140), "LAT"),
                (780, 260, 140, 270, (218, 132, 58), "EMO"),
                (950, 210, 130, 420, (176, 86, 198), "CMB"),
                (1110, 310, 160, 220, (92, 184, 212), "MONO"),
                (1300, 280, 150, 250, (214, 92, 122), "BIDI"),
            ]
            for bx, by, bw, bh, col, tag in box_specs:
                c.fill_rect(bx, by, bw, bh, col)
                c.draw_rect_border(bx, by, bw, bh, 3, (244, 240, 255))
                c.draw_text(bx + 18, by + 26, tag, 4, (255, 255, 255))
            c.fill_checkerboard(80, 690, 1440, 88, 16, (44, 32, 68), (72, 54, 108))
            c.draw_rgb_calibration_bar(826)
            c.draw_corner_crosshairs((206, 164, 255))
            c.draw_seed_stamp(seed, idx)

        elif idx == 5:
            c = RgbCanvas(width, height, (12, 22, 34))
            # Minor 20px grid and major 100px grid
            for gx in range(0, width, 20):
                c.fill_rect(gx, 0, 1, height, (22, 42, 62))
            for gy in range(0, height, 20):
                c.fill_rect(0, gy, width, 1, (22, 42, 62))
            for gx in range(0, width, 100):
                c.fill_rect(gx, 0, 2, height, (42, 92, 130))
            for gy in range(0, height, 100):
                c.fill_rect(0, gy, width, 2, (42, 92, 130))
            # Concentric precision calibration borders
            c.draw_rect_border(12, 12, width - 24, height - 24, 3, (64, 206, 232))
            c.draw_rect_border(48, 48, width - 96, height - 96, 2, (112, 228, 176))
            c.draw_rect_border(96, 96, width - 192, height - 192, 2, (242, 198, 86))
            c.fill_rect(120, 118, 1020, 64, (14, 30, 48))
            c.draw_text(140, 134, label, 5, (224, 248, 255))
            # Four precision pixel-pitch checkerboard swatches (2px, 4px, 8px, 16px)
            swatches = [(140, 240, 2, "2PX"), (480, 240, 4, "4PX"), (820, 240, 8, "8PX"), (1160, 240, 16, "16PX")]
            for sx, sy, cell, tlabel in swatches:
                c.fill_checkerboard(sx, sy, 280, 280, cell, (230, 240, 248), (22, 34, 48))
                c.draw_rect_border(sx, sy, 280, 280, 3, (64, 206, 232))
                c.fill_rect(sx, sy + 292, 280, 48, (18, 44, 68))
                c.draw_text(sx + 76, sy + 304, tlabel, 4, (230, 248, 255))
            c.fill_h_gradient(140, 630, 1300, 110, (12, 22, 34), (64, 212, 236))
            c.draw_rect_border(140, 630, 1300, 110, 2, (164, 232, 248))
            c.draw_text(170, 668, "100% / 125% / 150% / 200% DPI CALIBRATION TARGET", 4, (255, 255, 255))
            c.draw_rgb_calibration_bar(826)
            c.draw_corner_crosshairs((64, 220, 242))
            c.draw_seed_stamp(seed, idx)

        else:
            c = RgbCanvas(width, height, (30, 16, 24))
            c.fill_h_gradient(0, 0, width, 118, (112, 34, 58), (44, 20, 34))
            c.draw_text(80, 38, label, 5, (255, 236, 242))
            states = [
                ("01 COLD", 110, 185, (74, 92, 118)),
                ("02 LOADING", 605, 185, (198, 138, 38)),
                ("03 ACTIVE", 1100, 185, (38, 164, 114)),
                ("04 WARM", 110, 495, (58, 126, 214)),
                ("05 PAUSED", 605, 495, (162, 86, 198)),
                ("06 CLOSING", 1100, 495, (198, 62, 82)),
            ]
            # Connectors between tiles
            c.fill_rect(490, 278, 115, 18, (226, 196, 206))
            c.fill_rect(985, 278, 115, 18, (226, 196, 206))
            c.fill_rect(290, 385, 18, 110, (226, 196, 206))
            c.fill_rect(785, 385, 18, 110, (226, 196, 206))
            c.fill_rect(1280, 385, 18, 110, (226, 196, 206))
            c.fill_rect(490, 588, 115, 18, (226, 196, 206))
            c.fill_rect(985, 588, 115, 18, (226, 196, 206))
            for st_name, sx, sy, col in states:
                c.fill_rect(sx, sy, 380, 200, col)
                c.draw_rect_border(sx, sy, 380, 200, 4, (255, 240, 246))
                c.draw_text(sx + 44, sy + 80, st_name, 5, (255, 255, 255))
            c.fill_rect(110, 740, 1370, 54, (54, 28, 42))
            c.draw_rect_border(110, 740, 1370, 54, 2, (224, 152, 174))
            c.draw_text(140, 756, "MAX VISIBLE = 1  /  MAX WARM = 1  /  WARM TTL = 15000MS", 4, (255, 236, 242))
            c.draw_rgb_calibration_bar(826)
            c.draw_corner_crosshairs((242, 112, 148))
            c.draw_seed_stamp(seed, idx)

        png_bytes = c.encode_png()
        results.append(
            {
                "index": idx,
                "src": rel_src,
                "label": label,
                "caption": caption,
                "width": width,
                "height": height,
                "pixel_count": width * height,
                "decoded_rgba8_bytes": width * height * 4,
                "png_bytes": png_bytes,
            }
        )
    return results


# ---------------------------------------------------------------------------
# Shared CSS theme tokens honoring --gpui-* host mappings
# ---------------------------------------------------------------------------

COMMON_THEME_CSS = """:root {
  --bg: var(--gpui-bg, #ffffff);
  --surface: var(--gpui-surface, #f6f8fa);
  --surface-alt: var(--gpui-surface-alt, #eef2f6);
  --fg: var(--gpui-fg, #1f2328);
  --muted: var(--gpui-muted, #57606a);
  --border: var(--gpui-border, #d0d7de);
  --link: var(--gpui-link, #0969da);
  --accent: var(--gpui-accent, #147a52);
  --accent-bg: var(--gpui-accent-bg, #dafbe1);
  --warn: var(--gpui-warn, #9a6700);
  --warn-bg: var(--gpui-warn-bg, #fff8c5);
  --danger: var(--gpui-danger, #cf222e);
  --danger-bg: var(--gpui-danger-bg, #ffebe9);
  --font-sans: var(--gpui-font-sans, "Microsoft YaHei UI", "Segoe UI", "PingFang SC", sans-serif);
  --font-mono: var(--gpui-font-mono, "Cascadia Mono", Consolas, "Microsoft YaHei UI", monospace);
}

* {
  box-sizing: border-box;
}

html, body {
  margin: 0;
  padding: 0;
  background: var(--bg);
  color: var(--fg);
  font-family: var(--font-sans);
  font-size: 15px;
  line-height: 1.65;
}

a {
  color: var(--link);
  text-decoration: underline;
}

code {
  font-family: var(--font-mono);
  font-size: 0.92em;
  background: var(--surface-alt);
  padding: 1px 5px;
  border-radius: 4px;
}
"""


# ---------------------------------------------------------------------------
# Page 01: 01-report (60 paragraphs, headings, nested lists, 10 anchors, links)
# ---------------------------------------------------------------------------

def build_page_01(rng: random.Random, writer: ArtifactWriter) -> dict[str, Any]:
    css = COMMON_THEME_CSS + """
.report-shell {
  max-width: 960px;
  margin: 0 auto;
  padding: 28px 32px 64px;
}

.report-header {
  border-bottom: 2px solid var(--border);
  padding-bottom: 18px;
  margin-bottom: 24px;
}

.report-header h1 {
  margin: 0 0 10px;
  font-size: 26px;
  line-height: 1.3;
}

.meta-strip {
  display: flex;
  flex-wrap: wrap;
  gap: 10px;
  color: var(--muted);
  font-size: 13px;
}

.meta-badge {
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  padding: 3px 10px;
}

.toc-box {
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 16px 20px;
  margin: 20px 0 32px;
}

.toc-box h2 {
  margin: 0 0 10px;
  font-size: 16px;
}

.toc-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 6px 18px;
  margin: 0;
  padding-left: 20px;
}

.sibling-links {
  margin-top: 14px;
  padding-top: 12px;
  border-top: 1px solid var(--border);
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  font-size: 13px;
}

.report-section {
  margin: 0 0 36px;
  padding-top: 12px;
  border-top: 1px solid var(--border);
}

.report-section h2 {
  margin: 0 0 8px;
  font-size: 20px;
  line-height: 1.35;
}

.report-section h3 {
  margin: 14px 0 8px;
  font-size: 16px;
  color: var(--muted);
}

.report-section p {
  margin: 0 0 12px;
}

.report-list {
  margin: 10px 0 14px;
  padding-left: 24px;
}

.report-list li {
  margin: 4px 0;
}

.section-footer {
  margin-top: 10px;
  font-size: 13px;
  color: var(--muted);
  display: flex;
  gap: 16px;
}
"""
    writer.write_text("01-report/styles.css", css, "page-css")

    sections_meta = [
        ("sec-01", "一、静态渲染主线与原生绘制基线 (Native GPUI Rendering)", "Native Scene Extraction & Baseline"),
        ("sec-02", "二、跨行文字排版、标点与中英混排 (CJK + English Typography)", "Mixed Script Line Breaking & Selection"),
        ("sec-03", "三、文档线程与覆盖槽并发取消 (Document Worker & Cancellation)", "Stamp Versioning & Coalesced Queue"),
        ("sec-04", "四、多标签一热一温冷存策略 (Active / Warm / Cold Tabs)", "Semantic Scroll Anchor Restoration"),
        ("sec-05", "五、六标签软预算与精细分账 (Bounded Memory Accounting)", "Owner / Tab / Resource / Generation"),
        ("sec-06", "六、图像按档解码与纹理回收 (Image Decoding & Texture Drop)", "Deduplication & Window Atlas Eviction"),
        ("sec-07", "七、受控资源解析与路径隔离 (ResourceResolver & Security)", "Offline Sandbox & Path Canonicalization"),
        ("sec-08", "八、明暗主题与阅读模式契约 (Document vs Reader Theme)", "ActiveTheme Tokens & Layout Stability"),
        ("sec-09", "九、按需 QuickJS 辅助进程与撤权 (Interactive Script Host)", "Explicit Grant & Immediate Revocation"),
        ("sec-10", "十、Windows 采样口径与验收门槛 (Benchmark Methodology)", "PrivateUsage & Percentile Reporting"),
    ]

    topic_phrases = [
        ("SceneSnapshot", "不可变绘制场景快照", "crates/gpui-html-protocol"),
        ("RecordingBackend", "无窗口录制断言后端", "crates/gpui-html-engine"),
        ("HtmlSession", "单窗口多标签持久实体", "crates/gpui-html"),
        ("ResourceResolver", "受控离线资源解析接口", "crates/gpui-html/src/services.rs"),
        ("TextSelectionLayer", "窗口级文本选择适配层", "crates/gpui-html/src/kit/selection.rs"),
        ("WarmTabEviction", "十五秒温存到期淘汰路径", "crates/gpui-html/src/tabs.rs"),
        ("BudgetLedger", "四元组多窗口字节记账表", "crates/gpui-html/src/budget.rs"),
        ("Window::drop_image", "窗口图集纹理显式回收", "crates/gpui-html/src/kit/images.rs"),
        ("ScriptHostIpc", "匿名管道受限交互通信", "crates/gpui-html-script-host"),
        ("PrivateUsage", "Windows 私有提交字节口径", "tools/html-bench/src/sampler/windows.rs"),
    ]

    sibling_links = [
        ("../02-table/index.html", "02 宽表格页 (200×8)"),
        ("../03-layout/index.html", "03 响应式布局页 (40 Cards)"),
        ("../04-images/index.html", "04 本地图片与破图页 (1600×900)"),
        ("../05-code/index.html", "05 长代码与字素页 (1,500 Lines)"),
        ("../06-interactive/static.html", "06 静态公平对照页 (static.html)"),
        ("../06-interactive/index.html", "06 交互最小冒烟页 (index.html)"),
    ]

    html_parts: list[str] = [
        "<!doctype html>",
        '<html lang="zh-CN">',
        "<head>",
        '  <meta charset="utf-8">',
        '  <meta name="viewport" content="width=device-width, initial-scale=1">',
        "  <title>01 报告 — GPUI HTML 静态排版与跨行复制验收语料</title>",
        '  <link rel="stylesheet" href="./styles.css">',
        "</head>",
        "<body>",
        '  <article class="report-shell" id="top">',
        '    <header class="report-header">',
        "      <h1>GPUI HTML 静态预览与长文档排版验收报告（合成语料 01）</h1>",
        '      <div class="meta-strip">',
        '        <span class="meta-badge">语料类别：合成离线样本 (Synthetic)</span>',
        '        <span class="meta-badge">段落总数：60 段中英文正文</span>',
        '        <span class="meta-badge">锚点数量：10 个命名章节</span>',
        '        <span class="meta-badge">用途：跨行拖选、Ctrl+C 逐字复制与锚点滚动</span>',
        "      </div>",
        "    </header>",
        '    <nav class="toc-box" id="toc" aria-label="章节目录">',
        "      <h2>章节目录（10 个页内锚点）</h2>",
        '      <ol class="toc-grid">',
    ]

    plain_blocks: list[str] = [
        "GPUI HTML 静态预览与长文档排版验收报告（合成语料 01）",
        "语料类别：合成离线样本 (Synthetic) 段落总数：60 段中英文正文 锚点数量：10 个命名章节 用途：跨行拖选、Ctrl+C 逐字复制与锚点滚动",
        "章节目录（10 个页内锚点）",
    ]

    for sec_id, sec_title, _ in sections_meta:
        html_parts.append(f'        <li><a href="#{sec_id}">{html.escape(sec_title)}</a></li>')
        plain_blocks.append(sec_title)

    html_parts.append("      </ol>")
    html_parts.append('      <div class="sibling-links" id="sibling-links">')
    sibling_plain: list[str] = []
    for href, label in sibling_links:
        html_parts.append(f'        <a href="{html.escape(href)}">{html.escape(label)}</a>')
        sibling_plain.append(label)
    html_parts.append("      </div>")
    html_parts.append("    </nav>")
    plain_blocks.append(" ".join(sibling_plain))

    paragraphs_expected: list[dict[str, Any]] = []
    section_list_texts: dict[str, list[str]] = {}
    p_counter = 0

    for s_idx, (sec_id, sec_title, sec_sub) in enumerate(sections_meta):
        sym, zh_desc, mod_path = topic_phrases[s_idx]
        next_sec = sections_meta[(s_idx + 1) % len(sections_meta)][0]
        html_parts.append(f'    <section class="report-section" id="{sec_id}">')
        html_parts.append(f"      <h2>{html.escape(sec_title)}</h2>")
        html_parts.append(f"      <h3>{html.escape(sec_sub)} — 模块路径 {html.escape(mod_path)}</h3>")
        plain_blocks.append(sec_title)
        plain_blocks.append(f"{sec_sub} — 模块路径 {mod_path}")

        for local_p in range(1, 7):
            p_counter += 1
            pid = f"p-{p_counter:02d}"
            sample_ms = 12 + rng.randint(1, 85)
            sample_kib = 64 + rng.randint(16, 480)
            dpi_choice = (100, 125, 150, 200)[(p_counter + s_idx) % 4]
            zoom_choice = (80, 100, 125)[(p_counter + local_p) % 3]

            if local_p == 1:
                # Explicitly includes bold mixed CJK + English for M1 baseline alignment check
                p_html = (
                    f'      <p id="{pid}">'
                    f"段落 [{pid.upper()}]：<strong>加粗中英文基线对齐检查 {html.escape(sym)} Native Baseline</strong>"
                    f" 验证 {html.escape(zh_desc)} 在 {dpi_choice}% DPI 与 {zoom_choice}% 页面缩放下的行高一致性；"
                    f"当前合成样例在 <code>{html.escape(mod_path)}</code> 中采用单调版本头 <code>Stamp</code> 隔离过期回复，"
                    f"并确保 <em>zero full-viewport readbacks</em>（全视口像素回读为 0）。"
                    f"</p>"
                )
                p_plain = (
                    f"段落 [{pid.upper()}]：加粗中英文基线对齐检查 {sym} Native Baseline "
                    f"验证 {zh_desc} 在 {dpi_choice}% DPI 与 {zoom_choice}% 页面缩放下的行高一致性；"
                    f"当前合成样例在 {mod_path} 中采用单调版本头 Stamp 隔离过期回复，"
                    f"并确保 zero full-viewport readbacks（全视口像素回读为 0）。"
                )
            elif local_p == 2:
                p_html = (
                    f'      <p id="{pid}">'
                    f"段落 [{pid.upper()}]：在 1920×1080 物理视口与 3840×2160 压力视口切换时，"
                    f"引擎以 <code>CSS pixels</code> 统一维护文档坐标，避免在 Blitz、<code>anyrender</code> 与 GPUI 间重复乘以缩放系数；"
                    f"合成检查点 <code>CHK-{s_idx + 1:02d}-{local_p:02d}</code> 的模拟局部缓存切片为 {sample_kib} KiB，"
                    f"对应解析窗口目标耗时 ≤ {sample_ms} ms，且页面静止 30 秒内主动重绘计数保持 0。"
                    f"</p>"
                )
                p_plain = (
                    f"段落 [{pid.upper()}]：在 1920×1080 物理视口与 3840×2160 压力视口切换时，"
                    f"引擎以 CSS pixels 统一维护文档坐标，避免在 Blitz、anyrender 与 GPUI 间重复乘以缩放系数；"
                    f"合成检查点 CHK-{s_idx + 1:02d}-{local_p:02d} 的模拟局部缓存切片为 {sample_kib} KiB，"
                    f"对应解析窗口目标耗时 ≤ {sample_ms} ms，且页面静止 30 秒内主动重绘计数保持 0。"
                )
            elif local_p == 3:
                p_html = (
                    f'      <p id="{pid}">'
                    f"段落 [{pid.upper()}]：中文全角标点「引号」、『双引号』、破折号——以及英文括号 (parentheses) 与斜杠 / "
                    f"在同一行内连续混排时，<code>TextRun</code> 必须保持 UTF-8 字节偏移、字素簇边界与 IME 所需 UTF-16 索引的无损双向映射；"
                    f"跨行拖选按 <code>Ctrl+C</code> 复制后，应严格按文档逻辑顺序输出规范空白，绝不依赖截图或绘制顺序猜测选区。"
                    f"</p>"
                )
                p_plain = (
                    f"段落 [{pid.upper()}]：中文全角标点「引号」、『双引号』、破折号——以及英文括号 (parentheses) 与斜杠 / "
                    f"在同一行内连续混排时，TextRun 必须保持 UTF-8 字节偏移、字素簇边界与 IME 所需 UTF-16 索引的无损双向映射；"
                    f"跨行拖选按 Ctrl+C 复制后，应严格按文档逻辑顺序输出规范空白，绝不依赖截图或绘制顺序猜测选区。"
                )
            elif local_p == 4:
                p_html = (
                    f'      <p id="{pid}">'
                    f"段落 [{pid.upper()}]：针对「{html.escape(zh_desc)}」子系统，多窗口预算管理器按 "
                    f"<code>Owner / Tab / Resource / Generation</code> 四元组记账，并在超过软预算时依既定优先级触发限量 <code>trim</code>；"
                    f"待占用回落至预算 80% 以下后才恢复上下半屏预取，防止在阈值边缘出现频繁震荡（参考锚点 "
                    f'<a href="#{next_sec}">跳转至下一节 {next_sec}</a>）。'
                    f"</p>"
                )
                p_plain = (
                    f"段落 [{pid.upper()}]：针对「{zh_desc}」子系统，多窗口预算管理器按 "
                    f"Owner / Tab / Resource / Generation 四元组记账，并在超过软预算时依既定优先级触发限量 trim；"
                    f"待占用回落至预算 80% 以下后才恢复上下半屏预取，防止在阈值边缘出现频繁震荡（参考锚点 跳转至下一节 {next_sec}）。"
                )
            elif local_p == 5:
                p_html = (
                    f'      <p id="{pid}">'
                    f"段落 [{pid.upper()}]：当用户把标签从 <code>Active</code> 切出至 <code>Warm</code> 或 <code>Cold</code> 状态时，"
                    f"系统立即清空容量为 1 的待展示场景覆盖槽并释放窗口图集引用，仅保留标签 ID、源内容摘要与语义滚动锚点；"
                    f"若源内容 <code>revision</code> 递增，旧版选区与旧脚本授权令牌同步失效，确保不会发生跨版本串帧。"
                    f"</p>"
                )
                p_plain = (
                    f"段落 [{pid.upper()}]：当用户把标签从 Active 切出至 Warm 或 Cold 状态时，"
                    f"系统立即清空容量为 1 的待展示场景覆盖槽并释放窗口图集引用，仅保留标签 ID、源内容摘要与语义滚动锚点；"
                    f"若源内容 revision 递增，旧版选区与旧脚本授权令牌同步失效，确保不会发生跨版本串帧。"
                )
            else:
                tok = seed_token(rng)
                p_html = (
                    f'      <p id="{pid}">'
                    f"段落 [{pid.upper()}]：安全边界方面，离线语料默认配置 <code>remote = &quot;deny&quot;</code> 与 "
                    f"<code>project_files = &quot;granted_only&quot;</code>，所有相对路径在打开句柄后均须二次校验工作区边界；"
                    f"本节编号 {s_idx + 1:02d} 的合成校验码为 <code>SYN-{tok}</code>，专用于验证静态排版与纯文本逐字复制稳定性。"
                    f"</p>"
                )
                p_plain = (
                    f"段落 [{pid.upper()}]：安全边界方面，离线语料默认配置 remote = \"deny\" 与 "
                    f"project_files = \"granted_only\"，所有相对路径在打开句柄后均须二次校验工作区边界；"
                    f"本节编号 {s_idx + 1:02d} 的合成校验码为 SYN-{tok}，专用于验证静态排版与纯文本逐字复制稳定性。"
                )

            p_plain_clean = collapse_ws(p_plain)
            html_parts.append(p_html)
            plain_blocks.append(p_plain_clean)
            paragraphs_expected.append(
                {
                    "index": p_counter,
                    "id": pid,
                    "section_id": sec_id,
                    "text": p_plain_clean,
                    "utf8_bytes": len(p_plain_clean.encode("utf-8")),
                    "utf16_units": utf16_len(p_plain_clean),
                }
            )

        # Nested list inside every section
        li_main_1 = f"要点 {s_idx + 1}.1：{sym} 阶段核查项（目标无溢出、PushClip/PopClip 严格平衡）。"
        li_sub_1 = f"子项 {s_idx + 1}.1.a：验证 Document 与 Reader 主题切换后文本换行与容器边界稳定。"
        li_sub_2 = f"子项 {s_idx + 1}.1.b：确认离线相对资源不触发远程网络请求或工作区越界读取。"
        li_main_2 = f"要点 {s_idx + 1}.2：跨行选择本节列表与上方段落 p-{p_counter - 1:02d}..p-{p_counter:02d}，按 Ctrl+C 比对纯文本。"
        section_list_texts[sec_id] = [li_main_1, li_sub_1, li_sub_2, li_main_2]

        html_parts.extend(
            [
                f'      <ul class="report-list" id="list-{sec_id}">',
                f"        <li>{html.escape(li_main_1)}",
                "          <ol>",
                f"            <li>{html.escape(li_sub_1)}</li>",
                f"            <li>{html.escape(li_sub_2)}</li>",
                "          </ol>",
                "        </li>",
                f"        <li>{html.escape(li_main_2)}</li>",
                "      </ul>",
                '      <div class="section-footer">',
                f'        <a href="#top">返回顶部目录 (#top)</a>',
                f'        <a href="#{next_sec}">下一章节 (#{next_sec})</a>',
                "      </div>",
                "    </section>",
            ]
        )
        plain_blocks.extend([li_main_1, li_sub_1, li_sub_2, li_main_2, "返回顶部目录 (#top) 下一章节 (#" + next_sec + ")"])

    html_parts.extend(["  </article>", "</body>", "</html>", ""])

    if p_counter != 60:
        raise RuntimeError(f"Expected exactly 60 paragraphs in 01-report, got {p_counter}")

    html_record = writer.write_text("01-report/index.html", "\n".join(html_parts), "page-html")
    plain_full = "\n".join(plain_blocks) + "\n"
    plain_record = writer.write_text("expected/01-report-plaintext.txt", plain_full, "expected")

    p_by_id = {item["id"]: item["text"] for item in paragraphs_expected}

    cross_line_cases = [
        {
            "id": "copy-sec01-p01-p02",
            "description": "跨段拖选：首节加粗中英文基线段落 p-01 至 p-02",
            "start_id": "p-01",
            "end_id": "p-02",
            "expected_text": f"{p_by_id['p-01']}\n{p_by_id['p-02']}",
        },
        {
            "id": "copy-sec01-p03-punctuation",
            "description": "单段多行全角标点与中英混排复制（p-03）",
            "start_id": "p-03",
            "end_id": "p-03",
            "expected_text": p_by_id["p-03"],
        },
        {
            "id": "copy-sec03-p17-p18-and-list",
            "description": "跨段落与嵌套列表拖选（p-18 + list-sec-03）",
            "start_id": "p-18",
            "end_id": "list-sec-03",
            "expected_text": "\n".join([p_by_id["p-18"], *section_list_texts["sec-03"]]),
        },
        {
            "id": "copy-mid-boundary-p30-p31",
            "description": "跨章节边界拖选：sec-05 末段 p-30 跨至 sec-06 标题与 p-31",
            "start_id": "p-30",
            "end_id": "p-31",
            "expected_text": "\n".join(
                [
                    p_by_id["p-30"],
                    *section_list_texts["sec-05"],
                    "返回顶部目录 (#top) 下一章节 (#sec-06)",
                    sections_meta[5][1],
                    f"{sections_meta[5][2]} — 模块路径 {topic_phrases[5][2]}",
                    p_by_id["p-31"],
                ]
            ),
        },
        {
            "id": "copy-tail-p59-p60",
            "description": "文末跨段拖选：p-59 至 p-60",
            "start_id": "p-59",
            "end_id": "p-60",
            "expected_text": f"{p_by_id['p-59']}\n{p_by_id['p-60']}",
        },
    ]
    for case in cross_line_cases:
        case["utf8_bytes"] = len(case["expected_text"].encode("utf-8"))
        case["utf16_units"] = utf16_len(case["expected_text"])

    expected_payload = {
        "page_id": "01-report",
        "entry": "01-report/index.html",
        "plaintext_file": plain_record["path"],
        "plaintext_sha256": plain_record["sha256"],
        "paragraph_count": 60,
        "anchor_count": 10,
        "anchors": [item[0] for item in sections_meta],
        "relative_links": [{"href": h, "label": l} for h, l in sibling_links],
        "cross_line_copy_cases": cross_line_cases,
        "paragraphs": paragraphs_expected,
    }
    expected_record = writer.write_json("expected/01-report-copy.json", expected_payload, "expected")

    return {
        "id": "01-report",
        "index": 1,
        "title": "01 报告",
        "dir": "01-report",
        "entry": "01-report/index.html",
        "static_entry": "01-report/index.html",
        "has_script": False,
        "resources": ["01-report/styles.css"],
        "relative_resources": ["./styles.css"],
        "expected": [expected_record["path"], plain_record["path"]],
        "stats": {
            "html_bytes": html_record["size_bytes"],
            "paragraph_count": 60,
            "anchor_count": 10,
            "section_count": 10,
        },
    }


def seed_token(rng: random.Random) -> str:
    alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789"
    return "".join(rng.choice(alphabet) for _ in range(8))


# ---------------------------------------------------------------------------
# Page 02: 02-table (200 rows x 8 cols, numeric, long headers, horizontal overflow)
# ---------------------------------------------------------------------------

def build_page_02(rng: random.Random, writer: ArtifactWriter) -> dict[str, Any]:
    col_specs = [
        ("col-1", 220, "序号与任务标识 (Row ID / Task Key)"),
        ("col-2", 420, "模块与场景完整路径名称 (Module & Scenario Canonical Identifier)"),
        ("col-3", 320, "私有提交增量采样值 (PrivateUsage Commit Delta, Bytes)"),
        ("col-4", 300, "私有工作集驻留字节 (PrivateWorkingSetSize, MiB)"),
        ("col-5", 280, "温恢复 P95 切换耗时 (Warm Restore P95 Latency, ms)"),
        ("col-6", 280, "冷恢复重建 P95 耗时 (Cold Rebuild P95 Latency, ms)"),
        ("col-7", 360, "纹理缓存与场景预算状态 (GPU Texture & Scene Budget Classification)"),
        ("col-8", 380, "关联离线详情与锚点定位链接 (Offline Relative Detail & Anchor Target)"),
    ]
    total_width = sum(w for _, w, _ in col_specs)

    css = COMMON_THEME_CSS + f"""
.table-shell {{
  padding: 20px 24px 48px;
}}

.table-header {{
  margin-bottom: 16px;
  padding-bottom: 12px;
  border-bottom: 1px solid var(--border);
}}

.table-header h1 {{
  margin: 0 0 8px;
  font-size: 22px;
}}

.notice-bar {{
  background: var(--warn-bg);
  color: var(--warn);
  border: 1px solid var(--border);
  border-radius: 8px;
  padding: 8px 12px;
  font-size: 13px;
  margin-bottom: 16px;
}}

.table-scroll {{
  width: 100%;
  overflow-x: auto;
  border: 1px solid var(--border);
  border-radius: 8px;
  background: var(--bg);
}}

#metrics-table {{
  width: {total_width}px;
  min-width: {total_width}px;
  table-layout: fixed;
  border-collapse: collapse;
  font-size: 13px;
}}

#metrics-table th,
#metrics-table td {{
  border: 1px solid var(--border);
  padding: 8px 10px;
  vertical-align: middle;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}}

#metrics-table thead th {{
  background: var(--surface);
  text-align: left;
  font-weight: 700;
  line-height: 1.4;
}}

#metrics-table tbody tr:nth-child(even) {{
  background: var(--surface);
}}

#metrics-table tfoot td {{
  background: var(--surface-alt);
  font-weight: 700;
}}

.num {{
  text-align: right;
  font-family: var(--font-mono);
  font-variant-numeric: tabular-nums;
}}

.mono {{
  font-family: var(--font-mono);
}}

.status-pill {{
  display: inline-block;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 12px;
  border: 1px solid var(--border);
  background: var(--accent-bg);
  color: var(--accent);
}}

.status-pill--warn {{
  background: var(--warn-bg);
  color: var(--warn);
}}

.row-link {{
  font-weight: 600;
}}
"""
    writer.write_text("02-table/styles.css", css, "page-css")

    modules = [
        "gpui-html-protocol::scene::SceneSnapshot",
        "gpui-html-engine::blitz_adapter::paint_sink",
        "gpui-html-engine::selection::PlainTextExtractor",
        "gpui-html::tabs::WarmColdLifecycleState",
        "gpui-html::budget::MultiWindowLedger",
        "gpui-html::kit::images::WindowAtlasCache",
        "gpui-html::worker::CoalescingDocWorker",
        "gpui-html-script-host::timers::MicrotaskPump",
    ]
    budget_states = [
        ("预算内 / Within Soft Budget", False),
        ("温存回收 / Warm Eviction Triggered", False),
        ("接近 80% 迟滞线 / Near Hysteresis", True),
        ("纹理复用命中 / Atlas Variant Hit", False),
    ]

    html_parts: list[str] = [
        "<!doctype html>",
        '<html lang="zh-CN">',
        "<head>",
        '  <meta charset="utf-8">',
        '  <meta name="viewport" content="width=device-width, initial-scale=1">',
        "  <title>02 表格 — 200 行 × 8 列宽表与横向滚动命中语料</title>",
        '  <link rel="stylesheet" href="./styles.css">',
        "</head>",
        "<body>",
        '  <main class="table-shell" id="top">',
        '    <header class="table-header">',
        "      <h1>GPUI HTML 宽表格与横向滚动链接命中测试（200 行 × 8 列）</h1>",
        '      <div class="notice-bar">说明：本页全部数值均为固定种子生成的合成表格压测样本（非实测报告数据）。表格固定总宽 2560px，在 1920×1080 视口下必然触发横向溢出，用于验证横向滚动后的列位置对齐与第 8 列链接点击命中。</div>',
        "    </header>",
        '    <div class="table-scroll" id="table-scroll-container">',
        '      <table id="metrics-table" data-rows="200" data-cols="8">',
        "        <colgroup>",
    ]

    col_meta: list[dict[str, Any]] = []
    x_cursor = 0
    for cid, cw, cheader in col_specs:
        html_parts.append(f'          <col id="{cid}" style="width: {cw}px;">')
        col_meta.append(
            {
                "id": cid,
                "header": cheader,
                "width_px": cw,
                "x_start_px": x_cursor,
                "x_end_px": x_cursor + cw,
            }
        )
        x_cursor += cw

    html_parts.extend(["        </colgroup>", "        <thead>", "          <tr>"])
    for _, _, cheader in col_specs:
        html_parts.append(f"            <th scope=\"col\">{html.escape(cheader)}</th>")
    html_parts.extend(["          </tr>", "        </thead>", "        <tbody>"])

    rows_expected: list[dict[str, Any]] = []
    sum_commit_bytes = 0
    sum_ws_mib = 0.0
    sum_warm_ms = 0.0
    sum_cold_ms = 0.0

    for row_idx in range(1, 201):
        row_id = f"row-{row_idx:03d}"
        row_code = f"R-{row_idx:03d}"
        mod_name = modules[(row_idx - 1) % len(modules)]
        scenario_suffix = f"case-{((row_idx - 1) // len(modules)) + 1:02d}"
        canonical = f"{mod_name}::{scenario_suffix}"

        commit_bytes = 12_400_000 + rng.randint(0, 68_500_000)
        ws_mib = round((commit_bytes / 1_048_576.0) * rng.uniform(0.72, 0.96), 2)
        warm_ms = round(rng.uniform(14.5, 78.4), 2)
        cold_ms = round(rng.uniform(118.0, 412.5), 2)
        status_label, is_warn = budget_states[rng.randrange(len(budget_states))]

        sum_commit_bytes += commit_bytes
        sum_ws_mib += ws_mib
        sum_warm_ms += warm_ms
        sum_cold_ms += cold_ms

        target_kind = (row_idx - 1) % 5
        if target_kind == 0:
            sec_num = ((row_idx - 1) % 10) + 1
            href = f"../01-report/index.html?row={row_idx:03d}#sec-{sec_num:02d}"
        elif target_kind == 1:
            card_num = ((row_idx - 1) % 40) + 1
            href = f"../03-layout/index.html?row={row_idx:03d}#card-{card_num:02d}"
        elif target_kind == 2:
            img_num = ((row_idx - 1) % 6) + 1
            href = f"../04-images/index.html?row={row_idx:03d}#fig-{img_num:02d}-a"
        elif target_kind == 3:
            line_num = min(1500, row_idx * 7)
            href = f"../05-code/index.html?row={row_idx:03d}#line-{line_num:04d}"
        else:
            href = f"../06-interactive/static.html?row={row_idx:03d}#status"

        link_text = f"查看离线目标 {row_code} →"
        anchor_id = f"row-anchor-{row_idx:03d}"
        link_id = f"row-link-{row_idx:03d}"
        pill_cls = "status-pill status-pill--warn" if is_warn else "status-pill"

        html_parts.extend(
            [
                f'          <tr id="{row_id}" data-row="{row_idx}">',
                f'            <td class="mono"><a id="{anchor_id}" href="#{row_id}">{row_code}</a></td>',
                f'            <td class="mono">{html.escape(canonical)}</td>',
                f'            <td class="num">{commit_bytes:,}</td>',
                f'            <td class="num">{ws_mib:.2f}</td>',
                f'            <td class="num">{warm_ms:.2f}</td>',
                f'            <td class="num">{cold_ms:.2f}</td>',
                f'            <td><span class="{pill_cls}">{html.escape(status_label)}</span></td>',
                f'            <td><a id="{link_id}" class="row-link" href="{html.escape(href)}">{html.escape(link_text)}</a></td>',
                "          </tr>",
            ]
        )

        rows_expected.append(
            {
                "row": row_idx,
                "row_id": row_id,
                "anchor_id": anchor_id,
                "anchor_href": f"#{row_id}",
                "link_id": link_id,
                "link_text": link_text,
                "expected_href": href,
                "commit_bytes": commit_bytes,
                "ws_mib": ws_mib,
                "warm_ms": warm_ms,
                "cold_ms": cold_ms,
            }
        )

    avg_ws_mib = round(sum_ws_mib / 200.0, 2)
    avg_warm_ms = round(sum_warm_ms / 200.0, 2)
    avg_cold_ms = round(sum_cold_ms / 200.0, 2)

    html_parts.extend(
        [
            "        </tbody>",
            "        <tfoot>",
            '          <tr id="table-summary-row">',
            "            <td>合计 / 均值 (200 行)</td>",
            "            <td>全部合成测试样本汇总</td>",
            f'            <td class="num">{sum_commit_bytes:,}</td>',
            f'            <td class="num">{avg_ws_mib:.2f}</td>',
            f'            <td class="num">{avg_warm_ms:.2f}</td>',
            f'            <td class="num">{avg_cold_ms:.2f}</td>',
            "            <td>主题切换尺寸须保持稳定</td>",
            '            <td><a id="summary-top-link" href="#top">回到表头 (#top)</a></td>',
            "          </tr>",
            "        </tfoot>",
            "      </table>",
            "    </div>",
            "  </main>",
            "</body>",
            "</html>",
            "",
        ]
    )

    html_record = writer.write_text("02-table/index.html", "\n".join(html_parts), "page-html")
    expected_payload = {
        "page_id": "02-table",
        "entry": "02-table/index.html",
        "row_count": 200,
        "column_count": 8,
        "table_id": "metrics-table",
        "scroll_container_id": "table-scroll-container",
        "table_width_px": total_width,
        "overflow_guaranteed_at_viewport_width_px": 1920,
        "columns": col_meta,
        "tfoot_summary": {
            "sum_commit_bytes": sum_commit_bytes,
            "avg_ws_mib": avg_ws_mib,
            "avg_warm_ms": avg_warm_ms,
            "avg_cold_ms": avg_cold_ms,
        },
        "theme_stability_assertion": "Switching light/dark --gpui-* color variables must keep table width, row heights, and column x-ranges unchanged.",
        "rows": rows_expected,
    }
    expected_record = writer.write_json("expected/02-table-hits.json", expected_payload, "expected")

    return {
        "id": "02-table",
        "index": 2,
        "title": "02 表格",
        "dir": "02-table",
        "entry": "02-table/index.html",
        "static_entry": "02-table/index.html",
        "has_script": False,
        "resources": ["02-table/styles.css"],
        "relative_resources": ["./styles.css"],
        "expected": [expected_record["path"]],
        "stats": {
            "html_bytes": html_record["size_bytes"],
            "row_count": 200,
            "column_count": 8,
            "table_width_px": total_width,
        },
    }


# ---------------------------------------------------------------------------
# Page 03: 03-layout (40 cards, Flex, Grid, CSS vars, radius, shadow, responsive)
# ---------------------------------------------------------------------------

def build_page_03(rng: random.Random, writer: ArtifactWriter) -> dict[str, Any]:
    css = COMMON_THEME_CSS + """
:root {
  --card-radius: 12px;
  --card-shadow: 0 4px 14px rgba(15, 23, 42, 0.08), 0 1px 3px rgba(15, 23, 42, 0.06);
  --grid-gap: 16px;
  --pill-radius: 999px;
}

.layout-shell {
  padding: 20px 24px 56px;
  max-width: 1680px;
  margin: 0 auto;
}

.high-z-banner {
  position: sticky;
  top: 8px;
  z-index: 9999;
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  padding: 10px 16px;
  margin-bottom: 18px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 10px;
  box-shadow: var(--card-shadow);
}

.banner-title {
  font-weight: 700;
  font-size: 14px;
}

.bp-badges {
  display: flex;
  gap: 8px;
  align-items: center;
}

.bp-chip {
  display: none;
  padding: 3px 10px;
  border-radius: var(--pill-radius);
  font-size: 12px;
  font-weight: 700;
  background: var(--accent-bg);
  color: var(--accent);
  border: 1px solid var(--border);
}

.bp-chip--xs { display: inline-block; }

.hero-flex {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: flex-end;
  gap: 16px;
  margin-bottom: 20px;
}

.hero-flex h1 {
  margin: 0 0 6px;
  font-size: 24px;
}

.hero-sub {
  margin: 0;
  color: var(--muted);
  font-size: 14px;
}

.kpi-strip {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  margin-bottom: 22px;
}

.kpi-tile {
  flex: 1 1 180px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: var(--card-radius);
  padding: 12px 16px;
  box-shadow: var(--card-shadow);
}

.kpi-label {
  font-size: 12px;
  color: var(--muted);
}

.kpi-value {
  font-size: 20px;
  font-weight: 700;
  font-family: var(--font-mono);
}

.responsive-split {
  display: grid;
  grid-template-columns: 1fr;
  gap: var(--grid-gap);
  margin-bottom: 24px;
}

.split-aside {
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: var(--card-radius);
  padding: 16px;
  box-shadow: var(--card-shadow);
}

.split-aside h2 {
  margin: 0 0 10px;
  font-size: 16px;
}

.split-aside ul {
  margin: 0;
  padding-left: 18px;
  font-size: 13px;
}

.split-main {
  min-width: 0;
}

.card-grid {
  display: grid;
  grid-template-columns: repeat(1, minmax(0, 1fr));
  gap: var(--grid-gap);
}

.card {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 12px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: var(--card-radius);
  padding: 16px;
  box-shadow: var(--card-shadow);
}

.card-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
}

.card-id {
  font-family: var(--font-mono);
  font-size: 12px;
  color: var(--muted);
}

.card-pill {
  padding: 2px 9px;
  border-radius: var(--pill-radius);
  font-size: 11px;
  font-weight: 700;
  border: 1px solid var(--border);
  background: var(--bg);
}

.card-pill--ok {
  background: var(--accent-bg);
  color: var(--accent);
}

.card-pill--warn {
  background: var(--warn-bg);
  color: var(--warn);
}

.card h3 {
  margin: 0;
  font-size: 16px;
  line-height: 1.35;
}

.card p {
  margin: 0;
  font-size: 13px;
  color: var(--muted);
}

.meter-track {
  width: 100%;
  height: 8px;
  border-radius: var(--pill-radius);
  background: var(--surface-alt);
  overflow: hidden;
}

.meter-fill {
  height: 100%;
  border-radius: var(--pill-radius);
  background: var(--accent);
}

.card-foot {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--border);
  font-size: 12px;
}

@media (min-width: 640px) {
  .card-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .bp-chip--xs { display: none; }
  .bp-chip--sm { display: inline-block; }
}

@media (min-width: 900px) {
  .responsive-split { grid-template-columns: 260px minmax(0, 1fr); }
}

@media (min-width: 1024px) {
  .card-grid { grid-template-columns: repeat(3, minmax(0, 1fr)); }
  .bp-chip--sm { display: none; }
  .bp-chip--md { display: inline-block; }
}

@media (min-width: 1440px) {
  .card-grid { grid-template-columns: repeat(4, minmax(0, 1fr)); }
  .bp-chip--md { display: none; }
  .bp-chip--lg { display: inline-block; }
}
"""
    writer.write_text("03-layout/styles.css", css, "page-css")

    domains = [
        ("Flex 对齐与弹性伸缩", "Flex Alignment & Wrap"),
        ("Grid 响应式列轨道", "CSS Grid Auto-Flow"),
        ("CSS 变量主题映射", "Custom Properties (--gpui-*)"),
        ("圆角裁剪与阴影层次", "Border Radius & Elevation"),
        ("嵌套容器最小宽度", "min-width: 0 Overflow Guard"),
        ("宿主弹窗层级隔离", "Overlay Z-Index Isolation"),
        ("明暗主题色板切换", "Theme Contrast Stability"),
        ("分隔条拖拽重排", "Pane Splitter Resize"),
    ]

    html_parts: list[str] = [
        "<!doctype html>",
        '<html lang="zh-CN">',
        "<head>",
        '  <meta charset="utf-8">',
        '  <meta name="viewport" content="width=device-width, initial-scale=1">',
        "  <title>03 布局 — 40 张卡片、Flex/Grid、CSS 变量与响应式断点</title>",
        '  <link rel="stylesheet" href="./styles.css">',
        "</head>",
        "<body>",
        '  <main class="layout-shell" id="top">',
        '    <aside class="high-z-banner" id="high-z-banner" data-local-z-index="9999">',
        '      <span class="banner-title">层级遮挡校验条（页内 z-index: 9999 — 宿主弹窗/菜单必须始终压在此条上方）</span>',
        '      <div class="bp-badges" id="breakpoint-indicator">',
        '        <span class="bp-chip bp-chip--xs">当前断点：XS (&lt;640px · 1 列)</span>',
        '        <span class="bp-chip bp-chip--sm">当前断点：SM (640–1023px · 2 列)</span>',
        '        <span class="bp-chip bp-chip--md">当前断点：MD (1024–1439px · 3 列)</span>',
        '        <span class="bp-chip bp-chip--lg">当前断点：LG (≥1440px · 4 列)</span>',
        "      </div>",
        "    </aside>",
        '    <header class="hero-flex">',
        "      <div>",
        "        <h1>GPUI HTML 响应式卡片网格与 CSS 变量布局验收（40 张卡片）</h1>",
        '        <p class="hero-sub">拖动宿主面板分隔条改变逻辑宽度时，应实时在 1 / 2 / 3 / 4 列断点及双栏侧边布局（900px）间切换。</p>',
        "      </div>",
        '      <div><a href="../01-report/index.html#sec-08">查看主题规范说明 →</a></div>',
        "    </header>",
        '    <section class="kpi-strip" aria-label="布局特征概览">',
        '      <div class="kpi-tile"><div class="kpi-label">卡片总数</div><div class="kpi-value">40</div></div>',
        '      <div class="kpi-tile"><div class="kpi-label">响应式网格断点</div><div class="kpi-value">640 / 1024 / 1440px</div></div>',
        '      <div class="kpi-tile"><div class="kpi-label">侧栏分栏断点</div><div class="kpi-value">900px</div></div>',
        '      <div class="kpi-tile"><div class="kpi-label">局部高 z-index 探针</div><div class="kpi-value">9999</div></div>',
        "    </section>",
        '    <div class="responsive-split" id="responsive-split">',
        '      <aside class="split-aside" id="layout-sidebar">',
        "        <h2>响应式断点清单</h2>",
        "        <ul>",
        "          <li><code>&lt; 640px</code>：卡片网格 1 列，侧栏堆叠</li>",
        "          <li><code>640px – 899px</code>：卡片网格 2 列，侧栏堆叠</li>",
        "          <li><code>900px – 1023px</code>：卡片网格 2 列，左侧 260px 分栏</li>",
        "          <li><code>1024px – 1439px</code>：卡片网格 3 列，左侧 260px 分栏</li>",
        "          <li><code>≥ 1440px</code>：卡片网格 4 列，左侧 260px 分栏</li>",
        "        </ul>",
        "      </aside>",
        '      <div class="split-main">',
        '        <section class="card-grid" id="card-grid" data-card-count="40">',
    ]

    cards_expected: list[dict[str, Any]] = []
    for idx in range(1, 41):
        cid = f"card-{idx:02d}"
        zh_title, en_title = domains[(idx - 1) % len(domains)]
        pct = 20 + rng.randint(0, 75)
        is_warn = (idx % 7 == 0)
        status_text = "窄屏关注" if is_warn else "布局正常"
        pill_cls = "card-pill card-pill--warn" if is_warn else "card-pill card-pill--ok"
        sec_target = f"../01-report/index.html#sec-{((idx - 1) % 10) + 1:02d}"
        card_title = f"卡片 #{idx:02d} · {zh_title}"

        html_parts.extend(
            [
                f'          <article class="card" id="{cid}" data-index="{idx}">',
                '            <div class="card-head">',
                f'              <span class="card-id">{cid.upper()}</span>',
                f'              <span class="{pill_cls}">{status_text}</span>',
                "            </div>",
                f"            <h3>{html.escape(card_title)}</h3>",
                f"            <p>{html.escape(en_title)} — 验证 CSS 变量、12px 圆角、柔和盒阴影与弹性容器在面板拖动缩放时的重排一致性（合成占比 {pct}%）。</p>",
                '            <div class="meter-track"><div class="meter-fill" style="width: ' + str(pct) + '%;"></div></div>',
                '            <div class="card-foot">',
                f'              <span>填充占比 {pct}%</span>',
                f'              <a href="{html.escape(sec_target)}">关联章节 →</a>',
                "            </div>",
                "          </article>",
            ]
        )
        cards_expected.append(
            {
                "index": idx,
                "id": cid,
                "title": card_title,
                "meter_percent": pct,
                "link_href": sec_target,
            }
        )

    html_parts.extend(
        [
            "        </section>",
            "      </div>",
            "    </div>",
            "  </main>",
            "</body>",
            "</html>",
            "",
        ]
    )

    html_record = writer.write_text("03-layout/index.html", "\n".join(html_parts), "page-html")
    expected_payload = {
        "page_id": "03-layout",
        "entry": "03-layout/index.html",
        "card_count": 40,
        "grid_id": "card-grid",
        "split_id": "responsive-split",
        "high_z_probe": {
            "element_id": "high-z-banner",
            "css_z_index": 9999,
            "assertion": "Host Kit popups, context menus, and modal backdrops must always render above #high-z-banner and block pointer/keyboard bleed-through.",
        },
        "css_features": [
            "flexbox",
            "css-grid",
            "css-custom-properties",
            "border-radius",
            "box-shadow",
            "media-queries",
            "position-sticky",
        ],
        "responsive_breakpoints": [
            {"viewport_width_px": 480, "expected_grid_columns": 1, "expected_split_mode": "stacked", "active_chip": "bp-chip--xs"},
            {"viewport_width_px": 639, "expected_grid_columns": 1, "expected_split_mode": "stacked", "active_chip": "bp-chip--xs"},
            {"viewport_width_px": 640, "expected_grid_columns": 2, "expected_split_mode": "stacked", "active_chip": "bp-chip--sm"},
            {"viewport_width_px": 899, "expected_grid_columns": 2, "expected_split_mode": "stacked", "active_chip": "bp-chip--sm"},
            {"viewport_width_px": 900, "expected_grid_columns": 2, "expected_split_mode": "side-by-side", "active_chip": "bp-chip--sm"},
            {"viewport_width_px": 1023, "expected_grid_columns": 2, "expected_split_mode": "side-by-side", "active_chip": "bp-chip--sm"},
            {"viewport_width_px": 1024, "expected_grid_columns": 3, "expected_split_mode": "side-by-side", "active_chip": "bp-chip--md"},
            {"viewport_width_px": 1439, "expected_grid_columns": 3, "expected_split_mode": "side-by-side", "active_chip": "bp-chip--md"},
            {"viewport_width_px": 1440, "expected_grid_columns": 4, "expected_split_mode": "side-by-side", "active_chip": "bp-chip--lg"},
            {"viewport_width_px": 1920, "expected_grid_columns": 4, "expected_split_mode": "side-by-side", "active_chip": "bp-chip--lg"},
        ],
        "cards": cards_expected,
    }
    expected_record = writer.write_json("expected/03-layout-breakpoints.json", expected_payload, "expected")

    return {
        "id": "03-layout",
        "index": 3,
        "title": "03 布局",
        "dir": "03-layout",
        "entry": "03-layout/index.html",
        "static_entry": "03-layout/index.html",
        "has_script": False,
        "resources": ["03-layout/styles.css"],
        "relative_resources": ["./styles.css"],
        "expected": [expected_record["path"]],
        "stats": {
            "html_bytes": html_record["size_bytes"],
            "card_count": 40,
            "breakpoint_tiers": 4,
        },
    }


# ---------------------------------------------------------------------------
# Page 04: 04-images (6 unique 1600x900 PNGs repeated once + 1 broken image)
# ---------------------------------------------------------------------------

def build_page_04(seed: int, writer: ArtifactWriter) -> dict[str, Any]:
    css = COMMON_THEME_CSS + """
.images-shell {
  max-width: 1052px;
  margin: 0 auto;
  padding: 24px 28px 64px;
}

.images-header {
  border-bottom: 2px solid var(--border);
  padding-bottom: 14px;
  margin-bottom: 24px;
}

.images-header h1 {
  margin: 0 0 8px;
  font-size: 24px;
}

.images-header p {
  margin: 0;
  color: var(--muted);
  font-size: 14px;
}

.gallery-section {
  margin-bottom: 36px;
}

.gallery-section h2 {
  margin: 0 0 14px;
  font-size: 19px;
}

.img-figure {
  margin: 0 0 28px;
  padding: 16px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 10px;
}

.img-frame {
  width: 962px;
  max-width: 100%;
  height: 542px;
  background: var(--surface-alt);
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
}

.img-frame img {
  display: block;
  width: 960px;
  max-width: 100%;
  height: 540px;
  object-fit: contain;
}

.broken-frame {
  width: 668px;
  max-width: 100%;
  min-height: 360px;
  background: var(--danger-bg);
  border: 2px dashed var(--danger);
  border-radius: 6px;
  padding: 12px;
}

.broken-frame img {
  display: block;
  width: 640px;
  max-width: 100%;
  height: 360px;
}

.img-figure figcaption {
  margin-top: 10px;
  font-size: 13px;
  color: var(--muted);
  display: flex;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}
"""
    writer.write_text("04-images/styles.css", css, "page-css")

    png_items = generate_six_pngs(seed)
    resource_paths = ["04-images/styles.css"]
    relative_resources = ["./styles.css"]
    image_records: list[dict[str, Any]] = []

    for item in png_items:
        if item["pixel_count"] > writer.limits["max_image_pixels"]:
            raise ValueError(
                f"Image '{item['src']}' pixel_count {item['pixel_count']} exceeds max_image_pixels"
            )
        rel_repo_path = f"04-images/{item['src']}"
        rec = writer.write_bytes(rel_repo_path, item["png_bytes"], "page-image")
        resource_paths.append(rec["path"])
        relative_resources.append(item["src"])
        image_records.append(
            {
                "index": item["index"],
                "src": item["src"],
                "repo_path": rec["path"],
                "sha256": rec["sha256"],
                "compressed_bytes": rec["size_bytes"],
                "intrinsic_width": item["width"],
                "intrinsic_height": item["height"],
                "pixel_count": item["pixel_count"],
                "decoded_rgba8_bytes": item["decoded_rgba8_bytes"],
                "display_css_width": 960,
                "display_css_height": 540,
                "occurrences": 2,
                "element_ids": [f"img-{item['index']:02d}-a", f"img-{item['index']:02d}-b"],
                "expected_variant_reuse": True,
                "caption": item["caption"],
            }
        )

    broken_rel_src = "assets/img-broken.png"
    broken_rec = writer.write_bytes(
        f"04-images/{broken_rel_src}", BROKEN_IMAGE_BYTES, "page-image-broken"
    )
    resource_paths.append(broken_rec["path"])
    relative_resources.append(broken_rel_src)
    broken_alt = "破图占位验证：assets/img-broken.png 解码失败，应显示 640×360 占位框与本替代文本"

    html_parts: list[str] = [
        "<!doctype html>",
        '<html lang="zh-CN">',
        "<head>",
        '  <meta charset="utf-8">',
        '  <meta name="viewport" content="width=device-width, initial-scale=1">',
        "  <title>04 图片 — 6 张 1600×900 本地图（各重复 1 次）与破图占位验证</title>",
        '  <link rel="stylesheet" href="./styles.css">',
        "</head>",
        "<body>",
        '  <main class="images-shell" id="top">',
        '    <header class="images-header">',
        "      <h1>GPUI HTML 本地图片复用、内存预算与破图占位验收（04）</h1>",
        "      <p>共包含 6 张互不相同的 1600×900 本地 PNG（单张解码 RGBA8 约 5.49 MiB，6 张唯一解码约 32.96 MiB，高于默认 24 MiB CPU 图片缓存软预算），每张以相同 960×540 CSS 规格展示 2 次以验证变体去重复用，另含 1 张故意损坏的破图以验证占位框与替代文本。</p>",
        "    </header>",
        '    <section class="gallery-section" id="gallery-primary">',
        "      <h2>一、首次展示组（6 张唯一 1600×900 本地图）</h2>",
    ]

    for rec in image_records:
        idx = rec["index"]
        alt_a = f"样本图 {idx:02d}（首次展示）：{rec['caption']}（1600×900）"
        html_parts.extend(
            [
                f'      <figure class="img-figure" id="fig-{idx:02d}-a">',
                '        <div class="img-frame">',
                f'          <img id="img-{idx:02d}-a" src="{rec["src"]}" width="1600" height="900" alt="{html.escape(alt_a)}">',
                "        </div>",
                "        <figcaption>",
                f'          <span>图 {idx:02d}-A：{html.escape(rec["caption"])}</span>',
                f'          <span><code>{rec["src"]}</code> · 1600×900 · 首次引用</span>',
                "        </figcaption>",
                "      </figure>",
            ]
        )

    html_parts.extend(
        [
            "    </section>",
            '    <section class="gallery-section" id="broken-image-section">',
            "      <h2>二、破图占位与替代文本验证（1 张故意损坏的 PNG）</h2>",
            '      <figure class="img-figure" id="fig-broken">',
            '        <div class="broken-frame">',
            f'          <img id="img-broken" src="{broken_rel_src}" width="640" height="360" alt="{html.escape(broken_alt)}">',
            "        </div>",
            "        <figcaption>",
            "          <span>破图探针：故意无效字节流，严禁崩溃，须展示占位框、固有 640×360 尺寸及完整替代文本。</span>",
            f'          <span><code>{broken_rel_src}</code> · intentional decode failure</span>',
            "        </figcaption>",
            "      </figure>",
            "    </section>",
            '    <section class="gallery-section" id="gallery-repeat">',
            "      <h2>三、重复引用组（相同 6 张本图 · 同 960×540 规格变体复用）</h2>",
        ]
    )

    for rec in image_records:
        idx = rec["index"]
        alt_b = f"样本图 {idx:02d}（重复复用展示）：{rec['caption']}（1600×900）"
        html_parts.extend(
            [
                f'      <figure class="img-figure" id="fig-{idx:02d}-b">',
                '        <div class="img-frame">',
                f'          <img id="img-{idx:02d}-b" src="{rec["src"]}" width="1600" height="900" alt="{html.escape(alt_b)}">',
                "        </div>",
                "        <figcaption>",
                f'          <span>图 {idx:02d}-B（重复引用）：{html.escape(rec["caption"])}</span>',
                f'          <span><code>{rec["src"]}</code> · 1600×900 · 应命中同规格解码/纹理缓存</span>',
                "        </figcaption>",
                "      </figure>",
            ]
        )

    html_parts.extend(["    </section>", "  </main>", "</body>", "</html>", ""])

    html_record = writer.write_text("04-images/index.html", "\n".join(html_parts), "page-html")

    total_unique_rgba8 = sum(r["decoded_rgba8_bytes"] for r in image_records)
    expected_payload = {
        "page_id": "04-images",
        "entry": "04-images/index.html",
        "unique_valid_images": 6,
        "total_valid_img_elements": 12,
        "broken_img_elements": 1,
        "total_img_elements": 13,
        "budget_math": {
            "single_image_rgba8_bytes": 1600 * 900 * 4,
            "total_unique_full_rgba8_bytes": total_unique_rgba8,
            "naive_duplicated_full_rgba8_bytes": total_unique_rgba8 * 2,
            "default_cpu_images_budget_bytes": 24 * 1024 * 1024,
            "default_gpu_budget_bytes": 32 * 1024 * 1024,
            "note": "Six unique 1600x900 RGBA8 frames total 32.96 MiB > 24 MiB soft CPU image budget, exercising LRU eviction and same-spec variant deduplication during 60s scroll.",
        },
        "images": image_records,
        "broken_image": {
            "element_id": "img-broken",
            "figure_id": "fig-broken",
            "src": broken_rel_src,
            "repo_path": broken_rec["path"],
            "sha256": broken_rec["sha256"],
            "size_bytes": broken_rec["size_bytes"],
            "intentional_decode_failure": True,
            "expected_placeholder_width": 640,
            "expected_placeholder_height": 360,
            "expected_alt": broken_alt,
        },
    }
    expected_record = writer.write_json("expected/04-images-assets.json", expected_payload, "expected")

    return {
        "id": "04-images",
        "index": 4,
        "title": "04 图片",
        "dir": "04-images",
        "entry": "04-images/index.html",
        "static_entry": "04-images/index.html",
        "has_script": False,
        "resources": resource_paths,
        "relative_resources": relative_resources,
        "expected": [expected_record["path"]],
        "stats": {
            "html_bytes": html_record["size_bytes"],
            "unique_valid_images": 6,
            "valid_img_occurrences": 12,
            "broken_img_occurrences": 1,
        },
    }


# ---------------------------------------------------------------------------
# Page 05: 05-code (1,500 lines, long lines, Chinese comments, Emoji, graphemes)
# ---------------------------------------------------------------------------

def build_page_05(rng: random.Random, writer: ArtifactWriter) -> dict[str, Any]:
    css = COMMON_THEME_CSS + """
.code-shell {
  padding: 20px 24px 56px;
}

.code-header {
  border-bottom: 1px solid var(--border);
  padding-bottom: 14px;
  margin-bottom: 16px;
}

.code-header h1 {
  margin: 0 0 8px;
  font-size: 22px;
}

.jump-bar {
  display: flex;
  flex-wrap: wrap;
  gap: 10px;
  font-size: 13px;
  margin-top: 10px;
}

.typography-sample {
  margin-top: 10px;
  padding: 8px 12px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 8px;
  font-size: 13px;
}

.code-surface {
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 16px 20px;
  overflow-x: auto;
}

#code-block {
  margin: 0;
  font-family: var(--font-mono);
  font-size: 13px;
  line-height: 1.55;
  white-space: pre;
  tab-size: 4;
}

.kw { color: var(--link); font-weight: 700; }
.cm { color: var(--muted); font-style: italic; }
.str { color: var(--accent); }
.num { color: var(--warn); }
"""
    writer.write_text("05-code/styles.css", css, "page-css")

    # Build exactly 1,500 raw plain-text lines plus matching lightly-highlighted HTML spans.
    # Keeping syntax spans minimal (~1-2 per line) keeps total DOM nodes ~4,000 (well under 50,000 limit).
    raw_lines: list[str] = []
    html_lines: list[str] = []

    def add_line(plain_text: str, rendered_inner: str | None = None) -> None:
        line_no = len(raw_lines) + 1
        lid = f"line-{line_no:04d}"
        raw_lines.append(plain_text)
        inner = rendered_inner if rendered_inner is not None else html.escape(plain_text)
        html_lines.append(f'<span class="cl" id="{lid}" data-line="{line_no:04d}">{inner}</span>')

    def add_comment(text: str) -> None:
        add_line(text, f'<span class="cm">{html.escape(text)}</span>')

    def add_kw_line(kw: str, rest: str) -> None:
        plain = f"{kw}{rest}"
        add_line(plain, f'<span class="kw">{html.escape(kw)}</span>{html.escape(rest)}')

    # Lines 1..15: File header & Unicode/Emoji/Grapheme/BiDi probe declarations
    add_comment("// [L0001] gpui-html 离线长代码压测语料（共 1,500 行，含中文注释、超长行、Emoji、组合字素与 BiDi 样例）")
    add_comment("// 特性覆盖：简体中文、全角标点「」『』——、连字序列 -> => :: != <= >=、粗斜体与等宽字体对齐。")
    add_kw_line("use", " std::collections::BTreeMap;")
    add_kw_line("use", " std::sync::Arc;")
    add_line("")
    add_comment("// 组合字素 (NFD Combining Graphemes): Cafe\u0301, na\u0308i\u0308ve, re\u0301sume\u0301, e\u0301\u0323, n\u0303, a\u030a, o\u0308")
    add_comment("// Emoji 与 ZWJ 序列: 🚀 🧪 ⚡ 🔍 📌 👍🏽 👩🏻‍💻 👨‍👩‍👧‍👦 👩‍🚀 🇨🇳 ⚠️ ❤️")
    add_comment("// BiDi 双向文本注释: مرحبا بالعالم / שלום עולם — UTF-8 ↔ 字素簇 ↔ UTF-16 无损映射")
    add_kw_line("pub const", ' CORPUS_TAG: &str = "gpui-html-05-code-1500-lines";')
    add_kw_line("pub const", " WARM_TTL_MS: u64 = 15_000; // 温存淘汰阈值：默认 15 秒")
    add_kw_line("pub const", " MAX_PENDING_SCENES: usize = 1;")
    add_kw_line("pub const", " MAX_HTML_BYTES: usize = 2 * 1024 * 1024;")
    add_line("")
    add_kw_line("pub struct", " SceneSnapshot { pub revision: u64, pub visible_ops: usize, pub label: String }")
    add_line("")

    # Generate structured deterministic blocks up to line 1500
    module_names = [
        "protocol_stamp",
        "scene_builder",
        "text_selection",
        "in_page_search",
        "warm_cold_tabs",
        "budget_ledger",
        "window_atlas",
        "dpi_transform",
        "resource_guard",
        "script_ipc_frame",
    ]
    special_comments = [
        "// 组合字素检查：Cafe\u0301 与 na\u0308i\u0308ve 在光标移动和跨行复制时不可拆分基字符与附加音标。",
        "// Emoji 簇检查：家族序列 👨‍👩‍👧‍👦、肤色修饰 👩🏻‍💻 与火箭 🚀 必须映射到正确的 UTF-16 代理对偏移。",
        "// 温存淘汰阈值检查：超过 warm_ttl_ms 后从 Warm 降级为 Cold，仅保留语义滚动锚点。",
        "// 双向文字检查：BiDi 标记 مرحبا بالعالم / שלום עולם 与等宽运算符 -> => :: != <= >= 共存。",
        "// 零全视口回读断言：full_viewport_readbacks == 0，仅提取可见区与上下半屏预取 SceneSnapshot。",
    ]

    block_idx = 0
    while len(raw_lines) < 1494:
        cur = len(raw_lines) + 1
        # Reserve exact known anchor block around line 740..746 for deterministic search/copy assertions
        if cur == 740:
            add_comment("// === [L0740] 精确定位测试区块（查找与冷热恢复锚点） ===")
            add_comment("// 关键注释：温存淘汰阈值与跨行复制校验，含 Emoji 🚀 👨‍👩‍👧‍👦 与组合字素 Cafe\u0301 e\u0301\u0323。")
            add_kw_line("pub const", ' NEEDLE_UNIQUE_ANCHOR_0742: &str = "NEEDLE_UNIQUE_ANCHOR_0742::SceneSnapshot::OK";')
            long_743 = (
                'pub fn verify_long_line_clipping_and_horizontal_scroll_0743(scene: &SceneSnapshot) -> &'
                "static str { "
                '"LONG_LINE_PROBE_0743::'
                + "segment_width_verification_1920x1080_3840x2160_" * 4
                + '中文长行不换行横向滚动边界检查_Cafe\u0301_🚀" }'
            )
            add_line(long_743)
            add_comment("// 双向混排与全角标点：「左引号」『内层』—— مرحبا بالعالم / שלום עולם (UTF-16 surrogate check 👍🏽)")
            add_line('pub fn anchor_target_0745() -> usize { 745 } // 冷热切换后恢复到 #line-0742 / #line-0745')
            add_line("")
            continue

        # Reserve exact known Emoji + combining grapheme copy block at lines 120..126
        if cur == 120:
            add_comment("// === [L0120] Emoji 与组合字素跨行复制基准块 ===")
            add_line('let grapheme_nfd = "Cafe\u0301 / na\u0308i\u0308ve / re\u0301sume\u0301 / e\u0301\u0323"; // 组合音标不可拆裂')
            add_line('let emoji_zwj = "🚀 🧪 👩🏻‍💻 👨‍👩‍👧‍👦 🇨🇳 ⚠️ ❤️"; // UTF-16 代理对与 ZWJ 序列')
            add_line('let cjk_punct = "简体中文标点：，。；：「」『』（）——……与 ASCII -> => :: != <= >=";')
            add_line('let bidi_note = "BiDi: مرحبا بالعالم | שלום עולם | 逻辑序复制验证";')
            add_line("let snapshot = SceneSnapshot { revision: 125, visible_ops: 64, label: grapheme_nfd.to_string() };")
            add_line("")
            continue

        # Reserve BiDi + NFD block at lines 1100..1105
        if cur == 1100:
            add_comment("// === [L1100] BiDi 与多组合音标高行号恢复区块 ===")
            add_line('let multi_comb = "Z\u0304\u0327 + a\u030a + n\u0303 + o\u0308 + Cafe\u0301";')
            add_line('let bidi_mix = "前缀 مرحبا بالعالم 中段 שלום עולם 后缀 🚀";')
            add_line("let warm_policy_ms: u64 = 15_000; // 温存淘汰阈值核对点 #line-1103")
            add_line("let cold_restore_line: usize = 1104; // 冷存重建滚动锚点目标")
            add_line("")
            continue

        mod = module_names[block_idx % len(module_names)]
        fn_id = block_idx + 1
        budget_kb = 128 + rng.randint(16, 1024)
        ops_count = 16 + rng.randint(4, 240)
        comment = special_comments[block_idx % len(special_comments)]

        # Ensure a 9-line block never overshoots reserved 1-based line numbers (120, 740, 1100, 1495).
        target_len = min(
            [r - 1 for r in (120, 740, 1100, 1495) if (r - 1) > len(raw_lines)]
        )
        remaining = target_len - len(raw_lines)
        if remaining < 9:
            while len(raw_lines) < target_len:
                ln = len(raw_lines) + 1
                add_comment(f"// [L{ln:04d}] 补齐对齐行：{mod} 缓冲区校验 token={seed_token(rng)}")
            continue

        add_comment(f"// --- Block {fn_id:03d} ({mod}) at line {cur:04d} ---")
        add_comment(comment)
        add_kw_line("pub fn", f" process_{mod}_{fn_id:03d}(snapshot: &SceneSnapshot, zoom: f32) -> Result<usize, &'static str> {{")
        add_line(f"    let estimated_kib: usize = {budget_kb}; // 模块估算字节（合成样本）")
        if fn_id % 3 == 0:
            # Deliberately long line (>190 chars) for horizontal scrolling verification
            long_line = (
                f'    let long_diag = format!("module={mod}::block_{fn_id:03d}::'
                + f"rev={{}}::ops={{}}::zoom={{:.2}}::trace_payload_"
                + "_".join(f"seg{k:02d}_{seed_token(rng)}" for k in range(1, 9))
                + '::中文长行横向溢出检验", snapshot.revision, snapshot.visible_ops, zoom);'
            )
            add_line(long_line)
        else:
            add_line(f'    let tag = "{mod}_{fn_id:03d}_SceneSnapshot_Cafe\u0301";')
        add_line(f"    if snapshot.visible_ops > {ops_count} && zoom >= 0.5 && zoom <= 3.0 {{")
        add_line("        Ok(estimated_kib.saturating_add(snapshot.visible_ops))")
        add_line("    } else { Ok(estimated_kib) }")
        add_line("}")
        block_idx += 1

    # Tail lines: lines 1495..1500 (exact 6 lines appended after len(raw_lines) == 1494)
    while len(raw_lines) < 1494:
        ln = len(raw_lines) + 1
        add_comment(f"// [L{ln:04d}] 尾部填充检查行：滚动锚点与缩放回归校验 token={seed_token(rng)}")

    add_comment("// === [L1495..L1500] 文件尾部跨行复制与底端恢复锚点 ===")
    add_kw_line("pub fn", " tail_anchor_1496() -> &'static str { \"尾端锚点_1496_🚀_Cafe\u0301\" }")
    add_line("pub fn tail_scene_check_1497(s: &SceneSnapshot) -> bool { s.visible_ops > 0 }")
    add_comment("// 末段检查：确认 1,500 行代码无截断、缩放与冷热切换可精准回到 #line-1495..#line-1500。")
    add_line('pub const FINAL_LINE_MARKER_1499: &str = "END_OF_1500_LINE_CODE_FIXTURE";')
    add_comment("// [L1500] EOF — gpui-html 05-code synthetic 1,500-line fixture complete. 🏁")

    if len(raw_lines) != 1500:
        raise RuntimeError(f"Expected exactly 1500 lines in 05-code, got {len(raw_lines)}")

    html_doc = "\n".join(
        [
            "<!doctype html>",
            '<html lang="zh-CN">',
            "<head>",
            '  <meta charset="utf-8">',
            '  <meta name="viewport" content="width=device-width, initial-scale=1">',
            "  <title>05 代码 — 1,500 行代码、长行、中文注释、Emoji 与组合字素</title>",
            '  <link rel="stylesheet" href="./styles.css">',
            "</head>",
            "<body>",
            '  <main class="code-shell" id="top">',
            '    <header class="code-header" id="code-header">',
            "      <h1>GPUI HTML 长代码排版、查找、跨行复制与冷热行恢复验收（1,500 行）</h1>",
            '      <div class="typography-sample">',
            "        <strong>粗体中文与 English 基线</strong> · <em>斜体 Italic</em> · "
            "组合字素 <code>Cafe\u0301 / na\u0308i\u0308ve / e\u0301\u0323</code> · "
            "Emoji <code>🚀 👩🏻‍💻 👨‍👩‍👧‍👦 🇨🇳</code> · "
            "BiDi <code>مرحبا بالعالم / שלום עולם</code>",
            "      </div>",
            '      <nav class="jump-bar" aria-label="关键行锚点跳转">',
            '        <a href="#line-0001">第 1 行</a>',
            '        <a href="#line-0120">第 120 行 (Emoji/字素)</a>',
            '        <a href="#line-0250">第 250 行</a>',
            '        <a href="#line-0500">第 500 行</a>',
            '        <a href="#line-0742">第 742 行 (唯一查找锚点)</a>',
            '        <a href="#line-1100">第 1100 行 (BiDi/组合音标)</a>',
            '        <a href="#line-1250">第 1250 行</a>',
            '        <a href="#line-1500">第 1500 行 (文末)</a>',
            "      </nav>",
            "    </header>",
            '    <section class="code-surface" id="code-scroll-surface">',
            '      <pre id="code-block" data-line-count="1500">' + "\n".join(html_lines) + "</pre>",
            "    </section>",
            "  </main>",
            "</body>",
            "</html>",
            "",
        ]
    )

    html_record = writer.write_text("05-code/index.html", html_doc, "page-html")

    # Compute exact search cases directly from raw_lines
    search_needles = [
        ("unique-anchor", "NEEDLE_UNIQUE_ANCHOR_0742"),
        ("type-symbol", "SceneSnapshot"),
        ("chinese-phrase", "温存淘汰阈值"),
        ("emoji-rocket", "🚀"),
        ("emoji-zwj-family", "👨‍👩‍👧‍👦"),
        ("combining-cafe", "Cafe\u0301"),
        ("bidi-arabic", "مرحبا بالعالم"),
    ]
    search_cases: list[dict[str, Any]] = []
    for cid, needle in search_needles:
        matches: list[dict[str, Any]] = []
        total_occurrences = 0
        for idx, line in enumerate(raw_lines, start=1):
            start_pos = 0
            while True:
                found = line.find(needle, start_pos)
                if found == -1:
                    break
                prefix = line[:found]
                total_occurrences += 1
                if len(matches) < 25:
                    matches.append(
                        {
                            "line": idx,
                            "element_id": f"line-{idx:04d}",
                            "char_col": found,
                            "utf8_byte_col": len(prefix.encode("utf-8")),
                            "utf16_unit_col": utf16_len(prefix),
                        }
                    )
                start_pos = found + len(needle)
        if total_occurrences == 0:
            raise RuntimeError(f"Search needle '{needle}' did not occur in 05-code")
        search_cases.append(
            {
                "id": cid,
                "needle": needle,
                "expected_total_matches": total_occurrences,
                "first_matches": matches,
            }
        )

    def build_copy_span(span_id: str, desc: str, start_line: int, end_line: int) -> dict[str, Any]:
        joined = "\n".join(raw_lines[start_line - 1 : end_line])
        return {
            "id": span_id,
            "description": desc,
            "start_line": start_line,
            "end_line": end_line,
            "start_id": f"line-{start_line:04d}",
            "end_id": f"line-{end_line:04d}",
            "expected_text": joined,
            "utf8_bytes": len(joined.encode("utf-8")),
            "utf16_units": utf16_len(joined),
            "unicode_scalars": len(joined),
        }

    cross_line_copy_cases = [
        build_copy_span("code-copy-header", "文件头与中文/Unicode 声明（第 1–8 行）", 1, 8),
        build_copy_span("code-copy-emoji-grapheme", "Emoji ZWJ、组合字素与 BiDi 基准块（第 120–125 行）", 120, 125),
        build_copy_span("code-copy-needle-longline", "唯一查找锚点与超长行跨行复制（第 740–745 行）", 740, 745),
        build_copy_span("code-copy-bidi-highline", "高行号 BiDi 与多组合音标区块（第 1100–1104 行）", 1100, 1104),
        build_copy_span("code-copy-tail", "文件尾部 1,495–1,500 行跨行复制", 1495, 1500),
    ]

    # Exact UTF-8 / UTF-16 offset probe for line 122 (Emoji ZWJ + skin tone)
    probe_line_122 = raw_lines[121]
    utf_mapping_probes: list[dict[str, Any]] = []
    for token in ("🚀", "👩🏻‍💻", "👨‍👩‍👧‍👦", "🇨🇳", "⚠️", "❤️"):
        pos = probe_line_122.index(token)
        prefix = probe_line_122[:pos]
        utf_mapping_probes.append(
            {
                "line": 122,
                "element_id": "line-0122",
                "token": token,
                "scalar_start": pos,
                "scalar_len": len(token),
                "utf8_byte_start": len(prefix.encode("utf-8")),
                "utf8_byte_len": len(token.encode("utf-8")),
                "utf16_unit_start": utf16_len(prefix),
                "utf16_unit_len": utf16_len(token),
            }
        )

    long_lines = [i + 1 for i, ln in enumerate(raw_lines) if len(ln) >= 160]
    max_len = max(len(ln) for ln in raw_lines)

    expected_payload = {
        "page_id": "05-code",
        "entry": "05-code/index.html",
        "line_count": 1500,
        "long_line_threshold_chars": 160,
        "long_line_count": len(long_lines),
        "sample_long_lines": long_lines[:20],
        "max_line_chars": max_len,
        "scroll_restore_targets": [
            {"line": 250, "element_id": "line-0250"},
            {"line": 742, "element_id": "line-0742"},
            {"line": 1104, "element_id": "line-1104"},
            {"line": 1495, "element_id": "line-1495"},
        ],
        "search_cases": search_cases,
        "cross_line_copy_cases": cross_line_copy_cases,
        "utf8_utf16_mapping_probes": utf_mapping_probes,
    }
    expected_record = writer.write_json("expected/05-code-search-copy.json", expected_payload, "expected")

    return {
        "id": "05-code",
        "index": 5,
        "title": "05 代码",
        "dir": "05-code",
        "entry": "05-code/index.html",
        "static_entry": "05-code/index.html",
        "has_script": False,
        "resources": ["05-code/styles.css"],
        "relative_resources": ["./styles.css"],
        "expected": [expected_record["path"]],
        "stats": {
            "html_bytes": html_record["size_bytes"],
            "line_count": 1500,
            "long_line_count": len(long_lines),
            "max_line_chars": max_len,
        },
    }


# ---------------------------------------------------------------------------
# Page 06: 06-interactive (index.html verbatim smoke + benchmark.html + static.html)
# ---------------------------------------------------------------------------

def build_page_06(writer: ArtifactWriter) -> dict[str, Any]:
    css = COMMON_THEME_CSS + """
.interactive-shell {
  max-width: 820px;
  margin: 0 auto;
  padding: 24px 28px 56px;
  display: grid;
  gap: 18px;
}

.panel-card {
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 16px 20px;
  display: grid;
  gap: 12px;
}

.panel-card h1 {
  margin: 0;
  font-size: 22px;
}

.panel-card h2 {
  margin: 0;
  font-size: 16px;
}

.status-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}

#status {
  margin: 0;
  padding: 4px 12px;
  border-radius: 999px;
  background: var(--surface-alt);
  border: 1px solid var(--border);
  font-weight: 700;
}

#status.active-mode {
  background: var(--accent-bg);
  color: var(--accent);
}

.control-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 12px;
}

button {
  font-family: var(--font-sans);
  font-size: 14px;
  padding: 7px 14px;
  border-radius: 8px;
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--fg);
  cursor: pointer;
}

input[type="text"] {
  font-family: var(--font-sans);
  font-size: 14px;
  padding: 7px 10px;
  min-width: 280px;
  border-radius: 8px;
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--fg);
}

.metric-value {
  font-family: var(--font-mono);
  font-size: 18px;
  padding: 2px 10px;
  border-radius: 6px;
  background: var(--bg);
  border: 1px solid var(--border);
}

.changed {
  color: #147a52;
  font-weight: 700;
}

.details-panel {
  padding: 12px 14px;
  border-radius: 8px;
  background: var(--bg);
  border: 1px solid var(--border);
  font-size: 13px;
}

.is-hidden {
  display: none;
}

.log-list {
  margin: 0;
  padding-left: 20px;
  font-family: var(--font-mono);
  font-size: 12px;
  color: var(--muted);
}

.hint-text {
  margin: 0;
  font-size: 13px;
  color: var(--muted);
}
"""
    writer.write_text("06-interactive/styles.css", css, "page-css")

    # 1) Minimal smoke test: STRICTLY VERBATIM from docs/verification/windows-benchmark.md
    smoke_rec = writer.write_text("06-interactive/index.html", SMOKE_INTERACTIVE_HTML, "page-html")

    # Shared body markup for benchmark.html and static.html (zero inline event handlers)
    def render_full_interactive_body(subtitle: str, initial_status: str, mode_note: str) -> str:
        return f"""  <main class="interactive-shell" id="interactive-root">
    <section class="panel-card">
      <div class="status-row">
        <h1>{html.escape(subtitle)}</h1>
        <p id="status">{html.escape(initial_status)}</p>
      </div>
      <p class="hint-text">{html.escape(mode_note)}</p>
    </section>

    <section class="panel-card" aria-label="计数器测试">
      <h2>1. 计数器与样式切换（沿用 #inc / #n / #status）</h2>
      <div class="control-row">
        <button id="inc" type="button">增加一次</button>
        <button id="reset" type="button">重置交互状态</button>
        <span>当前计数：</span>
        <span id="n" class="metric-value">0</span>
      </div>
    </section>

    <section class="panel-card" aria-label="中文文本输入测试">
      <h2>2. 文本框输入与回显（input#name）</h2>
      <div class="control-row">
        <label for="name">备注输入：</label>
        <input id="name" type="text" value="" placeholder="输入中文或标签备注，例如：窗口验收测试">
        <span id="name-mirror" class="hint-text">未输入</span>
      </div>
    </section>

    <section class="panel-card" aria-label="显示隐藏切换测试">
      <h2>3. 显示 / 隐藏详情按钮</h2>
      <div class="control-row">
        <button id="toggle-details" type="button" aria-expanded="false">显示详情面板</button>
        <span id="details-state" class="hint-text">已折叠</span>
      </div>
      <div id="details-panel" class="details-panel is-hidden">
        <p>本详情区由最小 DOM 子集的 <code>classList.toggle</code> 与 <code>setAttribute</code> 控制显隐，不使用 <code>innerHTML</code> 或外部脚本。</p>
      </div>
    </section>

    <section class="panel-card" aria-label="Promise 微任务测试">
      <h2>4. Promise 微任务队列校验</h2>
      <div class="control-row">
        <button id="trigger-promise" type="button">触发 Promise 微任务</button>
        <span>完成次数：</span>
        <span id="promise-count" class="metric-value">0</span>
      </div>
      <p id="promise-status" class="hint-text">尚未触发 Promise</p>
    </section>

    <section class="panel-card" aria-label="受控定时器测试">
      <h2>5. 定时器调度与后台暂停 / 停止归零（setTimeout / clearTimeout）</h2>
      <div class="control-row">
        <button id="timer-toggle" type="button">启动定时器</button>
        <button id="timer-once" type="button">单次延时 (120ms)</button>
        <span>定时器状态：</span>
        <span id="timer-state" class="metric-value">已停止</span>
        <span>跳动计数：</span>
        <span id="timer-ticks" class="metric-value">0</span>
      </div>
    </section>

    <section class="panel-card" aria-label="有界事件日志">
      <h2>6. 最小 DOM 节点增删日志（最多保留 8 条）</h2>
      <ul id="event-log" class="log-list">
        <li id="log-initial">等待用户交互（静态模式不产生脚本日志）</li>
      </ul>
    </section>
  </main>"""

    # Inline classic script strictly adhering to docs/design/quickjs-interactive.md minimal DOM subset:
    # - Uses ONLY: document.getElementById, createElement, appendChild, remove, textContent,
    #   classList (add/remove/toggle/contains), setAttribute, value, addEventListener,
    #   Promise.resolve().then(), setTimeout, clearTimeout.
    # - Zero innerHTML, zero setInterval, zero fetch/XHR, zero external imports.
    benchmark_script = """  <script>
    (function () {
      const statusNode = document.getElementById("status");
      const incBtn = document.getElementById("inc");
      const resetBtn = document.getElementById("reset");
      const countNode = document.getElementById("n");
      const nameInput = document.getElementById("name");
      const nameMirror = document.getElementById("name-mirror");
      const toggleDetailsBtn = document.getElementById("toggle-details");
      const detailsState = document.getElementById("details-state");
      const detailsPanel = document.getElementById("details-panel");
      const promiseBtn = document.getElementById("trigger-promise");
      const promiseCountNode = document.getElementById("promise-count");
      const promiseStatusNode = document.getElementById("promise-status");
      const timerToggleBtn = document.getElementById("timer-toggle");
      const timerOnceBtn = document.getElementById("timer-once");
      const timerStateNode = document.getElementById("timer-state");
      const timerTicksNode = document.getElementById("timer-ticks");
      const eventLog = document.getElementById("event-log");
      const initialLogItem = document.getElementById("log-initial");

      let count = 0;
      let promiseCount = 0;
      let timerTicks = 0;
      let timerRunning = false;
      let loopTimerId = null;
      let onceTimerId = null;
      let initialLogRemoved = false;
      const logNodes = [];

      function appendLog(message) {
        if (!initialLogRemoved && initialLogItem) {
          initialLogItem.remove();
          initialLogRemoved = true;
        }
        const item = document.createElement("li");
        item.textContent = message;
        eventLog.appendChild(item);
        logNodes.push(item);
        while (logNodes.length > 8) {
          const oldest = logNodes.shift();
          oldest.remove();
        }
      }

      function stopLoopTimer() {
        timerRunning = false;
        if (loopTimerId !== null) {
          clearTimeout(loopTimerId);
          loopTimerId = null;
        }
        timerToggleBtn.textContent = "启动定时器";
        timerStateNode.textContent = "已停止";
        timerStateNode.classList.remove("changed");
      }

      function scheduleNextTick() {
        if (!timerRunning) {
          return;
        }
        loopTimerId = setTimeout(() => {
          loopTimerId = null;
          if (!timerRunning) {
            return;
          }
          timerTicks += 1;
          timerTicksNode.textContent = String(timerTicks);
          timerTicksNode.classList.add("changed");
          appendLog("timer:tick #" + String(timerTicks));
          scheduleNextTick();
        }, 250);
      }

      statusNode.textContent = "交互已启用";
      statusNode.classList.add("active-mode");
      appendLog("init:交互已启用");

      incBtn.addEventListener("click", () => {
        count += 1;
        countNode.textContent = String(count);
        countNode.classList.add("changed");
        appendLog("click:#inc -> " + String(count));
      });

      function syncNameMirror() {
        const val = nameInput.value;
        if (val.length === 0) {
          nameMirror.textContent = "未输入";
          nameMirror.classList.remove("changed");
        } else {
          nameMirror.textContent = "当前输入：" + val + "（字符数 " + String(val.length) + "）";
          nameMirror.classList.add("changed");
        }
      }

      nameInput.addEventListener("input", () => {
        syncNameMirror();
        appendLog("input:#name len=" + String(nameInput.value.length));
      });

      nameInput.addEventListener("change", () => {
        syncNameMirror();
        appendLog("change:#name");
      });

      toggleDetailsBtn.addEventListener("click", () => {
        const hidden = detailsPanel.classList.toggle("is-hidden");
        if (hidden) {
          toggleDetailsBtn.textContent = "显示详情面板";
          toggleDetailsBtn.setAttribute("aria-expanded", "false");
          detailsState.textContent = "已折叠";
          detailsState.classList.remove("changed");
          appendLog("toggle:#details-panel -> hidden");
        } else {
          toggleDetailsBtn.textContent = "隐藏详情面板";
          toggleDetailsBtn.setAttribute("aria-expanded", "true");
          detailsState.textContent = "已展开";
          detailsState.classList.add("changed");
          appendLog("toggle:#details-panel -> visible");
        }
      });

      promiseBtn.addEventListener("click", () => {
        const seq = promiseCount + 1;
        promiseStatusNode.textContent = "Promise #" + String(seq) + " 排队中...";
        Promise.resolve(seq)
          .then((stepOne) => stepOne * 10 + 1)
          .then((checksum) => {
            promiseCount = seq;
            promiseCountNode.textContent = String(promiseCount);
            promiseCountNode.classList.add("changed");
            promiseStatusNode.textContent =
              "Promise #" + String(promiseCount) + " 已完成（校验=" + String(checksum) + "）";
            promiseStatusNode.classList.add("changed");
            appendLog("promise:#" + String(promiseCount) + " ok=" + String(checksum));
          });
      });

      timerToggleBtn.addEventListener("click", () => {
        if (timerRunning) {
          stopLoopTimer();
          appendLog("timer:stopped");
        } else {
          timerRunning = true;
          timerToggleBtn.textContent = "停止定时器";
          timerStateNode.textContent = "运行中";
          timerStateNode.classList.add("changed");
          appendLog("timer:started");
          scheduleNextTick();
        }
      });

      timerOnceBtn.addEventListener("click", () => {
        if (onceTimerId !== null) {
          clearTimeout(onceTimerId);
        }
        timerStateNode.textContent = "单次等待中";
        onceTimerId = setTimeout(() => {
          onceTimerId = null;
          timerTicks += 1;
          timerTicksNode.textContent = String(timerTicks);
          timerTicksNode.classList.add("changed");
          if (!timerRunning) {
            timerStateNode.textContent = "单次完成";
          }
          appendLog("timer:once -> #" + String(timerTicks));
        }, 120);
      });

      resetBtn.addEventListener("click", () => {
        stopLoopTimer();
        if (onceTimerId !== null) {
          clearTimeout(onceTimerId);
          onceTimerId = null;
        }
        count = 0;
        promiseCount = 0;
        timerTicks = 0;
        countNode.textContent = "0";
        countNode.classList.remove("changed");
        nameInput.value = "";
        syncNameMirror();
        detailsPanel.classList.add("is-hidden");
        toggleDetailsBtn.textContent = "显示详情面板";
        toggleDetailsBtn.setAttribute("aria-expanded", "false");
        detailsState.textContent = "已折叠";
        detailsState.classList.remove("changed");
        promiseCountNode.textContent = "0";
        promiseCountNode.classList.remove("changed");
        promiseStatusNode.textContent = "尚未触发 Promise";
        promiseStatusNode.classList.remove("changed");
        timerTicksNode.textContent = "0";
        timerTicksNode.classList.remove("changed");
        while (logNodes.length > 0) {
          const node = logNodes.pop();
          node.remove();
        }
        appendLog("reset:状态已归零");
      });
    })();
  </script>"""

    # 2) Interactive benchmark page (benchmark.html)
    benchmark_html = "\n".join(
        [
            "<!doctype html>",
            '<html lang="zh-CN">',
            "<head>",
            '  <meta charset="utf-8">',
            '  <meta name="viewport" content="width=device-width, initial-scale=1">',
            "  <title>06 交互基准页 — 计数器、文本输入、Promise 与定时器</title>",
            '  <link rel="stylesheet" href="./styles.css">',
            "</head>",
            "<body>",
            render_full_interactive_body(
                "06 交互基准测试页（QuickJS D 组验收）",
                "静态预览",
                "未授权静态模式下全部按钮与输入框保持初始值且零脚本进程；经宿主受信 UI 授权后进入交互，停止/撤权后必须彻底归零。",
            ),
            benchmark_script,
            "</body>",
            "</html>",
            "",
        ]
    )
    bench_rec = writer.write_text("06-interactive/benchmark.html", benchmark_html, "page-html")

    # 3) Static fair comparison page (static.html) — ZERO <script>, ZERO on* handlers
    static_html = "\n".join(
        [
            "<!doctype html>",
            '<html lang="zh-CN">',
            "<head>",
            '  <meta charset="utf-8">',
            '  <meta name="viewport" content="width=device-width, initial-scale=1">',
            "  <title>06 静态公平对照页 — 无脚本基线（A/B/C 组对照）</title>",
            '  <link rel="stylesheet" href="./styles.css">',
            "</head>",
            "<body>",
            render_full_interactive_body(
                "06 静态公平对照页（无脚本，用于 A/B/C 组基线）",
                "静态预览",
                "本页为 A 组与 B/C 组静态对比提供的等价无脚本快照：保留与 benchmark.html 一致的 DOM 结构与样式，不含任何 <script> 或内联事件处理器。",
            ),
            "</body>",
            "</html>",
            "",
        ]
    )
    static_rec = writer.write_text("06-interactive/static.html", static_html, "page-html")

    expected_payload = {
        "page_id": "06-interactive",
        "entries": {
            "smoke": "06-interactive/index.html",
            "benchmark": "06-interactive/benchmark.html",
            "static_fair_control": "06-interactive/static.html",
        },
        "smoke_contract": {
            "file": "06-interactive/index.html",
            "verbatim_doc_source": "docs/verification/windows-benchmark.md",
            "sha256": smoke_rec["sha256"],
            "ids": ["status", "inc", "n"],
            "static_mode": {
                "initial_status": "静态预览",
                "initial_n": "0",
                "after_click_inc_n": "0",
                "expected_js_runtimes": 0,
            },
            "interactive_mode": {
                "authorized_status": "交互已启用",
                "after_3_clicks_n": "3",
                "after_3_clicks_n_has_class": "changed",
                "after_stop_or_revoke": {
                    "status": "静态预览",
                    "n": "0",
                    "expected_js_runtimes": 0,
                    "expected_helper_processes": 0,
                    "max_cleanup_ms": 2000,
                },
                "source_modification_invalidates_grant": True,
            },
        },
        "benchmark_contract": {
            "file": "06-interactive/benchmark.html",
            "sha256": bench_rec["sha256"],
            "ids": [
                "status",
                "inc",
                "n",
                "reset",
                "name",
                "name-mirror",
                "toggle-details",
                "details-state",
                "details-panel",
                "trigger-promise",
                "promise-count",
                "promise-status",
                "timer-toggle",
                "timer-once",
                "timer-state",
                "timer-ticks",
                "event-log",
            ],
            "quickjs_minimal_dom_apis_used": [
                "document.getElementById",
                "document.createElement",
                "Node.appendChild",
                "Element.remove",
                "Element.textContent",
                "Element.classList.add",
                "Element.classList.remove",
                "Element.classList.toggle",
                "Element.setAttribute",
                "HTMLInputElement.value",
                "EventTarget.addEventListener(click|input|change)",
                "Promise.resolve().then()",
                "setTimeout",
                "clearTimeout",
            ],
            "forbidden_apis_absent": ["innerHTML", "setInterval", "fetch", "XMLHttpRequest", "localStorage"],
            "d_group_sequence": [
                {"step": "static_before_grant", "assert": {"#status": "静态预览", "#n": "0", "js_runtimes": 0}},
                {"step": "authorize_interactive", "assert": {"#status": "交互已启用", "js_runtimes": 1}},
                {"step": "click_inc_3_times", "assert": {"#n": "3", "#n.classList": ["metric-value", "changed"]}},
                {
                    "step": "input_chinese_name",
                    "input_value": "窗口验收测试",
                    "assert": {"#name-mirror": "当前输入：窗口验收测试（字符数 6）"},
                },
                {"step": "click_toggle_details", "assert": {"#details-state": "已展开", "#details-panel.is_hidden": False}},
                {
                    "step": "click_trigger_promise",
                    "assert": {"#promise-count": "1", "#promise-status": "Promise #1 已完成（校验=11）"},
                },
                {"step": "click_timer_once", "wait_ms": 200, "assert": {"#timer-ticks_ge": 1}},
                {"step": "background_pause", "assert": {"timer_ticks_frozen_while_paused": True}},
                {"step": "foreground_resume", "assert": {"#status": "交互已启用"}},
                {
                    "step": "stop_or_revoke",
                    "assert": {
                        "#status": "静态预览",
                        "#n": "0",
                        "js_runtimes": 0,
                        "helper_processes": 0,
                        "max_cleanup_ms": 2000,
                    },
                },
            ],
        },
        "static_fair_comparison_contract": {
            "file": "06-interactive/static.html",
            "sha256": static_rec["sha256"],
            "has_script_tags": False,
            "has_inline_event_handlers": False,
            "shared_control_ids": ["status", "inc", "n", "name", "toggle-details", "trigger-promise", "timer-toggle", "reset"],
            "purpose": "Identical no-script baseline for fair A vs B/C group static memory comparison.",
        },
    }
    expected_record = writer.write_json("expected/06-interactive-states.json", expected_payload, "expected")

    return {
        "id": "06-interactive",
        "index": 6,
        "title": "06 交互",
        "dir": "06-interactive",
        "entry": "06-interactive/index.html",
        "static_entry": "06-interactive/static.html",
        "interactive_entries": {
            "smoke": "06-interactive/index.html",
            "benchmark": "06-interactive/benchmark.html",
        },
        "has_script": True,
        "resources": ["06-interactive/styles.css"],
        "relative_resources": ["./styles.css"],
        "expected": [expected_record["path"]],
        "stats": {
            "smoke_html_bytes": smoke_rec["size_bytes"],
            "benchmark_html_bytes": bench_rec["size_bytes"],
            "static_html_bytes": static_rec["size_bytes"],
        },
    }


# ---------------------------------------------------------------------------
# Control Groups: controls/six-blank/ and controls/six-identical/
# ---------------------------------------------------------------------------

def build_controls(rng: random.Random, writer: ArtifactWriter) -> dict[str, Any]:
    # Control Group 1: six-blank (6 minimal blank HTML pages)
    blank_entries: list[dict[str, Any]] = []
    for idx in range(1, 7):
        rel = f"controls/six-blank/{idx:02d}/index.html"
        content = (
            "<!doctype html>\n"
            '<html lang="zh-CN">\n'
            "<head>\n"
            '  <meta charset="utf-8">\n'
            f"  <title>空白控制页 {idx:02d}</title>\n"
            "</head>\n"
            "<body></body>\n"
            "</html>\n"
        )
        rec = writer.write_text(rel, content, "control-blank")
        blank_entries.append(
            {
                "index": idx,
                "dir": f"controls/six-blank/{idx:02d}",
                "entry": rel,
                "sha256": rec["sha256"],
                "size_bytes": rec["size_bytes"],
            }
        )

    # Control Group 2: six-identical (6 independent instances with byte-for-byte identical HTML & CSS)
    identical_css = COMMON_THEME_CSS + """
.identical-shell {
  max-width: 880px;
  margin: 0 auto;
  padding: 24px 28px 64px;
}

.identical-header {
  border-bottom: 2px solid var(--border);
  padding-bottom: 14px;
  margin-bottom: 20px;
}

.identical-header h1 {
  margin: 0 0 8px;
  font-size: 22px;
}

.anchor-nav {
  display: flex;
  flex-wrap: wrap;
  gap: 10px;
  font-size: 13px;
  margin-top: 10px;
}

.ident-sec {
  padding: 16px 0 22px;
  border-bottom: 1px solid var(--border);
}

.ident-sec h2 {
  margin: 0 0 10px;
  font-size: 18px;
}

.ident-sec p {
  margin: 0 0 10px;
}
"""

    ident_parts: list[str] = [
        "<!doctype html>",
        '<html lang="zh-CN">',
        "<head>",
        '  <meta charset="utf-8">',
        '  <meta name="viewport" content="width=device-width, initial-scale=1">',
        "  <title>同内容六实例控制页（独立滚动位置验收）</title>",
        '  <link rel="stylesheet" href="./styles.css">',
        "</head>",
        "<body>",
        '  <article class="identical-shell" id="top">',
        '    <header class="identical-header">',
        "      <h1>控制组 2：同一静态测试页的六个独立实例（six-identical）</h1>",
        "      <p>六个实例共享完全相同的内容字节与 SHA-256 摘要，允许底层按内容摘要共享只读源数据，但六个标签必须各自维护独立的滚动偏移、锚点与选区状态，严禁合并业务状态。</p>",
        '      <nav class="anchor-nav" aria-label="段落定位锚点">',
    ]
    for s in range(1, 11):
        ident_parts.append(f'        <a href="#sec-{s:02d}">第 {s:02d} 节</a>')
    ident_parts.extend(["      </nav>", "    </header>"])

    for s in range(1, 11):
        ident_parts.append(f'    <section class="ident-sec" id="sec-{s:02d}">')
        ident_parts.append(f"      <h2>第 {s:02d} 节 · 独立滚动锚点验证区块 (Section {s:02d})</h2>")
        for p in range(1, 5):
            tok = seed_token(rng)
            ident_parts.append(
                f'      <p id="ident-s{s:02d}-p{p}">'
                f"实例段落 [S{s:02d}-P{p}]：本段用于撑起稳定文档高度并校验 <code>six-identical</code> "
                f"六个标签在冷热切换后各自恢复到独立滚动位置（合成标记 <code>IDN-{tok}</code>）。"
                f"即使六份 HTML 的源哈希完全一致，每个 <code>TabId</code> 对应的 <code>ScrollAnchor</code>、"
                f"页面缩放比例与当前文本选区都必须保持彼此隔离，不可发生跨标签串位。"
                f"</p>"
            )
        ident_parts.append("    </section>")
    ident_parts.extend(["  </article>", "</body>", "</html>", ""])
    identical_html = "\n".join(ident_parts)

    identical_entries: list[dict[str, Any]] = []
    shared_html_sha: str | None = None
    shared_css_sha: str | None = None
    scroll_targets = [
        {"tab_index": 1, "target_anchor": "sec-01", "target_scroll_y_css_px": 0},
        {"tab_index": 2, "target_anchor": "sec-03", "target_scroll_y_css_px": 720},
        {"tab_index": 3, "target_anchor": "sec-05", "target_scroll_y_css_px": 1440},
        {"tab_index": 4, "target_anchor": "sec-07", "target_scroll_y_css_px": 2160},
        {"tab_index": 5, "target_anchor": "sec-09", "target_scroll_y_css_px": 2880},
        {"tab_index": 6, "target_anchor": "sec-10", "target_scroll_y_css_px": 3360},
    ]

    for idx in range(1, 7):
        dir_rel = f"controls/six-identical/{idx:02d}"
        css_rec = writer.write_text(f"{dir_rel}/styles.css", identical_css, "control-identical-css")
        html_rec = writer.write_text(f"{dir_rel}/index.html", identical_html, "control-identical-html")
        if shared_html_sha is None:
            shared_html_sha = html_rec["sha256"]
            shared_css_sha = css_rec["sha256"]
        elif html_rec["sha256"] != shared_html_sha or css_rec["sha256"] != shared_css_sha:
            raise RuntimeError("six-identical instances diverged in content hash")
        identical_entries.append(
            {
                "index": idx,
                "dir": dir_rel,
                "entry": f"{dir_rel}/index.html",
                "resources": [f"{dir_rel}/styles.css"],
                "relative_resources": ["./styles.css"],
                "sha256": html_rec["sha256"],
                "size_bytes": html_rec["size_bytes"],
                "independent_scroll_target": scroll_targets[idx - 1],
            }
        )

    controls_expected = {
        "six_blank": {
            "purpose": "Measure host/engine baseline overhead across 6 minimal blank HTML documents.",
            "count": 6,
            "entries": blank_entries,
        },
        "six_identical": {
            "purpose": "Verify 6 independent tab instances with identical content SHA-256 keep 6 independent scroll positions without merging tab state.",
            "count": 6,
            "identical_html_sha256": shared_html_sha,
            "identical_css_sha256": shared_css_sha,
            "must_preserve_independent_scroll_positions": True,
            "entries": identical_entries,
        },
    }
    controls_exp_rec = writer.write_json("expected/controls.json", controls_expected, "expected")

    return {
        "six_blank": blank_entries,
        "six_identical": {
            "identical_html_sha256": shared_html_sha,
            "identical_css_sha256": shared_css_sha,
            "entries": identical_entries,
        },
        "expected": controls_exp_rec["path"],
    }


# ---------------------------------------------------------------------------
# Main orchestration
# ---------------------------------------------------------------------------

def load_seed_config(root: Path, seed_override: int | None) -> dict[str, Any]:
    seed_path = root / "seed.json"
    if not seed_path.is_file():
        raise FileNotFoundError(f"Missing required seed configuration: {seed_path}")
    cfg = json.loads(seed_path.read_text(encoding="utf-8"))
    if seed_override is not None:
        cfg["seed"] = seed_override
    if not isinstance(cfg.get("seed"), int):
        raise ValueError("seed.json must contain an integer 'seed' field")
    return cfg


def generate_corpus(out_dir: Path, seed_override: int | None = None) -> dict[str, Any]:
    cfg = load_seed_config(out_dir, seed_override)
    seed: int = cfg["seed"]
    limits: dict[str, int] = cfg["limits"]

    writer = ArtifactWriter(out_dir, limits)
    # Derive isolated per-page RNG streams from the master seed so edits to one page never drift others.
    rng_01 = random.Random(f"{seed}:01-report")
    rng_02 = random.Random(f"{seed}:02-table")
    rng_03 = random.Random(f"{seed}:03-layout")
    rng_05 = random.Random(f"{seed}:05-code")
    rng_ctrl = random.Random(f"{seed}:controls")

    page_01 = build_page_01(rng_01, writer)
    page_02 = build_page_02(rng_02, writer)
    page_03 = build_page_03(rng_03, writer)
    page_04 = build_page_04(seed, writer)
    page_05 = build_page_05(rng_05, writer)
    page_06 = build_page_06(writer)
    controls = build_controls(rng_ctrl, writer)

    pages = [page_01, page_02, page_03, page_04, page_05, page_06]

    # Master expected assertions index
    assertions_index = {
        "schema_version": cfg["schema_version"],
        "corpus_id": cfg["corpus_id"],
        "corpus_kind": cfg["corpus_kind"],
        "seed": seed,
        "pages": {
            p["id"]: {
                "entry": p["entry"],
                "static_entry": p["static_entry"],
                "expected_files": p["expected"],
                "stats": p["stats"],
            }
            for p in pages
        },
        "controls_expected_file": controls["expected"],
    }
    assertions_rec = writer.write_json("expected/assertions.json", assertions_index, "expected")

    sorted_files = [writer.records[k] for k in sorted(writer.records.keys())]
    tree_hasher = hashlib.sha256()
    for rec in sorted_files:
        tree_hasher.update(f"{rec['path']}:{rec['sha256']}\n".encode("utf-8"))
    corpus_tree_sha256 = tree_hasher.hexdigest()

    tooling_records: list[dict[str, Any]] = []
    for tool_name in ("README.md", "generate.py", "seed.json"):
        tool_path = out_dir / tool_name
        if tool_path.is_file():
            data = tool_path.read_bytes()
            tooling_records.append(
                {
                    "path": tool_name,
                    "size_bytes": len(data),
                    "sha256": sha256_bytes(data),
                    "media_type": media_type_for(tool_name),
                }
            )

    manifest = {
        "schema_version": cfg["schema_version"],
        "corpus_id": cfg["corpus_id"],
        "corpus_kind": cfg["corpus_kind"],
        "seed": seed,
        "generator": cfg["generator"],
        "generator_version": cfg["generator_version"],
        "corpus_tree_sha256": corpus_tree_sha256,
        "limits": limits,
        "default_six_static_entries": [p["static_entry"] for p in pages],
        "default_six_entries": [p["entry"] for p in pages],
        "pages": pages,
        "controls": controls,
        "assertions_index": assertions_rec["path"],
        "tooling": tooling_records,
        "total_generated_files": len(sorted_files),
        "total_generated_bytes": sum(r["size_bytes"] for r in sorted_files),
        "files": sorted_files,
    }

    manifest_path = out_dir / "manifest.json"
    manifest_text = json.dumps(manifest, indent=2, ensure_ascii=False) + "\n"
    manifest_path.write_bytes(manifest_text.encode("utf-8"))
    return manifest


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Generate deterministic offline HTML fixtures, PNGs, controls, and expected assertions."
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=Path(__file__).resolve().parent,
        help="Output directory (default: directory containing generate.py).",
    )
    parser.add_argument(
        "--seed",
        type=int,
        default=None,
        help="Optional integer seed override (defaults to value in seed.json).",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    manifest = generate_corpus(args.out, seed_override=args.seed)
    print(
        f"Generated {manifest['total_generated_files']} files "
        f"({manifest['total_generated_bytes']:,} bytes) in {args.out} "
        f"[seed={manifest['seed']}, tree_sha256={manifest['corpus_tree_sha256'][:16]}]"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
