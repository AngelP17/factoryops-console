//! The finished program, run the way a person or a service would run it.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn factoryops() -> Command {
    Command::new(env!("CARGO_BIN_EXE_factoryops"))
}

fn config(dir: &Path, extra: &str, port: u16) -> String {
    let path = dir.join("devices.toml");
    let text = format!(
        "[monitor]\ninterval_secs = 1\ntimeout_ms = 300\nevent_log = \"events.jsonl\"\n{extra}\n\
         [[device]]\nname = \"PLC\"\nhost = \"127.0.0.1\"\nport = {port}\ngroup = \"Line 1\"\n"
    );
    std::fs::write(&path, text).unwrap();
    path.to_str().unwrap().into()
}

fn run(args: &[&str]) -> Output {
    factoryops().args(args).output().unwrap()
}

#[test]
fn check_uses_exit_codes_that_monitoring_tools_understand() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let file = config(dir.path(), "", port);

    let up = run(&["check", "-c", &file]);
    assert_eq!(up.status.code(), Some(0), "{up:?}");
    drop(listener);
    let down = run(&["check", "-c", &file, "--json"]);
    assert_eq!(down.status.code(), Some(2), "{down:?}");
    let json: serde_json::Value = serde_json::from_slice(&down.stdout).unwrap();
    assert_eq!(json[0]["state"], "down");
    assert_eq!(json[0]["failure"], "refused");

    for bad in [&["check", "-c", "missing.toml"][..], &["check", "--nope"]] {
        assert_eq!(run(bad).status.code(), Some(3), "{bad:?}");
    }
}

#[test]
fn the_example_config_validates_and_the_screen_needs_a_terminal() {
    let example = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/devices.toml");
    assert!(run(&["validate", example]).status.success());
    let watch = run(&["watch", "-c", example]);
    assert_eq!(watch.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&watch.stderr).contains("--headless"));
}

/// Outage, alert program, metrics, clean shutdown and report, in one run.
#[test]
fn a_service_run_from_outage_to_shift_report() {
    let dir = tempfile::tempdir().unwrap();
    let hook = dir.path().join("notify.sh");
    let alerts = dir.path().join("alerts.txt");
    let script = format!("#!/bin/sh\ncat >> '{0}'\necho >> '{0}'\n", alerts.display());
    std::fs::write(&hook, script).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let beat = dir.path().join("beat.sh");
    let beats = dir.path().join("beats.txt");
    let script = format!("#!/bin/sh\ncat >> '{0}'\necho >> '{0}'\n", beats.display());
    std::fs::write(&beat, script).unwrap();
    std::fs::set_permissions(&beat, std::fs::Permissions::from_mode(0o755)).unwrap();
    let systemd = UnixDatagram::bind(dir.path().join("notify.sock")).unwrap();
    systemd
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let extra = format!(
        "on_change = [\"{}\"]\nheartbeat = [\"{}\"]\nheartbeat_secs = 1",
        hook.display(),
        beat.display()
    );
    let file = config(dir.path(), &extra, port);

    let mut child = factoryops()
        .args([
            "watch",
            "-c",
            &file,
            "--headless",
            "--metrics",
            "127.0.0.1:0",
        ])
        .env("NOTIFY_SOCKET", dir.path().join("notify.sock"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut errors = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    errors.read_line(&mut line).unwrap();
    let metrics = line
        .trim()
        .trim_start_matches("Metrics on http://")
        .trim_end_matches("/metrics")
        .to_string();

    let mut changes = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next = || -> serde_json::Value {
        serde_json::from_str(&changes.next().unwrap().unwrap()).unwrap()
    };
    assert_eq!(next()["to"], "up");
    drop(listener);
    let down = next();
    assert_eq!(
        (&down["to"], &down["alert"]),
        (&"down".into(), &true.into())
    );

    let get = |path: &str| {
        let mut stream = TcpStream::connect(&metrics).unwrap();
        let request = format!("GET {path} HTTP/1.1\r\n\r\n");
        stream.write_all(request.as_bytes()).unwrap();
        let mut page = String::new();
        stream.read_to_string(&mut page).unwrap();
        page
    };
    let health = get("/healthz");
    assert!(health.starts_with("HTTP/1.1 200 OK"), "{health}");
    if cfg!(target_os = "linux") {
        let mut message = [0u8; 64];
        let n = systemd.recv(&mut message).unwrap();
        assert_eq!(&message[..n], b"READY=1\nWATCHDOG=1");
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    let page = loop {
        let mut stream = TcpStream::connect(&metrics).unwrap();
        stream.write_all(b"GET /metrics HTTP/1.1\r\n\r\n").unwrap();
        let mut page = String::new();
        stream.read_to_string(&mut page).unwrap();
        let wanted = "factoryops_device_state{device=\"PLC\",group=\"Line 1\",state=\"down\"} 1";
        if page.contains(wanted) {
            break page;
        }
        assert!(Instant::now() < deadline, "{page}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(page.starts_with("HTTP/1.1 200 OK"));

    let _back = TcpListener::bind(("127.0.0.1", port)).unwrap();
    assert_eq!(next()["to"], "up");

    let pid = child.id().to_string();
    assert!(Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap()
        .success());
    assert!(child.wait().unwrap().success());

    let sent = std::fs::read_to_string(&alerts).unwrap();
    let states: Vec<String> = sent
        .lines()
        .map(|l| {
            let event: serde_json::Value = serde_json::from_str(l).unwrap();
            event["to"].as_str().unwrap().to_string()
        })
        .collect();
    assert_eq!(states, ["down", "up"]);

    let beats = std::fs::read_to_string(&beats).unwrap();
    let first: serde_json::Value = serde_json::from_str(beats.lines().next().unwrap()).unwrap();
    assert_eq!(first["devices"], 1);

    let report = run(&["report", "-c", &file, "--hours", "1"]);
    let text = String::from_utf8(report.stdout).unwrap();
    assert!(text.contains("| PLC | Line 1 | 1 |"), "{text}");
    assert!(text.contains("connection refused"), "{text}");
    let log = std::fs::read_to_string(dir.path().join("events.jsonl")).unwrap();
    assert!(log.lines().last().unwrap().contains("\"stopped\""), "{log}");
}

#[test]
fn probe_shows_what_crossed_the_wire() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0u8; 3];
        stream.read_exact(&mut request).unwrap();
        stream.write_all(b"not a printer\r\n").unwrap();
    });
    let output = run(&["probe", "127.0.0.1", "--type", "printer", "--port", &port]);
    server.join().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(2), "{text}");
    assert!(text.contains("sent     (3 bytes): ~HS"), "{text}");
    assert!(text.contains("not a printer\\r\\n"), "{text}");
}
