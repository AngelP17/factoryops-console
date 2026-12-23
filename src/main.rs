use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use chrono::{TimeDelta, Utc};
use clap::{Parser, Subcommand};
use crossterm::event::{Event as TerminalEvent, EventStream, KeyEventKind};
use futures_util::StreamExt;

use factoryops::config::{Config, DeviceEntry, ProbeKind, Settings};
use factoryops::demo::Demo;
use factoryops::engine::check_once;
use factoryops::events::{read_log, Report};
use factoryops::import;
use factoryops::monitor::Health;
use factoryops::probe::{advice, inspect, Transcript};
use factoryops::session::Session;
use factoryops::ui::{summary, symbol, Action, Screen, View};

/// Watches plant-floor devices and says what is down, why, and where to look first.
///
/// Read-only: it never writes to a device. Do not use it for safety functions.
#[derive(Parser)]
#[command(name = "factoryops", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Try it now with pretend devices on this computer
    Demo,
    /// Watch your devices
    Watch {
        #[arg(short, long, default_value = "devices.toml")]
        config: PathBuf,
        /// No screen: print each change as a JSON line, for services and scripts
        #[arg(long)]
        headless: bool,
        /// Serve Prometheus metrics here, for example 127.0.0.1:9464
        #[arg(long, value_name = "ADDRESS")]
        metrics: Option<SocketAddr>,
    },
    /// Check every device once. Exit code: 0 all up, 1 warning, 2 down, 3 could not run
    Check {
        #[arg(short, long, default_value = "devices.toml")]
        config: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Summarize outages from the event log as Markdown, ready for a shift handoff
    Report {
        /// Event log file. Defaults to event_log in the config
        #[arg(long)]
        log: Option<PathBuf>,
        #[arg(short, long, default_value = "devices.toml")]
        config: PathBuf,
        /// How far back to look
        #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(u32).range(1..=87_600))]
        hours: u32,
        #[arg(long)]
        json: bool,
    },
    /// Check one address and show the raw bytes, to report how a real device answers
    Probe {
        /// IP address or host name
        host: String,
        /// What to speak: tcp, http, printer or modbus
        #[arg(long = "type", default_value = "tcp", value_parser = ["tcp", "http", "printer", "modbus"])]
        kind: String,
        #[arg(long)]
        port: Option<u16>,
        /// Modbus register to read, counting from 0
        #[arg(long, default_value_t = 0)]
        register: u16,
        #[arg(long, default_value_t = 3000)]
        timeout_ms: u64,
    },
    /// Turn a CSV device list into a config file
    Import { csv: PathBuf },
    /// Check a config file for mistakes without contacting any device
    Validate {
        #[arg(default_value = "devices.toml")]
        config: PathBuf,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let _ = error.print();
            // Monitoring tools read exit code 2 as "down", so bad arguments must not use it.
            return ExitCode::from(if error.use_stderr() { 3 } else { 0 });
        }
    };
    match run(cli.command).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("factoryops: {error:#}");
            ExitCode::from(3)
        }
    }
}

async fn run(command: Command) -> Result<ExitCode> {
    match command {
        Command::Demo => {
            let demo = Demo::start().await?;
            screen(Session::start(&demo.config, None).await?, true).await?;
        }
        Command::Watch {
            config,
            headless: quiet,
            metrics,
        } => {
            let config = Config::load(&config)?;
            if quiet {
                headless(Session::start(&config, metrics).await?).await?;
            } else {
                require_terminal()?;
                screen(Session::start(&config, metrics).await?, false).await?;
            }
        }
        Command::Check { config, json } => return check(&Config::load(&config)?, json).await,
        Command::Report {
            log,
            config,
            hours,
            json,
        } => {
            let log = match log {
                Some(log) => log,
                None => Config::load(&config)?
                    .settings
                    .event_log
                    .context("event_log is not set in the config. Use --log")?,
            };
            report(&log, hours, json)?;
        }
        Command::Probe {
            host,
            kind,
            port,
            register,
            timeout_ms,
        } => return probe_one(host, &kind, port, register, timeout_ms).await,
        Command::Import { csv } => {
            let file = std::fs::File::open(&csv)
                .with_context(|| format!("cannot read {}", csv.display()))?;
            let (toml, ignored) = import::from_csv(file)?;
            if !ignored.is_empty() {
                eprintln!("Ignored columns: {}", ignored.join(", "));
            }
            print(&toml)?;
        }
        Command::Validate { config } => {
            let devices = Config::load(&config)?.devices.len();
            print(&format!(
                "{} is valid: {devices} devices\n",
                config.display()
            ))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn print(text: &str) -> Result<()> {
    std::io::stdout()
        .write_all(text.as_bytes())
        .context("cannot write output")
}

async fn check(config: &Config, json: bool) -> Result<ExitCode> {
    let (monitor, _) = check_once(config).await;
    let mut out = String::new();
    if json {
        let devices: Vec<_> = monitor
            .devices
            .iter()
            .zip(&monitor.states)
            .map(|(device, state)| {
                serde_json::json!({
                    "device": device.name,
                    "group": device.group,
                    "location": device.location,
                    "address": device.address(),
                    "state": state.health,
                    "reason": summary(state),
                    "failure": state.failure,
                    "latency_ms": state.latency_ms,
                })
            })
            .collect();
        out = serde_json::to_string_pretty(&devices)? + "\n";
    } else {
        let width = monitor
            .devices
            .iter()
            .map(|d| d.name.chars().count())
            .max()
            .unwrap_or(0);
        for (device, state) in monitor.devices.iter().zip(&monitor.states) {
            out += &format!(
                "{} {:<8} {:<width$}  {}\n",
                symbol(state.health),
                state.health.label(),
                device.name,
                summary(state)
            );
        }
    }
    print(&out)?;
    let any = |health| monitor.count(health) > 0;
    Ok(ExitCode::from(
        if any(Health::Down) || any(Health::Behind) {
            2
        } else if any(Health::Unknown) {
            3
        } else {
            u8::from(any(Health::Warning))
        },
    ))
}

async fn probe_one(
    host: String,
    kind: &str,
    port: Option<u16>,
    register: u16,
    timeout_ms: u64,
) -> Result<ExitCode> {
    let probe = match kind {
        "http" => ProbeKind::Http,
        "printer" => ProbeKind::Printer,
        "modbus" => ProbeKind::Modbus,
        _ => ProbeKind::Tcp,
    };
    let modbus = (probe == ProbeKind::Modbus)
        .then(|| toml::from_str(&format!("register = {register}")))
        .transpose()?;
    let settings = Settings {
        interval_secs: timeout_ms.div_ceil(1000).max(1),
        timeout_ms,
        ..Default::default()
    };
    let entry = DeviceEntry {
        name: "probe".into(),
        host,
        port,
        probe,
        modbus,
        ..Default::default()
    };
    let device = Config::resolve(settings, vec![entry])?.devices.remove(0);
    let mut wire = Transcript::default();
    let result = inspect(&device, &mut wire).await;

    let mut out = format!(
        "factoryops {} probe --type {kind}, port {}\nsent     ({} bytes): {}\nreceived ({} bytes): {}\n",
        env!("CARGO_PKG_VERSION"),
        device.port,
        wire.sent.len(),
        wire.sent.escape_ascii(),
        wire.received.len(),
        wire.received.escape_ascii(),
    );
    let code = match result {
        Ok(reading) => {
            let detail = reading.detail.unwrap_or_else(|| "connected".into());
            let code = u8::from(reading.warning.is_some());
            out += &format!("result: {detail}, {} ms\n", reading.latency.as_millis());
            if let Some(warning) = reading.warning {
                out += &format!("warning: {}\n", warning.message);
            }
            code
        }
        Err(failure) => {
            let (likely, first) = advice(failure.kind);
            out += &format!(
                "result: {}\nlikely: {likely}\ndo first: {first}\n",
                failure.message
            );
            2
        }
    };
    print(&out)?;
    Ok(ExitCode::from(code))
}

fn report(log: &Path, hours: u32, json: bool) -> Result<()> {
    let (records, damaged) = read_log(log)?;
    let now = Utc::now();
    let report = Report::build(records, damaged, now - TimeDelta::hours(hours.into()), now);
    if json {
        print(&(serde_json::to_string_pretty(&report)? + "\n"))
    } else {
        print(&report.markdown())
    }
}

fn require_terminal() -> Result<()> {
    if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
        bail!("the screen needs a terminal. Use `factoryops watch --headless` for services");
    }
    Ok(())
}

async fn headless(mut session: Session) -> Result<()> {
    if let Some(address) = session.metrics_address {
        eprintln!("Metrics on http://{address}/metrics");
    }
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut stop = std::pin::pin!(shutdown());
    let mut reported = None;
    loop {
        tokio::select! {
            events = session.next() => {
                for event in events {
                    // Nobody is reading any more: stop, as `| head` would expect.
                    if print(&(serde_json::to_string(&event)? + "\n")).is_err() {
                        return session.stop().await;
                    }
                }
                if session.notice != reported {
                    reported.clone_from(&session.notice);
                    if let Some(notice) = &reported {
                        eprintln!("factoryops: {notice}");
                    }
                }
            }
            _ = tick.tick() => session.publish(),
            _ = &mut stop => return session.stop().await,
        }
    }
}

async fn screen(mut session: Session, demo: bool) -> Result<()> {
    require_terminal()?;
    // Also restores the terminal if anything panics.
    let mut terminal = ratatui::try_init().context("cannot set up the terminal")?;
    let result = draw_loop(&mut terminal, &mut session, demo).await;
    ratatui::restore();
    let stopped = session.stop().await;
    result.and(stopped)
}

async fn draw_loop(
    terminal: &mut ratatui::DefaultTerminal,
    session: &mut Session,
    demo: bool,
) -> Result<()> {
    // https://no-color.org
    let color = std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    let mut view = View::new(color);
    let mut input = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut stop = std::pin::pin!(shutdown());
    loop {
        terminal.draw(|frame| {
            view.draw(
                frame,
                &Screen {
                    monitor: &session.monitor,
                    events: &session.events,
                    notice: session.notice.as_deref(),
                    demo,
                    now: Utc::now(),
                },
            )
        })?;
        tokio::select! {
            _ = session.next() => {}
            _ = tick.tick() => session.publish(),
            _ = &mut stop => return Ok(()),
            event = input.next() => match event {
                Some(Ok(TerminalEvent::Key(key))) if key.kind == KeyEventKind::Press => {
                    // Any key means someone has read the notice.
                    session.notice = None;
                    match view.on_key(key, &session.monitor) {
                        Action::Quit => return Ok(()),
                        Action::CheckSelected(index) => session.check_now(index),
                        Action::CheckAll => session.check_all(),
                        Action::None => {}
                    }
                }
                Some(Ok(_)) => {}
                // The terminal went away, for example a dropped SSH session.
                Some(Err(_)) | None => return Ok(()),
            }
        }
    }
}

/// Resolves on Ctrl-C, or on the signals sent by `kill`, systemd and a closed SSH session.
async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let (Ok(mut term), Ok(mut hangup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
            _ = hangup.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
