//! A small read-only HTTP endpoint in the Prometheus text format.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinHandle;

use crate::monitor::{Health, Monitor};

#[derive(Clone, Default)]
struct Page {
    metrics: String,
    /// `/healthz` answers 200 until this moment. Checked per request, so a stalled monitor
    /// cannot keep reporting that it is fine.
    fresh_until: Option<Instant>,
}

pub struct Metrics {
    page: watch::Sender<Page>,
    pub address: SocketAddr,
    server: JoinHandle<()>,
}

impl Drop for Metrics {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Metrics {
    pub async fn start(address: SocketAddr) -> Result<Self> {
        let listener = TcpListener::bind(address)
            .await
            .with_context(|| format!("cannot serve metrics on {address}"))?;
        let address = listener.local_addr()?;
        let (page, reader) = watch::channel(Page::default());
        let server = tokio::spawn(async move {
            let slots = Arc::new(Semaphore::new(16));
            loop {
                let Ok(slot) = slots.clone().acquire_owned().await else {
                    return;
                };
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let page = reader.borrow().clone();
                        tokio::spawn(async move {
                            let _slot = slot;
                            let limit = Duration::from_secs(5);
                            let _ = tokio::time::timeout(limit, answer(stream, page)).await;
                        });
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        });
        Ok(Self {
            page,
            address,
            server,
        })
    }

    pub fn publish(&self, monitor: &Monitor, fresh_until: Option<Instant>) {
        self.page.send_replace(Page {
            metrics: render(monitor),
            fresh_until,
        });
    }
}

async fn answer(mut stream: TcpStream, page: Page) -> std::io::Result<()> {
    let mut request = Vec::new();
    let mut chunk = [0u8; 512];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).await?;
        if n == 0 || request.len() > 8192 {
            return Ok(());
        }
        request.extend_from_slice(&chunk[..n]);
    }
    let (status, body) = if request.starts_with(b"GET /metrics ") {
        ("200 OK", page.metrics)
    } else if request.starts_with(b"GET /healthz ") {
        if page.fresh_until.is_some_and(|until| Instant::now() < until) {
            ("200 OK", "ok\n".to_string())
        } else {
            (
                "503 Service Unavailable",
                "not checking devices, or cannot write the event log\n".to_string(),
            )
        }
    } else {
        ("404 Not Found", "See /metrics and /healthz\n".to_string())
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; version=0.0.4; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

pub fn render(monitor: &Monitor) -> String {
    let mut out = String::new();
    let devices = || monitor.devices.iter().zip(&monitor.states);
    let labels = |d: &crate::config::Device| {
        format!(
            "device=\"{}\",group=\"{}\"",
            escape(&d.name),
            escape(&d.group)
        )
    };

    out.push_str("# HELP factoryops_device_state 1 for the state the device is in now.\n");
    out.push_str("# TYPE factoryops_device_state gauge\n");
    for (device, state) in devices() {
        for health in Health::ALL {
            let _ = writeln!(
                out,
                "factoryops_device_state{{{},state=\"{}\"}} {}",
                labels(device),
                health.label(),
                u8::from(state.health == health)
            );
        }
    }
    out.push_str("# HELP factoryops_check_duration_seconds Time the last good check took.\n");
    out.push_str("# TYPE factoryops_check_duration_seconds gauge\n");
    for (device, state) in devices() {
        if let Some(ms) = state.latency_ms {
            let _ = writeln!(
                out,
                "factoryops_check_duration_seconds{{{}}} {}",
                labels(device),
                f64::from(ms) / 1000.0
            );
        }
    }
    if let Some(last) = monitor.states.iter().filter_map(|s| s.last_check).max() {
        out.push_str(
            "# HELP factoryops_last_check_timestamp_seconds When the newest check finished.\n",
        );
        out.push_str("# TYPE factoryops_last_check_timestamp_seconds gauge\n");
        let _ = writeln!(
            out,
            "factoryops_last_check_timestamp_seconds {}",
            last.timestamp()
        );
    }
    out.push_str("# HELP factoryops_checks_total Checks finished since start.\n");
    out.push_str("# TYPE factoryops_checks_total counter\n");
    for (device, state) in devices() {
        for (result, count) in [("ok", state.checks_ok), ("failed", state.checks_failed)] {
            let _ = writeln!(
                out,
                "factoryops_checks_total{{{},result=\"{result}\"}} {count}",
                labels(device)
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn health_expires_even_if_nothing_new_is_published() {
        let server = Metrics::start(([127, 0, 0, 1], 0).into()).await.unwrap();
        let health = || async {
            let mut stream = TcpStream::connect(server.address).await.unwrap();
            stream
                .write_all(b"GET /healthz HTTP/1.1\r\n\r\n")
                .await
                .unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await.unwrap();
            reply
        };
        assert!(health().await.starts_with("HTTP/1.1 503"));
        let soon = Instant::now() + Duration::from_millis(300);
        server.page.send_replace(Page {
            metrics: String::new(),
            fresh_until: Some(soon),
        });
        assert!(health().await.starts_with("HTTP/1.1 200"));
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert!(health().await.starts_with("HTTP/1.1 503"));
    }
}
