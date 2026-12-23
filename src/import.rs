//! Turns the spreadsheet most plants already keep into a device file.

use std::io::Read;

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::config::{Config, DeviceEntry, ProbeKind, Settings};

#[derive(Serialize)]
struct Output<'a> {
    device: &'a [DeviceEntry],
}

/// Column names we accept, compared without case, spaces, dashes or underscores.
fn field(header: &str) -> Option<&'static str> {
    let key: String = header
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    Some(match key.as_str() {
        "name" | "device" | "devicename" | "hostname" | "asset" => "name",
        "host" | "ip" | "ipaddress" | "address" => "host",
        "port" | "tcpport" => "port",
        "probe" | "type" | "protocol" => "probe",
        "group" | "line" | "area" | "cell" => "group",
        "location" | "where" | "panel" => "location",
        "dependson" | "behind" | "switch" | "parent" => "depends_on",
        _ => return None,
    })
}

/// Read CSV and return TOML that `Config::parse` accepts, plus any ignored columns.
pub fn from_csv(input: impl Read) -> Result<(String, Vec<String>)> {
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .flexible(true)
        .from_reader(input);
    let headers = reader.headers().context("cannot read the CSV header")?;
    // Excel starts UTF-8 files with an invisible marker.
    let columns: Vec<_> = headers
        .iter()
        .map(|h| field(h.trim_start_matches('\u{feff}')))
        .collect();
    let ignored = headers
        .iter()
        .zip(&columns)
        .filter(|(_, column)| column.is_none())
        .map(|(h, _)| h.to_string())
        .collect();
    for required in ["name", "host"] {
        if !columns.contains(&Some(required)) {
            bail!("the CSV needs a \"{required}\" column");
        }
    }

    let mut devices = Vec::new();
    for (row, record) in reader.records().enumerate() {
        let line = row + 2;
        let record = record.with_context(|| format!("line {line}"))?;
        if record.iter().all(str::is_empty) {
            continue;
        }
        let mut entry = DeviceEntry::default();
        for (column, value) in columns.iter().zip(&record) {
            let (Some(column), false) = (column, value.is_empty()) else {
                continue;
            };
            let text = value.to_string();
            match *column {
                "name" => entry.name = text,
                "host" => entry.host = text,
                "port" => {
                    entry.port = Some(
                        value
                            .parse()
                            .with_context(|| format!("line {line}: \"{value}\" is not a port"))?,
                    )
                }
                "probe" => {
                    entry.probe = match value.to_lowercase().as_str() {
                        "tcp" => ProbeKind::Tcp,
                        "http" => ProbeKind::Http,
                        "printer" | "zpl" | "zebra" => ProbeKind::Printer,
                        "modbus" => {
                            bail!("line {line}: add modbus devices by hand, they need a register")
                        }
                        _ => bail!("line {line}: unknown probe \"{value}\""),
                    }
                }
                "group" => entry.group = Some(text),
                "location" => entry.location = Some(text),
                _ => entry.depends_on = Some(text),
            }
        }
        devices.push(entry);
    }
    // Same rules as a hand-written file, so the result is known to load.
    Config::resolve(Settings::default(), devices.clone())?;
    Ok((toml::to_string(&Output { device: &devices })?, ignored))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_a_typical_spreadsheet() {
        let csv = "\u{feff}Device Name,IP Address,Port,Type,Line,Switch,Serial\r\n\
                   Panel switch,192.0.2.1,443,,Line 1,,A1\r\n\
                   \"Printer, east\",192.0.2.20,,Zebra,Line 1,Panel switch,B2\r\n\
                   ,,,,,,\r\n";
        let (toml, ignored) = from_csv(csv.as_bytes()).unwrap();
        assert_eq!(ignored, ["Serial"]);
        let config = Config::parse(&toml).unwrap();
        assert_eq!(config.devices.len(), 2);
        assert_eq!(config.devices[1].name, "Printer, east");
        assert_eq!(config.devices[1].port, 9100);
        assert_eq!(config.devices[1].parent, Some(0));
    }

    #[test]
    fn points_at_the_bad_line() {
        let error = from_csv("name,ip,port\na,192.0.2.1,eighty\n".as_bytes()).unwrap_err();
        assert!(error.to_string().contains("line 2"), "{error}");
        assert!(from_csv("name,port\na,1\n".as_bytes()).is_err());
    }
}
