mod auth;
mod host;

use std::sync::Arc;
use std::time::{Duration, Instant};

use russh::{Channel, ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Disconnect, client};
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use xhpc_config::{Config, Endpoint};

use crate::Output;
use host::HostKeys;

type Session = client::Handle<HostKeys>;

pub struct Connection {
    session: Session,
}

impl Connection {
    pub async fn connect(config: &Config, endpoint: &Endpoint) -> Result<Self, String> {
        let path = config.auth.known_hosts.clone();
        let target = endpoint.clone();
        let keys = spawn_blocking(move || HostKeys::load(path.as_deref(), &target));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let (keys, stream) = tokio::time::timeout_at(deadline, async {
            tokio::try_join!(
                async { keys.await.map_err(|_| "cannot load SSH known_hosts")? },
                async {
                    crate::proxy::connect(config.proxy.as_ref(), endpoint)
                        .await
                        .map_err(|e| {
                            format!(
                                "cannot connect to SSH endpoint {}:{}: {e}",
                                endpoint.host, endpoint.port
                            )
                        })
                }
            )
        })
        .await
        .map_err(|_| "SSH connection timed out")??;
        let options = client::Config {
            preferred: keys.preferred(),
            keepalive_interval: Some(Duration::from_secs(30)),
            keepalive_max: 3,
            nodelay: true,
            ..Default::default()
        };
        let mut session = tokio::time::timeout_at(
            deadline,
            client::connect_stream(Arc::new(options), stream, keys),
        )
        .await
        .map_err(|_| "SSH connection timed out")?
        .map_err(|e| match e {
            russh::Error::UnknownKey => format!(
                "SSH host key for {}:{} does not match known_hosts",
                endpoint.host, endpoint.port
            ),
            _ => format!(
                "cannot connect to SSH endpoint {}:{}: {e}",
                endpoint.host, endpoint.port
            ),
        })?;
        timeout(
            Duration::from_secs(30),
            auth::authenticate(&mut session, config.clone()),
        )
        .await
        .map_err(|_| "SSH authentication timed out")??;
        Ok(Self { session })
    }

    pub fn is_closed(&self) -> bool {
        self.session.is_closed()
    }

    pub async fn close(&self) {
        let _ = timeout(
            Duration::from_secs(2),
            self.session.disconnect(Disconnect::ByApplication, "", ""),
        )
        .await;
    }

    pub async fn channel(&self) -> Result<Channel<client::Msg>, String> {
        self.session
            .channel_open_session()
            .await
            .map_err(|e| format!("cannot open SSH session channel: {e}"))
    }

    pub(crate) async fn direct(
        &self,
        node: &str,
        port: u16,
        source: u16,
    ) -> Result<Channel<client::Msg>, String> {
        timeout(Duration::from_secs(10), self.session.channel_open_direct_tcpip(
            node, u32::from(port), "127.0.0.1", u32::from(source),
        )).await.map_err(|_| "SSH port forwarding timed out")?
            .map_err(|e| format!("SSH forwarding to {node}:{port} failed. Check the service address and login node forwarding policy ({e})"))
    }

    pub async fn run(
        &self,
        command: &str,
        stdin: Option<&[u8]>,
        limit: usize,
    ) -> Result<Output, String> {
        let started = Instant::now();
        let (reader, writer) = self.channel().await?.split();
        let mut pending = CloseOnCancel(Some(writer));
        let writer = pending.0.as_ref().unwrap();
        writer
            .exec(true, command)
            .await
            .map_err(|e| format!("cannot start SSH command: {e}"))?;

        // Neither side has to consume the other's input first. A command may also exit
        // without ever reading all its stdin, leaving a writer blocked on the SSH window.
        let send = async {
            if let Some(bytes) = stdin {
                writer.data(bytes).await?;
            }
            writer.eof().await
        };
        let receive = receive(reader, limit, started);
        tokio::pin!(receive);
        let output = tokio::select! {
            result = &mut receive => result,
            result = send => {
                result.map_err(|e| format!("cannot send SSH command input: {e}"))?;
                receive.await
            }
        }?;
        pending.0.take();
        Ok(output)
    }
}

// A command timeout drops its future. Close just that channel on the shared session.
struct CloseOnCancel(Option<ChannelWriteHalf<client::Msg>>);

impl Drop for CloseOnCancel {
    fn drop(&mut self) {
        if let Some(writer) = self.0.take() {
            tokio::spawn(async move {
                let _ = writer.close().await;
            });
        }
    }
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Capture {
    fn push(&mut self, data: &[u8], limit: usize) {
        let n = data.len().min(limit - self.bytes.len());
        self.bytes.extend_from_slice(&data[..n]);
        self.truncated |= n < data.len();
    }

    fn text(self) -> String {
        String::from_utf8(self.bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
    }
}

async fn receive(
    mut reader: ChannelReadHalf,
    limit: usize,
    started: Instant,
) -> Result<Output, String> {
    let mut stdout = Capture::default();
    let mut stderr = Capture::default();
    let mut status = None;
    while let Some(message) = reader.wait().await {
        match message {
            ChannelMsg::Data { data } => stdout.push(&data, limit),
            ChannelMsg::ExtendedData { ext: 1, data } => stderr.push(&data, limit),
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            ChannelMsg::Failure => return Err("SSH server rejected command".into()),
            ChannelMsg::Close => break,
            // EOF and exit-status can arrive in either order. Drain through channel close.
            _ => {}
        }
    }
    let status = status.ok_or("SSH channel closed without an exit status")?;
    Ok(Output {
        exit_code: i32::try_from(status).map_err(|_| "invalid SSH exit status")?,
        elapsed_ms: started.elapsed().as_millis(),
        stdout_truncated: stdout.truncated,
        stderr_truncated: stderr.truncated,
        stdout: stdout.text(),
        stderr: stderr.text(),
        timed_out: false,
    })
}

#[cfg(test)]
mod tests;
