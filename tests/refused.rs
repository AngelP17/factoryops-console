//! Runs on every platform. Windows retries a refused connection for about two seconds, so the
//! default timeout there has to be long enough to still hear the refusal.

use factoryops::config::{Config, DeviceEntry, Settings};
use factoryops::probe::{check, FailureKind};

#[tokio::test]
async fn a_closed_port_is_reported_as_refused_with_default_settings() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let entry = DeviceEntry {
        name: "closed".into(),
        host: "127.0.0.1".into(),
        port: Some(port),
        ..Default::default()
    };
    let config = Config::resolve(Settings::default(), vec![entry]).unwrap();
    let failure = check(&config.devices[0]).await.unwrap_err();
    assert_eq!(failure.kind, FailureKind::Refused, "{}", failure.message);
}
