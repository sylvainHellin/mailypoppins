import re
import struct
import sys
import tempfile
import unittest
import zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from tuikit import (BOLD, DIM, FONT_DIR, ITALIC, Buffer, Rect, bg, char_width, fg, page_size,  # noqa: E402
                    render_html, render_png, text_width, truncate)

ICON = "\uf0c6"  # paperclip, BMP private use
ICON15 = "\U000f045a"  # reply, plane 15


def row(buf: Buffer, y: int) -> str:
    return "".join(c.ch for c in buf.cells[y])


class Width(unittest.TestCase):
    def test_char_widths(self):
        self.assertEqual(char_width("a"), 1)
        self.assertEqual(char_width("山"), 2)
        self.assertEqual(char_width("ü"), 1)
        self.assertEqual(char_width(ICON), 1)
        self.assertEqual(char_width(ICON15), 1)
        self.assertEqual(char_width("\u0301"), 0)
        self.assertEqual(text_width("山田 花子"), 9)

    def test_truncate_ascii(self):
        self.assertEqual(truncate("Hello world", 20), "Hello world")
        self.assertEqual(truncate("Hello world", 5), "Hell…")
        self.assertEqual(truncate("Hello world", 5, ellipsis="..."), "He...")
        self.assertEqual(truncate("Hello", 0), "")

    def test_truncate_cjk(self):
        self.assertEqual(truncate("山田花子", 5), "山田…")  # 2+2+1
        self.assertEqual(truncate("山田花子", 4), "山…")  # a wide char never half-fits
        self.assertLessEqual(text_width(truncate("山田花子", 4)), 4)

    def test_truncate_icon(self):
        self.assertEqual(truncate(ICON + "abcdef", 4), ICON + "ab…")
        self.assertEqual(truncate(ICON15 + ICON + "x", 3), ICON15 + ICON + "x")
        self.assertEqual(truncate(ICON15 + ICON + "xy", 3), ICON15 + ICON + "…")

    def test_put_truncates_and_aligns(self):
        b = Buffer(12, 2)
        end = b.put(0, 0, "山田花子と凧", max_width=7)
        self.assertTrue(row(b, 0).startswith("山田花…"), row(b, 0))
        self.assertEqual(end, 7)
        b.put(0, 1, "abc", max_width=12, align="right")
        self.assertEqual(row(b, 1), " " * 9 + "abc")


class Clipping(unittest.TestCase):
    def test_right_and_left_edge(self):
        b = Buffer(10, 3)
        b.put(7, 0, "abcdef")
        self.assertEqual(row(b, 0), "       abc")
        b.put(-2, 1, "abcdef")
        self.assertEqual(row(b, 1), "cdef      ")

    def test_wide_char_at_edge_is_dropped(self):
        b = Buffer(10, 1)
        b.put(8, 0, "x山")
        self.assertEqual(row(b, 0), "        x ")

    def test_outside_rows_and_rects(self):
        b = Buffer(4, 2)
        b.put(0, 5, "nope")
        b.put(0, -1, "nope")
        b.fill(Rect(-3, -3, 20, 20), fg("#fff"), "#")
        self.assertEqual(b.to_text(), "####\n####")
        b.box(Rect(2, 1, 10, 10))
        self.assertEqual(row(b, 1), "##╭─")

    def test_clip_context(self):
        b = Buffer(10, 1)
        with b.clip(Rect(2, 0, 3, 1)):
            b.put(0, 0, "abcdefgh")
        self.assertEqual(row(b, 0), "  cde     ")
        b.put(0, 0, "z")  # clip is gone after the block
        self.assertEqual(row(b, 0)[0], "z")


class Boxes(unittest.TestCase):
    def test_rounded_corners_and_title(self):
        b = Buffer(12, 4)
        inner = b.box(Rect(0, 0, 12, 4), "rounded", title=" Mail ", bottom_title=" 3 ")
        self.assertEqual(inner, Rect(1, 1, 10, 2))
        lines = b.to_text().split("\n")
        self.assertEqual(lines[0], "╭ Mail ────╮")
        self.assertEqual(lines[1], "│          │")
        self.assertEqual(lines[3], "╰─── 3 ────╯")

    def test_title_alignment_and_cut(self):
        b = Buffer(12, 2)
        b.box(Rect(0, 0, 12, 2), title=" Mail ", title_align="right")
        self.assertEqual(row(b, 0), "╭──── Mail ╮")
        b = Buffer(8, 2)
        b.box(Rect(0, 0, 8, 2), title="A long title")
        self.assertEqual(row(b, 0), "╭A lon…╮")

    def test_joints(self):
        b = Buffer(7, 4)
        r = Rect(0, 0, 7, 4)
        b.box(r, "square")
        b.hline(0, 2, 7, ends=True, border="square")
        b.vline(3, 2, 2, ends=True, border="square")
        self.assertEqual(b.to_text().split("\n")[2:], ["├──┬──┤", "└──┴──┘"])


class Geometry(unittest.TestCase):
    def test_splits_sum_to_parent(self):
        parent = Rect(3, 2, 97, 41)
        cases = [(10, None), ("30%", None, 12), (0.25, "75%"), (None, None, None),
                 ("33%", "33%", None), (1, 2, "*", "*")]
        for sizes in cases:
            for gap in (0, 1):
                cols = parent.split_h(*sizes, gap=gap)
                self.assertEqual(sum(c.w for c in cols) + gap * (len(cols) - 1), parent.w, (sizes, gap))
                self.assertEqual(cols[0].x, parent.x)
                self.assertEqual(cols[-1].right, parent.right)
                rows = parent.split_v(*sizes, gap=gap)
                self.assertEqual(sum(r.h for r in rows) + gap * (len(rows) - 1), parent.h, (sizes, gap))
                self.assertEqual(rows[-1].bottom, parent.bottom)

    def test_inner_and_center(self):
        self.assertEqual(Rect(0, 0, 10, 6).inner(2, 1), Rect(2, 1, 6, 4))
        self.assertEqual(Rect(0, 0, 10, 6).center(4, 2), Rect(3, 2, 4, 2))


class Styles(unittest.TestCase):
    def test_combine_and_dim_all(self):
        s = fg("#111111") + BOLD + fg("#222222")
        self.assertEqual((s.fg, s.bold), ("#222222", True))
        b = Buffer(3, 1)
        b.put_spans(0, 0, [("a", BOLD), "b", ("c", fg("#ff0000"))])
        self.assertEqual([c.bold for c in b.cells[0]], [True, False, False])
        b.dim_all()
        self.assertTrue(all(c.dim for c in b.cells[0]))
        self.assertTrue(b.cells[0][0].bold)
        self.assertEqual(DIM.dim, True)


class Png(unittest.TestCase):
    def check(self, cols, rows, **opts):
        buf = Buffer(cols, rows)
        buf.box(buf.rect, title=" 山 \uf0c6 ")
        with tempfile.TemporaryDirectory(dir="/var/tmp") as d:
            out = render_png(buf, Path(d) / "t.png", html_path=Path(d) / "t.html", **opts)
            with open(out, "rb") as f:
                head = f.read(24)
        self.assertEqual(head[:8], b"\x89PNG\r\n\x1a\n")
        w, h = struct.unpack(">II", head[16:24])
        cw, ch, pad = opts.get("cell_w", 9), opts.get("cell_h", 19), opts.get("padding", 12)
        self.assertEqual((w, h), (2 * (cols * cw + 2 * pad), 2 * (rows * ch + 2 * pad)))
        self.assertEqual((w // 2, h // 2), page_size(buf, cw, ch, pad))

    def test_default_size(self):
        self.check(13, 4)

    def test_custom_cell_and_padding(self):
        self.check(20, 3, cell_w=10, cell_h=21, font_size=16, padding=5)


def read_png(path) -> tuple[int, int, list[bytes]]:
    """Width, height and RGBA rows of an 8-bit RGB or RGBA PNG (stdlib only)."""
    data = Path(path).read_bytes()
    pos, idat = 8, b""
    w = h = color = 0
    while pos < len(data):
        n, kind = struct.unpack(">I4s", data[pos:pos + 8])
        chunk = data[pos + 8:pos + 8 + n]
        if kind == b"IHDR":
            w, h, depth, color = struct.unpack(">IIBB", chunk[:10])
            assert depth == 8 and color in (2, 6), (depth, color)
        elif kind == b"IDAT":
            idat += chunk
        pos += 12 + n
    bpp = 4 if color == 6 else 3
    raw, stride, rows, prev = zlib.decompress(idat), w * bpp, [], bytearray(w * bpp)
    for y in range(h):
        ft, line = raw[y * (stride + 1)], bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for i in range(stride):
            a = line[i - bpp] if i >= bpp else 0
            b, c = prev[i], prev[i - bpp] if i >= bpp else 0
            if ft == 1:
                line[i] = (line[i] + a) & 255
            elif ft == 2:
                line[i] = (line[i] + b) & 255
            elif ft == 3:
                line[i] = (line[i] + (a + b) // 2) & 255
            elif ft == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(bytes(line) if bpp == 4 else bytes(v for px in range(w) for v in (*line[px * 3:px * 3 + 3], 255)))
        prev = line
    return w, h, rows


class Italic(unittest.TestCase):
    """Italic cells use the real JetBrains Mono Italic face, unclipped, on the same grid."""

    def test_css_registers_italic_face_of_base_family(self):
        with tempfile.TemporaryDirectory(dir="/var/tmp") as d:
            html = render_html(Buffer(2, 1), Path(d) / "t.html", fonts=[("Extra", str(FONT_DIR / "JetBrainsMono-Variable.woff2"))]).read_text()
        faces = re.findall(r"@font-face\{([^}]*)\}", html)
        italic = [f for f in faces if "font-family:'JetBrains Mono'" in f and "font-style:italic" in f]
        self.assertEqual(len(italic), 1, faces)
        self.assertIn("font-weight:100 800", italic[0])
        self.assertIn("JetBrainsMono-Italic-Variable.woff2", italic[0])
        upright = [f for f in faces if "font-family:'JetBrains Mono'" in f and "font-style:italic" not in f]
        self.assertEqual(len(upright), 1, faces)
        self.assertTrue(any("font-family:'Extra'" in f for f in faces))

    def render(self, buf):
        with tempfile.TemporaryDirectory(dir="/var/tmp") as d:
            return read_png(render_png(buf, Path(d) / "t.png", html_path=Path(d) / "t.html"))

    def test_overhang_is_drawn_not_clipped(self):
        # Bold italic W reaches 0.66 em right of its origin, past the 0.6 em cell:
        # a clipped cell leaves the next cell's pixels at the background colour.
        sel = "#204060"
        buf = Buffer(4, 2, fg="#ffffff", bg="#000000")
        buf.put(0, 0, "W", BOLD + ITALIC)
        buf.fill(Rect(0, 1, 4, 1), bg(sel))
        buf.put(0, 1, "W", BOLD + ITALIC)  # the next cell paints its own background
        w, h, rows = self.render(buf)
        x0 = 2 * (12 + 9)  # first device column of cell 1
        for r, back in ((0, (0, 0, 0)), (1, (0x20, 0x40, 0x60))):
            y0, y1 = 2 * (12 + 19 * r), 2 * (12 + 19 * (r + 1))
            inked = [(x, y) for y in range(y0, y1) for x in (x0, x0 + 1)
                     if tuple(rows[y][4 * x:4 * x + 3]) != back]
            self.assertTrue(inked, f"row {r}: no ink right of the italic cell")

    def test_mixed_row_keeps_column_alignment(self):
        buf = Buffer(12, 2, fg="#ffffff", bg="#000000")
        buf.fill(Rect(0, 0, 10, 2), bg("#ff0000"))
        buf.put(0, 0, "declinedxx")
        buf.put_spans(0, 1, [("de", ITALIC), "cl", ("in", BOLD + ITALIC), "ed", ("xx", ITALIC)])
        w, h, rows = self.render(buf)

        def red_edge(y):
            line = rows[y]
            return max(x for x in range(w) if tuple(line[4 * x:4 * x + 3]) == (255, 0, 0))

        edges = [red_edge(2 * (12 + 19 * r) + 1) for r in (0, 1)]
        self.assertEqual(edges[0], edges[1])
        self.assertEqual(edges[0], 2 * (12 + 10 * 9) - 1)


if __name__ == "__main__":
    unittest.main()
