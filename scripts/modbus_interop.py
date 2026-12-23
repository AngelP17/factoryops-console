#!/usr/bin/env python3
"""Check the Modbus probe against pymodbus, a server this project did not write.

    pip install "pymodbus<4"
    cargo build --release
    python3 scripts/modbus_interop.py
"""

import asyncio
import pathlib
import socket
import sys

from pymodbus.datastore import (
    ModbusDeviceContext,
    ModbusSequentialDataBlock,
    ModbusServerContext,
)
from pymodbus.server import ModbusTcpServer

ROOT = pathlib.Path(__file__).resolve().parent.parent
BINARY = ROOT / "target" / "release" / "factoryops"
HOLDING = [1234, 0xFFF6, 65535]  # plain, -10 as signed, largest unsigned
INPUT = [42]


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


async def run(*args):
    process = await asyncio.create_subprocess_exec(
        BINARY, *args, stdout=asyncio.subprocess.PIPE
    )
    out, _ = await process.communicate()
    return process.returncode, out.decode()


def entry(name, port, modbus):
    return (
        f'[[device]]\nname = "{name}"\nhost = "127.0.0.1"\nport = {port}\n'
        f'probe = "modbus"\nmodbus = {{ {modbus} }}\n'
    )


async def main():
    # pymodbus data blocks start at address 1 for protocol address 0.
    device = ModbusDeviceContext(
        hr=ModbusSequentialDataBlock(1, HOLDING),
        ir=ModbusSequentialDataBlock(1, INPUT),
    )
    port = free_port()
    server = ModbusTcpServer(
        ModbusServerContext(devices=device, single=True), address=("127.0.0.1", port)
    )
    serving = asyncio.create_task(server.serve_forever())
    await asyncio.sleep(0.5)

    config = ROOT / "tmp" / "modbus.toml"
    config.parent.mkdir(exist_ok=True)
    config.write_text(
        entry("plain", port, "register = 0")
        + entry("signed", port, "register = 1, signed = true")
        + entry("unsigned", port, "register = 2")
        + entry("input", port, 'register = 0, table = "input"')
        + entry("missing", port, "register = 500")
    )
    code, out = await run("check", "-c", str(config))
    print(out)
    wanted = {
        "plain": "value 1234",
        "signed": "value -10",
        "unsigned": "value 65535",
        "input": "value 42",
        "missing": "Modbus exception 2: register does not exist",
    }
    lines = {line.split()[2]: line for line in out.splitlines()}
    failed = [n for n, text in wanted.items() if text not in lines.get(n, "")]
    await server.shutdown()
    serving.cancel()
    config.unlink()
    if failed or code != 1:
        sys.exit(f"FAIL: {failed}, exit code {code}")
    print(f"PASS: {len(wanted)} reads agree with pymodbus")


asyncio.run(main())
