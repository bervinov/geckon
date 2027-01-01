#!/usr/bin/env python3
"""Draws the detailed schemes of docs/architecture.md: python3 docs/img/architecture.py

Every scheme comes out twice, like the other pictures: for a light page and for a dark one. The colors: blue is the service, green the virtual machine, violet Linux.
"""
from pathlib import Path
from xml.sax.saxutils import escape

HERE = Path(__file__).parent
THEME = "light"
LEFT, RIGHT = "{", "}"  # for f-strings


COLORS = {
    "light": dict(bg="#F5F5F7", text="#0F1014", soft="#565A64", line="#0F1014", cell="#FFFFFF", host="#FFFFFF", hostE="#C3C6CF",
                  svc="#D9E6FB", svcE="#1D55A8", vm="#D8EADF", vmE="#1E6B4F", lin="#E8DFF3", linE="#5F418F", bad="#FBDDD6", badE="#B3301C",
                  svcB="#E9F0FC", vmB="#E6F2EB"),
    "dark": dict(bg="#17181D", text="#F5F5F7", soft="#A8ACB7", line="#F5F5F7", cell="#24262D", host="#33363F", hostE="#757A86",
                 svc="#1D3557", svcE="#8FBAF3", vm="#1F3D31", vmE="#7FD3AF", lin="#3A2F4D", linE="#C9B3EE", bad="#4F2319", badE="#FF9A86",
                 svcB="#1A2A42", vmB="#1C3229"),
}


def css(c):
    out = [f".bg{LEFT}fill:{c['bg']};stroke:none{RIGHT}", f"text{LEFT}fill:{c['text']}{RIGHT}", f".s{LEFT}fill:{c['soft']}{RIGHT}",
           f".a{LEFT}stroke:{c['line']}{RIGHT}", f".h{LEFT}fill:{c['line']}{RIGHT}", f".cell{LEFT}fill:{c['cell']}{RIGHT}", f".halo{LEFT}stroke:{c['bg']}{RIGHT}"]
    for kind in ('host', 'svc', 'vm', 'lin', 'bad'):
        out.append(f".{kind}{LEFT}fill:{c[kind]};stroke:{c[kind + 'E']}{RIGHT}")
        out.append(f".{kind}T{LEFT}fill:{c[kind + 'E']}{RIGHT}")
        out.append(f".{kind}C{LEFT}stroke:{c[kind + 'E']}{RIGHT}")
        out.append(f".{kind}H{LEFT}stroke:{c[kind]}{RIGHT}")
    for kind in ('svc', 'vm'):
        out.append(f".{kind}B{LEFT}fill:{c[kind + 'B']};stroke:{c[kind + 'E']}{RIGHT}.{kind}BH{LEFT}stroke:{c[kind + 'B']}{RIGHT}")
    return ''.join(out)


STYLE = ("text{font:13px system-ui,-apple-system,'Segoe UI',Roboto,'Helvetica Neue',Arial,sans-serif}"
         ".t{font-weight:600}.s{font-size:12px}.c{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,'DejaVu Sans Mono',monospace;font-size:12px}"
         ".a{fill:none;stroke-width:1.5}.dash{stroke-dasharray:5 4}"
         ".halo,.svcH,.vmH,.linH,.hostH,.badH,.svcBH,.vmBH{paint-order:stroke;stroke-width:5px;stroke-linejoin:round}")


class Picture:
    def __init__(self, width, height, about):
        self.w, self.h, self.about, self.body = width, height, about, []

    def rect(self, x, y, w, h, kind, r=8, extra=''):
        self.body.append(f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" class="{kind}" {extra}/>')

    def text(self, x, y, text, kind='', anchor='start'):
        at = '' if anchor == 'start' else f' text-anchor="{anchor}"'
        self.body.append(f'<text x="{x}" y="{y}" class="{kind}"{at}>{escape(text)}</text>')

    def box(self, x, y, w, h, kind, title, lines=(), mono=False):
        self.rect(x, y, w, h, kind)
        rows = [(title, 'c t' if mono else 't')] + [(line, 's') for line in lines]
        top = y + h / 2 - (len(rows) - 1) * 9 + 4.5
        for number, (text, style) in enumerate(rows):
            self.text(x + w / 2, top + number * 18, text, style, 'middle')

    def cell(self, x, y, w, h, kind, title, lines=(), mono=True):
        self.box(x, y, w, h, f'cell {kind}C', title, lines, mono)

    def line(self, points, dash=False, both=False, none=False):
        path = 'M' + 'L'.join(f'{x} {y}' for x, y in points)
        marks = '' if none else ' marker-end="url(#m)"' + (' marker-start="url(#m)"' if both else '')
        self.body.append(f'<path d="{path}" class="a{" dash" if dash else ""}"{marks}/>')

    def label(self, x, y, lines, anchor='start', halo='halo', kind='s'):
        for number, line in enumerate(lines if isinstance(lines, list) else [lines]):
            self.text(x, y + number * 16, line, f'{kind} {halo}', anchor)

    def save(self, name):
        head = (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {self.w} {self.h}" width="{self.w}" height="{self.h}" role="img">\n'
                f"<title>{escape(self.about)}</title>\n<style>{STYLE}{css(COLORS[THEME])}</style>\n"
                '<defs><marker id="m" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="8" markerHeight="8" markerUnits="userSpaceOnUse" '
                'orient="auto-start-reverse"><path d="M0 0L8 4L0 8z" class="h"/></marker></defs>\n'
                f'<rect width="{self.w}" height="{self.h}" rx="16" class="bg"/>\n')
        (HERE / f"arch-{name}.{THEME}.svg").write_text(head + "\n".join(self.body) + "\n</svg>\n", encoding="utf-8")


def overview():
    p = Picture(900, 700, 'The processes of geckon and the data that flows between them')
    c = [40, 250, 460, 670]
    w = 190
    # Outside
    p.box(c[0], 24, w, 52, 'host', 'docker, compose, geckon', ['commands in a terminal'])
    p.box(c[1], 24, w, 52, 'host', 'browser, curl, psql', ['clients of the ports'])
    p.box(c[3], 24, w, 52, 'host', 'editor, git, npm', ['change files on the Mac'])
    for number, (kind, text) in enumerate([('svc', 'the service'), ('vm', 'the VM, virtual machine'), ('lin', 'Linux')]):
        p.rect(c[2] + 34, 26 + number * 18, 12, 12, kind, 3)
        p.text(c[2] + 54, 36 + number * 18, text, 's')
    # The service
    p.rect(24, 124, 384, 164, 'svc')
    p.text(40, 146, 'The service', 't svcT')
    p.text(392, 146, 'geckon daemon', 'c svcT', 'end')
    p.cell(40, 158, 170, 50, 'svc', 'docker.rs, list.rs', ['docker commands'])
    p.cell(222, 158, 170, 50, 'svc', 'ports.rs, names.rs', ['ports and *.localhost'])
    p.cell(40, 220, 352, 54, 'svc', 'projects.rs, idle.rs, running.rs', ['who may sleep, whom to wake and how'])
    # The disk and the folders
    p.box(c[2], 158, w, 50, 'host', '~/.geckon/disk.img', ['the Linux disk, one file'], mono=True)
    p.box(c[3], 158, w, 50, 'host', 'project folders', ['/Users, /Volumes and others'])
    # The virtual machine
    p.rect(24, 352, 852, 326, 'vm')
    p.text(40, 374, 'The VM', 't vmT')
    p.text(860, 666, 'geckon vm · libkrun, Hypervisor.framework', 'c vmT', 'end')
    p.cell(c[0], 388, w, 50, 'vm', 'vsock', ['docker and helper commands'])
    p.cell(c[1], 388, w, 50, 'vm', 'net.rs, net/', ['network card of Linux, NAT'])
    p.cell(c[2], 388, w, 50, 'vm', 'virtio/block/', ['the disk, order of fsync'])
    p.cell(c[3], 388, w, 50, 'vm', 'share.rs, share/', ['files of the Mac folders'])
    # Linux
    p.rect(40, 496, 820, 148, 'lin')
    p.text(54, 518, 'Linux', 't linT')
    p.text(846, 630, 'guest/initrd, guest/modules', 'c linT', 'end')
    p.cell(54, 532, 162, 74, 'lin', 'dockerd', ['containerd, geckon-ctl,', 'geckon-helper'], mono=False)
    p.cell(264, 532, 162, 74, 'lin', 'containers', ['Docker gives them', 'addresses and ports'], mono=False)
    p.cell(474, 532, 162, 74, 'lin', 'ext4', ['images, volumes,', 'container layers'], mono=False)
    p.cell(684, 532, 162, 74, 'lin', 'the folder driver', ['virtiofs with changes', 'of ours'], mono=False)
    # The arrows
    p.line([(125, 76), (125, 156)])
    p.label(133, 112, 'docker.sock', kind='c')
    p.line([(424, 76), (424, 386)], both=True)
    p.label(416, 98, '127.0.0.1:3000', 'end', kind='c')
    p.label(416, 114, 'connections', 'end')
    p.line([(765, 76), (765, 156)])
    p.line([(125, 288), (125, 386)], both=True)
    p.label(133, 316, ['docker commands,', '“sleep” and “wake up”'])
    p.line([(300, 288), (300, 386)], dash=True)
    p.label(308, 316, ['open ports', '(descriptors)'])
    p.line([(555, 208), (555, 386)], both=True)
    p.label(547, 268, ['reads and writes,', 'F_BARRIERFSYNC'], 'end')
    p.line([(738, 208), (738, 386)], dash=True)
    p.label(730, 268, ['what has changed:', 'FSEvents, kqueue'], 'end')
    p.line([(792, 208), (792, 386)], both=True)
    p.label(800, 268, ['reads', 'and writes'])
    for x, text in [(135, None), (345, 'Ethernet frames'), (555, 'disk requests'), (765, 'FUSE, counters')]:
        p.line([(x, 438), (x, 530)], both=True)
        if text:
            p.label(x + 8, 470, text, halo='vmH')
    p.label(143, 470, 'ports 2375, 1, 2', halo='vmH')
    p.save('overview')


class Talk(Picture):
    """Who says what to whom: the lanes are at the top, time goes down."""

    def __init__(self, width, lanes, about):
        super().__init__(width, 0, about)
        self.lanes, self.y, self.blocks, self.halo = lanes, 92, [], 'halo'

    def step(self, a, b, text, dash=False, both=False, gap=40, number=None):
        x, z = self.lanes[a][0], self.lanes[b][0]
        self.y += gap
        self.line([(x + (3 if z > x else -3), self.y), (z - (3 if z > x else -3), self.y)], dash, both)
        middle = (x + z) / 2
        lines = text if isinstance(text, list) else [text]
        for n, line in enumerate(lines):
            self.text(middle, self.y - 7 - (len(lines) - 1 - n) * 15, line, f's {self.halo}', 'middle')

    def note(self, lane, lines, kind='host', w=230, gap=16, dx=0):
        lines = lines if isinstance(lines, list) else [lines]
        h = 12 + 16 * len(lines)
        self.y += gap
        x = self.lanes[lane][0] - w / 2 + dx
        self.rect(x, self.y, w, h, kind, 6)
        for n, line in enumerate(lines):
            self.text(x + w / 2, self.y + 18 + n * 16, line, 's', 'middle')
        self.y += h

    def section(self, title, gap=34):
        self.y += gap
        self.body.append(f'<path d="M24 {self.y - 4}H{self.w - 24}" class="a dash" style="stroke-width:1;opacity:.5"/>')
        self.text(28, self.y + 14, title, 't halo')
        self.y += 14

    def start_block(self, title, kind='svc', gap=20):
        self.y += gap
        self.block, self.halo = (self.y, kind), f'{kind}BH'
        self.text(28, self.y + 18, title, f't {kind}T {kind}BH')

    def end_block(self, gap=16):
        self.y += gap
        (top, kind), self.halo = self.block, 'halo'
        self.blocks.append(f'<rect x="16" y="{top}" width="{self.w - 32}" height="{self.y - top}" rx="8" class="{kind}B" style="stroke-opacity:.5"/>')

    def finish(self, name, gap=26):
        self.y += gap
        rows = []
        for x, w, kind, title, sub in self.lanes:
            rows.append(f'<path d="M{x} 76V{self.y - 6}" class="a" style="stroke-width:1;opacity:.55"/>')
        self.body[0:0] = self.blocks + rows
        for x, w, kind, title, sub in self.lanes:
            self.box(x - w / 2, 20, w, 52, kind, title, [sub] if sub else [])
        self.h = int(self.y + 8)
        self.save(name)


def port():
    p = Talk(900, [(110, 170, 'host', 'the client', 'curl localhost:3000'),
                   (330, 180, 'svc', 'the service', 'ports.rs, projects.rs'),
                   (570, 190, 'vm', 'the virtual machine', 'net.rs, net/door.rs'),
                   (790, 170, 'lin', 'Linux', 'Docker and the container')],
             'The way of a request to a port of a container')
    p.section('Beforehand: docker run -p 3000:3000', gap=6)
    p.step(3, 1, 'a Docker event: a container has started, port 3000', gap=34)
    p.note(1, 'opens 127.0.0.1:3000 and ::1', 'svc', gap=10)
    p.step(1, 2, 'the open port itself, SCM_RIGHTS', gap=32)
    p.section('A request')
    p.step(0, 2, 'a connection: the service takes no part in it', gap=30)
    p.note(2, 'the “door” thread takes it at once', 'vm', gap=8)
    p.step(2, 1, 'somebody uses port 3000', dash=True, gap=32)
    p.start_block('Only if the project was asleep', gap=18)
    p.y += 14
    p.note(2, ['the client waits, Linux does not', 'know about it yet'], 'vm', gap=12)
    p.step(1, 3, 'wake the containers, bring their memory back', gap=30)
    p.step(1, 2, 'let them in', gap=34)
    p.end_block()
    p.step(2, 3, ['SYN from 192.168.127.1,', 'then the DNAT of Docker'], gap=48)
    p.step(0, 3, 'data: from the socket right into the memory of Linux and back, no copies in between', both=True, gap=36)
    p.finish('port')


def fsync():
    p = Talk(900, [(95, 150, 'lin', 'a program', 'in a container'),
                   (285, 160, 'lin', 'ext4', 'Linux, a volume or layer'),
                   (515, 180, 'vm', 'the virtual machine', 'virtio/block/'),
                   (690, 120, 'host', 'disk.img', 'macOS memory'),
                   (825, 120, 'host', 'the drive', 'APFS, SSD')],
             'The way of a write with fsync')
    p.step(0, 1, 'write()', gap=24)
    p.note(1, 'in the memory of Linux so far', 'lin', w=215, gap=8)
    p.step(0, 1, 'fsync()', gap=30)
    p.step(1, 2, 'data of the file, the journal', gap=34)
    p.step(2, 3, 'pwrite', gap=30)
    p.note(2, ['direct.rs: straight from Linux memory,', 'up to 2 MB on the thread of the CPU'], 'vm', w=250, gap=8)
    p.step(1, 2, 'the commit record, “barrier”', gap=34)
    p.start_block('One flush for everybody who has asked before it', 'vm', gap=16)
    p.y += 12
    p.step(3, 4, 'all before it', gap=26)
    p.note(2, ['ahead.rs: disk space in advance', 'dirty.rs: many pieces at once'], 'vm', w=250, gap=-20)
    p.step(2, 4, 'F_BARRIERFSYNC: before anything that comes later', gap=36)
    p.step(2, 4, 'the commit record and the second F_BARRIERFSYNC', gap=34)
    p.end_block()
    p.step(2, 0, 'done, but only if everything went well', gap=36)
    p.note(2, ['If a flush has failed even once, every fsync after it reports an error until the next start.',
               'macOS tells about an error once and then takes the pages for written.'], 'bad', w=640, gap=20, dx=-65)
    p.finish('fsync', gap=14)


def sleep():
    p = Picture(900, 432, 'How a project falls asleep and wakes up')
    boxes = [(40, 'lin', 'Running', ['containers as usual,', 'with CPU and memory']),
             (350, 'svc', 'Asleep', ['not a single instruction,', 'memory still in Linux']),
             (660, 'svc', 'Asleep, memory on disk', ['pages are in swap.img,', '8 MB per container stay'])]
    for x, kind, title, lines in boxes:
        p.box(x, 60, 200, 86, kind, title, lines)
    p.text(40, 36, 'Falling asleep', 't')
    p.line([(242, 103), (348, 103)])
    p.line([(552, 103), (658, 103)])
    p.label(295, 90, 'cgroup freeze', 'middle')
    p.label(605, 90, 'reclaim', 'middle')
    # The conditions
    rows = ['· nobody has used its ports and addresses for 15 minutes',
            '· for 5 minutes it was not busy by itself: under 5 % of a core, no connections',
            '  to the internet, other projects and the Mac, nobody in docker exec',
            '· it has no scheduler (cron, Celery beat), no UDP port and no host network']
    p.rect(40, 164, 510, 100, 'host', 6)
    p.text(56, 185, 'Falls asleep only if all of this is true (projects.rs, idle.rs):', 's t')
    for n, row in enumerate(rows):
        p.text(56 + 8 * row[0].startswith(' '), 203 + n * 16, row, 's')
    p.rect(568, 164, 292, 100, 'host', 6)
    p.text(584, 185, 'Gives the memory back only if:', 's t')
    p.text(584, 203, '· the Mac has at least 5 GB of free disk', 's')
    p.text(584, 219, '· nobody has woken the project meanwhile', 's')
    # Waking up
    p.text(40, 300, 'Waking up: a request to a port or address, a docker command, an edited file on the Mac', 't')
    steps = [('host', 'a request arrives', 'it is held, not lost'),
             ('svc', 'geckon-helper', 'all processes thaw'),
             ('lin', 'Linux', 'brings memory back'),
             ('vm', 'the client gets in', 'the answer is as usual'),
             ('svc', 'Docker is told', 'later, unpause')]
    w, gap = 152, 15
    for n, (kind, title, line) in enumerate(steps):
        x = 40 + n * (w + gap)
        p.box(x, 318, w, 56, kind, title, [line])
        if n:
            p.line([(x - gap + 1, 346), (x - 1, 346)])
    p.text(40, 404, 'The order matters: Docker learns about the pause first and about the wake-up last, so docker ps and health checks stay right.', 's')
    p.save('sleep')


def edit():
    p = Talk(900, [(95, 150, 'host', 'an editor', 'on the Mac'),
                   (270, 140, 'host', 'macOS', 'kqueue, FSEvents'),
                   (465, 170, 'vm', 'share/edits.rs', 'in the VM process'),
                   (650, 150, 'lin', 'counters', 'in the memory of Linux'),
                   (815, 140, 'lin', 'a program', 'in a container')],
             'How an edit on the Mac shows up in a container')
    p.step(0, 1, 'saves a file', gap=26)
    p.step(1, 2, 'an event', gap=30)
    p.step(2, 3, 'counter + 1', gap=30)
    p.start_block('Why a server does not answer with old content', gap=18)
    p.y += 12
    p.note(2, ['before any message from the Mac: a request', 'to a port, a docker command, a signal'], 'vm', w=300, gap=14)
    p.step(2, 3, 'events still on their way', gap=30)
    p.step(2, 4, 'and only then the message itself', gap=34)
    p.end_block()
    p.step(4, 3, 'open(), stat()', gap=36)
    p.note(3, ['the same number: answer from memory', 'another one: ask the Mac again'], 'lin', w=300, gap=8)
    p.step(2, 4, 'geckon-helper: wake whoever watches the file (inotify)', dash=True, gap=36)
    p.finish('edit')


if __name__ == "__main__":
    for THEME in COLORS:
        overview(), port(), fsync(), sleep(), edit()

