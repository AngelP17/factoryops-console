//! Runs the `on_change` program for each alert. No shell is involved: arguments are passed as
//! written, and the event arrives on stdin, so a device name can never become a command.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::monitor::Event;

const LIMIT: Duration = Duration::from_secs(10);
const QUEUE: usize = 256;

pub struct Hook {
    sender: mpsc::Sender<Event>,
    worker: JoinHandle<()>,
}

impl Hook {
    /// Problems with the program itself are sent to `errors`.
    pub fn start(command: Vec<String>, errors: mpsc::Sender<String>) -> Option<Self> {
        let (program, args) = command.split_first()?;
        let (program, args) = (program.clone(), args.to_vec());
        let (sender, mut queue) = mpsc::channel::<Event>(QUEUE);
        let worker = tokio::spawn(async move {
            while let Some(event) = queue.recv().await {
                let result = match serde_json::to_vec(&event) {
                    Ok(body) => run(&program, &args, &body).await,
                    Err(error) => Err(error.to_string()),
                };
                if let Err(problem) = result {
                    let _ = errors.try_send(format!("alert program {program}: {problem}"));
                }
            }
        });
        Some(Self { sender, worker })
    }

    /// Returns false when alerts arrive faster than the program can handle them.
    pub fn send(&self, event: &Event) -> bool {
        self.sender.try_send(event.clone()).is_ok()
    }

    /// Let queued alerts finish, but never hold up shutdown for long.
    pub async fn finish(self) {
        drop(self.sender);
        let _ = tokio::time::timeout(LIMIT, self.worker).await;
    }
}

/// Run a program with `body` on stdin, and stop it if it takes too long.
pub(crate) async fn run(program: &str, args: &[String], body: &[u8]) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| e.to_string())?;
    let work = async {
        if let Some(mut stdin) = child.stdin.take() {
            // A program that ignores stdin may close it early. That is fine.
            let _ = stdin.write_all(body).await;
        }
        child.wait().await
    };
    match tokio::time::timeout(LIMIT, work).await {
        Err(_) => Err(format!("stopped after {}s", LIMIT.as_secs())),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(status)) if !status.success() => Err(format!("ended with {status}")),
        Ok(Ok(_)) => Ok(()),
    }
}
