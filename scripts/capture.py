"""Records the real demo in a pseudo-terminal and saves frames as SVG for the README.

Needs `pip install pyte`. Usage:
    python3 scripts/capture.py COLUMNSxROWS SECONDS KEYS OUTPUT.svg
KEYS are sent one second before the capture. Use "-" for none.
"""
import fcntl
import html
import os
import pty
import select
import struct
import subprocess
import sys
import termios
import time

import pyte

# pyte reports the 16 basic colors by name or by their classic xterm hex value.
COLORS = {
    "default": "#d8dee6", "cd0000": "#ff7b72", "ff0000": "#ff7b72", "00cd00": "#56d364",
    "cdcd00": "#e3b341", "cd00cd": "#d2a8ff", "00cdcd": "#56c8d8", "e5e5e5": "#98a3af",
    "7f7f7f": "#5b6570",
}
BACKGROUND = "#0f1317"
CELL_W, CELL_H, PAD = 8.4, 18, 14


def record(columns, rows, seconds, keys):
    screen = pyte.Screen(columns, rows)
    stream = pyte.ByteStream(screen)
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
    process = subprocess.Popen(
        ["target/release/factoryops", "demo"], stdin=slave, stdout=slave, stderr=slave,
        env={**os.environ, "TERM": "xterm-256color"},
    )

    def read(until):
        while time.monotonic() < until:
            if select.select([master], [], [], 0.05)[0]:
                stream.feed(os.read(master, 65536))

    end = time.monotonic() + seconds
    read(end - 1)
    for key in keys:
        os.write(master, key.encode())
        time.sleep(0.05)
    read(end)
    os.write(master, b"q")
    process.wait(timeout=5)
    return screen


def color(name, fallback):
    if name == "default":
        return fallback
    return COLORS.get(name, f"#{name}" if len(name) == 6 else fallback)


def svg(screen):
    width = screen.columns * CELL_W + 2 * PAD
    height = screen.lines * CELL_H + 2 * PAD
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width:.0f} {height:.0f}" '
        f'font-family="ui-monospace, SFMono-Regular, Menlo, Consolas, monospace" font-size="14">',
        f'<rect width="100%" height="100%" rx="8" fill="{BACKGROUND}"/>',
    ]
    for y in range(screen.lines):
        runs = []
        for x in range(screen.columns):
            cell = screen.buffer[y][x]
            fg, bg = color(cell.fg, COLORS["default"]), color(cell.bg, BACKGROUND)
            if cell.reverse:
                fg, bg = bg, fg
            look = (fg, bg, cell.bold)
            if runs and runs[-1][1] == look:
                runs[-1][2].append(cell.data)
            else:
                runs.append((x, look, [cell.data]))
        for x, (fg, bg, bold), text in runs:
            left, top = PAD + x * CELL_W, PAD + y * CELL_H
            length = len(text) * CELL_W
            if bg != BACKGROUND:
                out.append(f'<rect x="{left:.1f}" y="{top}" width="{length:.1f}" height="{CELL_H}" fill="{bg}"/>')
            joined = "".join(text)
            if joined.strip():
                weight = ' font-weight="700"' if bold else ""
                out.append(
                    f'<text x="{left:.1f}" y="{top + 13.5}" fill="{fg}"{weight} '
                    f'textLength="{length:.1f}" lengthAdjust="spacingAndGlyphs" '
                    f'xml:space="preserve">{html.escape(joined)}</text>'
                )
    return "\n".join(out + ["</svg>"]) + "\n"


size, seconds, keys, path = sys.argv[1:5]
columns, rows = map(int, size.split("x"))
captured = record(columns, rows, float(seconds), "" if keys == "-" else keys)
with open(path, "w", encoding="utf-8") as file:
    file.write(svg(captured))
print("\n".join(captured.display))
