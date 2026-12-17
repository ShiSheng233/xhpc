use crate::{Output, Plan, native::Connection, queries::ResourceCache};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;
use xhpc_config::Config;

#[derive(Default)]
struct Activity {
    users: BTreeMap<Uuid, &'static str>,
    idle_since: Option<Instant>,
}

/// Ownership follows the channel, including pending allocations and silent PTYs.
pub struct Lease {
    state: Arc<Mutex<Activity>>,
    id: Uuid,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut activity = self.state.lock().unwrap();
        activity.users.remove(&self.id);
        if activity.users.is_empty() {
            activity.idle_since = Some(Instant::now());
        }
    }
}

pub enum Pty {
    Native(russh::Channel<russh::client::Msg>),
    #[cfg(unix)]
    OpenSsh(std::process::Command),
}

enum Transport {
    Native(Arc<Connection>),
    #[cfg(unix)]
    OpenSsh(String),
}

#[derive(Default)]
struct Slot {
    connection: Option<Arc<Transport>>,
    resources: Arc<ResourceCache>,
    // Only requests already waiting when a probe or login finishes share its result.
    checked: Option<(Instant, Result<(), String>)>,
}

pub struct Login {
    config: Arc<Config>,
    transport: AsyncMutex<Slot>,
    state: Arc<Mutex<Activity>>,
    idle: Duration,
}

#[cfg(unix)]
async fn master(config: &Config, user: &str, action: &str) -> Result<bool, String> {
    use crate::{mux, ssh};
    let mut cmd = ssh::base(config, user)?;
    let create = action == "start";
    if !mux::configure(&mut cmd, config, !create)? {
        return Ok(false);
    }
    let mut diagnostics = None;
    if create {
        crate::proxy::configure(&mut cmd, config, &config.login.endpoint)?;
        // ControlPersist redirects the proxy helper's stderr to /dev/null.
        if config.proxy.is_some() {
            let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
            cmd.env(crate::proxy::DIAGNOSTICS, dir.path());
            diagnostics = Some(dir);
        }
        // Authenticate without creating a session or sending a remote command.
        cmd.args(["-fN", "-n"]);
    } else {
        cmd.args(["-O", action]);
    }
    cmd.arg(&config.login.endpoint.host).env("LC_ALL", "C");
    let output = tokio::time::timeout(
        Duration::from_secs(if create { 30 } else { 3 }),
        ssh::collect(cmd, None, 8192),
    )
    .await
    .map_err(|_| "OpenSSH master timed out")??;
    if output.exit_code == 0 {
        return Ok(true);
    }
    if let Some(dir) = diagnostics
        && let Ok(message) = std::fs::read_to_string(dir.path().join("error"))
    {
        return Err(format!("OpenSSH: {message}"));
    }
    if !create
        && (output.stderr.contains("No such file or directory")
            || output.stderr.contains("Connection refused"))
    {
        return Ok(false);
    }
    Err(format!("OpenSSH: {}", output.stderr.trim()))
}

impl Login {
    pub fn new(config: Arc<Config>) -> Result<Self, String> {
        Ok(Self {
            idle: Duration::from_secs(config.login.idle_seconds()?.into()),
            config,
            transport: AsyncMutex::default(),
            state: Arc::default(),
        })
    }
    pub fn config(&self) -> &Config {
        &self.config
    }
    pub(crate) async fn resource_cache(&self) -> Arc<ResourceCache> {
        self.transport.lock().await.resources.clone()
    }
    pub fn operations(&self) -> Vec<&'static str> {
        self.state.lock().unwrap().users.values().copied().collect()
    }

    async fn alive(&self, transport: &Transport) -> Result<bool, String> {
        match transport {
            Transport::Native(conn) => Ok(!conn.is_closed()),
            #[cfg(unix)]
            Transport::OpenSsh(user) => master(&self.config, user, "check").await,
        }
    }

    async fn open(&self) -> Result<Transport, String> {
        #[cfg(unix)]
        if !self.config.login.native {
            // Keep status checks and disconnect independent of the credential file.
            let user = crate::ssh::username(&self.config)?;
            master(&self.config, &user, "start").await?;
            return Ok(Transport::OpenSsh(user));
        }
        let conn = tokio::time::timeout(
            Duration::from_secs(30),
            Connection::connect(&self.config, &self.config.login.endpoint),
        )
        .await
        .map_err(|_| "SSH login timed out")??;
        Ok(Transport::Native(Arc::new(conn)))
    }

    async fn ensure_connected(&self, slot: &mut Slot) -> Result<(), String> {
        if let Some(conn) = &slot.connection {
            if self.alive(conn).await? {
                return Ok(());
            }
            *slot = Slot::default();
        }
        slot.connection = Some(Arc::new(self.open().await?));
        Ok(())
    }

    async fn acquire(&self, label: &'static str) -> Result<(Arc<Transport>, Lease), String> {
        let requested = Instant::now();
        let mut slot = self.transport.lock().await;
        if let Some((finished, result)) = &slot.checked
            && *finished >= requested
        {
            result.clone()?;
        } else {
            slot.checked = None;
            let result = self.ensure_connected(&mut slot).await;
            slot.checked = Some((Instant::now(), result.clone()));
            result?;
        }
        let conn = slot.connection.as_ref().unwrap().clone();
        let mut activity = self.state.lock().unwrap();
        let id = Uuid::new_v4();
        activity.idle_since = None;
        activity.users.insert(id, label);
        Ok((
            conn,
            Lease {
                state: self.state.clone(),
                id,
            },
        ))
    }

    pub async fn connect(&self) -> Result<(), String> {
        let _connection = self.acquire("connect").await?;
        Ok(())
    }

    pub async fn disconnect(&self, idle_only: bool) -> Result<(), String> {
        let mut slot = self.transport.lock().await;
        {
            let activity = self.state.lock().unwrap();
            if idle_only
                && !activity
                    .idle_since
                    .is_some_and(|since| since.elapsed() >= self.idle)
            {
                return Ok(());
            }
            if !activity.users.is_empty() {
                return Err(format!(
                    "active login channels: {:?}",
                    activity.users.values()
                ));
            }
        }
        match slot.connection.as_deref() {
            Some(Transport::Native(conn)) => conn.close().await,
            #[cfg(unix)]
            Some(Transport::OpenSsh(user)) => {
                master(&self.config, user, "exit").await?;
            }
            None => (),
        }
        *slot = Slot::default();
        Ok(())
    }

    pub async fn shutdown(&self) {
        let mut slot = self.transport.lock().await;
        let previous = std::mem::take(&mut *slot);
        match previous.connection.as_deref() {
            Some(Transport::Native(conn)) => conn.close().await,
            #[cfg(unix)]
            Some(Transport::OpenSsh(user)) => {
                let _ = master(&self.config, user, "exit").await;
            }
            None => (),
        }
    }

    pub async fn connected(&self) -> bool {
        let requested = Instant::now();
        let mut slot = self.transport.lock().await;
        let Some(conn) = slot.connection.as_deref() else {
            return false;
        };
        if let Some((finished, Ok(()))) = &slot.checked
            && *finished >= requested
        {
            return true;
        }
        let alive = self.alive(conn).await.unwrap_or(false);
        slot.checked = alive.then(|| (Instant::now(), Ok(())));
        alive
    }

    pub async fn pty(&self) -> Result<(Pty, Lease), String> {
        if !self.config.permissions.shell {
            return Err("permission denied: shell".into());
        }
        let (transport, lease) = self.acquire("terminal").await?;
        let channel = match transport.as_ref() {
            Transport::Native(conn) => Pty::Native(conn.channel().await?),
            #[cfg(unix)]
            Transport::OpenSsh(user) => {
                Pty::OpenSsh(crate::ssh::session(&self.config, user, true)?)
            }
        };
        Ok((channel, lease))
    }

    pub async fn run(
        &self,
        plan: &Plan,
        stdin: Option<&[u8]>,
        timeout: Option<Duration>,
        limit: usize,
    ) -> Result<Output, String> {
        plan.authorize(&self.config.permissions)?;
        if plan.pty {
            return Err("use shell_open for interactive sessions".into());
        }
        let start = Instant::now();
        let (transport, _lease) = self.acquire(plan.label()).await?;
        let execute = async {
            match transport.as_ref() {
                Transport::Native(conn) => conn.run(plan.preview(), stdin, limit).await,
                #[cfg(unix)]
                Transport::OpenSsh(user) => {
                    let mut cmd = crate::ssh::session(&self.config, user, false)?;
                    cmd.arg(plan.preview());
                    crate::ssh::collect(cmd, stdin, limit).await
                }
            }
        };
        let result = match timeout {
            None => execute.await,
            Some(duration) => match tokio::time::timeout(duration, execute).await {
                Ok(out) => out,
                Err(_) => Ok(Output {
                    stdout: String::new(),
                    stderr: "SSH timed out, remote outcome unknown".into(),
                    exit_code: 124,
                    timed_out: true,
                    elapsed_ms: start.elapsed().as_millis(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                }),
            },
        };
        result.map_err(|e| {
            if plan.submission() {
                format!("submission_unknown: {e}")
            } else {
                e
            }
        })
    }
}
