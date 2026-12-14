use std::time::Duration;

use russh::{Channel, ChannelMsg, ChannelReadHalf, ChannelWriteHalf, client::Msg};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{End, Input, Screen, Size, TERM, screen::publish};

pub(super) async fn run(
    channel: Channel<Msg>,
    command: String,
    size: Size,
    updates: &watch::Sender<Screen>,
    input: mpsc::Receiver<Input>,
    stop: CancellationToken,
) -> End {
    let (mut reader, writer) = channel.split();
    let end = tokio::select! {
        biased;
        _ = stop.cancelled() => End::Closed,
        result = async {
            let start = start(&mut reader, &writer, command, size, updates);
            match timeout(Duration::from_secs(30), start).await {
                Err(_) => return End::Disconnected("SSH terminal setup timed out".into()),
                Ok(Err(end)) => return end,
                Ok(Ok(())) => {}
            }
            // Keep draining the channel while a write waits for window credit.
            // A Slurm queue has no local timeout.
            tokio::select! {
                end = receive(&mut reader, updates) => end,
                end = send(&writer, input) => end,
            }
        } => result,
    };
    let _ = timeout(Duration::from_secs(2), writer.close()).await;
    end
}

async fn start(
    reader: &mut ChannelReadHalf,
    writer: &ChannelWriteHalf<Msg>,
    command: String,
    size: Size,
    updates: &watch::Sender<Screen>,
) -> Result<(), End> {
    writer
        .request_pty(true, TERM, size.cols.into(), size.rows.into(), 0, 0, &[])
        .await
        .map_err(|err| End::Disconnected(err.to_string()))?;
    // A rejected PTY must never start srun or open a noninteractive shell.
    loop {
        match reader.wait().await {
            Some(ChannelMsg::Success) => break,
            Some(ChannelMsg::Failure | ChannelMsg::OpenFailure(_)) => {
                return Err(End::Failed("SSH server refused the PTY".into()));
            }
            Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                publish(updates, &data);
            }
            Some(ChannelMsg::Eof | ChannelMsg::Close) | None => {
                return Err(End::Disconnected("SSH closed during PTY setup".into()));
            }
            _ => {}
        }
    }
    writer
        .exec(true, command)
        .await
        .map_err(|err| End::Disconnected(err.to_string()))
}

async fn receive(reader: &mut ChannelReadHalf, updates: &watch::Sender<Screen>) -> End {
    let mut outcome = None;
    let mut eof = false;
    loop {
        match reader.wait().await {
            Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                publish(updates, &data);
            }
            Some(ChannelMsg::Failure | ChannelMsg::OpenFailure(_)) => {
                return End::Failed("SSH server refused the terminal command".into());
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => outcome = Some(End::Exit(exit_status)),
            Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                outcome = Some(End::Failed(format!(
                    "terminal ended on signal {signal_name:?}"
                )));
            }
            Some(ChannelMsg::Eof) => eof = true,
            Some(ChannelMsg::Close) | None => break,
            _ => {}
        }
        // The server can send the exit status before its final data packet.
        if eof && outcome.is_some() {
            break;
        }
    }
    outcome
        .unwrap_or_else(|| End::Disconnected("SSH terminal closed without an exit status".into()))
}

async fn send(writer: &ChannelWriteHalf<Msg>, mut input: mpsc::Receiver<Input>) -> End {
    while let Some(Input { data, resize, done }) = input.recv().await {
        if let Some(size) = resize
            && let Err(error) = writer
                .window_change(size.cols.into(), size.rows.into(), 0, 0)
                .await
        {
            return End::Disconnected(format!("SSH terminal resize failed: {error}"));
        }
        if !data.is_empty()
            && let Err(error) = writer.data_bytes(data).await
        {
            return End::Disconnected(format!("SSH terminal write failed: {error}"));
        }
        let _ = done.send(());
    }
    End::Closed
}
