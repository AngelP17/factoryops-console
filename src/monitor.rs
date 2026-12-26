//! Turns check results into device states and events. No I/O and no clock, so every rule is testable.
//!
//! Three rules keep alerts worth reading:
//! 1. One bad check is not an outage. A device is down after `fail_after` failures in a row.
//! 2. A device behind a dead switch is "behind", not down. The switch gets the one alert.
//! 3. If a device fails before its switch has been checked again, the verdict waits for that check.

use std::collections::VecDeque;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::Device;
use crate::probe::{FailureKind, ProbeResult, Warning};

/// Checks kept per device for the latency chart.
pub const HISTORY: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    /// Not enough checks yet.
    Unknown,
    Up,
    /// Answering, but someone should look.
    Warning,
    Down,
    /// Unreachable because the switch or gateway in front of it is down.
    Behind,
}

impl Health {
    pub const ALL: [Health; 5] = [
        Health::Down,
        Health::Warning,
        Health::Behind,
        Health::Unknown,
        Health::Up,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Health::Unknown => "checking",
            Health::Up => "up",
            Health::Warning => "warning",
            Health::Down => "down",
            Health::Behind => "behind",
        }
    }
}

/// One state change. This is also the line format of the event log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// When the change was decided.
    pub at: DateTime<Utc>,
    /// When the new state began. For an outage this is the first failed check.
    pub since: DateTime<Utc>,
    pub device: String,
    pub group: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    pub address: String,
    pub from: Health,
    pub to: Health,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureKind>,
    /// Seconds spent in the previous state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_secs: Option<i64>,
    /// When the last failed check began. Set when a device leaves the down state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failed: Option<DateTime<Utc>>,
    /// True when a person should hear about it.
    pub alert: bool,
}

#[derive(Debug, Clone)]
pub struct DeviceState {
    pub health: Health,
    pub since: Option<DateTime<Utc>>,
    pub reason: String,
    pub detail: Option<String>,
    pub failure: Option<FailureKind>,
    pub latency_ms: Option<u32>,
    pub last_check: Option<DateTime<Utc>>,
    /// Latency per check, oldest first. `None` is a failed check.
    pub history: VecDeque<Option<u32>>,
    pub checks_ok: u64,
    pub checks_failed: u64,
    /// Start of the most recent successful check.
    last_ok: Option<DateTime<Utc>>,
    first_failure: Option<DateTime<Utc>>,
    last_failure: Option<DateTime<Utc>>,
    failures: u32,
    successes: u32,
    warnings: u32,
    warning_code: Option<String>,
}

impl DeviceState {
    fn new() -> Self {
        Self {
            health: Health::Unknown,
            since: None,
            reason: "waiting for the first check".into(),
            detail: None,
            failure: None,
            latency_ms: None,
            last_check: None,
            history: VecDeque::with_capacity(HISTORY),
            checks_ok: 0,
            checks_failed: 0,
            last_ok: None,
            first_failure: None,
            last_failure: None,
            failures: 0,
            successes: 0,
            warnings: 0,
            warning_code: None,
        }
    }

    /// Failed checks in a row that have not become an outage yet.
    pub fn unconfirmed_failures(&self) -> Option<u32> {
        (self.failures > 0 && !matches!(self.health, Health::Down | Health::Behind))
            .then_some(self.failures)
    }
}

/// What the caller should do after a result was applied.
#[derive(Debug, Default)]
pub struct Update {
    pub events: Vec<Event>,
    /// Devices worth checking again right away.
    pub recheck: Vec<usize>,
}

pub struct Monitor {
    pub devices: Arc<Vec<Device>>,
    pub states: Vec<DeviceState>,
    children: Vec<Vec<usize>>,
    fail_after: u32,
    recover_after: u32,
}

impl Monitor {
    pub fn new(devices: Arc<Vec<Device>>, fail_after: u32, recover_after: u32) -> Self {
        let mut children = vec![Vec::new(); devices.len()];
        for (i, device) in devices.iter().enumerate() {
            if let Some(parent) = device.parent {
                children[parent].push(i);
            }
        }
        Self {
            states: devices.iter().map(|_| DeviceState::new()).collect(),
            devices,
            children,
            fail_after,
            recover_after,
        }
    }

    pub fn count(&self, health: Health) -> usize {
        self.states.iter().filter(|s| s.health == health).count()
    }

    /// How many devices are cut off by this one, directly or through another switch.
    pub fn behind(&self, index: usize) -> usize {
        self.children[index]
            .iter()
            .filter(|child| self.states[**child].health == Health::Behind)
            .map(|child| 1 + self.behind(*child))
            .sum()
    }

    /// Devices with no verdict yet, or with failures that still need confirming.
    pub fn unsettled(&self) -> Vec<usize> {
        (0..self.states.len())
            .filter(|i| {
                let state = &self.states[*i];
                state.health == Health::Unknown || state.unconfirmed_failures().is_some()
            })
            .collect()
    }

    /// Record one finished check.
    pub fn apply(
        &mut self,
        index: usize,
        started: DateTime<Utc>,
        finished: DateTime<Utc>,
        result: ProbeResult,
    ) -> Update {
        let mut update = Update::default();
        let state = &mut self.states[index];
        state.last_check = Some(finished);
        let latency = result
            .as_ref()
            .ok()
            .map(|r| r.latency.as_millis().min(u128::from(u32::MAX)) as u32);
        state.latency_ms = latency;
        if state.history.len() == HISTORY {
            state.history.pop_front();
        }
        state.history.push_back(latency);

        match result {
            Ok(reading) => {
                state.checks_ok += 1;
                state.last_ok = Some(started);
                state.first_failure = None;
                state.failures = 0;
                state.failure = None;
                state.successes = state.successes.saturating_add(1);
                state.detail = reading.detail;
                self.succeeded(index, finished, reading.warning, &mut update);
            }
            Err(failure) => {
                state.checks_failed += 1;
                state.first_failure.get_or_insert(started);
                state.last_failure = Some(started);
                state.failures = state.failures.saturating_add(1);
                state.successes = 0;
                state.warnings = 0;
                state.detail = None;
                state.failure = Some(failure.kind);
                state.reason = failure.message;
                self.judge_failure(index, finished, &mut update);
            }
        }

        // This result may settle devices that were waiting to hear about their switch.
        for child in self.children[index].clone() {
            self.judge_failure(child, finished, &mut update);
        }
        update
    }

    fn succeeded(
        &mut self,
        index: usize,
        at: DateTime<Utc>,
        warning: Option<Warning>,
        update: &mut Update,
    ) {
        let state = &mut self.states[index];
        let recovering = matches!(state.health, Health::Down | Health::Behind);
        if recovering && state.successes < self.recover_after {
            return;
        }
        match warning {
            None => {
                state.warnings = 0;
                state.warning_code = None;
                state.reason = state.detail.clone().unwrap_or_else(|| "answering".into());
                self.change(index, Health::Up, at, at, update);
            }
            Some(warning) => {
                state.warnings = state.warnings.saturating_add(1);
                let confirmed = state.health != Health::Up || state.warnings >= self.fail_after;
                if !confirmed {
                    return;
                }
                let new_problem = state.health == Health::Warning
                    && state.warning_code.as_deref() != Some(warning.code.as_str());
                state.warning_code = Some(warning.code);
                state.reason = warning.message;
                if new_problem {
                    let event = self.event(index, Health::Warning, at, at);
                    update.events.push(event);
                } else {
                    self.change(index, Health::Warning, at, at, update);
                }
            }
        }
    }

    fn judge_failure(&mut self, index: usize, at: DateTime<Utc>, update: &mut Update) {
        let state = &self.states[index];
        let Some(first_failure) = state.first_failure else {
            return;
        };
        if state.failures < self.fail_after || state.health == Health::Down {
            return;
        }
        if let Some(parent) = self.devices[index].parent {
            let gate = &self.states[parent];
            if matches!(gate.health, Health::Down | Health::Behind) {
                self.states[index].reason = format!("behind {}", self.devices[parent].name);
                self.change(index, Health::Behind, first_failure, at, update);
                return;
            }
            // Blame the device only if its switch answered after the trouble started.
            if gate.last_ok.is_none_or(|ok| ok < first_failure) {
                update.recheck.push(parent);
                return;
            }
        }
        self.change(index, Health::Down, first_failure, at, update);
    }

    fn change(
        &mut self,
        index: usize,
        to: Health,
        since: DateTime<Utc>,
        at: DateTime<Utc>,
        update: &mut Update,
    ) {
        let from = self.states[index].health;
        if from == to {
            return;
        }
        update.events.push(self.event(index, to, since, at));
        let state = &mut self.states[index];
        state.health = to;
        state.since = Some(since);

        let was_out = matches!(from, Health::Down | Health::Behind);
        let is_out = matches!(to, Health::Down | Health::Behind);
        if was_out && !is_out {
            // Old failures were the switch's fault. Give devices behind it a fresh start.
            for child in self.children[index].clone() {
                let child_state = &mut self.states[child];
                if child_state.health == Health::Behind {
                    child_state.failures = 0;
                    child_state.first_failure = None;
                    update.recheck.push(child);
                }
            }
        }
    }

    fn event(&self, index: usize, to: Health, since: DateTime<Utc>, at: DateTime<Utc>) -> Event {
        let device = &self.devices[index];
        let state = &self.states[index];
        let from = state.health;
        Event {
            at,
            since,
            device: device.name.clone(),
            group: device.group.clone(),
            location: device.location.clone(),
            address: device.address(),
            from,
            to,
            reason: state.reason.clone(),
            failure: state.failure.filter(|_| to == Health::Down),
            previous_secs: state
                .since
                .map(|start| (since - start).num_seconds().max(0)),
            last_failed: state.last_failure.filter(|_| from == Health::Down),
            alert: match to {
                Health::Down | Health::Warning => true,
                Health::Up => matches!(from, Health::Down | Health::Warning),
                Health::Behind | Health::Unknown => false,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, DeviceEntry, Settings};
    use crate::probe::{Failure, Reading};
    use chrono::TimeDelta;
    use std::time::Duration;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000 + seconds, 0).unwrap()
    }

    fn ok() -> ProbeResult {
        Ok(Reading {
            latency: Duration::from_millis(4),
            detail: None,
            warning: None,
        })
    }

    fn warn(code: &str, message: &str) -> ProbeResult {
        Ok(Reading {
            latency: Duration::from_millis(4),
            detail: None,
            warning: Some(Warning {
                code: code.into(),
                message: message.into(),
            }),
        })
    }

    fn bad() -> ProbeResult {
        Err(Failure {
            kind: FailureKind::NoAnswer,
            message: "no answer".into(),
        })
    }

    /// Device 0 is a switch. The rest sit behind it.
    fn plant(behind: usize) -> Monitor {
        let entry = |name: String, depends_on: Option<String>| DeviceEntry {
            name,
            host: "192.0.2.1".into(),
            port: Some(1),
            depends_on,
            ..Default::default()
        };
        let mut entries = vec![entry("switch".into(), None)];
        entries.extend((0..behind).map(|i| entry(format!("d{i}"), Some("switch".into()))));
        let config = Config::resolve(Settings::default(), entries).unwrap();
        Monitor::new(Arc::new(config.devices), 2, 1)
    }

    fn feed(m: &mut Monitor, device: usize, second: i64, result: ProbeResult) -> Vec<Event> {
        m.apply(device, at(second), at(second), result).events
    }

    fn alerts(events: &[Event]) -> Vec<(&str, Health)> {
        events
            .iter()
            .filter(|e| e.alert)
            .map(|e| (e.device.as_str(), e.to))
            .collect()
    }

    #[test]
    fn one_missed_check_is_not_an_outage() {
        let mut m = plant(0);
        feed(&mut m, 0, 0, ok());
        assert!(feed(&mut m, 0, 10, bad()).is_empty());
        assert_eq!(m.states[0].unconfirmed_failures(), Some(1));
        assert!(feed(&mut m, 0, 20, ok()).is_empty());
        assert_eq!(m.states[0].health, Health::Up);
    }

    #[test]
    fn an_outage_starts_at_the_first_failed_check() {
        let mut m = plant(0);
        feed(&mut m, 0, 0, ok());
        feed(&mut m, 0, 10, bad());
        let down = feed(&mut m, 0, 20, bad());
        assert_eq!(alerts(&down), [("switch", Health::Down)]);
        assert_eq!(down[0].since, at(10));
        assert_eq!(down[0].failure, Some(FailureKind::NoAnswer));
        let up = feed(&mut m, 0, 100, ok());
        assert_eq!(alerts(&up), [("switch", Health::Up)]);
        assert_eq!(up[0].previous_secs, Some(90));
        assert_eq!(up[0].last_failed, Some(at(20)));
    }

    #[test]
    fn a_dead_switch_raises_one_alert_for_everything_behind_it() {
        let mut m = plant(12);
        for i in 0..=12 {
            feed(&mut m, i, 0, ok());
        }
        let mut events = Vec::new();
        // The devices notice first. The switch is checked last in every round.
        for round in 1..=3 {
            for i in (0..=12).rev() {
                events.extend(feed(&mut m, i, round * 10, bad()));
            }
        }
        assert_eq!(alerts(&events), [("switch", Health::Down)]);
        assert_eq!(m.count(Health::Behind), 12);
        assert_eq!(m.states[3].reason, "behind switch");
    }

    #[test]
    fn a_device_verdict_waits_for_a_newer_check_of_its_switch() {
        let mut m = plant(1);
        feed(&mut m, 0, 0, ok());
        feed(&mut m, 1, 0, ok());
        feed(&mut m, 1, 10, bad());
        let held = m.apply(1, at(20), at(20), bad());
        assert!(held.events.is_empty());
        assert_eq!(held.recheck, [0]);
        // The switch is fine, so the device itself is down, since its first failure.
        let events = feed(&mut m, 0, 21, ok());
        assert_eq!(alerts(&events), [("d0", Health::Down)]);
        assert_eq!(events[0].since, at(10));
    }

    #[test]
    fn a_switch_recovery_does_not_blame_devices_that_are_still_booting() {
        let mut m = plant(1);
        for t in [10, 20] {
            feed(&mut m, 0, t, bad());
            feed(&mut m, 1, t, bad());
        }
        assert_eq!(m.states[1].health, Health::Behind);
        let back = m.apply(0, at(30), at(30), ok());
        assert_eq!(alerts(&back.events), [("switch", Health::Up)]);
        assert!(back.recheck.contains(&1));
        assert!(feed(&mut m, 1, 31, bad()).is_empty());
        assert!(alerts(&feed(&mut m, 1, 40, ok())).is_empty());
        assert_eq!(m.states[1].health, Health::Up);
    }

    #[test]
    fn a_device_that_stays_dead_after_its_switch_returns_is_reported() {
        let mut m = plant(1);
        for t in [10, 20] {
            feed(&mut m, 0, t, bad());
            feed(&mut m, 1, t, bad());
        }
        feed(&mut m, 0, 30, ok());
        feed(&mut m, 1, 31, bad());
        feed(&mut m, 1, 41, bad());
        let events = feed(&mut m, 0, 42, ok());
        assert_eq!(alerts(&events), [("d0", Health::Down)]);
    }

    #[test]
    fn a_device_already_down_is_not_hidden_when_its_switch_dies() {
        let mut m = plant(1);
        feed(&mut m, 1, 10, bad());
        feed(&mut m, 1, 20, bad());
        feed(&mut m, 0, 21, ok());
        assert_eq!(m.states[1].health, Health::Down);
        feed(&mut m, 0, 30, bad());
        feed(&mut m, 0, 40, bad());
        feed(&mut m, 1, 41, bad());
        assert_eq!(m.states[1].health, Health::Down);
    }

    #[test]
    fn a_changing_number_does_not_repeat_a_warning_but_a_new_problem_does() {
        let mut m = plant(0);
        let first = feed(&mut m, 0, 0, warn("Oven high", "Oven high: 210 C"));
        assert_eq!(alerts(&first), [("switch", Health::Warning)]);
        assert!(feed(&mut m, 0, 10, warn("Oven high", "Oven high: 212 C")).is_empty());
        assert_eq!(m.states[0].reason, "Oven high: 212 C");
        let other = feed(&mut m, 0, 20, warn("slow", "slow: 900 ms"));
        assert_eq!(alerts(&other), [("switch", Health::Warning)]);
    }

    #[test]
    fn a_single_slow_check_does_not_raise_a_warning() {
        let mut m = plant(0);
        feed(&mut m, 0, 0, ok());
        assert!(feed(&mut m, 0, 10, warn("slow", "slow: 900 ms")).is_empty());
        assert!(feed(&mut m, 0, 20, ok()).is_empty());
        feed(&mut m, 0, 30, warn("slow", "slow: 900 ms"));
        let events = feed(&mut m, 0, 40, warn("slow", "slow: 950 ms"));
        assert_eq!(alerts(&events), [("switch", Health::Warning)]);
    }

    #[test]
    fn recovery_can_require_several_good_checks() {
        let mut m = plant(0);
        m.recover_after = 2;
        feed(&mut m, 0, 0, bad());
        feed(&mut m, 0, 10, bad());
        assert!(feed(&mut m, 0, 20, ok()).is_empty());
        assert_eq!(alerts(&feed(&mut m, 0, 30, ok())), [("switch", Health::Up)]);
    }

    #[test]
    fn history_stays_bounded() {
        let mut m = plant(0);
        for i in 0..5_000 {
            let start = at(0) + TimeDelta::seconds(i);
            m.apply(0, start, start, if i % 7 == 0 { bad() } else { ok() });
        }
        assert_eq!(m.states[0].history.len(), HISTORY);
        assert_eq!(m.states[0].checks_ok + m.states[0].checks_failed, 5_000);
    }
}
