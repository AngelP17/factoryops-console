import json
import os
import pty
import select
import struct
import subprocess
import termios
import time
import fcntl
from pathlib import Path

binary = Path("target/release/factoryops-console")
out = Path("evidence")
out.mkdir(exist_ok=True)
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 160, 0, 0))
before = termios.tcgetattr(slave)
proc = subprocess.Popen([str(binary.resolve())], stdin=slave, stdout=slave, stderr=slave, env={**os.environ, "TERM": "xterm-256color"})
data = bytearray()
deadline = time.monotonic() + 10
try:
    while b"SIMULATION" not in data and time.monotonic() < deadline:
        if select.select([master], [], [], 0.1)[0]:
            data.extend(os.read(master, 65536))
    assert b"SIMULATION" in data, "Simulation label not rendered"
    os.write(master, b"q")
    while proc.poll() is None and time.monotonic() < deadline:
        if select.select([master], [], [], 0.1)[0]:
            data.extend(os.read(master, 65536))
    assert proc.wait(timeout=2) == 0
    assert termios.tcgetattr(slave) == before, "Terminal attributes were not restored"
    assert b"\x1b[?1049l" in data or select.select([master], [], [], 0.2)[0], "No alternate-screen cleanup output"
    if select.select([master], [], [], 0)[0]:
        data.extend(os.read(master, 65536))
    assert b"\x1b[?1049l" in data, "Alternate screen not restored"
    (out / "session.ansi").write_bytes(data)
    (out / "result.json").write_text(json.dumps({"commit": os.environ.get("GITHUB_SHA"), "binary_bytes": binary.stat().st_size, "terminal_restored": True, "exit_code": 0, "telemetry": "synthetic"}, indent=2) + "\n")
finally:
    if proc.poll() is None:
        proc.kill()
        proc.wait()
    os.close(master)
    os.close(slave)
