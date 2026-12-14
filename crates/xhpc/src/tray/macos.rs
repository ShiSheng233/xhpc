use std::{fs, io, os::unix::fs::PermissionsExt, process::Stdio, sync::Arc, time::Duration};

use serde::Deserialize;
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    sync::mpsc,
    time::interval,
};
use tokio_util::sync::CancellationToken;

use crate::service::TransferPrompt;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    Quit,
    ConfirmQuit,
    Selected { path: Option<std::path::PathBuf> },
}

async fn send(pipe: &mut ChildStdin, message: serde_json::Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&message)?;
    bytes.push(b'\n');
    pipe.write_all(&bytes).await
}

pub async fn run(
    name: &str,
    url: String,
    state: Arc<dyn Fn() -> (bool, usize, usize) + Send + Sync>,
    mut transfers: mpsc::Receiver<TransferPrompt>,
    cancel: CancellationToken,
) -> Result<(), String> {
    let result: io::Result<()> = async {
        let dir = tempfile::Builder::new().prefix("xhpc-tray-").permissions(fs::Permissions::from_mode(0o700)).tempdir()?;
        let path = dir.path().join("xhpc-tray");
        fs::write(&path, include_bytes!(concat!(env!("OUT_DIR"), "/xhpc-tray")))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        let mut child = Command::new(&path)
            .env_remove("HPC_PASSWORD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut input = child.stdin.take().unwrap();
        let mut events = BufReader::new(child.stdout.take().unwrap()).lines();
        // The private dashboard URL never appears in process arguments or logs.
        send(&mut input, json!({"name":name,"url":url})).await?;
        let mut refresh = interval(Duration::from_secs(1));
        let mut previous = None;
        let mut pending: Option<TransferPrompt> = None;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = refresh.tick() => {
                    let (login, dtn, _) = state();
                    if previous != Some((login,dtn)) {
                        send(&mut input, json!({"login":login,"dtn":dtn})).await?;
                        previous = Some((login,dtn));
                    }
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
                            let active = state().2;
                            if active == 0 { break; }
                            send(&mut input, json!({"confirmQuit":active})).await?;
                        }
                        Action::ConfirmQuit => break,
                        Action::Selected { path } => {
                            if let Some(prompt) = pending.take() {
                                let _ = prompt.reply.send(path);
                            }
                        }
                    }
                }
            }
        }
        drop(input);
        if tokio::time::timeout(Duration::from_secs(2), child.wait()).await.is_err() {
            child.kill().await?;
        }
        Ok(())
    }.await;
    result.map_err(|e| format!("macOS tray: {e}"))
}
