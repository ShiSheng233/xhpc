#[path = "notifications.rs"]
mod notifications;

use std::{fs, io, os::unix::fs::PermissionsExt, process::Stdio, sync::Arc, time::Duration};

use serde::Deserialize;
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::unix::pipe,
    process::Command,
    sync::mpsc,
    time::interval,
};
use tokio_util::sync::CancellationToken;

use crate::service::{Service, TransferPrompt};
use notifications::{Notifications, Settings};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    Quit,
    ConfirmQuit,
    Selected { path: Option<std::path::PathBuf> },
    Notifications { settings: Settings, revision: u64 },
}

async fn send(pipe: &mut (impl AsyncWrite + Unpin), message: serde_json::Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&message)?;
    bytes.push(b'\n');
    pipe.write_all(&bytes).await
}

pub async fn run(
    tray_stdio: bool,
    name: &str,
    url: String,
    service: Arc<Service>,
    transfers: mpsc::Receiver<TransferPrompt>,
    cancel: CancellationToken,
) -> Result<(), String> {
    let result: io::Result<()> = async {
        if tray_stdio {
            // In the app bundle Swift owns the UI and starts this daemon with private pipes.
            let reader = pipe::Receiver::from_owned_fd(rustix::io::dup(io::stdin())?)?;
            let writer = pipe::Sender::from_owned_fd(rustix::io::dup(io::stdout())?)?;
            return serve(reader, writer, name, url, service, transfers, cancel).await;
        }
        // Homebrew links to the CLI inside the signed app. Use its notarized UI
        // there and extract the embedded tray only for a standalone binary.
        let exe = std::env::current_exe()?.canonicalize()?;
        let dir;
        let helpers = exe.parent().filter(|p| p.ends_with("Contents/Helpers"));
        let mut command = if let Some(helpers) = helpers {
            let mut command = Command::new(helpers.join("../MacOS/XHPC"));
            command.arg("--tray-stdio");
            command
        } else {
            dir = tempfile::Builder::new()
                .prefix("xhpc-tray-")
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()?;
            let path = dir.path().join("xhpc-tray");
            fs::write(
                &path,
                include_bytes!(concat!(env!("OUT_DIR"), "/xhpc-tray")),
            )?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
            Command::new(path)
        };
        let mut child = command
            .env_remove("HPC_PASSWORD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let reader = child.stdout.take().unwrap();
        let writer = child.stdin.take().unwrap();
        let result = serve(reader, writer, name, url, service, transfers, cancel).await;
        if tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .is_err()
        {
            child.kill().await?;
        }
        result
    }
    .await;
    result.map_err(|e| format!("macOS tray: {e}"))
}

async fn serve(
    reader: impl AsyncRead + Unpin,
    mut input: impl AsyncWrite + Unpin,
    name: &str,
    url: String,
    service: Arc<Service>,
    mut transfers: mpsc::Receiver<TransferPrompt>,
    cancel: CancellationToken,
) -> io::Result<()> {
    let mut events = BufReader::new(reader).lines();
    // The private dashboard URL never appears in process arguments or logs.
    send(&mut input, json!({"name":name,"url":url})).await?;
    let mut refresh = interval(Duration::from_secs(1));
    let mut previous = None;
    let mut pending: Option<TransferPrompt> = None;
    let mut notifications = Notifications::default();
    let mut revision = 0;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = refresh.tick() => {
                let (login, dtn, _) = service.state();
                if previous != Some((login,dtn)) {
                    send(&mut input, json!({"login":login,"dtn":dtn})).await?;
                    previous = Some((login,dtn));
                }
            }
            body = notifications.next() => {
                send(&mut input, json!({"notification":body,"revision":revision})).await?;
            }
            Some(prompt) = transfers.recv(), if pending.is_none() => {
                if !prompt.reply.is_closed() {
                    send(&mut input, json!({"remote":prompt.remote,"saveAs":prompt.save_as,"chinese":prompt.chinese})).await?;
                    pending = Some(prompt);
                }
            }
            line = events.next_line() => {
                let line = line?.ok_or_else(|| io::Error::other("menu bar process exited"))?;
                match serde_json::from_str(&line)? {
                    Action::Quit => {
                        let active = service.state().2;
                        if active == 0 { break; }
                        send(&mut input, json!({"confirmQuit":active})).await?;
                    }
                    Action::ConfirmQuit => break,
                    Action::Notifications { settings, revision: next } => {
                        notifications.configure(&service, settings);
                        revision = next;
                    }
                    Action::Selected { path } => {
                        if let Some(prompt) = pending.take() {
                            let _ = prompt.reply.send(path);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
