"""tuikit: draw terminal UI mockups on a character-cell grid, render them to PNG.

A mockup is a Python script that fills a `Buffer` of cells (one character
plus its style each) and calls `render_png`. Every cell becomes a box of
exactly `cell_w` x `cell_h` CSS pixels, so the picture shows nothing a
terminal could not draw: no half cells, no free positioning, no images.

    import sys; sys.path.insert(0, "kit")
    from tuikit import Buffer, Rect, Style, BOLD, DIM, fg, bg, render_png
    import fixture as fx

    T = fx.THEME                                  # the current TUI palette
    buf = Buffer(100, 30, fg=T["text"], bg=T["bg"])
    side, main = buf.rect.split_h(28, None)       # columns: 28 cells + rest
    inner = buf.box(side, "rounded", fg(T["border"]), title=" Mail ")
    for i, mb in enumerate(fx.MAILBOXES):
        buf.put(inner.x, inner.y + i, f"{mb.icon} {mb.name}")
        buf.put(inner.x, inner.y + i, str(mb.unread or ""), fg(T["unread_count"]) + BOLD,
                max_width=inner.w, align="right")
    lst = buf.box(main, "rounded", fg(T["border_focused"]), title=" Inbox ",
                  bottom_title=" j/k move ")
    buf.put(lst.x, lst.y, fx.INBOX[0].subject, BOLD + bg(T["surface"]), max_width=lst.w)
    render_png(buf, "figures/my-design.png")       # HTML goes to /var/tmp/mp-tui-design/

Geometry
    `Rect(x, y, w, h)`; `.right`/`.bottom` are exclusive. `r.inner(pad_x=1, pad_y=pad_x)`
    shrinks. `r.split_h(*sizes, gap=0)` gives columns left to right, `r.split_v(...)`
    rows top to bottom; a size is an int (cells), a percentage (`"30%"` or `0.3`) or
    `None`/`"*"` for an equal share of the remainder. Parts always sum to the parent
    when a remainder or 100 % is present. `r.center(w, h)` centres a modal; `r.row(i)`.

Styles
    `Style(fg, bg, bold, dim, italic, underline, underline_color, strike, reverse)`;
    colours are CSS hex strings. Combine with `+` (the right side wins):
    `fg("#FF8A3D") + bg("#174A68") + BOLD`. Constants: BOLD DIM ITALIC UNDERLINE
    CURLY (curly underline; colour it with `Style(underline_color=...)`) STRIKE REVERSE.
    Writing a cell sets its character, fg (unset = buffer default) and attributes from
    the style, and keeps the cell's background unless the style sets one, so text drawn
    on a filled panel keeps the panel colour. `bg("default")` writes the buffer default.

Drawing (everything clips silently at the buffer edge and at `with buf.clip(rect):`)
    put(x, y, text, style, max_width=None, align="left"|"right"|"center", ellipsis="…")
        -> x after the text. Width-aware: CJK takes 2 cells, Nerd Font icons 1.
        Without max_width it runs to the clip edge and is cut there without an
        ellipsis (right/center align use that edge); pass max_width to get the "…".
    put_spans(x, y, [(text, style), "plain", ...], max_width=None, style=None) -> end x
    fill(rect, style, char=" ")          restyle(rect, style)  (patches set fields only)
    box(rect, border="rounded"|"square"|"heavy"|"double"|"none", style, title=None,
        title_align="left", title_style=None, bottom_title=None,
        bottom_title_align="center", fill=None) -> inner Rect. Titles are drawn as
        given (pass " Mail " with its spaces, as ratatui does) and may be span lists.
    hline(x, y, w, style, char=None, border="rounded", ends=False)   ends=True puts
    vline(x, y, h, style, char=None, border="rounded", ends=False)   ├ ┤ / ┬ ┴ joints
    dim_all(rect=None)   the dim attribute on every cell, for a backdrop under a modal
    to_text()            the frame as plain text, for quick checks

Rendering
    render_png(buf, png_path, html_path=None, font_family="JetBrains Mono",
               font_size=15, cell_w=9, cell_h=19, page_bg=None, padding=12,
               fonts=[("Iosevka", "/path/Iosevka.woff2")]) -> png_path
    render_html(buf, html_path, ...same options) -> html_path
    The PNG is 2*(cols*cell_w + 2*padding) x 2*(rows*cell_h + 2*padding) pixels.
    Dim is drawn as the foreground mixed 50 % into the background, as terminals do;
    a terminal cannot dim a background, so neither does this kit.
    Italic uses the real JetBrains Mono Italic face (weights 100 to 800, so bold
    italic too). An italic glyph may overhang its cell sideways and is drawn over
    the neighbouring cells' backgrounds (glyphs over all backgrounds, as a GPU
    terminal paints); the cell grid itself does not move.
    Nerd Font icons are drawn at `icon_size` px (default cell_w * 10/9) to fit one
    cell. Block elements (U+2580..259F), braille, sextants and the powerline
    triangles and half circles (U+E0B0..E0B7) are drawn as vectors filling the
    cell, as ghostty, kitty and wezterm do (`builtin_glyphs=False` shows the
    fonts' own glyphs instead).
    Glyph helpers: char_width(ch), text_width(s), truncate(s, width, ellipsis="…").
"""

from __future__ import annotations

import glob
import html as _html
import math
import os
import re
import shutil
import struct
import subprocess
import unicodedata
from contextlib import contextmanager
from dataclasses import dataclass, fields
from pathlib import Path

KIT_DIR = Path(os.path.abspath(__file__)).parent
FONT_DIR = KIT_DIR / "fonts"
HTML_DIR = Path("/var/tmp/mp-tui-design")

FONT_SIZE = 15  # px; JetBrains Mono advances 0.6 em, so exactly 9 px
CELL_W = 9
CELL_H = 19  # 1.27 em, below the font's 1.32 em box: box lines overlap and join
PADDING = 12

# (family, file, weight range, style). JetBrains Mono 2.305 variable webfonts,
# upright and italic, from github.com/JetBrains/JetBrainsMono fonts/webfonts/ (OFL).
BASE_FONTS = [
    ("JetBrains Mono", FONT_DIR / "JetBrainsMono-Variable.woff2", "100 800", None),
    ("JetBrains Mono", FONT_DIR / "JetBrainsMono-Italic-Variable.woff2", "100 800", "italic"),
    ("Symbols Nerd Font Mono", FONT_DIR / "SymbolsNerdFontMono-Regular.woff2", None, None),
]
FALLBACK_STACK = [
    "Symbols Nerd Font Mono",
    "DejaVu Sans Mono",
    "Noto Sans Mono CJK JP",
    "Noto Sans CJK JP",
    "IPAGothic",
    "Droid Sans Fallback",
    "Noto Sans Symbols2",
    "DejaVu Sans",
    "monospace",
]


# --------------------------------------------------------------------------
# Display width


def is_nerd_icon(ch: str) -> bool:
    """A private-use codepoint (BMP U+E000..U+F8FF or plane 15/16), one cell wide."""
    o = ord(ch)
    return 0xE000 <= o <= 0xF8FF or 0xF0000 <= o <= 0x10FFFD


def char_width(ch: str) -> int:
    """Cells `ch` takes: 0 for combining and control characters, 2 for wide, else 1."""
    if is_nerd_icon(ch):
        return 1
    o = ord(ch)
    if o < 0x20 or 0x7F <= o < 0xA0:
        return 0
    cat = unicodedata.category(ch)
    if cat in ("Mn", "Me", "Cf") or o == 0x200B:
        return 0
    if unicodedata.east_asian_width(ch) in ("W", "F"):
        return 2
    return 1


def text_width(text: str) -> int:
    return sum(char_width(c) for c in text)


def truncate(text: str, width: int, ellipsis: str = "…") -> str:
    """`text` cut to at most `width` cells, ending in `ellipsis` when cut."""
    if width <= 0:
        return ""
    if text_width(text) <= width:
        return text
    ew = text_width(ellipsis)
    if ew > width:
        ellipsis, ew = "", 0
    budget = width - ew
    out, used = [], 0
    for ch in text:
        w = char_width(ch)
        if used + w > budget:
            break
        out.append(ch)
        used += w
    return "".join(out) + ellipsis


# --------------------------------------------------------------------------
# Geometry


def _resolve_sizes(total: int, sizes, gap: int) -> list[int]:
    n = len(sizes)
    avail = max(0, total - gap * max(0, n - 1))
    exact: list[float | None] = []
    for s in sizes:
        if s is None or s == "*":
            exact.append(None)
        elif isinstance(s, str) and s.endswith("%"):
            exact.append(float(s[:-1]) / 100 * avail)
        elif isinstance(s, float) and 0 < s < 1:
            exact.append(s * avail)
        elif isinstance(s, int):
            exact.append(float(s))
        else:
            raise ValueError(f"split size {s!r}: int, 'NN%', a float in (0, 1), None or '*'")
    rest = [i for i, e in enumerate(exact) if e is None]
    if rest:
        share = max(0.0, avail - sum(e for e in exact if e is not None)) / len(rest)
        for i in rest:
            exact[i] = share
    out, cum, prev = [], 0.0, 0
    for e in exact:
        cum += e
        b = min(avail, math.floor(cum + 0.5))
        out.append(max(0, b - prev))
        prev = max(prev, b)
    return out


@dataclass(frozen=True)
class Rect:
    x: int
    y: int
    w: int
    h: int

    @property
    def right(self) -> int:
        return self.x + self.w

    @property
    def bottom(self) -> int:
        return self.y + self.h

    def inner(self, pad_x: int = 1, pad_y: int | None = None) -> "Rect":
        pad_y = pad_x if pad_y is None else pad_y
        return Rect(self.x + pad_x, self.y + pad_y, max(0, self.w - 2 * pad_x), max(0, self.h - 2 * pad_y))

    def intersect(self, other: "Rect") -> "Rect":
        x, y = max(self.x, other.x), max(self.y, other.y)
        r, b = min(self.right, other.right), min(self.bottom, other.bottom)
        return Rect(x, y, max(0, r - x), max(0, b - y))

    def contains(self, x: int, y: int) -> bool:
        return self.x <= x < self.right and self.y <= y < self.bottom

    def split_h(self, *sizes, gap: int = 0) -> list["Rect"]:
        """Columns, left to right."""
        out, x = [], self.x
        for w in _resolve_sizes(self.w, sizes, gap):
            out.append(Rect(x, self.y, w, self.h))
            x += w + gap
        return out

    def split_v(self, *sizes, gap: int = 0) -> list["Rect"]:
        """Rows, top to bottom."""
        out, y = [], self.y
        for h in _resolve_sizes(self.h, sizes, gap):
            out.append(Rect(self.x, y, self.w, h))
            y += h + gap
        return out

    def center(self, w: int, h: int) -> "Rect":
        w, h = min(w, self.w), min(h, self.h)
        return Rect(self.x + (self.w - w) // 2, self.y + (self.h - h) // 2, w, h)

    def row(self, i: int) -> "Rect":
        return Rect(self.x, self.y + i, self.w, 1)


# --------------------------------------------------------------------------
# Styles and cells


@dataclass(frozen=True)
class Style:
    fg: str | None = None
    bg: str | None = None
    bold: bool | None = None
    dim: bool | None = None
    italic: bool | None = None
    underline: str | bool | None = None  # True/"plain", "curly", False
    underline_color: str | None = None
    strike: bool | None = None
    reverse: bool | None = None

    def __add__(self, other: "Style | None") -> "Style":
        if other is None:
            return self
        return Style(**{f.name: (getattr(other, f.name) if getattr(other, f.name) is not None
                                 else getattr(self, f.name)) for f in fields(Style)})

    __or__ = __add__


def fg(color: str) -> Style:
    return Style(fg=color)


def bg(color: str) -> Style:
    return Style(bg=color)


PLAIN = Style()
BOLD = Style(bold=True)
DIM = Style(dim=True)
ITALIC = Style(italic=True)
UNDERLINE = Style(underline="plain")
CURLY = Style(underline="curly")
STRIKE = Style(strike=True)
REVERSE = Style(reverse=True)


def _ul(v) -> str | None:
    if v is True or v == "plain":
        return "plain"
    if v == "curly":
        return "curly"
    return None


@dataclass(slots=True)
class Cell:
    ch: str = " "  # "" marks the right half of a wide character
    fg: str | None = None
    bg: str | None = None
    bold: bool = False
    dim: bool = False
    italic: bool = False
    underline: str | None = None
    underline_color: str | None = None
    strike: bool = False
    reverse: bool = False

    def write(self, ch: str, st: Style) -> None:
        self.ch = ch
        self.fg = st.fg
        if st.bg is not None:
            self.bg = None if st.bg == "default" else st.bg
        self.bold = bool(st.bold)
        self.dim = bool(st.dim)
        self.italic = bool(st.italic)
        self.underline = _ul(st.underline)
        self.underline_color = st.underline_color
        self.strike = bool(st.strike)
        self.reverse = bool(st.reverse)

    def patch(self, st: Style) -> None:
        for f in fields(Style):
            v = getattr(st, f.name)
            if v is None:
                continue
            if f.name == "underline":
                v = _ul(v)
            elif f.name in ("fg", "bg") and v == "default":
                v = None
            setattr(self, f.name, v)


# --------------------------------------------------------------------------
# Borders

_LINES = {
    "square": dict(h="─", v="│", tl="┌", tr="┐", bl="└", br="┘", lt="├", rt="┤", tt="┬", bt="┴", x="┼"),
    "heavy": dict(h="━", v="┃", tl="┏", tr="┓", bl="┗", br="┛", lt="┣", rt="┫", tt="┳", bt="┻", x="╋"),
    "double": dict(h="═", v="║", tl="╔", tr="╗", bl="╚", br="╝", lt="╠", rt="╣", tt="╦", bt="╩", x="╬"),
}
BORDERS = {
    "rounded": {**_LINES["square"], "tl": "╭", "tr": "╮", "bl": "╰", "br": "╯"},
    **_LINES,
    "none": {k: " " for k in _LINES["square"]},
}


# --------------------------------------------------------------------------
# Buffer


class Buffer:
    def __init__(self, cols: int, rows: int, fg: str = "#F4F1E8", bg: str = "#0C1B33"):
        self.cols, self.rows = cols, rows
        self.fg, self.bg = fg, bg
        self.cells = [[Cell() for _ in range(cols)] for _ in range(rows)]
        self._clips = [Rect(0, 0, cols, rows)]

    @property
    def rect(self) -> Rect:
        return Rect(0, 0, self.cols, self.rows)

    @contextmanager
    def clip(self, rect: Rect):
        self._clips.append(self._clips[-1].intersect(rect))
        try:
            yield
        finally:
            self._clips.pop()

    def cell(self, x: int, y: int) -> Cell:
        return self.cells[y][x]

    def _visible(self, x: int, y: int) -> bool:
        return self._clips[-1].contains(x, y)

    def _set(self, x: int, y: int, ch: str, w: int, st: Style) -> bool:
        """Write one glyph of width `w`; a wide glyph that does not fit whole is skipped."""
        if not self._visible(x, y) or (w == 2 and not self._visible(x + 1, y)):
            return False
        row = self.cells[y]
        # Break wide characters this write cuts in half.
        if row[x].ch == "" and x > 0:
            row[x - 1].ch = " "
        end = x + w - 1
        if end + 1 < self.cols and row[end + 1].ch == "":
            row[end + 1].ch = " "
        row[x].write(ch, st)
        if w == 2:
            row[x + 1].write("", st)
        return True

    def put(self, x: int, y: int, text: str, style: Style | None = None, max_width: int | None = None,
            align: str = "left", ellipsis: str = "…") -> int:
        st = style or PLAIN
        if max_width is None:  # the clip edge cuts silently; only an explicit width ellipsizes
            max_width, ellipsis = max(0, self._clips[-1].right - x), ""
        t = truncate(text, max_width, ellipsis)
        tw = text_width(t)
        if align == "right":
            x += max_width - tw
        elif align == "center":
            x += (max_width - tw) // 2
        elif align != "left":
            raise ValueError(f"align {align!r}")
        last = None
        for ch in t:
            w = char_width(ch)
            if w == 0:
                if last is not None and unicodedata.category(ch) != "Cc":
                    last.ch += ch
                continue
            if self._set(x, y, ch, w, st):
                last = self.cells[y][x]
            else:
                last = None
            x += w
        return x

    def put_spans(self, x: int, y: int, spans, max_width: int | None = None, style: Style | None = None,
                  ellipsis: str = "…") -> int:
        base = style or PLAIN
        items = [(s, PLAIN) if isinstance(s, str) else (s[0], s[1] or PLAIN) for s in spans]
        if max_width is None:  # the clip edge cuts silently; only an explicit width ellipsizes
            max_width, ellipsis = max(0, self._clips[-1].right - x), ""
        total = sum(text_width(t) for t, _ in items)
        if total <= max_width:
            for t, st in items:
                x = self.put(x, y, t, base + st, max_width=text_width(t), ellipsis="")
            return x
        budget = max_width - text_width(ellipsis)
        for t, st in items:
            tw = text_width(t)
            if tw <= budget:
                x = self.put(x, y, t, base + st, max_width=tw, ellipsis="")
                budget -= tw
                continue
            x = self.put(x, y, truncate(t, budget, "") + ellipsis, base + st,
                         max_width=budget + text_width(ellipsis), ellipsis="")
            break
        return x

    def fill(self, rect: Rect, style: Style | None = None, char: str = " ") -> None:
        st = style or PLAIN
        r = rect.intersect(self._clips[-1])
        for y in range(r.y, r.bottom):
            for x in range(r.x, r.right):
                self._set(x, y, char, 1, st)

    def restyle(self, rect: Rect, style: Style) -> None:
        r = rect.intersect(self._clips[-1])
        for y in range(r.y, r.bottom):
            for x in range(r.x, r.right):
                self.cells[y][x].patch(style)

    def dim_all(self, rect: Rect | None = None) -> None:
        self.restyle(rect or self.rect, DIM)

    def hline(self, x: int, y: int, w: int, style: Style | None = None, char: str | None = None,
              border: str = "rounded", ends: bool = False) -> None:
        b = BORDERS[border]
        for i in range(w):
            c = char or b["h"]
            if ends and i == 0:
                c = b["lt"]
            elif ends and i == w - 1:
                c = b["rt"]
            self._set(x + i, y, c, 1, style or PLAIN)

    def vline(self, x: int, y: int, h: int, style: Style | None = None, char: str | None = None,
              border: str = "rounded", ends: bool = False) -> None:
        b = BORDERS[border]
        for i in range(h):
            c = char or b["v"]
            if ends and i == 0:
                c = b["tt"]
            elif ends and i == h - 1:
                c = b["bt"]
            self._set(x, y + i, c, 1, style or PLAIN)

    def _title(self, x: int, y: int, width: int, title, align: str, style: Style | None) -> None:
        if not title or width <= 0:
            return
        spans = [(title, PLAIN)] if isinstance(title, str) else title
        tw = min(width, sum(text_width(s if isinstance(s, str) else s[0]) for s in spans))
        off = {"left": 0, "right": width - tw, "center": (width - tw) // 2}[align]
        self.put_spans(x + off, y, spans, max_width=tw, style=style)

    def box(self, rect: Rect, border: str = "rounded", style: Style | None = None, title=None,
            title_align: str = "left", title_style: Style | None = None, bottom_title=None,
            bottom_title_align: str = "center", fill: Style | None = None) -> Rect:
        if fill is not None:
            self.fill(rect, fill)
        if rect.w < 2 or rect.h < 2:
            return Rect(rect.x, rect.y, 0, 0)
        b, st = BORDERS[border], style or PLAIN
        x0, y0, x1, y1 = rect.x, rect.y, rect.right - 1, rect.bottom - 1
        for x in range(x0 + 1, x1):
            self._set(x, y0, b["h"], 1, st)
            self._set(x, y1, b["h"], 1, st)
        for y in range(y0 + 1, y1):
            self._set(x0, y, b["v"], 1, st)
            self._set(x1, y, b["v"], 1, st)
        self._set(x0, y0, b["tl"], 1, st)
        self._set(x1, y0, b["tr"], 1, st)
        self._set(x0, y1, b["bl"], 1, st)
        self._set(x1, y1, b["br"], 1, st)
        self._title(x0 + 1, y0, rect.w - 2, title, title_align, title_style)
        self._title(x0 + 1, y1, rect.w - 2, bottom_title, bottom_title_align, title_style)
        return rect.inner(1, 1)

    def to_text(self) -> str:
        return "\n".join("".join(c.ch for c in row).rstrip() for row in self.cells)


# --------------------------------------------------------------------------
# HTML and PNG


def _cell_css(c: Cell, buf: Buffer) -> str:
    f, b = c.fg or buf.fg, c.bg or buf.bg
    if c.reverse:
        f, b = b, f
    if c.dim:
        f = f"color-mix(in srgb,{f} 50%,{b})"
    d = []
    if f != buf.fg:
        d.append(f"color:{f}")
    if b != buf.bg:
        d.append(f"background:{b}")
    if c.bold:
        d.append("font-weight:700")
    if c.italic:
        d.append("font-style:italic")
    lines = []
    if c.underline:
        lines.append("underline")
    if c.strike:
        lines.append("line-through")
    if lines:
        d.append("text-decoration-line:" + " ".join(lines))
        if c.underline == "curly":
            d.append("text-decoration-style:wavy")
        if c.underline_color:
            d.append(f"text-decoration-color:{c.underline_color}")
        d.append("text-decoration-skip-ink:none")
    return ";".join(d)


def _sextant_bits(o: int) -> int:
    n = o - 0x1FB00 + 1
    if n >= 21:
        n += 1
    if n >= 42:
        n += 1
    return n


def builtin_svg(ch: str, w: int, h: int) -> str | None:
    """The cell as vector drawing for the glyphs terminals draw themselves.

    ghostty, kitty and wezterm draw braille, sextants and the powerline
    triangles and half circles procedurally to fill the cell exactly; neither
    shipped font has braille or sextants, and the Nerd Font draws the
    separators on a 1 em square, so the kit does the same as those terminals.
    """
    o = ord(ch[0]) if ch else 0
    shapes = ""
    if 0x2801 <= o <= 0x28FF:
        pos = [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (0, 3), (1, 3)]
        r = max(0.8, min(w / 4, h / 8) * 0.75)
        for bit, (cx, cy) in enumerate(pos):
            if (o - 0x2800) >> bit & 1:
                shapes += f'<circle cx="{(cx * 2 + 1) * w / 4:.2f}" cy="{(cy * 2 + 1) * h / 8:.2f}" r="{r:.2f}"/>'
    elif 0x1FB00 <= o <= 0x1FB3B:
        bits = _sextant_bits(o)
        ys = [0, round(h / 3), round(2 * h / 3), h]
        xs = [0, w // 2 if w % 2 == 0 else (w + 1) // 2, w]
        for bit in range(6):
            if bits >> bit & 1:
                cx, cy = bit % 2, bit // 2
                shapes += f'<rect x="{xs[cx]}" y="{ys[cy]}" width="{xs[cx + 1] - xs[cx]}" height="{ys[cy + 1] - ys[cy]}"/>'
    elif 0x2580 <= o <= 0x259F:
        rects = []  # (x, y, w, h) in cell fractions
        if o == 0x2580:
            rects = [(0, 0, 1, .5)]
        elif o <= 0x2588:
            n = (o - 0x2580) / 8
            rects = [(0, 1 - n, 1, n)]
        elif o <= 0x258F:
            rects = [(0, 0, (0x2590 - o) / 8, 1)]
        elif o == 0x2590:
            rects = [(.5, 0, .5, 1)]
        elif o <= 0x2593:
            shapes = f'<rect width="{w}" height="{h}" fill-opacity="{(o - 0x2590) / 4}"/>'
        elif o == 0x2594:
            rects = [(0, 0, 1, 1 / 8)]
        elif o == 0x2595:
            rects = [(7 / 8, 0, 1 / 8, 1)]
        else:  # quadrants: bit 1 upper left, 2 upper right, 4 lower left, 8 lower right
            q = {0x2596: 4, 0x2597: 8, 0x2598: 1, 0x2599: 13, 0x259A: 9, 0x259B: 7, 0x259C: 11,
                 0x259D: 2, 0x259E: 6, 0x259F: 14}[o]
            rects = [(b % 2 * .5, b // 2 * .5, .5, .5) for b in range(4) if q >> b & 1]
        shapes += "".join(f'<rect x="{rx * w:g}" y="{ry * h:g}" width="{rw * w:g}" height="{rh * h:g}"/>'
                          for rx, ry, rw, rh in rects)
    elif o in (0xE0B0, 0xE0B2, 0xE0B4, 0xE0B6):
        d = {0xE0B0: f"M0,0 L{w},{h / 2} L0,{h} Z", 0xE0B2: f"M{w},0 L0,{h / 2} L{w},{h} Z",
             0xE0B4: f"M0,0 A{w},{h / 2} 0 0 1 0,{h} Z", 0xE0B6: f"M{w},0 A{w},{h / 2} 0 0 0 {w},{h} Z"}[o]
        shapes = f'<path d="{d}"/>'
    elif o in (0xE0B1, 0xE0B3, 0xE0B5, 0xE0B7):
        d = {0xE0B1: f"M0,0 L{w},{h / 2} L0,{h}", 0xE0B3: f"M{w},0 L0,{h / 2} L{w},{h}",
             0xE0B5: f"M0,0 A{w},{h / 2} 0 0 1 0,{h}", 0xE0B7: f"M{w},0 A{w},{h / 2} 0 0 0 {w},{h}"}[o]
        shapes = f'<path d="{d}" fill="none" stroke="currentColor" stroke-width="1"/>'
    else:
        return None
    crisp = ' shape-rendering="crispEdges"' if 0x1FB00 <= o <= 0x1FB3B or 0x2580 <= o <= 0x259F else ""
    return f'<svg width="{w}" height="{h}" viewBox="0 0 {w} {h}" fill="currentColor"{crisp}>{shapes}</svg>'


def _font_faces(fonts, out_dir: Path) -> tuple[str, list[str]]:
    """@font-face rules for the base and extra fonts, copied to `out_dir/fonts`."""
    fdir = out_dir / "fonts"
    fdir.mkdir(parents=True, exist_ok=True)
    rules, families = [], []
    for fam, path, weight, style in [*BASE_FONTS, *[(f, Path(p), "100 900", None) for f, p in fonts]]:
        path = Path(path)
        dst = fdir / path.name
        if not dst.exists() or dst.stat().st_size != path.stat().st_size:
            shutil.copyfile(path, dst)
        fmt = {".woff2": "woff2", ".woff": "woff", ".ttf": "truetype", ".otf": "opentype"}.get(path.suffix, "")
        w = f"font-weight:{weight};" if weight else ""
        s = f"font-style:{style};" if style else ""
        rules.append(f"@font-face{{font-family:'{fam}';{w}{s}font-display:block;"
                     f"src:url('fonts/{path.name}') format('{fmt}')}}")
        if fam not in families:
            families.append(fam)
    return "\n".join(rules), families


def page_size(buf: Buffer, cell_w: int = CELL_W, cell_h: int = CELL_H, padding: int = PADDING) -> tuple[int, int]:
    """CSS pixel size of the page; the PNG is twice this."""
    return buf.cols * cell_w + 2 * padding, buf.rows * cell_h + 2 * padding


def render_html(buf: Buffer, path, font_family: str = "JetBrains Mono", font_size: int = FONT_SIZE,
                cell_w: int = CELL_W, cell_h: int = CELL_H, page_bg: str | None = None,
                padding: int = PADDING, fonts=(), icon_size: int | None = None,
                builtin_glyphs: bool = True) -> Path:
    path = Path(path)
    # Symbols Nerd Font Mono draws on a 1 em square with ~0.9 em of ink, so at
    # the text size an icon would be wider than its cell: size it to the cell.
    icon_size = icon_size or round(cell_w * 10 / 9)
    path.parent.mkdir(parents=True, exist_ok=True)
    faces, _ = _font_faces(fonts, path.parent)
    stack = [font_family] + (["JetBrains Mono"] if font_family != "JetBrains Mono" else []) + FALLBACK_STACK
    stack_css = ",".join(f"'{f}'" if f != "monospace" else f for f in stack)
    classes: dict[str, str] = {}
    rows = []
    for row in buf.cells:
        parts = []
        for x, c in enumerate(row):
            if c.ch == "" and x > 0 and row[x - 1].ch != "":
                continue  # right half of a wide glyph
            ch = c.ch or " "
            css = _cell_css(c, buf)
            cls = []
            if css:
                cls.append(classes.setdefault(css, f"s{len(classes)}"))
            if x + 1 < len(row) and row[x + 1].ch == "" and ch != " ":
                cls.append("w")
            svg = builtin_svg(ch, cell_w, cell_h) if builtin_glyphs else None
            if svg is None and is_nerd_icon(ch[0]):
                cls.append("n")
            body = svg or _html.escape(ch, quote=False)
            if svg is None and c.italic and ch != " ":
                cls.append("it")
                body = f"<span>{body}</span>"
            attr = f' class="{" ".join(cls)}"' if cls else ""
            parts.append(f"<i{attr}>{body}</i>")
        rows.append("<div>" + "".join(parts) + "</div>")
    w, h = page_size(buf, cell_w, cell_h, padding)
    style_rules = "\n".join(f"#t .{name}{{{css}}}" for css, name in classes.items())
    doc = f"""<!doctype html><html><head><meta charset="utf-8"><style>
{faces}
html,body{{margin:0;padding:0;width:{w}px;height:{h}px;overflow:hidden;background:{page_bg or buf.bg}}}
#t{{position:absolute;left:{padding}px;top:{padding}px;width:{buf.cols * cell_w}px;height:{buf.rows * cell_h}px;
background:{buf.bg};color:{buf.fg};font-family:{stack_css};font-size:{font_size}px;line-height:{cell_h}px;
white-space:pre;font-variant-ligatures:none;font-feature-settings:"liga" 0,"calt" 0;font-kerning:none;
font-synthesis:weight style}}
#t div{{display:flex;height:{cell_h}px}}
#t i{{display:block;flex:none;width:{cell_w}px;height:{cell_h}px;overflow:hidden;font-style:normal;text-align:center}}
#t i.w{{width:{2 * cell_w}px}}
#t i.it{{overflow-x:visible;overflow-y:clip}}
#t i.it>span{{position:relative;z-index:1}}
#t i.n{{display:flex;justify-content:center;font-family:'Symbols Nerd Font Mono',{stack_css};font-size:{icon_size}px}}
#t svg{{display:block}}
{style_rules}
</style></head><body><div id="t">{"".join(rows)}</div></body></html>
"""
    path.write_text(doc, encoding="utf-8")
    return path


def find_chrome() -> str:
    """$CHROME, else the newest Playwright headless shell (as scripts/tui-screenshot.sh)."""
    if os.environ.get("CHROME"):
        return os.environ["CHROME"]
    found = glob.glob(os.path.expanduser("~/.cache/ms-playwright/chromium_headless_shell-*/*/chrome-headless-shell"))
    found += glob.glob(os.path.expanduser(
        "~/Library/Caches/ms-playwright/chromium_headless_shell-*/*/chrome-headless-shell"))
    if not found:
        raise FileNotFoundError("no headless Chromium: set $CHROME or install Playwright's chromium-headless-shell")
    return max(found, key=lambda p: int(re.search(r"headless_shell-(\d+)", p).group(1)))


def png_size(path) -> tuple[int, int]:
    """Width and height from a PNG's IHDR chunk."""
    with open(path, "rb") as f:
        head = f.read(24)
    if head[:8] != b"\x89PNG\r\n\x1a\n" or head[12:16] != b"IHDR":
        raise ValueError(f"{path}: not a PNG")
    return struct.unpack(">II", head[16:24])


def render_png(buf: Buffer, png_path, html_path=None, scale: int = 2, **opts) -> Path:
    png_path = Path(png_path).absolute()
    png_path.parent.mkdir(parents=True, exist_ok=True)
    html_path = Path(html_path) if html_path else HTML_DIR / (png_path.stem + ".html")
    render_html(buf, html_path, **opts)
    w, h = page_size(buf, opts.get("cell_w", CELL_W), opts.get("cell_h", CELL_H), opts.get("padding", PADDING))
    chrome = find_chrome()
    cmd = [chrome]
    if "headless-shell" not in os.path.basename(chrome):
        cmd.append("--headless")
    cmd += ["--no-sandbox", "--hide-scrollbars", f"--force-device-scale-factor={scale}",
            f"--window-size={w},{h}", "--virtual-time-budget=3000", "--allow-file-access-from-files",
            f"--screenshot={png_path}", f"file://{html_path.absolute()}"]
    if png_path.exists():
        png_path.unlink()
    res = subprocess.run(cmd, capture_output=True, text=True, timeout=120)
    if res.returncode != 0 or not png_path.exists():
        raise RuntimeError(f"chromium failed ({res.returncode}): {res.stderr[-2000:]}")
    got = png_size(png_path)
    if got != (scale * w, scale * h):
        raise RuntimeError(f"{png_path}: {got[0]}x{got[1]} px, expected {scale * w}x{scale * h}")
    return png_path
