#!/usr/bin/env python3
"""Draws the pictures of the README and the docs: python3 docs/img/draw.py

Every picture comes out twice, for a light page and for a dark one.
A lit window is a project that is running, a dark one is asleep. Everything else is black and white, like the icon.
Texts are 26 units high or more: a phone shows a picture 800 units wide at less than half its size.
"""
from html import escape
from pathlib import Path

HERE = Path(__file__).parent
SANS = "system-ui, -apple-system, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif"
MONO = "ui-monospace, SFMono-Regular, Menlo, Consolas, 'DejaVu Sans Mono', monospace"

THEMES = {
    "light": dict(card="#F5F5F7", ink="#0F1014", soft="#565A64", line="#D5D7DD", mark="#0F1014", wall="#33363F", roof="#0F1014",
                  night="#0F1014", lamp="#FFBE33", bar="#33363F", idle="#9A9EA9", ground="#E3E4E9", block="#FFFFFF"),
    "dark": dict(card="#17181D", ink="#F5F5F7", soft="#A8ACB7", line="#3A3D46", mark="#F5F5F7", wall="#3F434D", roof="#9A9EA9",
                 night="#0F1014", lamp="#FFBE33", bar="#D3D5DC", idle="#757A86", ground="#24262D", block="#33363F"),
}

# Memory of the sample projects, MB. The numbers are from the terminal recording docs/demo.svg.
MEMORY = dict(awake=2704, asleep=795, one=954, api=516, blog=81, site=373)


class Picture:
    def __init__(self, name, width, height, title):
        self.name, self.width, self.height, self.title = name, width, height, title
        self.parts = []

    def add(self, part):
        self.parts.append(part)

    def rect(self, x, y, w, h, fill, r=0, more=""):
        round_ = f' rx="{r}"' if r else ""
        self.add(f'<rect class="{fill}" x="{x:g}" y="{y:g}" width="{w:g}" height="{h:g}"{round_}{more}/>')

    def bar(self, x, y, w, h, fill):
        """A bar of a chart: square where it starts, round where the value is."""
        self.add(f'<path class="{fill}" d="M{x:g} {y:g}h{w - 4:g}a4 4 0 0 1 4 4v{h - 8:g}a4 4 0 0 1 -4 4h{4 - w:g}z"/>')

    def text(self, x, y, words, fill="ink", size=28, anchor="start", bold=False, mono=False):
        style = f' text-anchor="{anchor}"' if anchor != "start" else ""
        names = " ".join([f"f{fill}"] + ["b"] * bold + ["m"] * mono)
        self.add(f'<text class="{names}" x="{x:g}" y="{y:g}" font-size="{size:g}"{style}>{escape(words)}</text>')

    def lines(self, x, y, words, step=34, **more):
        for number, line in enumerate(words.split("\n")):
            self.text(x, y + number * step, line, **more)

    def line(self, *points, stroke="soft", arrow=True, dash=False):
        path = "M" + "L".join(f"{x:g} {y:g}" for x, y in points)
        end = ' marker-end="url(#tip)"' if arrow else ""
        self.add(f'<path class="s{stroke}" d="{path}"{end}{" stroke-dasharray=" + chr(34) + "2 9" + chr(34) if dash else ""}/>')

    def window(self, x, y, w, h, lit, words="", size=26, glow=False):
        if glow:
            self.rect(x, y, w, h, "lamp", 6, ' filter="url(#glow)" opacity=".5"')
        self.rect(x, y, w, h, "lamp" if lit else "night", 6)
        if words:
            self.text(x + w / 2, y + h / 2 + size * .35, words, "dusk" if lit else "dawn", size, "middle", bold=lit)

    def save(self, theme):
        colors = THEMES[theme]
        rule = lambda selector, body: selector + "{" + body + "}"
        fill = lambda color: "fill:" + color
        pen = ";stroke-width:3;stroke-linecap:round;stroke-linejoin:round"
        style = "".join(rule("." + name, fill(color)) for name, color in colors.items() if name not in ("ink", "soft"))
        style += "".join(rule(".f" + name, fill(colors[name])) for name in ("ink", "soft", "mark"))
        style += rule(".fdusk", fill("#0F1014")) + rule(".fdawn", fill("#A8ACB7")) + rule(".fpaper", fill("#F5F5F7"))
        style += "".join(rule(".s" + name, "fill:none;stroke:" + colors[name] + pen) for name in ("soft", "line", "mark", "lamp"))
        style += rule("text", "font-family:" + SANS) + rule(".b", "font-weight:600") + rule(".m", "font-family:" + MONO)
        tip = f'<marker id="tip" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto">' \
              f'<path d="M1 1L9 5L1 9z" fill="{colors["mark"]}"/></marker>'
        glow = '<filter id="glow" x="-40%" y="-40%" width="180%" height="180%"><feGaussianBlur stdDeviation="14"/></filter>'
        body = "\n".join(self.parts)
        defs = tip * ("#tip" in body) + glow * ("#glow" in body)
        (HERE / f"{self.name}.{theme}.svg").write_text(
            f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {self.width} {self.height}" width="{self.width}" height="{self.height}" role="img">\n'
            f"<title>{escape(self.title)}</title>\n<style>{style}</style>\n{f'<defs>{defs}</defs>' if defs else ''}\n"
            f'<rect class="card" width="{self.width}" height="{self.height}" rx="16"/>\n{body}\n</svg>\n')


def hero():
    """Four projects are up, one is in use. The memory of the other three is on disk."""
    mb = MEMORY
    p = Picture("hero", 800, 476, "Four projects are up. One is in use. Three are asleep, and their memory is on disk.")
    wide, step = 152, 178
    at = [57 + index * step for index in range(4)]
    # The request comes to the house, and one window is lit.
    middle = at[2] + wide / 2
    p.rect(middle - 200, 26, 400, 56, "block", 28)
    p.text(middle, 62, "http://shop.localhost", "ink", 26, "middle", mono=True)
    p.line((middle, 88), (middle, 118), stroke="mark")
    p.rect(20, 126, 760, 20, "roof", 4)
    p.rect(32, 146, 736, 194, "wall")
    p.rect(0, 340, 800, 4, "roof")
    for x, name in zip(at, ("api", "blog", "shop", "site")):
        lit = name == "shop"
        p.window(x, 170, wide, 104, lit, "in use" if lit else "asleep", glow=lit)
        p.text(x + wide / 2, 316, name, "paper", 30, "middle", bold=True)
        if not lit:
            p.rect(x, 364, wide, 52, "block", 8)
            p.text(x + wide / 2, 400, f"{mb[name]} {'MB'}", "ink", 28, "middle")
    p.text(at[0], 452, "Their memory is on disk until the next request", "soft", 26)
    return p


def memory():
    """Three states of the same virtual machine."""
    mb = MEMORY
    p = Picture("memory", 800, 456, "Memory of the whole virtual machine")
    p.text(40, 56, p.title, "ink", 30, bold=True)
    rows = [("1111", "all four projects awake", mb["awake"]),
            ("0000", "the same projects, all asleep", mb["asleep"]),
            ("0010", "one of them in use again", mb["one"])]
    for index, (windows, words, value) in enumerate(rows):
        y = 86 + index * 106
        p.rect(40, y, 116, 40, "wall", 4)
        for place, lit in enumerate(windows):
            p.rect(48 + place * 26, y + 8, 22, 24, "lamp" if lit == "1" else "night", 3)
        p.text(172, y + 30, words, "ink", 28)
        long = 580 * value / 2700
        p.bar(40, y + 52, long, 24, "bar")
        p.text(40 + long + 14, y + 74, f"{value:,} {'MB'}", "ink", 30, bold=True)
    p.text(40, 428, "4 sample projects, 10 containers. M4 Pro, 24 GB", "soft", 26)
    return p


def wake():
    """A request to a sleeping project: it arrives, geckon holds it, the same programs answer."""
    p = Picture("wake", 800, 528, "A request wakes a sleeping project")
    steps = [("asleep", "A request\ncomes to a\nsleeping\nproject"),
             ("waking", "geckon holds it\nwhile memory\ncomes back\nfrom disk"),
             ("awake", "The same\nprograms go on\nfrom the same\nplace")]
    for index, (state, words) in enumerate(steps):
        x = 32 + index * 256
        wall, pane = x + 96, x + 110
        p.rect(wall - 8, 40, 144, 14, "roof", 4)
        p.rect(wall, 54, 128, 190, "wall")
        p.rect(x, 244, 232, 4, "roof")
        p.window(pane, 72, 100, 104, state == "awake")
        if state == "waking":
            p.add(f'<path class="lamp" d="M{pane} 124h100v46a6 6 0 0 1 -6 6h-88a6 6 0 0 1 -6 -6z"/>')
        p.text(wall + 64, 220, "shop", "paper", 28, "middle", bold=True)
        # Under the ground is the disk.
        if state != "awake":
            high = 48 if state == "asleep" else 26
            p.rect(pane - 14, 308 - high, 128, high, "block", 6)
        if state == "asleep":
            p.text(pane + 50, 293, "memory", "ink", 26, "middle")
            p.text(x, 112, "request", "soft", 26)
            p.line((x, 136), (wall - 6, 136), stroke="mark")
        if state == "waking":
            p.line((pane + 50, 278), (pane + 50, 254), stroke="mark")
            p.text(x, 112, "waits", "soft", 26)
            p.line((x, 136), (wall - 14, 136), stroke="mark", arrow=False)
            p.line((wall - 14, 122), (wall - 14, 150), stroke="mark", arrow=False)
        if state == "awake":
            p.line((x, 112), (wall - 6, 112), stroke="mark")
            p.line((wall - 6, 146), (x + 4, 146), stroke="mark")
            p.text(x, 184, "answer", "soft", 26)
        p.rect(x, 340, 36, 36, "wall", 18)
        p.text(x + 18, 367, str(index + 1), "paper", 26, "middle", bold=True)
        p.lines(x, 410, words, 32, size=26)
    return p


def parts():
    """What geckon is made of: two programs on the Mac, and Linux with Docker inside the second one."""
    p = Picture("parts", 800, 604, "Two programs of geckon work on the Mac. In the second one runs Linux, with Docker and your projects in it.")
    # What is already on the Mac.
    for x, words, sign in [(32, "docker,\nCompose", "commands"),
                           (288, "browser,\nprograms", "requests"),
                           (548, "folders with\nyour code", "files")]:
        p.rect(x, 28, 220, 88, "block", 10)
        p.lines(x + 110, 64, words, 34, anchor="middle")
        p.line((x + 40, 122), (x + 40, 176), stroke="mark")
        p.text(x + 58, 158, sign, "soft", 26)
    # The background process.
    p.rect(32, 184, 220, 252, "ground", 10)
    p.text(52, 224, "geckon", "ink", 30, bold=True)
    p.lines(52, 264, "takes the\ncommands,\nputs projects\nto sleep and\nwakes them", 34, fill="soft", size=26)
    # The virtual machine and Linux in it.
    p.rect(288, 184, 480, 392, "ground", 10)
    p.text(308, 224, "Virtual machine", "ink", 30, bold=True)
    p.text(308, 262, "network, Mac folders, disk", "soft", 26)
    p.rect(308, 284, 440, 272, "wall", 8)
    p.text(328, 326, "Linux", "paper", 28, bold=True)
    p.text(728, 326, "Docker Engine", "paper", 26, "end")
    for index, name in enumerate(("api", "blog", "shop", "site")):
        x = 328 + index * 103
        p.window(x, 350, 91, 100, name == "shop")
        p.text(x + 45.5, 484, name, "paper", 26, "middle")
    p.text(328, 532, "your projects", "dawn", 26)
    p.line((258, 400), (302, 400), stroke="mark")
    # Where everything lies.
    p.line((302, 520), (260, 520), stroke="mark")
    p.rect(32, 464, 220, 112, "block", 10)
    p.text(46, 508, "One file", "ink", 30, bold=True)
    p.text(46, 548, "images, data", "soft", 26)
    return p


def day():
    """When a project falls asleep: 15 minutes after the last request. The times are made up."""
    p = Picture("day", 800, 424, "Three hours of one project, for example")
    p.text(32, 52, p.title, "ink", 30, bold=True)
    start, minute = 32, 736 / 180
    at = lambda minutes: start + minutes * minute
    p.text(at(0), 104, "requests", "soft", 26)
    for minutes in (1, 3, 4, 9, 14, 15, 17, 24, 31, 33, 40, 122, 123, 126, 131, 133, 139, 146, 147):
        p.rect(at(minutes) - 2, 120, 4, 34, "mark", 2)
    p.rect(at(0), 166, 736, 104, "night", 8)
    for begin, end in ((0, 55), (122, 162)):
        p.rect(at(begin), 166, (end - begin) * minute, 104, "lamp", 8)
        p.text(at((begin + end) / 2), 227, "awake", "dusk", 28, "middle", bold=True)
    p.lines(at(88.5), 210, "asleep,\nmemory on disk", 36, fill="dawn", size=26, anchor="middle")
    # The quarter of an hour without requests.
    for last in (40, 147):
        y = 290
        p.line((at(last), 278), (at(last), y), (at(last + 15), y), (at(last + 15), 278), arrow=False)
        p.text(at(last + 7.5), y + 34, "15 min", "ink", 26, "middle", bold=True)
    p.line((at(122), 326), (at(122), 280), stroke="mark")
    p.text(at(122), 354, "a request wakes it", "ink", 26, "middle")
    for hour in range(4):
        p.text(at(hour * 60), 400, f"{10 + hour}:00", "soft", 26, ("start", "middle", "middle", "end")[hour])
    return p


def page(p, x, y, state):
    """A file: new, old, or old and crossed out."""
    p.rect(x, y, 72, 84, "block" if state != "old" else "ground", 6)
    for row, wide in enumerate((48, 36, 44)):
        changed = state == "new" and row == 1
        p.rect(x + 12, y + 20 + row * 18, wide, 6, "mark" if changed else "idle", 3)
    if state == "crossed":
        p.line((x + 8, y + 10), (x + 64, y + 74), stroke="mark", arrow=False)
        p.line((x + 64, y + 10), (x + 8, y + 74), stroke="mark", arrow=False)


def edit():
    """An edit is there before the next request."""
    p = Picture("edit", 800, 560, "An edit is there before the next request")
    steps = ["You save a file\non the Mac",
             "geckon tells\nLinux: your\ncopy is old",
             "The program\nreads the\nnew file"]
    for index, words in enumerate(steps):
        x = 32 + index * 256
        wall = x + 100
        p.text(x, 78, "Mac", "soft", 26)
        page(p, wall + 30, 28, "new")
        p.text(x, 264 if index == 0 else 232, ("Linux", "request", "answer")[index], "soft", 26)
        p.rect(wall, 176, 132, 160, "wall", 8)
        page(p, wall + 30, 214, ("plain", "crossed", "new")[index])
        if index == 1:
            p.line((wall + 66, 118), (wall + 66, 170), stroke="mark")
            p.line((x, 256), (wall - 12, 256), stroke="mark", arrow=False)
            p.line((wall - 12, 240), (wall - 12, 272), stroke="mark", arrow=False)
        if index == 2:
            p.line((x, 256), (wall - 6, 256), stroke="mark")
            p.line((wall - 6, 288), (x + 4, 288), stroke="mark")
        p.rect(x, 372, 36, 36, "wall", 18)
        p.text(x + 18, 399, str(index + 1), "paper", 26, "middle", bold=True)
        p.lines(x, 444, words, 34, size=26)
    return p


def addresses():
    """Who can reach a container."""
    p = Picture("addresses", 800, 452, "Who can open your site")
    p.rect(592, 32, 176, 16, "roof", 4)
    p.rect(604, 48, 152, 388, "wall")
    p.window(622, 168, 116, 116, True)
    p.text(680, 324, "shop", "paper", 30, "middle", bold=True)
    rows = [("This Mac", "http://shop.localhost", "localhost:3000", None),
            ("Phone in your network", "192.168.1.23:3000", None, "lan=on"),
            ("The internet", None, None, "refused")]
    y = 32
    for title, one, two, sign in rows:
        high = 136 if two else 112
        p.rect(32, y, 400, high, "block", 10)
        middle = y + high / 2
        lines = [word for word in (one, two) if word]
        top = middle - (len(lines) * 34) / 2 + 9
        p.text(52, top, title, "ink", 28, bold=True)
        for row, word in enumerate(lines):
            p.text(52, top + 36 + row * 32, word, "soft", 24, mono=True)
        if sign == "lan=on":
            p.text(518, middle - 16, sign, "ink", 26, "middle", mono=True)
        elif sign:
            p.text(512, middle - 26, sign, "ink", 26, "middle")
        if one:
            p.line((444, middle), (598, middle), stroke="mark")
        else:
            p.line((444, middle), (560, middle), stroke="mark", arrow=False)
            p.line((560, middle - 16), (560, middle + 16), stroke="mark", arrow=False)
        y += high + 14
    return p


def move():
    """What geckon import copies and what it does not."""
    p = Picture("move", 800, 476, "What geckon import copies")
    p.text(32, 60, "Your old Docker", "ink", 30, bold=True)
    p.text(768, 60, "geckon", "ink", 30, "end", bold=True)
    rows = [("images", ""), ("volumes with names", ""),
            ("containers", "start them again"),
            ("volumes without a name", "stay there"),
            ("files inside containers", "stay there")]
    for index, (words, instead) in enumerate(rows):
        y = 84 + index * 76
        p.rect(32, y, 400, 60, "block", 8)
        p.text(52, y + 40, words, "ink", 28)
        if not instead:
            p.line((444, y + 30), (548, y + 30), stroke="mark")
            p.rect(560, y, 208, 60, "wall", 8)
            p.text(664, y + 40, "copied", "paper", 28, "middle", bold=True)
        else:
            p.line((444, y + 30), (488, y + 30), stroke="soft", arrow=False)
            p.line((488, y + 16), (488, y + 44), stroke="soft", arrow=False)
            p.text(520, y + 40, instead, "soft", 28)
    return p


def pause():
    """The first answer after a pause: two bars for each kind of page."""
    p = Picture("pause", 800, 560, "First answer after a pause of 0.3 s, ms")
    p.text(40, 56, p.title, "ink", 30, bold=True)
    without, with_ = "macOS chooses the cores", "geckon asks for fast ones"
    p.rect(40, 80, 24, 24, "idle", 4)
    p.text(76, 101, without, "ink", 26)
    p.rect(420, 80, 24, 24, "bar", 4)
    p.text(456, 101, with_, "ink", 26)
    rows = [(5, 23, 7.3), (20, 55, 24), (60, 109, 69)]
    for index, (thinks, before, after) in enumerate(rows):
        y = 146 + index * 138
        p.text(40, y + 16, f"The server thinks for {thinks} ms", "ink", 28)
        for place, (value, fill) in enumerate(((before, "idle"), (after, "bar"))):
            long = 600 * value / 109
            p.bar(40, y + 34 + place * 34, long, 24, fill)
            p.text(40 + long + 12, y + 56 + place * 34, str(value), "ink", 28, bold=True)
    return p


PICTURES = [hero, memory, wake, parts, day, edit, addresses, move, pause]

if __name__ == "__main__":
    for picture in PICTURES:
        for theme in THEMES:
            picture().save(theme)
