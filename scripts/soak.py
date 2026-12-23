#!/usr/bin/env python3
"""Run the real program against many pretend devices and watch for slow problems.

    cargo build --release
    python3 scripts/soak.py --minutes 30

Linux only. Samples memory, open files, threads and /healthz, and fails if memory or open
files keep growing, the health check ever fails, or the program does not stop cleanly.
"""

import argparse
import asyncio
import os
import pathlib
import random
import signal
import statistics
import sys
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
STX, ETX = b"\x02", b"\x03"


def printer_reply():
    lines = [b"030,0,0,1245,000,0,0,0,000,0,0,0", b"000,0,0,0,0,2,4,0,00000000,1,000", b"1234,0"]
    return b"".join(STX + line + ETX + b"\r\n" for line in lines)


async def handle(kind, reader, writer):
    try:
        request = await reader.read(512)
        if not request:
            return
        if kind == "hung":
            while await reader.read(512):
                pass
            return
        if kind == "http":
            writer.write(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
        elif kind == "printer":
            writer.write(printer_reply())
        elif kind == "modbus" and len(request) >= 12:
            writer.write(request[:2] + bytes([0, 0, 0, 5, request[6], request[7], 2, 0, 42]))
        elif kind == "garbage":
            writer.write(os.urandom(random.randint(1, 2000)))
        await writer.drain()
    except ConnectionError:
        pass
    finally:
        writer.close()


async def serve(kind, port=0):
    server = await asyncio.start_server(
        lambda r, w: handle(kind, r, w), "127.0.0.1", port, backlog=1024
    )
    return server, server.sockets[0].getsockname()[1]


async def flap(server, port):
    """Switch one device off and on, so outages and recoveries keep happening."""
    while True:
        await asyncio.sleep(random.uniform(5, 20))
        server.close()
        await asyncio.sleep(random.uniform(5, 20))
        server, _ = await serve("tcp", port)


async def healthz(port):
    try:
        reader, writer = await asyncio.open_connection("127.0.0.1", port)
        writer.write(b"GET /healthz HTTP/1.1\r\n\r\n")
        reply = await asyncio.wait_for(reader.read(), 5)
        writer.close()
        return reply.startswith(b"HTTP/1.1 200")
    except (OSError, asyncio.TimeoutError):
        return False


def sample(pid):
    status = dict(
        line.split(":", 1) for line in pathlib.Path(f"/proc/{pid}/status").read_text().splitlines()
    )
    ticks = pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    cpu = (int(ticks[11]) + int(ticks[12])) / os.sysconf("SC_CLK_TCK")
    return {
        "rss_kb": int(status["VmRSS"].split()[0]),
        "threads": int(status["Threads"]),
        "files": len(os.listdir(f"/proc/{pid}/fd")),
        "cpu_s": cpu,
    }


async def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--minutes", type=float, default=10)
    args.add_argument("--devices", type=int, default=500)
    args.add_argument("--binary", default=str(ROOT / "target" / "release" / "factoryops"))
    args = args.parse_args()

    kinds = ["tcp", "http", "printer", "modbus", "hung", "garbage"]
    ports = {kind: (await serve(kind))[1] for kind in kinds}
    flappers = []
    for _ in range(10):
        server, port = await serve("tcp")
        flappers.append((port, asyncio.create_task(flap(server, port))))

    work = ROOT / "tmp" / f"soak-{os.getpid()}"
    work.mkdir(parents=True)
    config = ['[monitor]\ninterval_secs = 1\ntimeout_ms = 800\nevent_log = "events.jsonl"\n']
    for i in range(args.devices):
        if i < len(flappers):
            kind, port = "tcp", flappers[i][0]
        else:
            # Mostly healthy, with a steady 5% hung and 1% talking nonsense.
            kind = "hung" if i % 20 == 0 else "garbage" if i % 100 == 1 else kinds[i % 4]
            port = ports[kind]
        probe = kind if kind in ("http", "printer", "modbus") else "http" if kind == "hung" else "tcp"
        if kind == "garbage":
            probe = "printer"
        config.append(
            f'[[device]]\nname = "d{i}"\nhost = "127.0.0.1"\nport = {port}\nprobe = "{probe}"\n'
        )
        if probe == "modbus":
            config.append("modbus = { register = 0 }\n")
    (work / "devices.toml").write_text("".join(config))

    with open(work / "changes.jsonl", "wb") as changes, open(work / "errors.log", "wb") as errors:
        program = await asyncio.create_subprocess_exec(
            args.binary, "watch", "--headless", "--metrics", "127.0.0.1:9477",
            "-c", str(work / "devices.toml"),
            stdout=changes, stderr=errors,
        )
    started = time.monotonic()
    samples, unhealthy = [], 0
    try:
        await asyncio.sleep(10)
        while time.monotonic() - started < args.minutes * 60:
            if program.returncode is not None:
                sys.exit(f"FAIL: the program exited with {program.returncode}")
            unhealthy += not await healthz(9477)
            samples.append(sample(program.pid))
            if len(samples) % 30 == 1:
                s = samples[-1]
                print(
                    f"{(time.monotonic() - started) / 60:6.1f} min  rss {s['rss_kb']} kB  "
                    f"files {s['files']}  threads {s['threads']}  cpu {s['cpu_s']:.0f} s",
                    flush=True,
                )
            await asyncio.sleep(10)
        program.send_signal(signal.SIGTERM)
        code = await asyncio.wait_for(program.wait(), 20)
    finally:
        if program.returncode is None:
            program.kill()
        for _, task in flappers:
            task.cancel()

    # Compare the second quarter with the last, so start-up growth is not counted.
    quarter = max(len(samples) // 4, 1)
    early, late = samples[quarter : 2 * quarter] or samples, samples[-quarter:]
    median = lambda rows, key: statistics.median(r[key] for r in rows)
    elapsed = time.monotonic() - started
    changes = sum(1 for _ in open(work / "changes.jsonl", "rb"))
    errors = (work / "errors.log").read_text(errors="replace").splitlines()[1:]
    print(
        f"\n{args.devices} devices for {elapsed / 60:.1f} minutes: {changes} state changes, "
        f"memory {median(early, 'rss_kb'):.0f} -> {median(late, 'rss_kb'):.0f} kB, "
        f"open files {median(early, 'files'):.0f} -> {median(late, 'files'):.0f}, "
        f"CPU {samples[-1]['cpu_s'] / elapsed * 100:.1f}% of one core, "
        f"failed health checks {unhealthy}, exit code {code}"
    )
    problems = []
    if median(late, "rss_kb") > median(early, "rss_kb") * 1.15 + 1024:
        problems.append("memory keeps growing")
    if max(s["files"] for s in late) > max(s["files"] for s in early) * 1.5 + 20:
        problems.append("open files keep growing")
    if unhealthy:
        problems.append("health check failed")
    if code != 0:
        problems.append(f"exit code {code}")
    if errors:
        problems.append(f"errors: {errors[:3]}")
    if problems:
        sys.exit("FAIL: " + "; ".join(problems) + f" (files kept in {work})")
    for file in work.iterdir():
        file.unlink()
    work.rmdir()
    print("PASS")


asyncio.run(main())
