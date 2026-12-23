//! Pretend devices on this computer. The demo and the tests run the real checks against them.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

#[derive(Debug, Clone)]
pub enum Behavior {
    /// Accept connections and wait for the caller to close.
    Accept,
    /// Accept, read, and never answer.
    Silent,
    /// Answer every HTTP request with this status.
    Http(u16),
    /// Answer `~HS`. The text lists active faults: "paper", "pause", "head", "ribbon".
    Printer(&'static str),
    /// Ignore `~HS`, as a printer out of labels does, and answer `~HQES` with these error bits.
    PrinterStopped(u32),
    /// Answer Modbus reads with this register value.
    Modbus(u16),
    /// Answer Modbus reads with this exception code.
    ModbusException(u8),
    /// Send these bytes whatever was asked.
    Raw(&'static [u8]),
}

struct Shared {
    behavior: Behavior,
    delay: Duration,
}

pub struct MockDevice {
    pub address: SocketAddr,
    shared: Arc<Mutex<Shared>>,
    server: Option<JoinHandle<()>>,
}

impl MockDevice {
    pub async fn start(behavior: Behavior) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let mut device = Self {
            address: listener.local_addr()?,
            shared: Arc::new(Mutex::new(Shared {
                behavior,
                delay: Duration::ZERO,
            })),
            server: None,
        };
        device.serve(listener);
        Ok(device)
    }

    pub fn behave(&self, behavior: Behavior) {
        self.shared.lock().unwrap().behavior = behavior;
    }

    pub fn delay(&self, delay: Duration) {
        self.shared.lock().unwrap().delay = delay;
    }

    /// Stop listening. New connections are refused.
    pub async fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
    }

    /// Listen again on the same port.
    pub async fn resume(&mut self) -> std::io::Result<()> {
        if self.server.is_none() {
            self.serve(TcpListener::bind(self.address).await?);
        }
        Ok(())
    }

    fn serve(&mut self, listener: TcpListener) {
        let shared = self.shared.clone();
        self.server = Some(tokio::spawn(async move {
            let mut open = JoinSet::new();
            loop {
                tokio::select! {
                    Ok((stream, _)) = listener.accept() => {
                        let (behavior, delay) = {
                            let shared = shared.lock().unwrap();
                            (shared.behavior.clone(), shared.delay)
                        };
                        open.spawn(async move {
                            let _ = respond(stream, behavior, delay).await;
                        });
                    }
                    Some(_) = open.join_next() => {}
                }
            }
        }));
    }
}

impl Drop for MockDevice {
    fn drop(&mut self) {
        if let Some(server) = &self.server {
            server.abort();
        }
    }
}

async fn respond(
    mut stream: TcpStream,
    behavior: Behavior,
    delay: Duration,
) -> std::io::Result<()> {
    let mut request = [0u8; 512];
    let n = stream.read(&mut request).await?;
    if n == 0 {
        return Ok(());
    }
    tokio::time::sleep(delay).await;
    let reply = match behavior {
        Behavior::Accept | Behavior::Silent => {
            while stream.read(&mut request).await? > 0 {}
            return Ok(());
        }
        Behavior::PrinterStopped(flags) => {
            let mut asked = request[..n].to_vec();
            while !asked.windows(5).any(|w| w == b"~HQES") {
                let n = stream.read(&mut request).await?;
                if n == 0 {
                    return Ok(());
                }
                asked.extend_from_slice(&request[..n]);
            }
            format!(
                "\x02\r\n  PRINTER STATUS\r\n   ERRORS:         {} 00000000 {flags:08X}\r\n   WARNINGS:       0 00000000 00000000\r\n\x03",
                u8::from(flags != 0)
            )
            .into_bytes()
        }
        Behavior::Http(status) => {
            format!("HTTP/1.1 {status} Mock\r\nContent-Length: 0\r\n\r\n").into_bytes()
        }
        Behavior::Printer(faults) => {
            let on = |fault| u8::from(faults.contains(fault));
            format!(
                "\x02030,{},{},1245,000,0,0,0,000,0,0,0\x03\r\n\x02000,0,{},{},0,2,4,0,00000000,1,000\x03\r\n\x021234,0\x03\r\n",
                on("paper"), on("pause"), on("head"), on("ribbon")
            )
            .into_bytes()
        }
        Behavior::Modbus(value) if n >= 12 => {
            let [hi, lo] = value.to_be_bytes();
            vec![
                request[0], request[1], 0, 0, 0, 5, request[6], request[7], 2, hi, lo,
            ]
        }
        Behavior::ModbusException(code) if n >= 12 => {
            vec![
                request[0],
                request[1],
                0,
                0,
                0,
                3,
                request[6],
                request[7] | 0x80,
                code,
            ]
        }
        Behavior::Modbus(_) | Behavior::ModbusException(_) => return Ok(()),
        Behavior::Raw(bytes) => bytes.to_vec(),
    };
    stream.write_all(&reply).await?;
    stream.shutdown().await
}
