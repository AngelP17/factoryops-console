//! Device list loading and validation. Every problem is reported at once.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeKind {
    /// Open a TCP connection, then close it. Sends no data.
    #[default]
    Tcp,
    /// Send one HTTP GET and read the status line.
    Http,
    /// Send the ZPL `~HS` status query to a label printer.
    Printer,
    /// Read one Modbus TCP register. Never writes.
    Modbus,
}

impl ProbeKind {
    pub fn default_port(self) -> Option<u16> {
        match self {
            ProbeKind::Tcp => None,
            ProbeKind::Http => Some(80),
            ProbeKind::Printer => Some(9100),
            ProbeKind::Modbus => Some(502),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ProbeKind::Tcp => "tcp",
            ProbeKind::Http => "http",
            ProbeKind::Printer => "printer",
            ProbeKind::Modbus => "modbus",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModbusTable {
    #[default]
    Holding,
    Input,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModbusRead {
    /// Zero-based protocol address. Register 40001 in many manuals is address 0 here.
    pub register: u16,
    #[serde(default)]
    pub table: ModbusTable,
    #[serde(default = "one")]
    pub unit: u8,
    #[serde(default)]
    pub signed: bool,
    #[serde(default = "one_f")]
    pub scale: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

fn one() -> u8 {
    1
}

fn one_f() -> f64 {
    1.0
}

/// One `[[device]]` entry exactly as written in the file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceEntry {
    pub name: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default)]
    pub probe: ProbeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Where to walk to: "Line 2, panel 4".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Name of the switch or gateway this device sits behind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_ms: Option<u64>,
    /// HTTP only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modbus: Option<ModbusRead>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub interval_secs: u64,
    pub timeout_ms: u64,
    pub slow_ms: u64,
    /// Failed checks in a row before a device is called down.
    pub fail_after: u32,
    /// Good checks in a row before a down device is called up again.
    pub recover_after: u32,
    /// Most checks in flight at the same time.
    pub max_concurrent: usize,
    /// Append state changes here as JSON lines. Relative to the config file.
    pub event_log: Option<PathBuf>,
    /// Program and arguments to run on each alert. The event arrives on stdin as JSON.
    pub on_change: Vec<String>,
    /// Program to run while checks are still happening, so something outside this computer
    /// can raise the alarm when they stop.
    pub heartbeat: Vec<String>,
    pub heartbeat_secs: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            interval_secs: 10,
            // Windows retries a refused connection for about two seconds before saying so.
            timeout_ms: if cfg!(windows) { 4000 } else { 2000 },
            slow_ms: 500,
            fail_after: 2,
            recover_after: 1,
            max_concurrent: 32,
            event_log: None,
            on_change: Vec::new(),
            heartbeat: Vec::new(),
            heartbeat_secs: 60,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    monitor: Settings,
    #[serde(default, rename = "device")]
    devices: Vec<DeviceEntry>,
}

/// A device with every default filled in and its parent resolved to an index.
#[derive(Debug, Clone)]
pub struct Device {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub probe: ProbeKind,
    pub group: String,
    pub location: Option<String>,
    pub parent: Option<usize>,
    pub interval: Duration,
    pub timeout: Duration,
    pub slow: Duration,
    pub path: String,
    pub modbus: Option<ModbusRead>,
}

impl Device {
    pub fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub settings: Settings,
    pub devices: Vec<Device>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| {
            format!(
                "cannot read {}. Start from examples/devices.toml, or run `factoryops demo`",
                path.display()
            )
        })?;
        let mut config =
            Self::parse(&text).with_context(|| format!("problem in {}", path.display()))?;
        if let (Some(log), Some(dir)) = (&config.settings.event_log, path.parent()) {
            config.settings.event_log = Some(dir.join(log));
        }
        Ok(config)
    }

    pub fn parse(text: &str) -> Result<Self> {
        let file: File = toml::from_str(text)?;
        Self::resolve(file.monitor, file.devices)
    }

    pub fn resolve(settings: Settings, entries: Vec<DeviceEntry>) -> Result<Self> {
        let mut problems = Vec::new();
        for (field, value) in [
            ("interval_secs", settings.interval_secs),
            ("timeout_ms", settings.timeout_ms),
            ("fail_after", settings.fail_after.into()),
            ("recover_after", settings.recover_after.into()),
            ("max_concurrent", settings.max_concurrent as u64),
            ("heartbeat_secs", settings.heartbeat_secs),
        ] {
            if value == 0 {
                problems.push(format!("[monitor] {field} must be at least 1"));
            }
        }
        if entries.is_empty() {
            problems.push("no [[device]] entries found".into());
        }

        let mut index = HashMap::new();
        for (i, entry) in entries.iter().enumerate() {
            if index.insert(entry.name.as_str(), i).is_some() {
                problems.push(format!("device name \"{}\" is used twice", entry.name));
            }
        }

        let mut devices = Vec::with_capacity(entries.len());
        for entry in &entries {
            let name = &entry.name;
            let mut problem = |text: String| problems.push(format!("device \"{name}\": {text}"));

            for (field, value) in [
                ("name", Some(&entry.name)),
                ("host", Some(&entry.host)),
                ("group", entry.group.as_ref()),
                ("location", entry.location.as_ref()),
                ("path", entry.path.as_ref()),
                (
                    "modbus label",
                    entry.modbus.as_ref().and_then(|m| m.label.as_ref()),
                ),
                (
                    "modbus units",
                    entry.modbus.as_ref().and_then(|m| m.units.as_ref()),
                ),
            ] {
                if value.is_some_and(|v| v.trim().is_empty() || v.chars().any(char::is_control)) {
                    problem(format!("{field} is empty or has control characters"));
                }
            }
            if entry.host.contains(['/', ' ']) {
                problem("host must be a name or IP address, without http:// or a path".into());
            }

            let port = entry.port.or(entry.probe.default_port()).unwrap_or(0);
            if port == 0 {
                problem("port is required for a tcp probe".into());
            }
            let interval = entry.interval_secs.unwrap_or(settings.interval_secs);
            let timeout = entry.timeout_ms.unwrap_or(settings.timeout_ms);
            if entry.interval_secs == Some(0) || entry.timeout_ms == Some(0) {
                problem("interval_secs and timeout_ms must be at least 1".into());
            } else if timeout > interval.saturating_mul(1000) {
                problem(format!(
                    "timeout_ms ({timeout}) is longer than the {interval}s interval"
                ));
            }

            match (entry.probe, &entry.modbus) {
                (ProbeKind::Modbus, None) => {
                    problem("a modbus probe needs modbus = { register = ... }".into())
                }
                (ProbeKind::Modbus, Some(m)) => {
                    if !m.scale.is_finite() || m.scale == 0.0 {
                        problem("modbus scale must be a number other than 0".into());
                    }
                    if [m.min, m.max].iter().flatten().any(|v| !v.is_finite()) {
                        problem("modbus min and max must be ordinary numbers".into());
                    }
                    if let (Some(min), Some(max)) = (m.min, m.max) {
                        if min > max {
                            problem("modbus min is higher than max".into());
                        }
                    }
                }
                (_, Some(_)) => problem("modbus settings need probe = \"modbus\"".into()),
                _ => {}
            }
            if entry.path.is_some() && entry.probe != ProbeKind::Http {
                problem("path needs probe = \"http\"".into());
            }
            let path = entry.path.clone().unwrap_or_else(|| "/".into());
            if !path.starts_with('/') || path.contains(' ') {
                problem("path must start with / and have no spaces".into());
            }

            let parent = entry.depends_on.as_deref().and_then(|p| {
                let found = index.get(p).copied();
                if found.is_none() {
                    problem(format!("depends_on \"{p}\" is not in the device list"));
                }
                found
            });

            devices.push(Device {
                name: entry.name.clone(),
                host: entry.host.clone(),
                port,
                probe: entry.probe,
                group: entry.group.clone().unwrap_or_else(|| "Ungrouped".into()),
                location: entry.location.clone(),
                parent,
                interval: Duration::from_secs(interval),
                timeout: Duration::from_millis(timeout),
                slow: Duration::from_millis(entry.slow_ms.unwrap_or(settings.slow_ms)),
                path,
                modbus: entry.modbus.clone(),
            });
        }

        for start in 0..devices.len() {
            let mut seen = HashSet::from([start]);
            let mut next = devices[start].parent;
            while let Some(i) = next {
                if i == start {
                    problems.push(format!(
                        "device \"{}\": depends_on loops back to itself",
                        devices[start].name
                    ));
                }
                if !seen.insert(i) {
                    break;
                }
                next = devices[i].parent;
            }
        }

        if !problems.is_empty() {
            bail!("{}", problems.join("\n"));
        }
        Ok(Self { settings, devices })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_defaults_and_resolves_parents() {
        let config = Config::parse(
            r#"
            [[device]]
            name = "printer"
            host = "192.0.2.20"
            probe = "printer"
            depends_on = "switch"

            [[device]]
            name = "switch"
            host = "192.0.2.1"
            port = 443
            "#,
        )
        .unwrap();
        assert_eq!(config.devices[0].port, 9100);
        assert_eq!(config.devices[0].parent, Some(1));
        assert_eq!(config.devices[0].interval, Duration::from_secs(10));
        assert_eq!(config.devices[1].group, "Ungrouped");
    }

    #[test]
    fn reports_every_problem_at_once() {
        let error = Config::parse(
            r#"
            [[device]]
            name = "a"
            host = "http://192.0.2.1"
            depends_on = "ghost"

            [[device]]
            name = "a"
            host = "192.0.2.2"
            probe = "modbus"
            "#,
        )
        .unwrap_err()
        .to_string();
        for expected in [
            "used twice",
            "without http://",
            "port is required",
            "\"ghost\" is not in the device list",
            "needs modbus",
        ] {
            assert!(
                error.contains(expected),
                "missing {expected:?} in:\n{error}"
            );
        }
    }

    #[test]
    fn rejects_dependency_loops_and_typos() {
        let looped = r#"
            [[device]]
            name = "a"
            host = "192.0.2.1"
            port = 1
            depends_on = "b"
            [[device]]
            name = "b"
            host = "192.0.2.2"
            port = 1
            depends_on = "a"
        "#;
        let error = Config::parse(looped).unwrap_err().to_string();
        assert!(error.contains("loops back"), "{error}");
        let typo = "[[device]]\nname = \"a\"\nhost = \"192.0.2.1\"\nprot = 80\n";
        let error = Config::parse(typo).unwrap_err().to_string();
        assert!(error.contains("prot"), "{error}");
    }

    #[test]
    fn rejects_a_limit_that_could_never_warn() {
        for limit in ["min = nan", "max = nan", "max = inf"] {
            let text = format!(
                "[[device]]\nname = \"oven\"\nhost = \"192.0.2.1\"\nprobe = \"modbus\"\n\
                 modbus = {{ register = 1, {limit} }}\n"
            );
            let error = Config::parse(&text).unwrap_err().to_string();
            assert!(error.contains("must be ordinary numbers"), "{error}");
        }
    }

    #[test]
    fn control_characters_cannot_reach_the_terminal() {
        let text = "[[device]]\nname = \"a\\u001b[2J\"\nhost = \"192.0.2.1\"\nport = 1\n";
        let error = Config::parse(text).unwrap_err().to_string();
        assert!(error.contains("control characters"), "{error}");
    }

    #[test]
    fn example_file_is_valid() {
        Config::parse(include_str!("../examples/devices.toml")).unwrap();
    }
}
