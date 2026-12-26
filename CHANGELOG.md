# Changelog

## Unreleased

- After the monitor's computer slept, a device that was down before and came back during the sleep could add a second, very short outage to the shift report. It no longer does: a recovery line in the log now says when the last failed check began (`last_failed`), and only a failed check after the sleep starts a second outage.

## 0.3.1

- The shift report no longer counts the time after a crash or power cut as watched. The log gets a line every five minutes while checks are running, and the report believes nothing beyond the last one. An outage stops counting there too, and starts again if the device is still down.
- That line also finds a full disk on a quiet day, when no device change would have.
- `validate` refuses a Modbus `min` or `max` of `nan` or `inf`, which could never raise a warning.

## 0.3.0

- A printer that ignores the status query is asked for its error flags, so the alert can name the cause.
- `probe` checks one address and shows the raw bytes, for reporting how real hardware answers.
- Watching the monitor: `heartbeat` setting, systemd watchdog, `/healthz` and a last-check metric.
- Printers that report a lost configuration or a cold print head are now flagged.
- Downloads for Linux (x86-64 and ARM), Windows and Apple silicon, with checksums and an install script.
- Tested against an independent Modbus server, and with a long-run test.
- The default timeout on Windows is 4 seconds, so a refused connection is no longer reported as no answer.

## 0.2.0

The first version that checks real devices. Version 0.1.0 showed random values for five made-up devices.

- Four read-only checks: TCP, HTTP, ZPL printer status and Modbus TCP registers.
- Causes are told apart, with a first thing to check for each.
- Devices behind a dead switch are grouped under it and raise no alerts of their own.
- New commands: `watch`, `check`, `report`, `import`, `validate` and `demo`.
- Event log, alert program and Prometheus metrics.
- The CPU and memory charts are gone. They showed random numbers.
- The program is now called `factoryops`, and the crate moved to the top of the repository.
