//! Watching the watcher. While checks keep finishing, tell systemd and the heartbeat program.
//! If this computer, this program or its network stack hangs, the messages stop.

use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::config::Settings;
use crate::hook;

pub struct Alive {
    command: Vec<String>,
    every: Duration,
    last_beat: Option<Instant>,
    running: Option<JoinHandle<()>>,
    errors: mpsc::Sender<String>,
    systemd: Option<Systemd>,
}

impl Alive {
    pub fn start(settings: &Settings, errors: mpsc::Sender<String>) -> Self {
        Self {
            command: settings.heartbeat.clone(),
            every: Duration::from_secs(settings.heartbeat_secs),
            last_beat: None,
            running: None,
            errors,
            systemd: Systemd::from_env(),
        }
    }

    /// Call about once a second. systemd hears from us while checks are finishing, because a
    /// restart only helps a stuck program. The heartbeat also stops when results cannot be
    /// saved, because a person should hear about that while monitoring carries on.
    pub fn tick(&mut self, checking: bool, saving: bool, summary: impl FnOnce() -> String) {
        if !checking {
            return;
        }
        if let Some(systemd) = &mut self.systemd {
            systemd.ping();
        }
        let due = self.last_beat.is_none_or(|at| at.elapsed() >= self.every);
        let busy = self
            .running
            .as_ref()
            .is_some_and(|task| !task.is_finished());
        let Some((program, args)) = self.command.split_first() else {
            return;
        };
        if saving && due && !busy {
            let (program, args) = (program.clone(), args.to_vec());
            let (body, errors) = (summary(), self.errors.clone());
            self.last_beat = Some(Instant::now());
            self.running = Some(tokio::spawn(async move {
                if let Err(problem) = hook::run(&program, &args, body.as_bytes()).await {
                    let _ = errors.try_send(format!("heartbeat program {program}: {problem}"));
                }
            }));
        }
    }
}

/// The `sd_notify` protocol: a datagram to the socket named in `NOTIFY_SOCKET`.
#[cfg(target_os = "linux")]
struct Systemd {
    socket: std::os::unix::net::UnixDatagram,
    address: std::os::unix::net::SocketAddr,
    every: Duration,
    last: Option<Instant>,
}

#[cfg(target_os = "linux")]
impl Systemd {
    fn from_env() -> Option<Self> {
        let path = std::env::var_os("NOTIFY_SOCKET")?;
        let watchdog = std::env::var("WATCHDOG_USEC")
            .ok()
            .and_then(|v| v.parse().ok());
        Self::new(&path, watchdog.map(Duration::from_micros))
    }

    fn new(path: &std::ffi::OsStr, watchdog: Option<Duration>) -> Option<Self> {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::net::{SocketAddr, UnixDatagram};

        let address = match path.as_bytes() {
            [b'@', name @ ..] => SocketAddr::from_abstract_name(name),
            _ => SocketAddr::from_pathname(path),
        }
        .ok()?;
        let socket = UnixDatagram::unbound().ok()?;
        socket.set_nonblocking(true).ok()?;
        Some(Self {
            socket,
            address,
            // systemd asks for a ping at twice the rate of its time limit.
            every: watchdog.map_or(Duration::from_secs(30), |limit| limit / 2),
            last: None,
        })
    }

    fn ping(&mut self) {
        if self.last.is_some_and(|at| at.elapsed() < self.every) {
            return;
        }
        let message: &[u8] = if self.last.is_none() {
            b"READY=1\nWATCHDOG=1"
        } else {
            b"WATCHDOG=1"
        };
        if self.socket.send_to_addr(message, &self.address).is_ok() {
            self.last = Some(Instant::now());
        }
    }
}

#[cfg(not(target_os = "linux"))]
struct Systemd;

#[cfg(not(target_os = "linux"))]
impl Systemd {
    fn from_env() -> Option<Self> {
        None
    }

    fn ping(&mut self) {}
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixDatagram;

    #[test]
    fn systemd_hears_ready_once_then_watchdog() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notify");
        let server = UnixDatagram::bind(&path).unwrap();
        let mut systemd = Systemd::new(path.as_os_str(), Some(Duration::from_millis(20))).unwrap();
        let read = || {
            let mut buf = [0u8; 64];
            let n = server.recv(&mut buf).unwrap();
            String::from_utf8(buf[..n].to_vec()).unwrap()
        };
        systemd.ping();
        assert_eq!(read(), "READY=1\nWATCHDOG=1");
        std::thread::sleep(Duration::from_millis(15));
        systemd.ping();
        assert_eq!(read(), "WATCHDOG=1");
    }
}
