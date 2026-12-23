# Contributing

The most useful thing you can send is a report from real hardware, even if everything worked. Use the "Device report" issue template. Remove real names and addresses first.

## Setup

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo build --release && python3 scripts/terminal_smoke.py   # Linux and macOS
```

The tests make mock devices on 127.0.0.1. They never contact anything else.

## Adding a device type

1. Add the request and a strict reply parser in `src/probe.rs`. Reads only.
2. Add a mock in `src/mock.rs`.
3. Test a healthy reply, garbage, silence and an endless reply in `tests/devices.rs`.
4. Add the exact bytes to `checks_send_only_read_requests`.

Link the vendor document that defines the protocol.

## Ground rules

- Nothing that writes to a device, scans a network or acts without being configured.
- No real company names, device names or addresses in code, tests, docs or issues. Use 192.0.2.x.
- Do not claim support for hardware nobody has tested.

## Screens in the README

They are recordings of the demo. After changing the screen, make them again:

```sh
pip install pyte
python3 scripts/capture.py 140x36 25 - docs/screenshots/line-down.svg
python3 scripts/capture.py 140x36 40 jj docs/screenshots/printer.svg
```
