//! One monitoring run: checks in, states out, with the log, alert program and metrics attached.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use tokio::sync::mpsc;

use crate::alive::Alive;
use crate::config::Config;
use crate::engine::{CheckResult, Engine};
use crate::events::{EventLog, Record, ALIVE_EVERY};
use crate::hook::Hook;
use crate::metrics::Metrics;
use crate::monitor::{Event, Health, Monitor};

/// Events kept in memory for the screen. The log file keeps everything.
pub const EVENTS_SHOWN: usize = 500;

pub struct Session {
    pub monitor: Monitor,
    /// Oldest first.
    pub events: VecDeque<Event>,
    /// A problem with the monitor itself, such as a full disk.
    pub notice: Option<String>,
    pub metrics_address: Option<SocketAddr>,
    engine: Engine,
    log: Option<EventLog>,
    hook: Option<Hook>,
    metrics: Option<Metrics>,
    alive: Alive,
    last_result: Option<Instant>,
    /// Longest normal silence between two finished checks.
    stale_after: Duration,
    last_saved: Option<Instant>,
    log_failing: bool,
    problems: mpsc::Receiver<String>,
    /// Keeps `problems` open when there is no alert program.
    _problem_sender: mpsc::Sender<String>,
}

impl Session {
    pub async fn start(config: &Config, metrics: Option<SocketAddr>) -> Result<Self> {
        let settings = &config.settings;
        let mut log = settings
            .event_log
            .as_deref()
            .map(EventLog::open)
            .transpose()?;
        if let Some(log) = &mut log {
            log.write(&Record::Started {
                at: Utc::now(),
                devices: config.devices.len(),
            })?;
        }
        let metrics = match metrics {
            Some(address) => Some(Metrics::start(address).await?),
            None => None,
        };
        let (problem_sender, problems) = mpsc::channel(16);
        let devices = Arc::new(config.devices.clone());
        let quickest = config.devices.iter().map(|d| d.interval).min();
        let slowest = config.devices.iter().map(|d| d.timeout).max();
        let quickest = quickest.unwrap_or_default();
        let stale_after =
            quickest + quickest / 10 + slowest.unwrap_or_default() * 2 + Duration::from_secs(30);
        let mut session = Self {
            monitor: Monitor::new(devices.clone(), settings.fail_after, settings.recover_after),
            events: VecDeque::new(),
            notice: None,
            metrics_address: metrics.as_ref().map(|m| m.address),
            engine: Engine::start(devices, settings.max_concurrent),
            log,
            hook: Hook::start(settings.on_change.clone(), problem_sender.clone()),
            metrics,
            alive: Alive::start(settings, problem_sender.clone()),
            last_result: None,
            stale_after,
            last_saved: None,
            log_failing: false,
            problems,
            _problem_sender: problem_sender,
        };
        session.publish();
        Ok(session)
    }

    /// Wait for the next check to finish and return the state changes it caused.
    /// Safe to cancel: nothing is lost if another branch of a `select!` wins.
    pub async fn next(&mut self) -> Vec<Event> {
        tokio::select! {
            Some(done) = self.engine.results.recv() => self.record(done),
            Some(problem) = self.problems.recv() => {
                self.notice = Some(problem);
                Vec::new()
            }
        }
    }

    fn record(&mut self, done: CheckResult) -> Vec<Event> {
        self.last_result = Some(Instant::now());
        let update = self
            .monitor
            .apply(done.index, done.started, done.finished, done.result);
        for index in update.recheck {
            self.engine.check_now(index);
        }
        for event in &update.events {
            self.save(&Record::Change(event.clone()));
            if event.alert && self.hook.as_ref().is_some_and(|hook| !hook.send(event)) {
                self.notice = Some("alert program is too slow, some alerts were skipped".into());
            }
            if self.events.len() == EVENTS_SHOWN {
                self.events.pop_front();
            }
            self.events.push_back(event.clone());
        }
        update.events
    }

    fn save(&mut self, record: &Record) {
        if let Some(log) = &mut self.log {
            let written = log.write(record);
            self.log_failing = written.is_err();
            if let Err(error) = written {
                self.notice = Some(format!("{error:#}"));
            }
        }
    }

    /// Refresh the metrics page and say "still alive". Call about once a second.
    pub fn publish(&mut self) {
        let fresh_until = self.last_result.map(|at| at + self.stale_after);
        let checking = fresh_until.is_some_and(|until| Instant::now() < until);
        // On a quiet day this is the only thing that notices a full disk, and the only proof
        // for the shift report that somebody was watching.
        if checking && self.last_saved.is_none_or(|at| at.elapsed() >= ALIVE_EVERY) {
            self.last_saved = Some(Instant::now());
            self.save(&Record::Alive { at: Utc::now() });
        }
        let saving = !self.log_failing;
        if let Some(metrics) = &self.metrics {
            metrics.publish(&self.monitor, fresh_until.filter(|_| saving));
        }
        let monitor = &self.monitor;
        self.alive.tick(checking, saving, || {
            serde_json::json!({
                "devices": monitor.devices.len(),
                "down": monitor.count(Health::Down),
                "behind": monitor.count(Health::Behind),
                "warning": monitor.count(Health::Warning),
            })
            .to_string()
        });
    }

    pub fn check_now(&self, index: usize) {
        self.engine.check_now(index);
    }

    pub fn check_all(&self) {
        self.engine.check_all();
    }

    pub async fn stop(mut self) -> Result<()> {
        if let Some(hook) = self.hook.take() {
            hook.finish().await;
        }
        match &mut self.log {
            Some(log) => log.write(&Record::Stopped { at: Utc::now() }),
            None => Ok(()),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// `/dev/full` answers every write with "no space left on device".
    #[tokio::test]
    async fn a_full_disk_is_noticed_even_when_no_device_changes() {
        let dir = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut config = Config::parse(&format!(
            "[[device]]\nname = \"plc\"\nhost = \"127.0.0.1\"\nport = {port}\n"
        ))
        .unwrap();
        config.settings.event_log = Some(dir.path().join("events.jsonl"));
        let mut session = Session::start(&config, None).await.unwrap();
        session.next().await;
        session.publish();
        assert!(!session.log_failing);

        session.log = Some(EventLog::open("/dev/full".as_ref()).unwrap());
        session.last_saved = Instant::now().checked_sub(ALIVE_EVERY);
        session.publish();
        assert!(session.log_failing);
        assert!(session.notice.unwrap().contains("event log"));
    }
}
