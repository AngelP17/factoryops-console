"""Runs the demo in a real pseudo-terminal and checks that it always gives the terminal back.

Usage: python3 scripts/terminal_smoke.py [path to factoryops]
"""
import fcntl
import json
import os
import pty
import select
import signal
import struct
import subprocess
import sys
import termios
import time
from pathlib import Path

binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/release/factoryops").resolve()
out = Path("evidence")
out.mkdir(exist_ok=True)


def session(stop):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 140, 0, 0))
    before = termios.tcgetattr(slave)
    process = subprocess.Popen(
        [str(binary), "demo"], stdin=slave, stdout=slave, stderr=slave,
        env={**os.environ, "TERM": "xterm-256color"},
    )
    data = bytearray()

    def read(seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            if select.select([master], [], [], 0.05)[0]:
                data.extend(os.read(master, 65536))

    try:
        read(3)
        assert b"DEMO" in data, "the demo label was not drawn"
        assert "●".encode() in data, "no device came up"
        stop(master, process)
        read(1)
        assert process.wait(timeout=5) == 0, "did not exit cleanly"
        assert termios.tcgetattr(slave) == before, "terminal settings were not restored"
        assert b"\x1b[?1049l" in data, "the normal screen was not restored"
        return bytes(data)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        os.close(master)
        os.close(slave)


ways = {
    "q": lambda master, _: os.write(master, b"q"),
    "ctrl_c": lambda master, _: os.write(master, b"\x03"),
    "sigterm": lambda _, process: process.send_signal(signal.SIGTERM),
    "ssh_hangup": lambda _, process: process.send_signal(signal.SIGHUP),
}
for name, stop in ways.items():
    recording = session(stop)
    print(f"{name}: clean exit, terminal restored")
(out / "session.ansi").write_bytes(recording)
(out / "result.json").write_text(json.dumps({
    "commit": os.environ.get("GITHUB_SHA"),
    "binary_bytes": binary.stat().st_size,
    "clean_exits": list(ways),
    "devices": "mock",
}, indent=2) + "\n")
