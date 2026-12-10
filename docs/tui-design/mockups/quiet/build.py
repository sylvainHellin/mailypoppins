"""Direction A, `quiet`: no frames, surfaces and whitespace.

Run from the repo root:  uv run python docs/tui-design/mockups/quiet/build.py
Writes docs/tui-design/figures/quiet-0N-<screen>.png and prints a WCAG contrast table.
"""

from __future__ import annotations

import sys
import textwrap
from datetime import datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
TR = HERE.parent.parent  # docs/tui-design
sys.path.insert(0, str(TR / "mockups" / "kit"))

import fixture as fx  # noqa: E402
from tuikit import (  # noqa: E402
    BOLD, ITALIC, STRIKE, UNDERLINE, Buffer, Rect, Style, bg, fg, render_png, text_width, truncate,
)

FIG = TR / "figures"
I = fx.ICONS

# --------------------------------------------------------------------------
# Palette

C = {
    "canvas": "#0C1B33",
    "sunken": "#091528",
    "raised": "#142A4A",    # resting cursor row of an unfocused pane, active mailbox, attachment chips on canvas
    "focus": "#162F56",     # the whole focused pane
    "overlay": "#172F52",
    "hairline": "#25406A",  # cursor row of the focused pane, chips on the focused pane, palette rule
    "chip_hi": "#33568A",   # a count chip on the focused cursor row
    "shadow": "#040A15",
    "text": "#F4F1E8",
    "muted": "#B4BFCE",
    "faint": "#7D8BA3",
    "accent": "#FF6700",
    "link": "#6DB6DA",
    "error": "#FF7A85",
    "success": "#8FD19E",
}

# Variant B: the content of an unfocused pane drops one text step. Faint is the floor and stays.
C["dim"] = "#98A4B7"   # muted, dimmed
DIM_MAP = {
    C["text"]: C["muted"],
    C["muted"]: C["dim"],
}


def mix(a: str, b: str, t: float) -> str:
    """`a` mixed into `b` at strength t (0 = b, 1 = a)."""
    pa = [int(a[i:i + 2], 16) for i in (1, 3, 5)]
    pb = [int(b[i:i + 2], 16) for i in (1, 3, 5)]
    return "#" + "".join(f"{round(x * t + y * (1 - t)):02X}" for x, y in zip(pa, pb))


C["link_dim"] = mix(C["link"], C["canvas"], 0.78)
C["success_dim"] = mix(C["success"], C["canvas"], 0.78)
C["accent_dim"] = mix(C["accent"], C["canvas"], 0.8)  # unread dots of an unfocused pane
DIM_MAP.update({C["link"]: C["link_dim"], C["success"]: C["success_dim"], C["accent"]: C["accent_dim"]})

# The week grid is the focused pane of the calendar: events mix into the focus tone.
CAL = {c.name: c.color for c in fx.CALENDARS}
TINT = {n: mix(col, C["focus"], 0.17) for n, col in CAL.items()}       # event fill
TINT_SEL = {n: mix(col, C["focus"], 0.22) for n, col in CAL.items()}   # selected event fill
TINT_TENT = {n: mix(col, C["focus"], 0.09) for n, col in CAL.items()}  # tentative event fill

# Panes abut: sidebar 0-23, list 24-79, reader 80-159. Inside the list, the sender column is 16 cells,
# 2 cells of gap, then subject and snippet; state glyphs end 2 cells before the 6-cell time column.
LAYOUT = dict(sidebar=24, gutter=0, list=56, pane_inset=4, right_margin=2, cursor_col=0, marker_col=2,
              row_lines=1, sender_w=16, col_gap=2, time_w=6, reader_text=74, hint_row=1)

INBOX_ICON = "\U000f0687"  # Material Design inbox tray; the fixture's U+F0172 reads as "()" at one cell


def lum(h: str) -> float:
    def f(c):
        c /= 255
        return c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4
    r, g, b = (int(h[i:i + 2], 16) for i in (1, 3, 5))
    return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b)


def ratio(a: str, b: str) -> float:
    la, lb = sorted((lum(a), lum(b)), reverse=True)
    return (la + 0.05) / (lb + 0.05)


def contrast_table() -> bool:
    """Print every foreground role on every background it is drawn on; True when all pass."""
    need = {"text": 4.5, "muted": 4.5, "faint": 3.0, "accent": 3.0, "link": 4.5, "error": 4.5, "success": 4.5,
            # variant B, unfocused panes: every dimmed text role keeps 4.5:1, the dimmed unread dot 3:1
            "dim": 4.5, "link_dim": 4.5, "success_dim": 4.5, "accent_dim": 3.0}
    used = {  # every background each foreground role is drawn on
        # focus = the focused pane; hairline = its cursor row, its chips, the palette's selected row
        "text": ["canvas", "sunken", "raised", "focus", "overlay", "hairline", "chip_hi"],
        "muted": ["canvas", "sunken", "raised", "focus", "overlay", "hairline"],
        "faint": ["canvas", "sunken", "raised", "focus", "overlay", "hairline"],
        "accent": ["canvas", "raised", "focus", "overlay", "hairline"],
        "link": ["canvas", "focus"],
        "error": ["canvas", "raised", "focus"],
        "success": ["canvas", "raised", "focus", "hairline"],
        "dim": ["canvas", "sunken", "raised"],
        "link_dim": ["canvas"],
        "success_dim": ["canvas", "raised"],
        "accent_dim": ["canvas", "raised"],
    }
    rows = [(f, b, need[f]) for f, bgs in used.items() for b in bgs]
    # The focused pane's title is accent text, so it needs 4.5:1, not the 3:1 of the bar and the dot.
    rows += [("accent", "focus", 4.5), ("accent", "canvas", 4.5)]
    # Variant B also turns text into muted on the chips of an unfocused pane (already listed: muted on hairline).
    # Calendar event fills: title in text, time in muted.
    for n in CAL:
        for label, table in (("tint", TINT), ("tint_sel", TINT_SEL), ("tint_tent", TINT_TENT)):
            rows.append(("text", f"{label}:{n}", 4.5))
            rows.append(("muted", f"{label}:{n}", 4.5))
    rows.append(("canvas", "muted", 4.5))  # the mode badge
    ok = True
    print(f"{'fg':<13}{'bg':<26}{'ratio':>7}  need  result")
    for f, b, n in rows:
        fh = C.get(f) or f
        if b.startswith("tint"):
            label, cal = b.split(":")
            bh = {"tint": TINT, "tint_sel": TINT_SEL, "tint_tent": TINT_TENT}[label][cal]
        else:
            bh = C[b]
        r = ratio(fh, bh)
        res = "pass" if r >= n else "FAIL"
        ok &= r >= n
        print(f"{f:<13}{b:<26}{r:7.2f}  {n:>4}  {res}")
    return ok


# --------------------------------------------------------------------------
# Small helpers

S_TEXT = fg(C["text"])
S_MUTED = fg(C["muted"])
S_FAINT = fg(C["faint"])
S_ACCENT = fg(C["accent"])


def rel_date(dt: datetime) -> str:
    days = (fx.TODAY - dt.date()).days
    if days == 0:
        return dt.strftime("%H:%M")
    if days == 1:
        return "Yesterday"
    if 1 < days < 7:
        return dt.strftime("%a")
    if dt.year == fx.TODAY.year:
        return f"{dt.day} {dt.strftime('%b')}"
    return f"{dt.day} {dt.strftime('%b')} {dt.year}"


HONORIFICS = ("Mr", "Mrs", "Miss", "Ms", "Dr", "Admiral", "Constable")


def short_name(name: str, address: str) -> str:
    if address == fx.ME[1]:
        return "me"
    first = name.split()[0]
    return name if first in HONORIFICS else first


def summarise(people, keep: int = 2) -> str:
    names = [short_name(n, a) for n, a in people]
    s = ", ".join(names[:keep])
    return s + (f" +{len(names) - keep}" if len(names) > keep else "")


def pane_title(buf: Buffer, x: int, y: int, w: int, title: str, focused: bool, right: str = "") -> None:
    buf.put(x, y, title.upper(), (S_ACCENT if focused else S_MUTED) + BOLD)
    if right:
        buf.put(x, y, right, S_FAINT, max_width=w, align="right")


def hint_bar(buf: Buffer, y: int, badge: str, hints, x0: int = 2, x1: int | None = None) -> None:
    """One line: a pill badge, then key/label pairs, always ending on Space Views."""
    x1 = buf.cols - LAYOUT["right_margin"] if x1 is None else x1
    hints = list(hints)
    sep = 3

    def width(hs):
        return 2 + len(badge) + 2 + 2 + sum(len(k) + 1 + len(v) for k, v in hs) + sep * (len(hs) - 1)

    while width(hints) > x1 - x0 and len(hints) > 2:
        hints.pop(-2)  # drop from the end of the middle, keep the closing Space Views
    x = buf.put(x0, y, I["pill_left"], fg(C["muted"]))
    x = buf.put(x, y, f" {badge} ", fg(C["canvas"]) + bg(C["muted"]) + BOLD)
    x = buf.put(x, y, I["pill_right"], fg(C["muted"])) + 2
    for i, (k, v) in enumerate(hints):
        x = buf.put(x, y, k, S_TEXT + BOLD) + 1
        x = buf.put(x, y, v, S_MUTED)
        if i < len(hints) - 1:
            x += sep


# --------------------------------------------------------------------------
# Sidebar (sunken tone, 24 cells)

VIEWS = [("Mail", I["email"]), ("Contacts", I["account_multiple"]), ("Calendar", I["invitation"])]


def sidebar_frame(buf: Buffer, h: int) -> Rect:
    r = Rect(0, 0, LAYOUT["sidebar"], h)
    buf.fill(r, bg(C["sunken"]))
    buf.put(2, 1, fx.ACTIVE_ACCOUNT.name.upper(), S_MUTED + BOLD)
    return r


def sidebar_views(buf: Buffer, r: Rect, view: str) -> None:
    y = r.bottom - 5
    buf.put(2, y, "VIEWS", S_FAINT)
    for i, (name, icon) in enumerate(VIEWS):
        yy = y + 1 + i
        on = name == view
        if on:
            buf.fill(Rect(r.x, yy, r.w, 1), bg(C["raised"]))
        st = (S_TEXT + BOLD) if on else S_MUTED
        buf.put(2, yy, icon, st)
        buf.put(4, yy, name, st)


def sidebar_mail(buf: Buffer, h: int, active: str = "Inbox") -> None:
    r = sidebar_frame(buf, h)
    y = 3
    folders_started = False
    for mb in fx.MAILBOXES:
        if mb.kind == "folder" and not folders_started:
            folders_started = True
            y += 1
            buf.put(2, y, "FOLDERS", S_FAINT)
            y += 1
        on = mb.name == active
        if on:
            buf.fill(Rect(r.x, y, r.w, 1), bg(C["raised"]))
        st = (S_TEXT + BOLD) if on else S_MUTED
        buf.put(2, y, INBOX_ICON if mb.icon == I["inbox"] else mb.icon, st)
        buf.put(4, y, mb.name, st, max_width=r.w - 6 - (len(str(mb.unread)) + 1 if mb.unread else 0))
        if mb.unread:
            buf.put(4, y, str(mb.unread), (S_TEXT + BOLD) if on else S_MUTED, max_width=r.w - 6, align="right")
        y += 1
    sidebar_views(buf, r, "Mail")


# --------------------------------------------------------------------------
# Message list (two-line rows, day groups)

GLYPH_ORDER = ["invitation", "answered", "forwarded", "note_open", "note_handed_off", "note_done",
               "attachment", "flag"]


def glyph_style(name: str) -> Style:
    if name == "flag":
        return S_TEXT
    if name == "note_done":
        return fg(C["success"])
    return S_MUTED


def chip_tone(row_bg: str) -> str:
    """A chip sits one step above the row it is on."""
    return C["chip_hi"] if row_bg == C["hairline"] else C["hairline"]


def count_chip(buf: Buffer, x: int, y: int, label: str, row_bg: str) -> int:
    """A conversation count as a small pill: rounded caps around the digits, one tone above the row."""
    tone = chip_tone(row_bg)
    x = buf.put(x, y, I["pill_left"], fg(tone) + bg(row_bg))
    x = buf.put(x, y, label, S_TEXT + bg(tone))
    return buf.put(x, y, I["pill_right"], fg(tone) + bg(row_bg))


def list_date(dt: datetime) -> str:
    """The time column: the day-group header already names the day, so today and yesterday show the time,
    this week the weekday, anything older the date."""
    b = fx.bucket(dt)
    if b in ("Today", "Yesterday"):
        return dt.strftime("%H:%M")
    if b == "This week":
        return dt.strftime("%a")
    return rel_date(dt)


def list_row(buf: Buffer, x: int, y: int, w: int, m, cursor: str | None, pane_bg: str) -> None:
    """One line per message. cursor: None, "focus" (hairline tone + orange bar) or "rest" (raised tone only,
    the pane is not focused)."""
    row_bg = pane_bg
    if cursor:
        row_bg = C["hairline"] if cursor == "focus" else C["raised"]
        buf.fill(Rect(x, y, w, 1), bg(row_bg))
        if cursor == "focus":
            buf.put(x, y, "▌", S_ACCENT)
    gap, tw = LAYOUT["col_gap"], LAYOUT["time_w"]
    tx, right = x + LAYOUT["pane_inset"], x + w - LAYOUT["right_margin"]  # text ends at right - 1
    if m.unread:
        buf.put(x + 2, y, I["unread"], S_ACCENT)
    buf.put(right - tw, y, list_date(m.date), S_TEXT if m.unread else S_MUTED, max_width=tw, align="right")
    zone_end = right - tw - gap  # state glyphs end here, right-aligned, one space apart
    glyphs = [g for g in GLYPH_ORDER if g in m.flags]
    gx = zone_end
    for g in reversed(glyphs):
        gx -= 1
        buf.put(gx, y, I[g], glyph_style(g))
        gx -= 1
    subj_end = gx + 1 - gap if glyphs else zone_end
    # sender column, with the conversation count chip after the name
    count = f"{m.members}" if m.members > 1 else ""
    name_w = LAYOUT["sender_w"] - (text_width(count) + 3 if count else 0)
    end = buf.put(tx, y, m.sender, (S_TEXT + BOLD) if m.unread else S_TEXT, max_width=name_w)
    if count:
        count_chip(buf, end + 1, y, count, row_bg)
    sx = tx + LAYOUT["sender_w"] + gap
    room = subj_end - sx
    subject = m.subject
    if text_width(subject) > room:  # cut, without a space or a comma left hanging before the ellipsis
        subject = truncate(subject, room)[:-1].rstrip(" ,:;") + "…"
    spans = [(subject, S_TEXT if m.unread else S_MUTED)]
    if room - text_width(m.subject) - 2 >= 8:  # a snippet shorter than a word or two is noise
        spans.append(("  " + m.snippet, S_FAINT))
    buf.put_spans(sx, y, spans, max_width=room)


def list_pane(buf: Buffer, pane: Rect, msgs, cursor_id: int, focused: bool, title: str = "Inbox",
              right: str = "", raise_focus: bool = True) -> None:
    """raise_focus=False keeps a focused pane on canvas, for a screen where it is the only pane."""
    pane_bg = C["canvas"]
    if focused and raise_focus:
        pane_bg = C["focus"]
        buf.fill(pane, bg(pane_bg))
    tx = pane.x + LAYOUT["pane_inset"]
    pane_title(buf, tx, pane.y + 1, pane.right - LAYOUT["right_margin"] - tx, title, focused, right)
    y = pane.y + 3
    group = None
    for m in msgs:
        b = fx.bucket(m.date)
        need = 1 + (2 if b != group else 0) - (1 if group is None else 0)
        if y + need > pane.bottom:
            break
        if b != group:
            if group is not None:
                y += 1
            buf.put(tx, y, b.upper(), S_FAINT)
            y += 1
            group = b
        list_row(buf, pane.x, y, pane.w, m, ("focus" if focused else "rest") if m.id == cursor_id else None,
                 pane_bg)
        y += 1


# --------------------------------------------------------------------------
# Reading area

def body_parts(lines):
    """Split the reader body into main text, the quoted block and the signature."""
    q = next(i for i, l in enumerate(lines) if l.startswith("On ") and l.endswith("wrote:"))
    qe = q + 1
    while qe < len(lines) and lines[qe].startswith(">"):
        qe += 1
    sig = next(i for i, l in enumerate(lines) if l == "--")
    main = lines[:q]
    while main and not main[-1].strip():
        main.pop()
    return main, qe - q, lines[sig:]


def reflow(lines, w: int):
    """Rewrap the fixture's pre-broken body to width w: paragraphs joined, bullets with a hanging indent,
    links and blank lines kept as they are."""
    out, para = [], []

    def flush():
        if para:
            first = para[0]
            if first.lstrip().startswith("•"):
                lead = first[: len(first) - len(first.lstrip())]
                out.extend(textwrap.wrap(" ".join(p.strip() for p in para), w, initial_indent=lead,
                                         subsequent_indent=lead + "  "))
            else:
                out.extend(textwrap.wrap(" ".join(para), w))
            para.clear()

    for line in lines:
        if not line.strip() or line.strip() in fx.READER.links:
            flush()
            out.append(line)
        else:
            # a new bullet, or a line after a short one (a closing such as "Best regards,"), starts afresh
            if line.lstrip().startswith("•") or (para and len(para[-1]) < 60):
                flush()
            para.append(line)
    flush()
    return out


def body_line(buf: Buffer, x: int, y: int, w: int, line: str) -> None:
    style = S_TEXT
    if any(line.strip() == l for l in fx.READER.links):
        style = fg(C["link"]) + Style(underline="plain", underline_color=C["link"])
    buf.put(x, y, line, style, max_width=w)


def chips(buf: Buffer, x: int, y: int, atts, base_bg: str) -> int:
    """Attachment chips: raised on canvas, hairline on the focused pane."""
    tone = C["hairline"] if base_bg == C["focus"] else C["raised"]
    for a in atts:
        x = buf.put(x, y, I["pill_left"], fg(tone) + bg(base_bg))
        x = buf.put(x, y, f"{I['attachment']} ", S_MUTED + bg(tone))
        x = buf.put(x, y, a.name, S_TEXT + bg(tone))
        x = buf.put(x, y, f"  {a.size}", S_MUTED + bg(tone))
        x = buf.put(x, y, I["pill_right"], fg(tone) + bg(base_bg)) + 2
    return x


def fold_line(buf: Buffer, x: int, y: int, n: int, extra: str = "") -> None:
    x = buf.put(x, y, f"▸ {n} quoted lines", S_MUTED)
    if extra:
        buf.put(x + 4, y, extra, S_MUTED)


def reader_pane(buf: Buffer, pane: Rect, focused: bool) -> None:
    R = fx.READER
    pane_bg = C["focus"] if focused else C["canvas"]
    if focused:
        buf.fill(pane, bg(pane_bg))
    tx, right = pane.x + LAYOUT["pane_inset"], pane.right - LAYOUT["right_margin"]
    w = right - tx
    pane_title(buf, tx, pane.y + 1, w, "Message", focused, "3 of 5 in conversation")
    y = pane.y + 3
    for part in textwrap.wrap(R.subject, w):
        buf.put(tx, y, part, S_TEXT + BOLD)
        y += 1
    y += 1
    end = buf.put(tx, y, R.sender, S_TEXT + BOLD)
    buf.put(end + 2, y, R.address, S_FAINT, max_width=right - end - 16)
    buf.put(tx, y, f"Today {rel_date(R.date)}", S_MUTED, max_width=w, align="right")
    y += 1
    buf.put_spans(tx, y, [("to ", S_FAINT), (summarise(R.to), S_MUTED), ("   cc ", S_FAINT),
                          (summarise(R.cc), S_MUTED)], max_width=w)
    y += 2
    chips(buf, tx, y, R.attachments, pane_bg)
    y += 2
    main, nq, sig = body_parts(R.body)
    for line in reflow(main, w):
        body_line(buf, tx, y, w, line)
        y += 1
    y += 1
    fold_line(buf, tx, y, nq)
    y += 2
    for line in sig:
        buf.put(tx, y, line, S_FAINT, max_width=w)
        y += 1


# --------------------------------------------------------------------------
# Screens

W, H = 160, 44
FOOT = 2  # the hint bar row plus one blank row of bottom padding


def mail_columns(rows: int):
    g = LAYOUT["gutter"]
    x_list = LAYOUT["sidebar"] + g
    x_read = x_list + LAYOUT["list"] + g
    h = rows - FOOT
    return Rect(x_list, 0, LAYOUT["list"], h), Rect(x_read, 0, W - x_read, h), h


def new_buf(cols: int = W, rows: int = H) -> Buffer:
    return Buffer(cols, rows, fg=C["text"], bg=C["canvas"])


GEORGE = fx.INBOX[0]
unread_total = sum(m.unread for m in fx.INBOX)


HINTS_READER = [("j/k", "Scroll"), ("J/K", "Next/prev"), ("r", "Reply"), ("a", "Archive"), ("d", "Delete"),
                (":", "Palette"), ("Space", "Views")]


def dim_pane(buf: Buffer, r: Rect) -> None:
    """Variant B: drop every text colour in an unfocused pane one step (DIM_MAP); faint stays."""
    for y in range(r.y, r.bottom):
        for x in range(r.x, r.right):
            c = buf.cells[y][x]
            col = (c.fg or buf.fg).upper()
            if col in DIM_MAP:
                c.fg = DIM_MAP[col]


def screen_mail(focus: str = "list", dim: bool = False) -> Buffer:
    """focus: "list", "reader" or "none" (an overlay holds it). dim=True draws variant B (unfocused panes
    dimmed one step)."""
    buf = new_buf()
    lst, rd, h = mail_columns(H)
    sidebar_mail(buf, h)
    list_pane(buf, lst, fx.INBOX, GEORGE.id, focused=focus == "list", right=f"{fx.MAILBOXES[0].unread} unread")
    reader_pane(buf, rd, focused=focus == "reader")
    if dim:
        dim_pane(buf, Rect(0, 0, LAYOUT["sidebar"], h))
        dim_pane(buf, rd if focus == "list" else lst)
    if focus == "list":
        hint_bar(buf, H - 2, fx.HINT_BADGE, fx.HINTS_MAIL_LIST, x0=2)
    else:
        hint_bar(buf, H - 2, "MAIL", HINTS_READER)
    return buf


def conv_date(dt: datetime) -> str:
    d = rel_date(dt)
    return d if (fx.TODAY - dt.date()).days == 0 else f"{d} {dt.strftime('%H:%M')}"


SYNC_WORD = {"synced": "synced", "pending": "pending", "conflict": "conflict", "failed": "failed"}


def conversation_pane(buf: Buffer, pane: Rect, cursor: int) -> None:
    conv, R = fx.CONVERSATION, fx.READER
    buf.fill(pane, bg(C["focus"]))  # the conversation pane has the focus on this screen
    tx, right = pane.x + LAYOUT["pane_inset"], pane.right - LAYOUT["right_margin"]
    w = right - tx
    boxes = []
    for m in conv.members:
        if m.mailbox not in boxes:
            boxes.append(m.mailbox)
    pane_title(buf, tx, pane.y + 1, w, "Conversation", True, f"{len(conv.members)} messages")
    y = pane.y + 3
    buf.put(tx, y, conv.subject, S_TEXT + BOLD, max_width=w)
    y += 1
    people = len({m.address for m in conv.members})
    buf.put(tx, y, f"{people} people   in {', '.join(boxes)}", S_FAINT, max_width=w)
    y += 2
    for i, m in enumerate(conv.members):
        on = i == cursor
        if on:
            buf.fill(Rect(pane.x, y, pane.w, 2), bg(C["hairline"]))
            buf.put(pane.x, y, "▌", S_ACCENT)
            buf.put(pane.x, y + 1, "▌", S_ACCENT)
        if m.unread:
            buf.put(pane.x + 2, y, I["unread"], S_ACCENT)
        me = m.address == fx.ME[1]
        name = "Mary Poppins (me)" if me else m.sender
        x = buf.put(tx, y, name, S_TEXT + BOLD if (m.unread or on) else S_TEXT)
        date = conv_date(m.date)
        buf.put(tx, y, date, S_TEXT if m.unread else S_MUTED, max_width=w, align="right")
        tag_r = right - text_width(date) - 3
        if m.draft_sync:
            word = SYNC_WORD[m.draft_sync]
            st = {"synced": fg(C["success"]), "pending": S_MUTED}.get(m.draft_sync, fg(C["error"]))
            tag = f"{I['sync_' + m.draft_sync]} {word}"
            buf.put(tag_r - text_width(tag), y, tag, st)
            tag_r -= text_width(tag) + 3
        box_icon = {"Inbox": INBOX_ICON, "Sent": I["sent"], "Drafts": I["draft"]}[m.mailbox]
        tag = f"{box_icon} {m.mailbox}"
        buf.put(tag_r - text_width(tag), y, tag, S_FAINT)
        if on:
            buf.put_spans(tx, y + 1, [("to ", S_FAINT), (summarise(R.to), S_MUTED), ("   cc ", S_FAINT),
                                      (summarise(R.cc), S_MUTED)], max_width=w)
            y += 3
            chips(buf, tx, y, R.attachments, C["focus"])
            y += 2
            main, nq, _ = body_parts(R.body)
            for line in reflow(main, w):
                body_line(buf, tx, y, w, line)
                y += 1
            y += 1
            fold_line(buf, tx, y, nq, "signature hidden")
            y += 2
        else:
            buf.put(tx, y + 1, m.snippet, S_MUTED if m.unread else S_FAINT, max_width=w)
            y += 3


def screen_conversation() -> Buffer:
    buf = new_buf()
    lst, rd, h = mail_columns(H)
    sidebar_mail(buf, h)
    list_pane(buf, lst, fx.INBOX, GEORGE.id, focused=False, right=f"{fx.MAILBOXES[0].unread} unread")
    conversation_pane(buf, rd, cursor=2)
    hint_bar(buf, H - 2, "MAIL", HINTS_READER)
    return buf


# --------------------------------------------------------------------------
# Calendar

CALW = dict(hours_x=28, days_x=32, day_w=17, day_gap=1, header_y=3, allday_y=4, grid_y=6,
            first_hour=8, last_hour=23, rows_per_hour=2, overlap_offset=2)
SELECTED = "Q3 ledger with George"


def cal_row(dt: datetime, up: bool = False) -> int:
    half = (dt.hour - CALW["first_hour"]) * 2 + dt.minute // 30
    if up and dt.minute % 30:
        half += 1
    return CALW["grid_y"] + half


def day_x(i: int) -> int:
    return CALW["days_x"] + i * (CALW["day_w"] + CALW["day_gap"])


def swatch(name: str) -> str:
    return mix(CAL[name], C["canvas"], 0.62)


def event_fill(e) -> str:
    if e.title == SELECTED:
        return TINT_SEL[e.calendar]
    return (TINT_TENT if e.status in ("tentative", "cancelled") else TINT)[e.calendar]


def grid_end() -> int:
    return CALW["grid_y"] + (CALW["last_hour"] - CALW["first_hour"]) * CALW["rows_per_hour"]


def covered_later(e) -> bool:
    """True when a later event on the same day starts inside e and will cover its second row onwards."""
    return not e.all_day and any(o is not e and not o.all_day and o.start.date() == e.start.date()
                                 and e.start < o.start < e.end for o in fx.WEEK_EVENTS)


def event_block(buf: Buffer, e, x: int, w: int, y0: int, y1: int) -> None:
    sel = e.title == SELECTED
    tent = e.status == "tentative"
    canc = e.status == "cancelled"
    declined = e.my_response == "declined"
    fill = event_fill(e)
    clipped = y1 > grid_end() and not e.all_day
    y1 = min(y1, grid_end()) if not e.all_day else y1
    buf.fill(Rect(x, y0, w, y1 - y0), bg(fill))
    tx, tw = x + 1, w - 2
    if sel:
        for yy in range(y0, y1):
            buf.put(x, yy, "▌", S_ACCENT)
    if tent:
        for yy in range(y0, y1):
            buf.put(x, yy, "░", fg(swatch(e.calendar)))
        tx, tw = x + 2, w - 3
    title_st = S_TEXT + (BOLD if sel else Style())
    if canc:
        title_st = S_MUTED + STRIKE
    if tent:
        title_st = S_TEXT + ITALIC
    if declined:
        title_st = S_MUTED
    title = e.title
    if e.my_response == "needs-action":
        title = f"{I['invitation']} {title}"
    if covered_later(e):
        # a later event covers this one from its second row: the start time moves up to the title row
        lines = [[(f"{e.start:%H:%M} ", S_MUTED), (title, title_st)]]
    else:
        lines = [[(title, title_st)], [(f"{e.start:%H:%M}–{e.end:%H:%M}", S_MUTED)]]
    if tent:
        lines.append([("tentative", S_MUTED + ITALIC)])
    elif declined:
        lines.append([("declined", S_MUTED)])
    elif e.location:
        lines.append([(e.location, S_MUTED)])
    for i, spans in enumerate(lines[: y1 - y0]):
        # the title row of a covered event gives up its right padding so "HH:MM" and the first words fit
        buf.put_spans(tx, y0 + i, spans, max_width=tw + (1 if i == 0 and covered_later(e) else 0))
    if clipped:  # the event runs past the last grid row
        buf.put(x + w - 2, y1 - 1, "↓", S_MUTED)


def week_pane(buf: Buffer, h: int) -> None:
    hx = CALW["hours_x"]
    last_x = day_x(6) + CALW["day_w"]
    buf.fill(Rect(LAYOUT["sidebar"], 0, W - LAYOUT["sidebar"], h), bg(C["focus"]))  # the focused week pane
    pane_title(buf, hx, 1, last_x - hx, "December 2026", True, "week 50   7 to 13 Dec")
    for i, d in enumerate(fx.WEEK):
        x = day_x(i)
        today = d == fx.TODAY
        label = f"{d:%a}".upper()
        st = S_ACCENT + BOLD if today else S_MUTED
        e = buf.put(x + 1, CALW["header_y"], label, st if today else S_FAINT)
        buf.put(e + 1, CALW["header_y"], str(d.day), st + BOLD)
    # hour labels
    for hr in range(CALW["first_hour"], CALW["last_hour"]):
        buf.put(hx, CALW["grid_y"] + (hr - CALW["first_hour"]) * 2, f"{hr:02d}", S_FAINT)
    # now line on today's column
    ti = fx.WEEK.index(fx.TODAY)
    ny = cal_row(fx.NOW)
    buf.put(day_x(ti), ny, "─" * CALW["day_w"], fg(C["muted"]))
    buf.put(day_x(ti) + 1, ny, f" {fx.NOW:%H:%M} ", S_TEXT + BOLD)
    # events
    for i, d in enumerate(fx.WEEK):
        evs = sorted((e for e in fx.WEEK_EVENTS if e.start.date() == d), key=lambda e: e.start)
        x = day_x(i)
        drawn = []
        for e in evs:
            if e.all_day:
                event_block(buf, e, x, CALW["day_w"], CALW["allday_y"], CALW["allday_y"] + 1)
                continue
            y0, y1 = cal_row(e.start), cal_row(e.end, up=True)
            under = [p for p in drawn if p.end > e.start]
            off = CALW["overlap_offset"] if under else 0
            event_block(buf, e, x + off, CALW["day_w"] - off, y0, y1)
            for p in under:  # the covered event keeps only its edge: clear its text left of the new block
                ye = min(y1, cal_row(p.end, up=True))
                buf.fill(Rect(x + 1, y0, off - 1, ye - y0), bg(event_fill(p)))
            drawn.append(e)
    # detail card of the selected event
    e = next(ev for ev in fx.WEEK_EVENTS if ev.title == SELECTED)
    card = Rect(hx - 2, h - 5, last_x - hx + 3, 4)  # 2 cells of the pane tone to its left and right
    buf.fill(card, bg(C["hairline"]))
    buf.put(card.x, card.y + 1, "▌", S_ACCENT)
    buf.put(card.x, card.y + 2, "▌", S_ACCENT)
    x = buf.put(hx, card.y + 1, e.title, S_TEXT + BOLD)
    buf.put(x + 3, card.y + 1, "■", fg(swatch(e.calendar)))
    buf.put(x + 5, card.y + 1, e.calendar, S_MUTED)
    resp = {"accepted": ("✓ accepted", fg(C["success"]))}[e.my_response]
    buf.put(hx, card.y + 1, resp[0], resp[1], max_width=card.right - 2 - hx, align="right")
    others = [ev for ev in fx.WEEK_EVENTS if ev is not e and ev.start.date() == e.start.date()
              and ev.start < e.end and ev.end > e.start]
    spans = [(f"Thu 10 Dec   {e.start:%H:%M}–{e.end:%H:%M}", S_MUTED), ("   at ", S_FAINT), (e.location, S_MUTED),
             ("   organised by ", S_FAINT), (e.organiser, S_MUTED)]
    if others:
        spans += [("   overlaps ", S_FAINT), (others[0].title, S_MUTED)]
    buf.put_spans(hx, card.y + 2, spans, max_width=card.right - 2 - hx)


def sidebar_calendar(buf: Buffer, h: int) -> None:
    r = sidebar_frame(buf, h)
    y = 3
    buf.put(2, y, "CALENDARS", S_FAINT)
    for c in fx.CALENDARS:
        y += 1
        buf.put(2, y, "■", fg(swatch(c.name)))
        buf.put(4, y, c.name, S_TEXT, max_width=r.w - 6)
    for label, day in (("TODAY", fx.TODAY), ("TOMORROW", fx.WEEK[4])):
        y += 2
        buf.put(2, y, label, S_FAINT)
        for e in sorted((e for e in fx.WEEK_EVENTS if e.start.date() == day), key=lambda e: e.start):
            y += 1
            buf.put(2, y, f"{e.start:%H:%M}", S_MUTED)
            buf.put(8, y, e.title, agenda_style(e), max_width=r.w - 9)
    sidebar_views(buf, r, "Calendar")


def agenda_style(e) -> Style:
    """The agenda title takes the grid block's tone: muted when declined, muted and struck through when cancelled."""
    if e.status == "cancelled":
        return S_MUTED + STRIKE
    if e.my_response == "declined":
        return S_MUTED
    return S_TEXT


def screen_calendar() -> Buffer:
    buf = new_buf()
    h = H - FOOT
    sidebar_calendar(buf, h)
    week_pane(buf, h)
    hints = [("j/k", "Events"), ("h/l", "Day/week"), ("t", "Go to today"), ("a/d/w", "Layout"), ("Enter", "Card"),
             ("V", "Respond"), ("c", "Calendars"), ("n", "New"), ("?", "Toggle this help"), ("Space", "Views")]
    hint_bar(buf, H - 2, "CALENDAR", hints, x0=2)
    return buf


# --------------------------------------------------------------------------
# Command palette over the dimmed mail view

def screen_palette() -> Buffer:
    buf = screen_mail(focus="none")  # the palette holds the focus: no pane behind it is raised
    buf.dim_all()
    cmds = [c for c in fx.PALETTE if "s" in c.name.lower()]  # the query "s", in palette order
    groups = len({c.group for c in cmds})
    pw = 72
    ph = 4 + len(cmds) + groups + (groups - 1) + 1  # pad, input, hairline, blank, list with headers, pad
    r = Rect((W - pw) // 2, (H - FOOT - ph) // 2, pw, ph)
    buf.fill(Rect(r.right, r.y + 1, 1, r.h), bg(C["shadow"]))
    buf.fill(Rect(r.x + 1, r.bottom, r.w, 1), bg(C["shadow"]))
    buf.fill(r, bg(C["overlay"]))
    ix, iright = r.x + 3, r.right - 3
    y = r.y + 1
    x = buf.put(ix, y, ":", S_ACCENT + BOLD)
    x = buf.put(x + 1, y, "s", S_TEXT)
    buf.put(x, y, "▏", S_TEXT)
    buf.put(ix, y, f"{len(cmds)} of {len(fx.PALETTE)}", S_FAINT, max_width=iright - ix, align="right")
    buf.hline(r.x + 1, y + 1, r.w - 2, fg(C["hairline"]), char="─")
    y += 3
    group = None
    for i, c in enumerate(cmds):
        if c.group != group:
            if group is not None:
                y += 1
            buf.put(ix, y, c.group.upper(), S_FAINT)
            y += 1
            group = c.group
        if i == 0:
            buf.fill(Rect(r.x, y, r.w, 1), bg(C["hairline"]))
            buf.put(r.x, y, "▌", S_ACCENT)
        base = S_TEXT + (BOLD if i == 0 else Style())
        k = c.name.lower().index("s")  # the matched character: bold, underlined in accent
        hit = base + BOLD + Style(underline="plain", underline_color=C["accent"])
        buf.put_spans(ix, y, [(c.name[:k], base), (c.name[k], hit), (c.name[k + 1:], base)],
                      max_width=iright - ix - 10)
        buf.put(ix, y, c.keys, S_MUTED, max_width=iright - ix, align="right")
        y += 1
    buf.fill(Rect(0, H - 2, W, 1), bg(C["canvas"]))
    hint_bar(buf, H - 2, "PALETTE", [("↑/↓", "Move"), ("Enter", "Run"), ("Esc", "Close"), ("Space", "Views")])
    return buf


# --------------------------------------------------------------------------
# Narrow terminal

def screen_narrow() -> Buffer:
    cols, rows = 80, 24
    buf = new_buf(cols, rows)
    pane = Rect(0, 0, cols, rows - FOOT - 1)
    list_pane(buf, pane, fx.INBOX, GEORGE.id, focused=True, title="Inbox",
              right=f"{fx.ACTIVE_ACCOUNT.name}   {fx.MAILBOXES[0].unread} unread", raise_focus=False)
    hint_bar(buf, rows - 2, fx.HINT_BADGE, fx.HINTS_MAIL_LIST, x0=2, x1=cols - 2)
    return buf


# --------------------------------------------------------------------------

SCREENS = [
    ("01-mail", screen_mail),
    ("02-conversation", screen_conversation),
    ("03-calendar", screen_calendar),
    ("04-palette", screen_palette),
    ("05-narrow", screen_narrow),
    ("07-mail-reader", lambda: screen_mail(focus="reader")),
    ("01b-mail", lambda: screen_mail(dim=True)),
    ("07b-mail-reader", lambda: screen_mail(focus="reader", dim=True)),
]


def blank(c) -> bool:
    return c.ch in (" ", "")


def layout_check(name: str, buf: Buffer) -> bool:
    """Read the cell buffer back: 2 empty cells at the right screen edge (and at the list's right edge on
    the split mail screens), and on the list one line per message with its columns aligned."""
    ok = True
    for y in range(buf.rows):
        if not all(blank(buf.cells[y][x]) for x in (buf.cols - 2, buf.cols - 1)):
            print(f"{name}: text within 2 cells of the right edge on row {y}")
            ok = False
    if buf.cols != W or name.startswith(("03", "04")):
        return ok
    lst, _, h = mail_columns(H)
    tx, right = lst.x + LAYOUT["pane_inset"], lst.right - LAYOUT["right_margin"]
    sx = tx + LAYOUT["sender_w"] + LAYOUT["col_gap"]
    rows = []
    for y in range(3, h):
        if not blank(buf.cells[y][tx]) and not blank(buf.cells[y][right - 1]):
            rows.append(y)
            # a message row: sender column ends, 2 blank cells, the subject starts at sx; the time ends at right-1
            if not (blank(buf.cells[y][sx - 2]) and blank(buf.cells[y][sx - 1]) and not blank(buf.cells[y][sx])):
                print(f"{name}: subject column misaligned on row {y}")
                ok = False
        if not all(blank(buf.cells[y][x]) for x in (lst.right - 2, lst.right - 1)):
            print(f"{name}: list text within 2 cells of the list's right edge on row {y}")
            ok = False
    print(f"{name}: {len(rows)} one-line message rows in the list (rows {rows[0]} to {rows[-1]})")
    return ok


def main() -> int:
    ok = contrast_table()
    only = sys.argv[1:]
    for name, fn in SCREENS:
        if only and name not in only:
            continue
        out = FIG / f"quiet-{name}.png"
        buf = fn()
        ok &= layout_check(name, buf)
        render_png(buf, out)
        print("wrote", f"docs/tui-design/figures/{out.name}")
    if not ok:
        print("contrast or layout: at least one check fails", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
