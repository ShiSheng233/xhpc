use std::io::{self, Read, Write};
use std::process::Command;
use std::sync::{Arc, Mutex};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::{mpsc, watch};
use tokio::task::spawn_blocking;
use tokio_util::sync::CancellationToken;

use super::{End, Input, Screen, Size, TERM, screen::publish};

impl From<Size> for PtySize {
    fn from(size: Size) -> Self {
        Self {
            cols: size.cols,
            rows: size.rows,
            ..Self::default()
        }
    }
}

struct Client {
    child: Box<dyn Child + Send + Sync>,
    reader: Box<dyn Read + Send>,
    controls: Controls,
}

struct Controls {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
}

fn start(ssh: Command, command: String, size: Size) -> Result<Client, String> {
    let mut builder = CommandBuilder::new(ssh.get_program());
    builder.args(ssh.get_args());
    builder.arg(command);
    for (key, value) in ssh.get_envs() {
        match value {
            Some(value) => builder.env(key, value),
            None => builder.env_remove(key),
        }
    }
    if let Some(dir) = ssh.get_current_dir() {
        builder.cwd(dir);
    }
    builder.env("TERM", TERM);
    let pair = native_pty_system()
        .openpty(size.into())
        .map_err(|e| e.to_string())?;
    let reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let child = pair
        .slave
        .spawn_command(builder)
        .map_err(|e| e.to_string())?;
    Ok(Client {
        child,
        reader,
        controls: Controls {
            master: pair.master,
            writer,
        },
    })
}

pub(super) async fn run(
    ssh: Command,
    command: String,
    size: Size,
    updates: &watch::Sender<Screen>,
    input: mpsc::Receiver<Input>,
    stop: CancellationToken,
) -> End {
    if stop.is_cancelled() {
        return End::Closed;
    }
    let Client {
        mut child,
        mut reader,
        controls,
    } = match spawn_blocking(move || start(ssh, command, size)).await {
        Ok(Ok(client)) => client,
        Ok(Err(error)) => return End::Failed(format!("cannot start OpenSSH terminal: {error}")),
        Err(error) => return End::Failed(error.to_string()),
    };
    let updates = updates.clone();
    let mut output = spawn_blocking(move || {
        let mut buffer = [0u8; 16 * 1024];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => return Ok(()),
                Ok(n) => publish(&updates, &buffer[..n]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    });
    // Retain the master writer through child exit: dropping it sends a newline
    // and EOT, which must never execute an unfinished command when closing.
    let controls = Arc::new(Mutex::new(controls));
    let mut drained = false;
    let reason = tokio::select! {
        biased;
        _ = stop.cancelled() => Some(End::Closed),
        result = &mut output => {
            drained = true;
            match result {
                Ok(Ok(())) => None,
                Ok(Err(err)) => Some(End::Disconnected(format!("OpenSSH terminal read failed: {err}"))),
                Err(err) => Some(End::Disconnected(err.to_string())),
            }
        }
        end = send(&controls, input) => Some(end),
    };
    let terminate = reason.is_some();
    let status = spawn_blocking(move || {
        if terminate && child.try_wait()?.is_none() {
            child.kill()?;
        }
        let status = child.wait();
        drop(controls);
        status
    })
    .await;
    if !drained {
        let _ = output.await;
    }
    if let Some(end) = reason {
        return end;
    }
    match status {
        Ok(Ok(status)) if status.exit_code() == 255 || status.signal().is_some() => {
            End::Disconnected(format!("OpenSSH terminal disconnected ({status})"))
        }
        Ok(Ok(status)) => End::Exit(status.exit_code()),
        Ok(Err(error)) => End::Disconnected(format!("cannot wait for OpenSSH: {error}")),
        Err(error) => End::Disconnected(error.to_string()),
    }
}

async fn send(controls: &Arc<Mutex<Controls>>, mut input: mpsc::Receiver<Input>) -> End {
    while let Some(Input { data, resize, done }) = input.recv().await {
        let controls = Arc::clone(controls);
        let result = spawn_blocking(move || {
            let mut controls = controls.lock().unwrap();
            if let Some(size) = resize {
                controls
                    .master
                    .resize(size.into())
                    .map_err(|e| e.to_string())?;
            }
            controls
                .writer
                .write_all(&data)
                .map_err(|e| e.to_string())?;
            // The last command can close the PTY before this blocking task
            // is polled again. Acknowledge it at the point of delivery.
            let _ = done.send(());
            Ok::<(), String>(())
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                return End::Disconnected(format!("OpenSSH terminal write failed: {error}"));
            }
            Err(error) => return End::Disconnected(error.to_string()),
        }
    }
    End::Closed
}
