//! One read-only check of one device. Nothing here writes to a device's memory or settings.

use std::io::ErrorKind;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{lookup_host, TcpStream};
use tokio::time::{timeout_at, Instant};

use crate::config::{Device, ModbusRead, ModbusTable, ProbeKind};

/// Largest reply we will read. A confused device cannot make us buffer without limit.
const MAX_REPLY: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Refused,
    NoAnswer,
    Unreachable,
    UnknownHost,
    NoReply,
    BadReply,
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
}

/// The device answered, but a person should look at it.
#[derive(Debug, Clone, PartialEq)]
pub struct Warning {
    /// Stable identity, so a changing number does not count as a new problem.
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub latency: Duration,
    pub detail: Option<String>,
    pub warning: Option<Warning>,
}

pub type ProbeResult = Result<Reading, Failure>;

/// What a failure usually means on a plant floor, and the first thing to check.
pub fn advice(kind: FailureKind) -> (&'static str, &'static str) {
    match kind {
        FailureKind::Refused => (
            "The device is on and on the network, but nothing is listening on that port.",
            "Restart the device's service, or check the port number.",
        ),
        FailureKind::NoAnswer => (
            "Nothing answered. It is off, unplugged, at a different IP, or behind a firewall.",
            "Check power and the network cable's link light.",
        ),
        FailureKind::Unreachable => (
            "This computer has no path to that address right now.",
            "Check the switch, VLAN or VPN between here and the device.",
        ),
        FailureKind::UnknownHost => (
            "The host name did not resolve to an address.",
            "Check the spelling and DNS, or use the IP address.",
        ),
        FailureKind::NoReply => (
            "It accepted the connection, then never answered. It may be hung or busy.",
            "See if another program holds the connection, then restart the device.",
        ),
        FailureKind::BadReply => (
            "Something answered, but not in the expected protocol.",
            "Check that the probe type and port match this device.",
        ),
        FailureKind::Other => (
            "The check failed for an unusual reason.",
            "Read the error text, then try the connection by hand.",
        ),
    }
}

fn fail(kind: FailureKind, message: impl Into<String>) -> Failure {
    Failure {
        kind,
        message: message.into(),
    }
}

fn io_failure(error: std::io::Error) -> Failure {
    match error.kind() {
        ErrorKind::ConnectionRefused => fail(FailureKind::Refused, "connection refused"),
        ErrorKind::TimedOut => fail(FailureKind::NoAnswer, "no answer"),
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => {
            fail(FailureKind::Unreachable, "no route to device")
        }
        ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof => {
            fail(FailureKind::BadReply, "device closed the connection early")
        }
        _ => fail(FailureKind::Other, error.to_string()),
    }
}

/// The bytes that crossed the wire during one check, for reporting how a real device answers.
#[derive(Debug, Default)]
pub struct Transcript {
    pub sent: Vec<u8>,
    pub received: Vec<u8>,
}

struct Tap<'a> {
    stream: TcpStream,
    transcript: &'a mut Transcript,
}

impl AsyncRead for Tap<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.stream).poll_read(cx, buf);
        if poll.is_ready() {
            let tap = &mut *self;
            tap.transcript
                .received
                .extend_from_slice(&buf.filled()[before..]);
        }
        poll
    }
}

impl AsyncWrite for Tap<'_> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let poll = Pin::new(&mut self.stream).poll_write(cx, data);
        if let Poll::Ready(Ok(n)) = &poll {
            let n = *n;
            self.transcript.sent.extend_from_slice(&data[..n]);
        }
        poll
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// Check one device. The timeout covers name lookup, connection and reply together. A printer
/// that stays silent gets one more query, with the same timeout again.
pub async fn check(device: &Device) -> ProbeResult {
    inspect(device, &mut Transcript::default()).await
}

/// `check`, also recording what was sent and received.
pub async fn inspect(device: &Device, transcript: &mut Transcript) -> ProbeResult {
    let deadline = Instant::now() + device.timeout;
    let no_answer = || {
        fail(
            FailureKind::NoAnswer,
            format!("no answer in {} ms", device.timeout.as_millis()),
        )
    };

    let addresses: Vec<_> =
        match timeout_at(deadline, lookup_host((device.host.as_str(), device.port))).await {
            Err(_) => return Err(fail(FailureKind::UnknownHost, "name lookup timed out")),
            Ok(Err(_)) => return Err(fail(FailureKind::UnknownHost, "host name not found")),
            Ok(Ok(found)) => found.collect(),
        };

    let started = Instant::now();
    let stream = match timeout_at(deadline, TcpStream::connect(addresses.as_slice())).await {
        Err(_) => return Err(no_answer()),
        Ok(Err(error)) => return Err(io_failure(error)),
        Ok(Ok(stream)) => stream,
    };
    let mut stream = Tap { stream, transcript };

    let exchange = async {
        match device.probe {
            ProbeKind::Tcp => Ok((None, None)),
            ProbeKind::Http => http(&mut stream, device).await,
            ProbeKind::Printer => printer(&mut stream).await,
            ProbeKind::Modbus => match &device.modbus {
                Some(read) => modbus(&mut stream, read).await,
                None => Err(fail(FailureKind::Other, "no modbus settings")),
            },
        }
    };
    let exchanged = timeout_at(deadline, exchange).await;
    // Measured here so that the follow-up query to a silent printer is not counted as slowness.
    let latency = started.elapsed();
    let (detail, mut warning) = match exchanged {
        Ok(result) => result?,
        // Zebra documents that ~HS gets no response when media or ribbon is out or the head is
        // open, so silence from an open printer port is a reason to walk over, not an outage.
        Err(_) if device.probe == ProbeKind::Printer => {
            (None, Some(why_silent(&mut stream, device.timeout).await))
        }
        Err(_) => return Err(fail(FailureKind::NoReply, "connected, but no reply")),
    };

    if warning.is_none() && latency > device.slow {
        warning = Some(Warning {
            code: "slow".into(),
            message: format!("slow: {} ms", latency.as_millis()),
        });
    }
    Ok(Reading {
        latency,
        detail,
        warning,
    })
}

type Exchange = Result<(Option<String>, Option<Warning>), Failure>;

async fn http<S>(stream: &mut S, device: &Device) -> Exchange
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: factoryops\r\nConnection: close\r\n\r\n",
        device.path,
        device.address()
    );
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(io_failure)?;
    let reply = read_until(stream, |data| data.contains(&b'\n')).await?;
    let status =
        http_status(&reply).ok_or_else(|| fail(FailureKind::BadReply, "reply was not HTTP"))?;
    // A login page still proves the device's web server works.
    let healthy = matches!(status, 200..=399 | 401 | 403);
    let text = format!("HTTP {status}");
    Ok(if healthy {
        (Some(text), None)
    } else {
        (
            None,
            Some(Warning {
                code: text.clone(),
                message: text,
            }),
        )
    })
}

fn http_status(reply: &[u8]) -> Option<u16> {
    let line = std::str::from_utf8(reply.split(|b| *b == b'\n').next()?).ok()?;
    let mut parts = line.trim_end().split(' ');
    if !parts.next()?.starts_with("HTTP/") {
        return None;
    }
    parts
        .next()?
        .parse()
        .ok()
        .filter(|code| (100..600).contains(code))
}

fn silent_printer() -> Warning {
    Warning {
        code: "printer silent".into(),
        message: "port open, no status: check labels, ribbon and head".into(),
    }
}

/// Ask a printer that ignored `~HS` for its error flags (`~HQES`). Zebra documents no `~HS`
/// reply for media out, ribbon out or head open. If this gets nothing either, say so.
async fn why_silent<S>(stream: &mut S, limit: Duration) -> Warning
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let query = async {
        stream.write_all(b"~HQES").await.ok()?;
        let reply = read_until(stream, |data| error_flags(data).is_some())
            .await
            .ok()?;
        error_flags(&reply)
    };
    match tokio::time::timeout(limit, query).await {
        Ok(Some(flags)) if flags != 0 => {
            let message = describe_errors(flags);
            Warning {
                code: message.clone(),
                message,
            }
        }
        _ => silent_printer(),
    }
}

/// The error bits from a `~HQES` reply: `ERRORS: flag group2 group1 ... WARNINGS:`.
fn error_flags(reply: &[u8]) -> Option<u32> {
    let text = String::from_utf8_lossy(reply);
    let (_, after) = text.split_once("ERRORS:")?;
    // Waiting for the next heading means group 1 has arrived whole.
    let (errors, _) = after.split_once("WARNINGS:")?;
    let mut parts = errors.split_whitespace();
    let flag = parts.next()?;
    let (_, group1) = (parts.next()?, parts.next()?);
    match flag {
        "0" => Some(0),
        "1" if group1.len() == 8 => u32::from_str_radix(group1, 16).ok(),
        _ => None,
    }
}

fn describe_errors(flags: u32) -> String {
    const KNOWN: [(u32, &str); 9] = [
        (0x1, "out of labels"),
        (0x2, "out of ribbon"),
        (0x4, "print head open"),
        (0x8, "cutter fault"),
        (0x10, "print head too hot"),
        (0x20, "motor too hot"),
        (0x40, "bad print head element"),
        (0x4000, "paper feed error"),
        (0x10000, "paused"),
    ];
    let mut issues: Vec<_> = KNOWN
        .iter()
        .filter_map(|(bit, text)| (flags & bit != 0).then_some(*text))
        .collect();
    let known = KNOWN.iter().fold(0, |all, (bit, _)| all | bit);
    if flags & !known != 0 {
        issues.push("other printer error, check its panel");
    }
    issues.join(", ")
}

async fn printer<S>(stream: &mut S) -> Exchange
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream.write_all(b"~HS").await.map_err(io_failure)?;
    let done = |data: &[u8]| data.iter().filter(|b| **b == ETX).count() >= 3;
    let reply = read_until(stream, done).await?;
    let status = PrinterStatus::parse(&reply)
        .ok_or_else(|| fail(FailureKind::BadReply, "not a ZPL status reply"))?;
    Ok(status.summary())
}

const STX: u8 = 2;
const ETX: u8 = 3;

#[derive(Debug, Default, PartialEq, Eq)]
struct PrinterStatus {
    paper_out: bool,
    paused: bool,
    buffer_full: bool,
    memory_lost: bool,
    too_cold: bool,
    too_hot: bool,
    head_open: bool,
    ribbon_out: bool,
    labels_left: u32,
}

impl PrinterStatus {
    /// `~HS` returns three comma-separated strings, each between STX and ETX.
    fn parse(reply: &[u8]) -> Option<Self> {
        let mut lines = Vec::new();
        for part in reply.split(|b| *b == ETX) {
            if let Some(start) = part.iter().position(|b| *b == STX) {
                let text = std::str::from_utf8(&part[start + 1..]).ok()?;
                lines.push(text.split(',').map(str::trim).collect::<Vec<_>>());
            }
        }
        let (first, second) = (lines.first()?, lines.get(1)?);
        if first.len() < 12 || second.len() < 9 {
            return None;
        }
        let flag = |line: &[&str], i: usize| match line[i] {
            "0" => Some(false),
            "1" => Some(true),
            _ => None,
        };
        Some(Self {
            paper_out: flag(first, 1)?,
            paused: flag(first, 2)?,
            buffer_full: flag(first, 5)?,
            memory_lost: flag(first, 9)?,
            too_cold: flag(first, 10)?,
            too_hot: flag(first, 11)?,
            head_open: flag(second, 2)?,
            ribbon_out: flag(second, 3)?,
            labels_left: second[8].parse().ok()?,
        })
    }

    fn summary(&self) -> (Option<String>, Option<Warning>) {
        let issues: Vec<_> = [
            (self.paper_out, "out of labels"),
            (self.ribbon_out, "out of ribbon"),
            (self.head_open, "print head open"),
            (self.paused, "paused"),
            (self.too_hot, "print head too hot"),
            (self.buffer_full, "buffer full"),
            (self.too_cold, "print head too cold"),
            (self.memory_lost, "printer lost its settings"),
        ]
        .into_iter()
        .filter_map(|(on, text)| on.then_some(text))
        .collect();
        let detail = match self.labels_left {
            0 => "ready".to_string(),
            n => format!("{n} labels left in batch"),
        };
        if issues.is_empty() {
            return (Some(detail), None);
        }
        let message = issues.join(", ");
        // "ready" next to "out of labels" would contradict itself.
        let detail = (self.labels_left > 0).then_some(detail);
        let warning = Warning {
            code: message.clone(),
            message,
        };
        (detail, Some(warning))
    }
}

async fn modbus<S>(stream: &mut S, read: &ModbusRead) -> Exchange
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let function = match read.table {
        ModbusTable::Holding => 3,
        ModbusTable::Input => 4,
    };
    let [hi, lo] = read.register.to_be_bytes();
    // Transaction 1, protocol 0, six bytes follow, then: unit, function, address, one register.
    stream
        .write_all(&[0, 1, 0, 0, 0, 6, read.unit, function, hi, lo, 0, 1])
        .await
        .map_err(io_failure)?;

    let mut header = [0u8; 7];
    stream.read_exact(&mut header).await.map_err(io_failure)?;
    let length = u16::from_be_bytes([header[4], header[5]]) as usize;
    if header[..4] != [0, 1, 0, 0] || header[6] != read.unit || !(3..=254).contains(&length) {
        return Err(fail(FailureKind::BadReply, "not a Modbus TCP reply"));
    }
    let mut body = vec![0u8; length - 1];
    stream.read_exact(&mut body).await.map_err(io_failure)?;
    match body.as_slice() {
        [f, 2, hi, lo] if *f == function => {
            Ok(describe_register(read, u16::from_be_bytes([*hi, *lo])))
        }
        // An exception proves the controller is alive. The register setting is what needs work.
        [f, code] if *f == function | 0x80 => {
            let warning = Warning {
                code: format!("modbus {code}"),
                message: format!("Modbus exception {code}: {}", exception_text(*code)),
            };
            Ok((None, Some(warning)))
        }
        _ => Err(fail(FailureKind::BadReply, "unexpected Modbus reply")),
    }
}

fn exception_text(code: u8) -> &'static str {
    match code {
        1 => "function not supported",
        2 => "register does not exist",
        3 => "value not allowed",
        4 => "device failure",
        6 => "device busy",
        10 | 11 => "gateway could not reach the unit",
        _ => "see the device manual",
    }
}

fn describe_register(read: &ModbusRead, raw: u16) -> (Option<String>, Option<Warning>) {
    let raw = if read.signed {
        f64::from(raw as i16)
    } else {
        f64::from(raw)
    };
    let value = raw * read.scale;
    let label = read.label.as_deref().unwrap_or("value");
    let shown = |v: f64| {
        let number = format!("{v:.2}");
        let number = number.trim_end_matches('0').trim_end_matches('.');
        match &read.units {
            Some(units) => format!("{number} {units}"),
            None => number.to_string(),
        }
    };
    let detail = format!("{label} {}", shown(value));
    let limit = match (read.min, read.max) {
        (_, Some(max)) if value > max => Some(("high", max)),
        (Some(min), _) if value < min => Some(("low", min)),
        _ => None,
    };
    let warning = limit.map(|(side, limit)| Warning {
        code: format!("{label} {side}"),
        message: format!("{label} {side}: {} (limit {})", shown(value), shown(limit)),
    });
    (Some(detail), warning)
}

async fn read_until<S>(stream: &mut S, done: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>, Failure>
where
    S: AsyncRead + Unpin,
{
    let mut data = Vec::new();
    let mut chunk = [0u8; 256];
    while !done(&data) {
        if data.len() >= MAX_REPLY {
            return Err(fail(FailureKind::BadReply, "reply was too long"));
        }
        match stream.read(&mut chunk).await.map_err(io_failure)? {
            0 => {
                return Err(fail(
                    FailureKind::BadReply,
                    "device closed the connection early",
                ))
            }
            n => data.extend_from_slice(&chunk[..n]),
        }
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(first: &str, second: &str) -> Vec<u8> {
        format!("\x02{first}\x03\r\n\x02{second}\x03\r\n\x021234,0\x03\r\n").into_bytes()
    }

    #[test]
    fn printer_status_follows_the_documented_field_order() {
        let ready = reply(
            "030,0,0,1245,000,0,0,0,000,0,0,0",
            "000,0,0,0,0,2,4,0,00000000,1,000",
        );
        let status = PrinterStatus::parse(&ready).unwrap();
        assert_eq!(status.summary(), (Some("ready".into()), None));

        let stopped = reply(
            "030,1,1,1245,000,0,0,0,000,0,0,0",
            "000,0,1,1,0,2,4,0,00000012,1,000",
        );
        let (detail, warning) = PrinterStatus::parse(&stopped).unwrap().summary();
        assert_eq!(detail.unwrap(), "12 labels left in batch");
        assert_eq!(
            warning.unwrap().message,
            "out of labels, out of ribbon, print head open, paused"
        );
    }

    #[test]
    fn garbage_is_never_read_as_a_healthy_printer() {
        for reply in [
            &b""[..],
            b"\x02\x03\x02\x03\x02\x03",
            b"\x02a,b\x03\x02c\x03\x02d\x03",
            b"\x02\xff\x03\x02\xfe\x03\x03",
        ] {
            assert_eq!(PrinterStatus::parse(reply), None);
        }
    }

    #[test]
    fn error_flags_follow_the_documented_bits() {
        let reply = b"\x02\r\n  PRINTER STATUS\r\n   ERRORS:         1 00000000 00000005\r\n   WARNINGS:       1 00000000 00000002\r\n\x03";
        assert_eq!(error_flags(reply), Some(5));
        assert_eq!(describe_errors(5), "out of labels, print head open");
        assert_eq!(
            describe_errors(0x8002),
            "out of ribbon, other printer error, check its panel"
        );
        let clean = b"ERRORS: 0 00000000 00000000 WARNINGS: 0 00000000 00000000";
        assert_eq!(error_flags(clean), Some(0));
        // A reply cut off part way must not be read as "no errors" or as a different error.
        assert_eq!(error_flags(b"ERRORS: 1 00000000 0000"), None);
        assert_eq!(error_flags(b"ERRORS: 1 00000000 5 WARNINGS:"), None);
    }

    #[test]
    fn register_values_are_scaled_signed_and_limited() {
        let read = ModbusRead {
            register: 0,
            table: ModbusTable::Holding,
            unit: 1,
            signed: true,
            scale: 0.1,
            label: Some("Oven".into()),
            units: Some("C".into()),
            min: Some(-5.0),
            max: Some(200.0),
        };
        assert_eq!(
            describe_register(&read, 1805),
            (Some("Oven 180.5 C".into()), None)
        );
        let high = describe_register(&read, 2101).1.unwrap();
        assert_eq!(high.message, "Oven high: 210.1 C (limit 200 C)");
        let low = describe_register(&read, (-100i16) as u16).1.unwrap();
        assert_eq!(low.code, "Oven low");
        assert_eq!(low.message, "Oven low: -10 C (limit -5 C)");
    }

    #[test]
    fn http_status_line_is_parsed_strictly() {
        assert_eq!(http_status(b"HTTP/1.1 204 No Content\r\n"), Some(204));
        assert_eq!(http_status(b"HTTP/1.0 503\r\n"), Some(503));
        assert_eq!(http_status(b"SSH-2.0-OpenSSH_9.6\r\n"), None);
        assert_eq!(http_status(b"HTTP/1.1 9999 What\r\n"), None);
    }
}
