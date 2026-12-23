//! Schedules checks. Each device has its own task, so a hung device only delays itself.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio::task::JoinSet;

use crate::config::{Config, Device};
use crate::monitor::{Event, Monitor};
use crate::probe::{self, ProbeResult};

pub struct CheckResult {
    pub index: usize,
    pub started: DateTime<Utc>,
    pub finished: DateTime<Utc>,
    pub result: ProbeResult,
}

/// Running checks. Dropping this stops all of them.
pub struct Engine {
    pub results: mpsc::Receiver<CheckResult>,
    wake: Vec<Arc<Notify>>,
    _tasks: JoinSet<()>,
}

impl Engine {
    pub fn start(devices: Arc<Vec<Device>>, max_concurrent: usize) -> Self {
        let (sender, results) = mpsc::channel(256);
        let slots = Arc::new(Semaphore::new(max_concurrent));
        let mut tasks = JoinSet::new();
        let mut wake = Vec::with_capacity(devices.len());
        for index in 0..devices.len() {
            let notify = Arc::new(Notify::new());
            wake.push(notify.clone());
            tasks.spawn(watch_device(
                devices.clone(),
                index,
                slots.clone(),
                notify,
                sender.clone(),
            ));
        }
        Self {
            results,
            wake,
            _tasks: tasks,
        }
    }

    /// Check a device now instead of waiting for its interval.
    pub fn check_now(&self, index: usize) {
        if let Some(notify) = self.wake.get(index) {
            notify.notify_one();
        }
    }

    pub fn check_all(&self) {
        self.wake.iter().for_each(|n| n.notify_one());
    }
}

async fn watch_device(
    devices: Arc<Vec<Device>>,
    index: usize,
    slots: Arc<Semaphore>,
    wake: Arc<Notify>,
    sender: mpsc::Sender<CheckResult>,
) {
    let device = &devices[index];
    // Spread the first round over up to a second, and each interval by a few percent, so
    // hundreds of devices do not get hit in the same instant.
    let spread = (index as u64 * 37) % 100;
    let first = device.interval.min(Duration::from_secs(1)) * spread as u32 / 100;
    tokio::time::sleep(first).await;
    let interval = device.interval + device.interval * spread as u32 / 2000;
    loop {
        let result = run_check(device, index, &slots).await;
        if sender.send(result).await.is_err() {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = wake.notified() => {}
        }
    }
}

async fn run_check(device: &Device, index: usize, slots: &Semaphore) -> CheckResult {
    let _slot = slots.acquire().await.expect("semaphore is never closed");
    let started = Utc::now();
    let result = probe::check(device).await;
    CheckResult {
        index,
        started,
        finished: Utc::now(),
        result,
    }
}

/// Check everything once, repeating only what needs confirming. Used by `factoryops check`.
pub async fn check_once(config: &Config) -> (Monitor, Vec<Event>) {
    let devices = Arc::new(config.devices.clone());
    let slots = Arc::new(Semaphore::new(config.settings.max_concurrent));
    let mut monitor = Monitor::new(devices.clone(), config.settings.fail_after, 1);
    let mut events = Vec::new();
    let mut due: Vec<usize> = (0..devices.len()).collect();
    // Confirming a failure takes `fail_after` rounds. A chain of switches can add a few more.
    for round in 0..config.settings.fail_after + 4 {
        if round > 0 {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let mut checks = JoinSet::new();
        for index in due {
            let (devices, slots) = (devices.clone(), slots.clone());
            checks.spawn(async move { run_check(&devices[index], index, &slots).await });
        }
        let mut again = Vec::new();
        while let Some(Ok(done)) = checks.join_next().await {
            let update = monitor.apply(done.index, done.started, done.finished, done.result);
            events.extend(update.events);
            again.extend(update.recheck);
        }
        due = monitor.unsettled();
        if due.is_empty() {
            break;
        }
        due.extend(again);
        due.sort_unstable();
        due.dedup();
    }
    (monitor, events)
}
