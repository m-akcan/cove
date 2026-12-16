#!/usr/bin/env python3
"""Turn an asciinema recording (.cast, v2 or v3) into an animated SVG.

    python3 docs/tools/cast2svg.py demo.cast docs/assets/demo.svg

Plays in real time (pauses are kept as recorded), then holds the last
frame and loops. Standard library only. A small terminal emulator handles
what CLI tools print: colors, cursor moves, line and screen erases.
"""
import json
import re
import sys
from html import escape

FONT = 14            # px
CW, LH = 8.43, 18    # cell width (0.602em of a typical monospace) and line height
PAD, BAR = 16, 30    # padding, title bar height
FRAME_GAP = 0.07     # events closer than this share a frame
HOLD = 3.0           # seconds the last frame stays before looping

BG, FG = "#1c1d21", "#d7dae0"
ANSI = ["#3b3f46", "#ef6b73", "#8fd18a", "#e5c07b", "#61afef", "#c678dd", "#56c2c9", "#d7dae0",
        "#5c6370", "#ff7b84", "#a6e3a1", "#f2d28b", "#82c1ff", "#d7a1ec", "#7ee0e6", "#ffffff"]


def xterm256(n):
    if n < 16:
        return ANSI[n]
    if n < 232:
        n -= 16
        v = [0, 95, 135, 175, 215, 255]
        return "#%02x%02x%02x" % (v[n // 36], v[n // 6 % 6], v[n % 6])
    g = 8 + (n - 232) * 10
    return "#%02x%02x%02x" % (g, g, g)


class Screen:
    def __init__(self, cols, rows):
        self.cols, self.rows = cols, rows
        self.cells = [[(" ", None, False)] * cols for _ in range(rows)]
        self.x = self.y = 0
        self.fg, self.bold = None, False

    def blank(self):
        return [(" ", None, False)] * self.cols

    def lf(self):
        if self.y == self.rows - 1:
            self.cells.pop(0)
            self.cells.append(self.blank())
        else:
            self.y += 1

    def put(self, ch):
        if self.x >= self.cols:
            self.x = 0
            self.lf()
        row = list(self.cells[self.y])
        row[self.x] = (ch, self.fg, self.bold)
        self.cells[self.y] = row
        self.x += 1

    def sgr(self, params):
        p = [int(v) if v else 0 for v in params.split(";")] if params else [0]
        i = 0
        while i < len(p):
            v = p[i]
            if v == 0:
                self.fg, self.bold = None, False
            elif v == 1:
                self.bold = True
            elif v == 22:
                self.bold = False
            elif 30 <= v <= 37:
                self.fg = ANSI[v - 30]
            elif 90 <= v <= 97:
                self.fg = ANSI[v - 90 + 8]
            elif v == 39:
                self.fg = None
            elif v == 38 and i + 2 < len(p) and p[i + 1] == 5:
                self.fg = xterm256(p[i + 2])
                i += 2
            elif v == 38 and i + 4 < len(p) and p[i + 1] == 2:
                self.fg = "#%02x%02x%02x" % tuple(p[i + 2:i + 5])
                i += 4
            i += 1

    def csi(self, params, cmd):
        priv = params.startswith("?")
        nums = [int(v) if v.isdigit() else 0 for v in params.lstrip("?").split(";")] if params else []
        n = nums[0] if nums and nums[0] else 1
        if priv:
            return
        if cmd == "m":
            self.sgr(params)
        elif cmd == "A":
            self.y = max(0, self.y - n)
        elif cmd == "B":
            self.y = min(self.rows - 1, self.y + n)
        elif cmd == "C":
            self.x = min(self.cols - 1, self.x + n)
        elif cmd == "D":
            self.x = max(0, self.x - n)
        elif cmd == "G":
            self.x = min(self.cols - 1, n - 1)
        elif cmd in "Hf":
            r = nums[0] if nums and nums[0] else 1
            c = nums[1] if len(nums) > 1 and nums[1] else 1
            self.y, self.x = min(self.rows, r) - 1, min(self.cols, c) - 1
        elif cmd == "J":
            mode = nums[0] if nums else 0
            if mode in (2, 3):
                self.cells = [self.blank() for _ in range(self.rows)]
            elif mode == 0:
                self.csi("0", "K")
                for r in range(self.y + 1, self.rows):
                    self.cells[r] = self.blank()
        elif cmd == "K":
            mode = nums[0] if nums else 0
            row = list(self.cells[self.y])
            rng = range(self.x, self.cols) if mode == 0 else range(0, self.x + 1) if mode == 1 else range(self.cols)
            for c in rng:
                row[c] = (" ", None, False)
            self.cells[self.y] = row

    def feed(self, s):
        i = 0
        while i < len(s):
            ch = s[i]
            if ch == "\x1b":
                m = re.match(r"\x1b\[([0-9;?]*)([A-Za-z])", s[i:])
                if m:
                    self.csi(m.group(1), m.group(2))
                    i += m.end()
                    continue
                m = re.match(r"\x1b\][^\x07\x1b]*(\x07|\x1b\\)", s[i:])
                i += m.end() if m else 2
                continue
            if ch == "\r":
                self.x = 0
            elif ch == "\n":
                self.lf()
            elif ch == "\b":
                self.x = max(0, self.x - 1)
            elif ch == "\t":
                self.x = min(self.cols - 1, (self.x // 8 + 1) * 8)
            elif ch >= " ":
                self.put(ch)
            i += 1

    def snapshot(self):
        return tuple(tuple(r) for r in self.cells)


def load(path):
    lines = open(path, encoding="utf-8").read().splitlines()
    head = json.loads(lines[0])
    if head.get("version") == 3:
        cols, rows = head["term"]["cols"], head["term"]["rows"]
        t, events = 0.0, []
        for l in lines[1:]:
            e = json.loads(l)
            t += e[0]
            events.append((t, e[1], e[2]))
    else:
        cols, rows = head["width"], head["height"]
        events = [tuple(json.loads(l)) for l in lines[1:]]
    return cols, rows, events


def frames(cols, rows, events):
    scr, out, last_t = Screen(cols, rows), [], None
    for t, kind, data in events:
        if kind != "o":
            continue
        scr.feed(data)
        snap = (scr.snapshot(), scr.y)
        if out and last_t is not None and t - last_t < FRAME_GAP and t - out[-1][0] < FRAME_GAP * 3:
            out[-1] = (out[-1][0], snap)
        else:
            out.append((t, snap))
        last_t = t
    end = events[-1][0] if events else 0
    dedup = []
    for t, s in out:
        if not dedup or dedup[-1][1] != s:
            dedup.append((t, s))
    return dedup, end


def render_rows(snap, used_rows):
    cells, _ = snap
    parts = []
    for r in range(used_rows):
        row = cells[r]
        text = "".join(c[0] for c in row).rstrip()
        if not text:
            continue
        runs, cur, start = [], None, 0
        for c in range(len(text)):
            key = (row[c][1], row[c][2])
            if key != cur:
                if cur is not None:
                    runs.append((start, c, cur))
                cur, start = key, c
        runs.append((start, len(text), cur))
        y = PAD + BAR + r * LH + FONT
        spans = []
        for a, b, (fg, bold) in runs:
            seg = text[a:b]
            if not seg.strip() and fg is None:
                continue
            attrs = f' x="{PAD + a * CW:.1f}"'
            if fg:
                attrs += f' fill="{fg}"'
            if bold:
                attrs += ' font-weight="700"'
            spans.append(f"<tspan{attrs}>{escape(seg)}</tspan>")
        parts.append(f'<text y="{y}">{"".join(spans)}</text>')
    return "".join(parts)


def main(src, dst):
    cols, rows, events = load(src)
    fr, end = frames(cols, rows, events)
    used = max((r + 1 for _, (cells, _) in fr for r in range(rows) if "".join(c[0] for c in cells[r]).strip()), default=1)
    used = min(rows, max(used, 4))
    w = round(PAD * 2 + cols * CW)
    h = PAD * 2 + BAR + used * LH
    total = end + HOLD
    strip_h = h  # each frame occupies one window height in the strip
    keyframes = []
    groups = []
    for i, (t, snap) in enumerate(fr):
        pct = 100 * t / total
        keyframes.append(f"{pct:.3f}%{{transform:translateY({-i * strip_h}px)}}")
        groups.append(f'<g transform="translate(0,{i * strip_h})">{render_rows(snap, used)}</g>')
    svg = f'''<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" role="img" aria-label="terminal recording">
<style>
.t{{font:{FONT}px ui-monospace,"SF Mono",SFMono-Regular,Menlo,Consolas,"Liberation Mono",monospace;fill:{FG};white-space:pre}}
.s{{animation:play {total:.2f}s steps(1,end) infinite}}
@keyframes play{{{"".join(keyframes)}100%{{transform:translateY({-(len(fr) - 1) * strip_h}px)}}}}
@media (prefers-reduced-motion:reduce){{.s{{animation:none;transform:translateY({-(len(fr) - 1) * strip_h}px)}}}}
</style>
<rect width="{w}" height="{h}" rx="10" fill="{BG}"/>
<circle cx="{PAD + 6}" cy="{PAD + 4}" r="6" fill="#ff5f57"/><circle cx="{PAD + 26}" cy="{PAD + 4}" r="6" fill="#febc2e"/><circle cx="{PAD + 46}" cy="{PAD + 4}" r="6" fill="#28c840"/>
<clipPath id="c"><rect x="0" y="{BAR}" width="{w}" height="{h - BAR}"/></clipPath>
<g clip-path="url(#c)"><g class="t s">{"".join(groups)}</g></g>
</svg>
'''
    open(dst, "w", encoding="utf-8").write(svg)
    print(f"{dst}: {len(fr)} frames, {end:.1f}s, {len(svg) // 1024} KB")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
