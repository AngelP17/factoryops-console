//! `factoryops demo`: a small plant made of mock devices on this computer.
//! The checks, rules and screen are the real ones. Only the devices are pretend.

use std::time::Duration;

use anyhow::Result;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use crate::config::{Config, DeviceEntry, ModbusRead, ModbusTable, ProbeKind, Settings};
use crate::mock::{Behavior, MockDevice};

pub struct Demo {
    pub config: Config,
    script: JoinHandle<()>,
}

impl Drop for Demo {
    fn drop(&mut self) {
        self.script.abort();
    }
}

const LINE_1: &str = "Line 1 switch";
const LINE_2: &str = "Line 2 switch";

/// name, group, location, switch, probe, starting behavior
type Row = (
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
    ProbeKind,
    Behavior,
);

fn rows() -> Vec<Row> {
    use Behavior::{Accept, Http, Modbus, Printer};
    use ProbeKind as P;
    vec![
        (LINE_1, "Line 1", "Panel 3, top shelf", None, P::Tcp, Accept),
        (
            "Label printer 1",
            "Line 1",
            "End of conveyor",
            Some(LINE_1),
            P::Printer,
            Printer(""),
        ),
        (
            "Oven controller",
            "Line 1",
            "Oven, left door",
            Some(LINE_1),
            P::Modbus,
            Modbus(1805),
        ),
        (
            "Vision camera",
            "Line 1",
            "Above station 4",
            Some(LINE_1),
            P::Http,
            Http(200),
        ),
        (LINE_2, "Line 2", "Panel 7", None, P::Tcp, Accept),
        (
            "Label printer 2",
            "Line 2",
            "Packing table",
            Some(LINE_2),
            P::Printer,
            Printer(""),
        ),
        (
            "Barcode scanner 2",
            "Line 2",
            "Station 2",
            Some(LINE_2),
            P::Tcp,
            Accept,
        ),
        (
            "Conveyor drive",
            "Line 2",
            "Under station 6",
            Some(LINE_2),
            P::Modbus,
            Modbus(600),
        ),
        (
            "Torque tool",
            "Line 2",
            "Station 8",
            Some(LINE_2),
            P::Tcp,
            Accept,
        ),
        (
            "Shipping scale",
            "Shipping",
            "Dock 1",
            None,
            P::Http,
            Http(200),
        ),
        (
            "Pallet printer",
            "Shipping",
            "Dock 2",
            None,
            P::Printer,
            Printer(""),
        ),
        (
            "Badge reader",
            "Shipping",
            "Dock door",
            None,
            P::Tcp,
            Accept,
        ),
    ]
}

impl Demo {
    pub async fn start() -> Result<Self> {
        let mut mocks = Vec::new();
        let mut entries = Vec::new();
        for (name, group, location, switch, probe, behavior) in rows() {
            let mock = MockDevice::start(behavior).await?;
            let modbus = (probe == ProbeKind::Modbus).then(|| {
                let oven = name.starts_with("Oven");
                ModbusRead {
                    register: 0,
                    table: ModbusTable::Holding,
                    unit: 1,
                    signed: false,
                    scale: 0.1,
                    label: Some(if oven { "Oven" } else { "Speed" }.into()),
                    units: Some(if oven { "C" } else { "Hz" }.into()),
                    min: None,
                    max: oven.then_some(200.0),
                }
            });
            entries.push(DeviceEntry {
                name: name.into(),
                host: "127.0.0.1".into(),
                port: Some(mock.address.port()),
                probe,
                group: Some(group.into()),
                location: Some(location.into()),
                depends_on: switch.map(Into::into),
                modbus,
                ..Default::default()
            });
            mocks.push((name, mock));
        }
        let settings = Settings {
            interval_secs: 2,
            timeout_ms: 700,
            slow_ms: 250,
            ..Default::default()
        };
        let config = Config::resolve(settings, entries)?;
        Ok(Self {
            config,
            script: tokio::spawn(story(mocks)),
        })
    }
}

/// A bad shift on repeat, about 80 seconds long.
async fn story(mut mocks: Vec<(&'static str, MockDevice)>) {
    let seconds = Duration::from_secs;
    let find = |mocks: &[(&str, MockDevice)], name: &str| {
        mocks
            .iter()
            .position(|(n, _)| *n == name)
            .expect("demo device exists")
    };
    let printer = find(&mocks, "Label printer 1");
    let oven = find(&mocks, "Oven controller");
    let scale = find(&mocks, "Shipping scale");
    let line_2: Vec<usize> = [
        LINE_2,
        "Label printer 2",
        "Barcode scanner 2",
        "Conveyor drive",
        "Torque tool",
    ]
    .map(|name| find(&mocks, name))
    .to_vec();

    loop {
        sleep(seconds(6)).await;
        mocks[printer].1.behave(Behavior::Printer("paper"));
        sleep(seconds(8)).await;
        // The whole of line 2 drops off because its switch died.
        for i in line_2.iter().rev() {
            mocks[*i].1.stop().await;
        }
        sleep(seconds(12)).await;
        mocks[oven].1.behave(Behavior::Modbus(2094));
        sleep(seconds(6)).await;
        mocks[scale].1.behave(Behavior::Silent);
        sleep(seconds(12)).await;
        for i in &line_2 {
            // If the port was taken meanwhile, the device just stays down.
            let _ = mocks[*i].1.resume().await;
        }
        mocks[printer].1.behave(Behavior::Printer(""));
        sleep(seconds(10)).await;
        mocks[oven].1.behave(Behavior::Modbus(1805));
        mocks[scale].1.behave(Behavior::Http(200));
        mocks[scale].1.delay(Duration::from_millis(400));
        sleep(seconds(12)).await;
        mocks[scale].1.delay(Duration::ZERO);
        sleep(seconds(10)).await;
    }
}
