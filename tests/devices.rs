//! The real checks against real sockets on this computer. No plant network is involved.
//!
//! Not run on Windows, which retries a refused connection for longer than these timeouts.
#![cfg(unix)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use factoryops::config::{Config, Device, DeviceEntry, ModbusRead, ProbeKind, Settings};
use factoryops::engine::{check_once, Engine};
use factoryops::mock::{Behavior, MockDevice};
use factoryops::monitor::{Health, Monitor};
use factoryops::probe::{check, FailureKind};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

fn entry(name: &str, probe: ProbeKind, port: u16) -> DeviceEntry {
    DeviceEntry {
        name: name.into(),
        host: "127.0.0.1".into(),
        port: Some(port),
        probe,
        modbus: (probe == ProbeKind::Modbus)
            .then(|| toml::from_str::<ModbusRead>("register = 7\nmax = 100").unwrap()),
        ..Default::default()
    }
}

fn settings() -> Settings {
    Settings {
        interval_secs: 1,
        timeout_ms: 300,
        slow_ms: 150,
        ..Default::default()
    }
}

fn device(probe: ProbeKind, port: u16) -> Device {
    Config::resolve(settings(), vec![entry("device", probe, port)])
        .unwrap()
        .devices
        .remove(0)
}

async fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

async fn failure(probe: ProbeKind, behavior: Behavior) -> FailureKind {
    let mock = MockDevice::start(behavior).await.unwrap();
    check(&device(probe, mock.address.port()))
        .await
        .unwrap_err()
        .kind
}

async fn warning(probe: ProbeKind, behavior: Behavior) -> String {
    let mock = MockDevice::start(behavior).await.unwrap();
    let reading = check(&device(probe, mock.address.port())).await.unwrap();
    reading.warning.expect("a warning").message
}

#[tokio::test]
async fn healthy_devices_are_read() {
    for (probe, behavior, detail) in [
        (ProbeKind::Tcp, Behavior::Accept, None),
        (ProbeKind::Http, Behavior::Http(200), Some("HTTP 200")),
        (ProbeKind::Http, Behavior::Http(401), Some("HTTP 401")),
        (ProbeKind::Printer, Behavior::Printer(""), Some("ready")),
        (ProbeKind::Modbus, Behavior::Modbus(42), Some("value 42")),
    ] {
        let mock = MockDevice::start(behavior).await.unwrap();
        let reading = check(&device(probe, mock.address.port())).await.unwrap();
        assert_eq!(reading.detail.as_deref(), detail, "{probe:?}");
        assert_eq!(reading.warning, None, "{probe:?}");
    }
}

#[tokio::test]
async fn each_way_to_fail_gets_its_own_name() {
    let refused = check(&device(ProbeKind::Tcp, closed_port().await)).await;
    assert_eq!(refused.unwrap_err().kind, FailureKind::Refused);

    for probe in [ProbeKind::Http, ProbeKind::Modbus] {
        assert_eq!(failure(probe, Behavior::Silent).await, FailureKind::NoReply);
    }
    for probe in [ProbeKind::Http, ProbeKind::Modbus, ProbeKind::Printer] {
        let ssh = Behavior::Raw(b"SSH-2.0-OpenSSH_9.6\r\n");
        assert_eq!(
            failure(probe, ssh).await,
            FailureKind::BadReply,
            "{probe:?}"
        );
        let endless = Behavior::Raw(&[b'x'; 5000]);
        assert_eq!(
            failure(probe, endless).await,
            FailureKind::BadReply,
            "{probe:?}"
        );
    }

    let mut unknown = device(ProbeKind::Tcp, 80);
    unknown.host = "no-such-device.invalid".into();
    assert_eq!(
        check(&unknown).await.unwrap_err().kind,
        FailureKind::UnknownHost
    );
}

/// A full accept queue makes Linux ignore new connections, like a device that is switched off.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_device_that_never_answers_times_out() {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(0).unwrap();
    let address = listener.local_addr().unwrap();
    let mut fill = Vec::new();
    while let Ok(Ok(stream)) = tokio::time::timeout(
        Duration::from_millis(200),
        tokio::net::TcpStream::connect(address),
    )
    .await
    {
        fill.push(stream);
        assert!(fill.len() < 50, "the queue never filled");
    }
    let started = Instant::now();
    let failure = check(&device(ProbeKind::Tcp, address.port()))
        .await
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::NoAnswer);
    assert!(started.elapsed() < Duration::from_millis(600));
}

#[tokio::test]
async fn devices_that_answer_but_need_a_person_are_warnings() {
    let faults = Behavior::Printer("paper head");
    assert_eq!(
        warning(ProbeKind::Printer, faults).await,
        "out of labels, print head open"
    );
    // A stopped printer ignores ~HS. The error flags still name the cause.
    let stopped = warning(ProbeKind::Printer, Behavior::PrinterStopped(0x5)).await;
    assert_eq!(stopped, "out of labels, print head open");
    for unexplained in [Behavior::Silent, Behavior::PrinterStopped(0)] {
        let silent = warning(ProbeKind::Printer, unexplained).await;
        assert!(silent.contains("check labels"), "{silent}");
    }
    let high = warning(ProbeKind::Modbus, Behavior::Modbus(101)).await;
    assert_eq!(high, "value high: 101 (limit 100)");
    let exception = warning(ProbeKind::Modbus, Behavior::ModbusException(2)).await;
    assert_eq!(exception, "Modbus exception 2: register does not exist");
    assert_eq!(
        warning(ProbeKind::Http, Behavior::Http(503)).await,
        "HTTP 503"
    );

    let slow = MockDevice::start(Behavior::Http(200)).await.unwrap();
    slow.delay(Duration::from_millis(200));
    let reading = check(&device(ProbeKind::Http, slow.address.port()))
        .await
        .unwrap();
    assert_eq!(reading.warning.unwrap().code, "slow");
}

/// The safety promise: these are the only bytes a device ever receives.
#[tokio::test]
async fn checks_send_only_read_requests() {
    let mut seen = Vec::new();
    for probe in [
        ProbeKind::Tcp,
        ProbeKind::Http,
        ProbeKind::Printer,
        ProbeKind::Modbus,
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let device = device(probe, port);
        let capture = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).await.unwrap();
            bytes
        });
        let _ = check(&device).await;
        seen.push((port, capture.await.unwrap()));
    }
    assert_eq!(seen[0].1, b"");
    let http = String::from_utf8(seen[1].1.clone()).unwrap();
    assert_eq!(
        http,
        format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUser-Agent: factoryops\r\nConnection: close\r\n\r\n",
            seen[1].0
        )
    );
    // This printer never answered, so it also got the second, read-only, status query.
    assert_eq!(seen[2].1, b"~HS~HQES");
    // Function 3, read holding registers: address 7, one register.
    assert_eq!(seen[3].1, [0, 1, 0, 0, 0, 6, 1, 3, 0, 7, 0, 1]);
}

/// 50 devices, 10 of them hung. The 40 good ones must not wait for the bad ones.
#[tokio::test(flavor = "multi_thread")]
async fn hung_devices_do_not_hold_up_the_rest_of_the_plant() {
    let mut mocks = Vec::new();
    let mut entries = Vec::new();
    for i in 0..50 {
        let (probe, behavior) = match i {
            0..=9 => (ProbeKind::Http, Behavior::Silent),
            10..=19 => (ProbeKind::Printer, Behavior::Printer("")),
            20..=29 => (ProbeKind::Modbus, Behavior::Modbus(5)),
            30..=39 => (ProbeKind::Http, Behavior::Http(200)),
            _ => (ProbeKind::Tcp, Behavior::Accept),
        };
        let mock = MockDevice::start(behavior).await.unwrap();
        entries.push(entry(&format!("device {i}"), probe, mock.address.port()));
        mocks.push(mock);
    }
    let settings = Settings {
        interval_secs: 5,
        timeout_ms: 3000,
        ..Default::default()
    };
    let config = Config::resolve(settings, entries).unwrap();
    let devices = Arc::new(config.devices);
    let mut monitor = Monitor::new(devices.clone(), 2, 1);
    let mut engine = Engine::start(devices, 32);

    let started = Instant::now();
    while monitor.count(Health::Up) < 40 {
        let done = tokio::time::timeout(Duration::from_secs(10), engine.results.recv())
            .await
            .expect("good devices were blocked")
            .unwrap();
        monitor.apply(done.index, done.started, done.finished, done.result);
    }
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "took {:?}, longer than one hung device's timeout allows",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_switch_is_one_alert_with_real_connections() {
    let switch = closed_port().await;
    let mut entries = vec![entry("switch", ProbeKind::Tcp, switch)];
    for i in 0..8 {
        let mut behind = entry(&format!("d{i}"), ProbeKind::Tcp, closed_port().await);
        behind.depends_on = Some("switch".into());
        entries.push(behind);
    }
    let config = Config::resolve(settings(), entries).unwrap();
    let (monitor, events) = check_once(&config).await;
    let alerts: Vec<_> = events
        .iter()
        .filter(|e| e.alert)
        .map(|e| &e.device)
        .collect();
    assert_eq!(alerts, ["switch"]);
    assert_eq!(monitor.count(Health::Behind), 8);
}
