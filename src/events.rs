//! The event log (JSON lines) and the shift report built from it.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write as _};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Local, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use crate::monitor::{Event, Health};

/// How often a run that is still checking says so in the log.
pub const ALIVE_EVERY: Duration = Duration::from_secs(5 * 60);
/// A run that wrote nothing for longer than this was not watching.
const LONGEST_SILENCE: TimeDelta = TimeDelta::minutes(11);
/// A silence begins at most `ALIVE_EVERY` after the last line before it, and is longer than
/// that. So a check that began later than this after that line began after the silence.
const SILENT_AFTER: TimeDelta = TimeDelta::seconds(330);

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Record {
    Started {
        at: DateTime<Utc>,
        devices: usize,
    },
    Stopped {
        at: DateTime<Utc>,
    },
    /// Checks are finishing and results can be saved.
    Alive {
        at: DateTime<Utc>,
    },
    Change(Event),
}

pub struct EventLog {
    file: File,
}

impl EventLog {
    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("cannot write event log {}", path.display()))?;
        Ok(Self { file })
    }

    pub fn write(&mut self, record: &Record) -> Result<()> {
        // One write call per line, so a crash can only ever damage the last line.
        let mut line = serde_json::to_string(record)?;
        line.push('\n');
        self.file
            .write_all(line.as_bytes())
            .context("cannot write to the event log")
    }
}

/// Returns the readable records and how many lines were damaged.
pub fn read_log(path: &Path) -> Result<(Vec<Record>, usize)> {
    let file =
        File::open(path).with_context(|| format!("cannot read event log {}", path.display()))?;
    let (mut records, mut damaged) = (Vec::new(), 0);
    for line in BufReader::new(file).split(b'\n') {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice(&line) {
            Ok(record) => records.push(record),
            Err(_) => damaged += 1,
        }
    }
    Ok((records, damaged))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Outage {
    pub device: String,
    pub group: String,
    pub reason: String,
    pub start: DateTime<Utc>,
    /// Missing while the outage is still open.
    pub end: Option<DateTime<Utc>>,
    /// Monitoring stopped before the device came back, so the real end is unknown.
    pub end_unknown: bool,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub watched_secs: i64,
    pub outages: Vec<Outage>,
    pub warnings: Vec<Event>,
    pub damaged_lines: usize,
}

impl Report {
    pub fn build(
        records: Vec<Record>,
        damaged: usize,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Self {
        let mut open: BTreeMap<String, Outage> = BTreeMap::new();
        let mut outages = Vec::new();
        let mut warnings = Vec::new();
        let mut watched = TimeDelta::zero();
        let mut session: Option<DateTime<Utc>> = None;
        let mut last_seen = from;
        // Older logs have no "alive" lines, so silence inside a run means nothing there.
        let mut says_alive = false;
        // Devices last seen down before a silence, with the last line before it. No check has
        // confirmed them since.
        let mut unconfirmed = BTreeMap::new();

        let mut close_session = |start: Option<DateTime<Utc>>, end: DateTime<Utc>| {
            if let Some(start) = start {
                watched += (end.min(to) - start.max(from)).max(TimeDelta::zero());
            }
        };
        for record in records {
            let at = match &record {
                Record::Started { at, .. } | Record::Stopped { at } | Record::Alive { at } => *at,
                Record::Change(event) => event.at,
            };
            if at > to {
                break;
            }
            let silent = says_alive && at - last_seen > LONGEST_SILENCE;
            if silent && session.is_some() {
                close_session(session.replace(at), last_seen);
                // Nobody saw what happened in between. A device that is still down when checks
                // resume starts a new outage there.
                let mut still_down = open.clone();
                abandon(&mut open, &mut outages, last_seen);
                match &record {
                    Record::Alive { .. } => {}
                    Record::Change(event) => {
                        still_down.remove(&event.device);
                    }
                    Record::Started { .. } | Record::Stopped { .. } => still_down.clear(),
                }
                for outage in still_down.values_mut() {
                    outage.start = at;
                }
                unconfirmed = still_down.keys().map(|d| (d.clone(), last_seen)).collect();
                open = still_down;
            }
            match record {
                Record::Started { at, .. } => {
                    // No "stopped" line means the last run ended abruptly.
                    close_session(session.take(), last_seen);
                    abandon(&mut open, &mut outages, last_seen);
                    session = Some(at);
                    says_alive = false;
                }
                Record::Stopped { at } => {
                    close_session(session.take(), at);
                    abandon(&mut open, &mut outages, at);
                }
                Record::Alive { .. } => says_alive = true,
                Record::Change(event) => {
                    let unconfirmed = unconfirmed.remove(&event.device);
                    if event.to == Health::Down {
                        open.insert(
                            event.device.clone(),
                            Outage {
                                device: event.device,
                                group: event.group,
                                reason: event.reason,
                                // A check that was running when the log went silent began
                                // before it, and nobody was watching until checks resumed.
                                start: session.map_or(event.since, |from| event.since.max(from)),
                                end: None,
                                end_unknown: false,
                            },
                        );
                    } else {
                        if let Some(mut outage) = open.remove(&event.device) {
                            // Without a failed check since the silence, nobody ever saw it
                            // down again. Older logs do not say when the last one was.
                            let seen_down = match (unconfirmed, event.last_failed) {
                                (None, _) => true,
                                (Some(before), Some(failed)) => failed > before + SILENT_AFTER,
                                (Some(_), None) => event.since > outage.start,
                            };
                            if seen_down {
                                outage.end = Some(event.since.max(outage.start));
                                outages.push(outage);
                            }
                        }
                        if event.to == Health::Warning && event.at >= from {
                            warnings.push(event);
                        }
                    }
                }
            }
            last_seen = at;
        }
        if to - last_seen > LONGEST_SILENCE {
            // Killed, or cut off by a power failure, and never started again.
            close_session(session, last_seen);
            abandon(&mut open, &mut outages, last_seen);
        } else {
            close_session(session, to);
        }
        outages.extend(open.into_values());
        outages.retain(|o| o.end.is_none_or(|end| end > from));
        outages.sort_by_key(|o| o.start);
        Self {
            from,
            to,
            watched_secs: watched.num_seconds(),
            outages,
            warnings,
            damaged_lines: damaged,
        }
    }

    /// Plain Markdown, ready to paste into a shift log, ticket or chat.
    pub fn markdown(&self) -> String {
        let time = |t: DateTime<Utc>| t.with_timezone(&Local).format("%b %d %H:%M").to_string();
        let mut out = String::new();
        let _ = writeln!(out, "# Shift report\n");
        let _ = writeln!(out, "{} to {}", time(self.from), time(self.to));
        let _ = writeln!(
            out,
            "Monitoring ran for {} of {}.\n",
            duration(self.watched_secs),
            duration((self.to - self.from).num_seconds())
        );

        let still_down: Vec<_> = self.outages.iter().filter(|o| o.end.is_none()).collect();
        if !still_down.is_empty() {
            let _ = writeln!(out, "## Still down\n");
            for o in still_down {
                let _ = writeln!(
                    out,
                    "- **{}** ({}): {}, since {}",
                    cell(&o.device),
                    cell(&o.group),
                    cell(&o.reason),
                    time(o.start)
                );
            }
            out.push('\n');
        }

        let _ = writeln!(out, "## Outages\n");
        if self.outages.is_empty() {
            let _ = writeln!(out, "None recorded.\n");
        } else {
            let mut by_device: BTreeMap<&str, Vec<&Outage>> = BTreeMap::new();
            for outage in &self.outages {
                by_device.entry(&outage.device).or_default().push(outage);
            }
            let mut rows: Vec<_> = by_device
                .into_iter()
                .map(|(device, list)| {
                    let lengths: Vec<i64> =
                        list.iter().map(|o| self.seconds_in_period(o)).collect();
                    let total: i64 = lengths.iter().sum();
                    let longest = lengths.into_iter().max().unwrap_or(0);
                    let uncertain = list.iter().any(|o| o.end_unknown);
                    (device, list, total, longest, uncertain)
                })
                .collect();
            rows.sort_by_key(|row| std::cmp::Reverse(row.2));
            let _ = writeln!(
                out,
                "| Device | Group | Outages | Time down | Longest | Last cause |"
            );
            let _ = writeln!(out, "|---|---|---|---|---|---|");
            for (device, list, total, longest, uncertain) in &rows {
                let last = list[list.len() - 1];
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {}{} | {} | {} |",
                    cell(device),
                    cell(&last.group),
                    list.len(),
                    if *uncertain { "at least " } else { "" },
                    duration(*total),
                    duration(*longest),
                    cell(&last.reason)
                );
            }
            out.push('\n');
        }

        if !self.warnings.is_empty() {
            let _ = writeln!(out, "## Warnings\n");
            for event in &self.warnings {
                let _ = writeln!(
                    out,
                    "- {} **{}**: {}",
                    time(event.at),
                    cell(&event.device),
                    cell(&event.reason)
                );
            }
            out.push('\n');
        }
        if self.damaged_lines > 0 {
            let _ = writeln!(out, "Skipped {} damaged log lines.", self.damaged_lines);
        }
        out
    }

    fn seconds_in_period(&self, outage: &Outage) -> i64 {
        let end = outage.end.unwrap_or(self.to);
        (end - outage.start.max(self.from)).num_seconds().max(0)
    }
}

/// Close open outages whose real end nobody saw.
fn abandon(open: &mut BTreeMap<String, Outage>, done: &mut Vec<Outage>, at: DateTime<Utc>) {
    for (_, mut outage) in std::mem::take(open) {
        outage.end = Some(at.max(outage.start));
        outage.end_unknown = true;
        done.push(outage);
    }
}

fn cell(text: &str) -> String {
    text.replace('|', "\\|")
}

/// "45s", "12m 5s", "3h 20m", "2d 4h"
pub fn duration(seconds: i64) -> String {
    let s = seconds.max(0);
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m {}s", s / 60, s % 60),
        3600..=86_399 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d {}h", s / 86_400, s % 86_400 / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000 + minute * 60, 0).unwrap()
    }

    fn change(minute: i64, device: &str, from: Health, to: Health, reason: &str) -> Record {
        Record::Change(Event {
            at: at(minute),
            since: at(minute),
            device: device.into(),
            group: "Line 1".into(),
            location: None,
            address: "192.0.2.1:1".into(),
            from,
            to,
            reason: reason.into(),
            failure: None,
            previous_secs: None,
            last_failed: None,
            alert: true,
        })
    }

    #[test]
    fn sums_outages_and_lists_what_is_still_down() {
        let records = vec![
            Record::Started {
                at: at(0),
                devices: 2,
            },
            change(10, "printer", Health::Up, Health::Down, "no answer"),
            change(15, "printer", Health::Down, Health::Up, "ready"),
            change(
                20,
                "printer",
                Health::Up,
                Health::Down,
                "connection refused",
            ),
            change(
                22,
                "printer",
                Health::Down,
                Health::Warning,
                "out of labels",
            ),
            change(50, "scale", Health::Up, Health::Down, "no answer"),
        ];
        let report = Report::build(records, 0, at(0), at(60));
        assert_eq!(report.watched_secs, 3600);
        assert_eq!(report.outages.len(), 3);
        let text = report.markdown();
        assert!(
            text.contains("| printer | Line 1 | 2 | 7m 0s | 5m 0s | connection refused |"),
            "{text}"
        );
        assert!(
            text.contains("- **scale** (Line 1): no answer, since"),
            "{text}"
        );
        assert!(text.contains("**printer**: out of labels"), "{text}");
    }

    #[test]
    fn does_not_invent_an_end_time_when_monitoring_stopped() {
        let records = vec![
            Record::Started {
                at: at(0),
                devices: 1,
            },
            change(10, "plc", Health::Up, Health::Down, "no answer"),
            Record::Stopped { at: at(12) },
        ];
        let report = Report::build(records, 0, at(0), at(60));
        assert!(report.outages[0].end_unknown);
        assert_eq!(report.watched_secs, 12 * 60);
        assert!(report.markdown().contains("at least 2m 0s"));
    }

    #[test]
    fn a_crash_does_not_count_as_watched_time() {
        let records = vec![
            Record::Started {
                at: at(0),
                devices: 1,
            },
            change(10, "plc", Health::Unknown, Health::Up, "answering"),
            Record::Started {
                at: at(40),
                devices: 1,
            },
            Record::Alive { at: at(50) },
        ];
        let report = Report::build(records, 0, at(0), at(60));
        assert_eq!(report.watched_secs, 30 * 60);
    }

    #[test]
    fn a_killed_monitor_does_not_count_as_watching() {
        let killed = || {
            vec![
                Record::Started {
                    at: at(0),
                    devices: 2,
                },
                Record::Alive { at: at(0) },
                change(1, "plc", Health::Unknown, Health::Up, "answering"),
                change(4, "scale", Health::Up, Health::Down, "no answer"),
                Record::Alive { at: at(5) },
            ]
        };
        let report = Report::build(killed(), 0, at(0), at(720));
        assert_eq!(report.watched_secs, 5 * 60);
        assert!(report.outages[0].end_unknown);
        // Moments after the last sign of life it still counts as running.
        let report = Report::build(killed(), 0, at(0), at(10));
        assert_eq!(report.watched_secs, 10 * 60);
        assert!(!report.outages[0].end_unknown);
    }

    #[test]
    fn a_long_silence_in_the_middle_does_not_count_either() {
        let mut records = vec![Record::Started {
            at: at(0),
            devices: 1,
        }];
        // The computer slept from minute 10 to minute 70.
        records.extend([0, 5, 10, 70, 75].map(|minute| Record::Alive { at: at(minute) }));
        let report = Report::build(records, 0, at(0), at(80));
        assert_eq!(report.watched_secs, 20 * 60);
    }

    #[test]
    fn an_outage_is_not_counted_while_nobody_was_watching() {
        let records = |after: Vec<Record>| {
            let mut records = vec![
                Record::Started {
                    at: at(0),
                    devices: 1,
                },
                Record::Alive { at: at(0) },
                change(2, "plc", Health::Up, Health::Down, "no answer"),
                Record::Alive { at: at(5) },
            ];
            records.extend(after);
            records
        };
        // Slept from minute 5 to minute 65, and the device was still down afterwards.
        let after = vec![Record::Alive { at: at(65) }];
        let report = Report::build(records(after), 0, at(0), at(70));
        assert!(report.outages[0].end_unknown);
        assert_eq!(report.outages[1].end, None);
        let text = report.markdown();
        assert!(text.contains("| 2 | at least 8m 0s | 5m 0s |"), "{text}");
        // The same sleep, but the device was back when checks resumed.
        let after = vec![change(65, "plc", Health::Down, Health::Up, "answering")];
        let report = Report::build(records(after), 0, at(0), at(70));
        assert_eq!(report.outages.len(), 1);
        assert_eq!(report.outages[0].end, Some(at(5)));
        // The monitor was started again instead. That adds no outage of its own.
        let after = vec![Record::Started {
            at: at(65),
            devices: 1,
        }];
        let report = Report::build(records(after), 0, at(0), at(70));
        assert_eq!(report.outages.len(), 1);
    }

    #[test]
    fn devices_that_came_back_during_a_silence_add_no_second_outage() {
        // Both were down when the computer went to sleep. The scale answers two seconds after
        // the plc, and the monitor writes that moment as both `at` and `since`.
        let records = |scale_failed| {
            let mut second = change(65, "scale", Health::Down, Health::Up, "answering");
            if let Record::Change(event) = &mut second {
                event.at += TimeDelta::seconds(2);
                event.since = event.at;
                event.last_failed = Some(scale_failed);
            }
            vec![
                Record::Started {
                    at: at(0),
                    devices: 2,
                },
                Record::Alive { at: at(0) },
                change(2, "plc", Health::Up, Health::Down, "no answer"),
                change(2, "scale", Health::Up, Health::Down, "no answer"),
                Record::Alive { at: at(5) },
                change(65, "plc", Health::Down, Health::Up, "answering"),
                second,
            ]
        };
        // Its last failed check began just before the sleep: nobody saw it down afterwards.
        let report = Report::build(records(at(9)), 0, at(0), at(70));
        assert_eq!(report.outages.len(), 2, "{:#?}", report.outages);
        assert!(report.outages.iter().all(|outage| outage.end_unknown));
        // It failed a check after the wake-up first, so that is a second outage.
        let report = Report::build(records(at(65)), 0, at(0), at(70));
        assert_eq!(report.outages.len(), 3, "{:#?}", report.outages);
        assert!(!report.outages[2].end_unknown);
    }

    #[test]
    fn a_slow_failed_check_after_a_silence_still_counts() {
        // The first check after the wake-up began at minute 65 and took ten minutes to fail.
        let mut back = change(80, "plc", Health::Down, Health::Up, "answering");
        if let Record::Change(event) = &mut back {
            event.last_failed = Some(at(65));
        }
        let records = vec![
            Record::Started {
                at: at(0),
                devices: 1,
            },
            Record::Alive { at: at(0) },
            change(2, "plc", Health::Up, Health::Down, "no answer"),
            Record::Alive { at: at(5) },
            Record::Alive { at: at(75) },
            back,
        ];
        let report = Report::build(records, 0, at(0), at(90));
        assert_eq!(report.outages.len(), 2, "{:#?}", report.outages);
        assert_eq!(report.outages[1].end, Some(at(80)));
    }

    #[test]
    fn a_check_caught_by_a_long_silence_does_not_reach_back_into_it() {
        // The first failed check began at minute 5 and ended after the computer woke up.
        let mut down = change(66, "plc", Health::Up, Health::Down, "no answer");
        if let Record::Change(event) = &mut down {
            event.since = at(5);
        }
        for resumed in [None, Some(Record::Alive { at: at(65) })] {
            let expected = if resumed.is_some() { 65 } else { 66 };
            let mut records = vec![
                Record::Started {
                    at: at(0),
                    devices: 1,
                },
                Record::Alive { at: at(5) },
            ];
            records.extend(resumed);
            if let Record::Change(event) = &down {
                records.push(Record::Change(event.clone()));
            }
            let report = Report::build(records, 0, at(0), at(70));
            assert_eq!(report.outages[0].start, at(expected));
        }
    }

    #[test]
    fn only_counts_the_part_of_an_outage_inside_the_period() {
        let records = vec![
            Record::Started {
                at: at(0),
                devices: 1,
            },
            change(10, "plc", Health::Up, Health::Down, "no answer"),
            change(40, "plc", Health::Down, Health::Up, "answering"),
        ];
        let text = Report::build(records, 0, at(30), at(60)).markdown();
        assert!(text.contains("| 10m 0s |"), "{text}");
    }

    #[test]
    fn survives_a_line_cut_short_by_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut log = EventLog::open(&path).unwrap();
        log.write(&Record::Started {
            at: at(0),
            devices: 1,
        })
        .unwrap();
        log.write(&change(1, "plc", Health::Up, Health::Down, "no answer"))
            .unwrap();
        log.file.write_all(b"{\"type\":\"chan\xff").unwrap();
        let (records, damaged) = read_log(&path).unwrap();
        assert_eq!((records.len(), damaged), (2, 1));
    }
}
