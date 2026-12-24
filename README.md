# FactoryOps Console

[![CI](https://github.com/AngelP17/factoryops-console/actions/workflows/ci.yml/badge.svg)](https://github.com/AngelP17/factoryops-console/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)

A terminal monitor for plant-floor devices: label printers, PLCs, scanners, cameras, switches. It tells you what is down, the likely cause, and where to walk first.

It is one program and one text file. It runs over SSH on whatever computer can already reach the devices, with no server, database or browser.

![One dead switch shown as a single outage, with the four devices behind it marked as behind](docs/screenshots/line-down.svg)

## Try it

On Linux (PC or 64-bit Raspberry Pi) or an Apple silicon Mac:

```sh
curl -fsSL https://raw.githubusercontent.com/AngelP17/factoryops-console/main/install.sh | sh
factoryops demo
```

The script checks the download against its published checksum and installs to `~/.local/bin`. On Windows, download the `.tar.gz` from [Releases](https://github.com/AngelP17/factoryops-console/releases) and unpack it with `tar -xzf`. The demo makes 12 pretend devices on your own computer and breaks them on a loop, so you don't need a factory.

Prefer to build it yourself? With [Rust](https://rustup.rs): `cargo install --git https://github.com/AngelP17/factoryops-console`.

The screens on this page are recordings of that demo. The devices are pretend. The checks, rules and screen are the real ones.

## What it does that a ping does not

- **Tells causes apart.** "Refused" means the device is on but its service is not. "No answer" means power, cable or address. Each one comes with a first thing to check.
- **One dead switch, one alert.** Say which switch a device sits behind. When the switch dies, its devices are marked "behind" and stay quiet.
- **Sees problems on devices that are still up.** Out of labels, print head open, oven over its limit, web page returning errors.
- **Ignores blips.** A device is down after two failed checks in a row, not one. You can change that.
- **Writes the shift handoff.** `factoryops report` turns the event log into a Markdown table of outages, time down and causes. It also says how long monitoring really ran, and does not count time after a crash or power cut.

![A label printer that is reachable but out of labels](docs/screenshots/printer.svg)

## Use it on your devices

Describe your devices, starting from the example:

```sh
curl -fsSLO https://raw.githubusercontent.com/AngelP17/factoryops-console/main/examples/devices.toml
# edit devices.toml, then:
factoryops validate                       # finds mistakes without contacting anything
factoryops watch
```

Already have the list in a spreadsheet? Save it as CSV and import it. It needs a name and an IP column. Port, type, line, location and switch are optional.

```sh
factoryops import devices.csv > devices.toml
```

A device looks like this. [examples/devices.toml](examples/devices.toml) shows every kind and setting.

```toml
[[device]]
name = "Line 1 label printer"
host = "192.0.2.20"
probe = "printer"
group = "Line 1"
location = "End of conveyor"
depends_on = "Line 1 switch"
```

| Probe | What it checks | What it sends |
|---|---|---|
| `tcp` | The port opens | Nothing |
| `http` | The status code | One GET request |
| `printer` | Labels, ribbon, head, pause, on ZPL printers | The `~HS` status query, then `~HQES` if it stays silent |
| `modbus` | One register, with optional limits | One read, function 3 or 4 |

### Commands

| Command | Use it for |
|---|---|
| `factoryops watch` | The live screen |
| `factoryops watch --headless` | A service. Prints each change as a line of JSON |
| `factoryops watch --metrics 127.0.0.1:9464` | Prometheus and Grafana, at `/metrics` |
| `factoryops check` | One pass, for cron or Nagios. Exit code 0 up, 1 warning, 2 down, 3 could not run |
| `factoryops report --hours 12` | The shift handoff |
| `factoryops probe 192.0.2.20 --type printer` | One address, with the raw bytes it sent back |

### Alerts

Set `on_change` in the config to any program. It receives each alert as JSON on stdin, so it can post to Teams, Slack, email or a stack light. [examples/notify.sh](examples/notify.sh) sends one to [ntfy](https://ntfy.sh). To run as a service, start from [examples/factoryops.service](examples/factoryops.service).

## Who watches the monitor

A monitor that dies silently is worse than none. Three ways to hear about it:

- **Heartbeat.** Set `heartbeat` to a command that pings a service outside this computer, such as [healthchecks.io](https://healthchecks.io). It runs only while checks are finishing and results can be saved. A power cut, a hang or a lost uplink stop it reaching that service, and so does a full disk within five minutes, if `event_log` is set.
- **systemd watchdog.** The [example service](examples/factoryops.service) restarts the program if it stops confirming that it is working.
- **`/healthz`.** With `--metrics`, it answers 200 while checks are running and 503 when they are not. `factoryops_last_check_timestamp_seconds` gives Grafana the same signal.

## Before you point it at a plant

- **It only reads.** The requests in the table above are the only bytes it sends, and a [test](tests/devices.rs) checks them byte for byte.
- **It only contacts devices you list.** It does not scan.
- **Ask whoever owns the control network first.** Some older controllers allow very few connections at once, and this uses one during each check.
- **Go easy on printers.** Status checks share a queue with print jobs. The example uses 30 seconds.
- **It is not a safety system.** Do not use it in place of alarms, interlocks or SCADA.
- **Keep your device list private.** `devices.toml` and event logs are git-ignored for that reason.

## How it was tested

| What | How |
|---|---|
| Modbus reads | Against [pymodbus](https://github.com/pymodbus-dev/pymodbus), an independent server, on every change (`scripts/modbus_interop.py`) |
| Printer status | Against an emulator written from Zebra's [`~HS`](https://docs.zebra.com/us/en/printers/software/zpl-pg/zpl-commands/~hs4.html) and `~HQES` documentation |
| Staying up | 500 pretend devices, some hung, some sending junk, some flapping. 2 minutes on every change, plus a [5.5 hour run scheduled weekly](https://github.com/AngelP17/factoryops-console/actions/workflows/soak.yml) |
| Installing | The install script is run against a built release, including a tampered one it must refuse |

It has not yet been run against a physical printer or PLC, so device behaviour comes from the documentation. If you have one, `factoryops probe` shows exactly what it answers. [Send that in a device report](https://github.com/AngelP17/factoryops-console/issues/new?template=device-report.md).

## Good to know

- `http` speaks plain HTTP. For HTTPS devices, use `tcp` on port 443.
- A `modbus` entry reads one 16-bit register. Add another entry to watch another register.
- The metrics page has no password. Keep it on 127.0.0.1 or behind something that does.

## How it works

```mermaid
flowchart LR
    C[devices.toml] --> E[Engine<br/>one task per device]
    E --> P[Probe<br/>tcp, http, printer, modbus]
    P --> E
    E --> M[Monitor<br/>states and alerts]
    M --> S[Screen]
    M --> L[Event log] --> R[Shift report]
    M --> H[Alert program]
    M --> X[Metrics]
```

Each device has its own task, so a hung one only delays itself. The monitor has no network code and no clock, so every alert rule is a plain unit test. When a device fails before its switch has been checked again, the verdict waits for that check. That is what stops a dead switch from raising ten alerts first.

| Claim | Where it is checked |
|---|---|
| Hung devices do not hold up the rest: 50 devices, 10 hung | `tests/devices.rs` |
| Every failure type is told apart over real sockets | `tests/devices.rs` |
| A dead switch raises one alert, whatever order checks finish in | `src/monitor.rs`, `tests/devices.rs` |
| A stopped printer's cause is read from its error flags | `tests/devices.rs` |
| A killed or sleeping monitor does not count as watching | `src/events.rs` |
| A full disk is noticed even when no device changes | `src/session.rs` |
| Health expires if checks stop, even with the web server still running | `src/metrics.rs` |
| Outage to alert, metrics, clean stop and report, in the real program | `tests/cli.rs` |
| The terminal is restored after q, Ctrl-C, kill and a dropped SSH session | `scripts/terminal_smoke.py` |

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). MIT licensed.
