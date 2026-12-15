use serde_json::{Value, json};
#[cfg(feature = "dashboard")]
use std::sync::OnceLock;
#[cfg(native_tray)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{path::Path, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
use xhpc_client::{
    Login, Native, Plan, api::*, queries::Queries, terminal::Terminals,
    transfer::Transfers as TransferManager, tunnel::Tunnels,
};
use xhpc_config::Config;

#[cfg(native_tray)]
pub struct TransferPrompt {
    pub remote: String,
    pub save_as: Option<String>,
    pub chinese: bool,
    pub reply: tokio::sync::oneshot::Sender<Option<std::path::PathBuf>>,
}

pub struct Service {
    login: Arc<Login>,
    #[cfg(native_tray)]
    connected: AtomicBool,
    sessions: Terminals,
    transfers: TransferManager,
    tunnels: Tunnels,
    queries: Queries,
    #[cfg(feature = "dashboard")]
    pub url: OnceLock<String>,
    #[cfg(native_tray)]
    pub picker: OnceLock<tokio::sync::mpsc::Sender<TransferPrompt>>,
    pub cancel: CancellationToken,
    pub stopped: CancellationToken,
}

impl Service {
    pub fn new(
        config: Arc<Config>,
        dir: &Path,
        config_path: Option<&Path>,
    ) -> Result<Arc<Self>, String> {
        let login = Arc::new(Login::new(config.clone())?);
        let service = Arc::new(Self {
            queries: Queries::new(login.clone(), dir)?,
            sessions: Terminals::new(login.clone()),
            tunnels: Tunnels::default(),
            transfers: TransferManager::new(config, dir, config_path)?,
            #[cfg(native_tray)]
            connected: AtomicBool::new(false),
            login,
            #[cfg(feature = "dashboard")]
            url: OnceLock::new(),
            #[cfg(native_tray)]
            picker: OnceLock::new(),
            cancel: CancellationToken::new(),
            stopped: CancellationToken::new(),
        });
        let monitor = service.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _=monitor.cancel.cancelled()=>break,
                    _=tokio::time::sleep(Duration::from_secs(1))=>{
                        let _=monitor.login.disconnect(true).await;
                        #[cfg(native_tray)]
                        monitor.connected.store(monitor.login.connected().await,Ordering::Relaxed);
                    }
                }
            }
        });
        Ok(service)
    }

    #[cfg(feature = "dashboard")]
    pub fn config(&self) -> &Config {
        self.login.config()
    }

    #[cfg(native_tray)]
    pub fn transfer_host(&self) -> Option<&str> {
        let config = self.login.config();
        (config.permissions.query && config.permissions.transfer && self.picker.get().is_some())
            .then_some(config.transfer.host.as_str())
    }

    #[cfg(feature = "dashboard")]
    pub fn can_edit(&self) -> bool {
        self.config().permissions.can_edit()
    }

    #[cfg(native_tray)]
    pub fn state(&self) -> (bool, usize, usize) {
        (
            self.connected.load(Ordering::Relaxed),
            self.transfers.connected(),
            self.transfers.active() + self.tunnels.active(),
        )
    }
    pub async fn shutdown(&self) {
        self.cancel.cancel();
        tokio::join!(
            self.sessions.shutdown(),
            self.transfers.shutdown(),
            self.tunnels.shutdown()
        );
        self.login.shutdown().await;
    }
    pub async fn call(&self, request: Request) -> Result<Value, String> {
        self.call_with_read_limit(request, None).await
    }

    pub async fn call_with_read_limit(
        &self,
        request: Request,
        max_file_bytes: Option<u64>,
    ) -> Result<Value, String> {
        if self.cancel.is_cancelled() {
            return Err("daemon shutting down".into());
        }
        let config = self.login.config();
        authorize(config, &request)?;
        match request {
            Request::Status => {
                let connected = self.login.connected().await;
                #[cfg(native_tray)]
                self.connected.store(connected, Ordering::Relaxed);
                Ok(json!({
                    "daemon": true,
                    "pid": std::process::id(),
                    "campus": config.campus(),
                    "login_host": config.login.endpoint.host,
                    "transfer_host": config.transfer.host,
                    "login": connected,
                    "dtn": self.transfers.connected(),
                    "operations": self.login.operations(),
                    "shells": self.sessions.list(),
                    "transfers": self.transfers.list(),
                    "tunnels": self.tunnels.list(),
                }))
            }
            Request::Connect => {
                self.login.connect().await?;
                #[cfg(native_tray)]
                self.connected.store(true, Ordering::Relaxed);
                Ok(json!({"login":true}))
            }
            Request::Disconnect => {
                self.login.disconnect(false).await?;
                #[cfg(native_tray)]
                self.connected.store(false, Ordering::Relaxed);
                Ok(json!({"login":false}))
            }
            Request::Stop { force } => {
                let active = self.transfers.active();
                let tunnels = self.tunnels.active();
                let operations = self.login.operations();
                if !force && (active > 0 || tunnels > 0 || !operations.is_empty()) {
                    return Err(format!(
                        "{active} active transfers, {tunnels} tunnels, login channels {operations:?}. Use daemon stop --force to interrupt them"
                    ));
                }
                Ok(json!({"stopping":true}))
            }
            #[cfg(not(feature = "dashboard"))]
            Request::Dashboard => Err("this daemon was built without the dashboard".into()),
            #[cfg(feature = "dashboard")]
            Request::Dashboard => Ok(json!({"url":self.url.get().ok_or("dashboard is starting")?})),
            Request::Exec(args) => {
                let plan = Plan::exec(
                    config,
                    args.cwd.as_deref(),
                    args.profile.as_deref(),
                    args.resources.as_ref(),
                    &args.env,
                    args.command,
                )?;
                let limit = args.max_output.unwrap_or(4 * 1024 * 1024);
                if limit > 16 * 1024 * 1024 {
                    return Err("max_output exceeds 16 MiB per stream".into());
                }
                if args.timeout.is_some_and(|s| !(1..=31_536_000).contains(&s)) {
                    return Err("timeout must be between 1 and 31536000 seconds".into());
                }
                let output = self
                    .login
                    .run(
                        &plan,
                        args.stdin.as_deref().map(str::as_bytes),
                        args.timeout.map(Duration::from_secs),
                        limit,
                    )
                    .await?;
                serde_json::to_value(output).map_err(|e| e.to_string())
            }
            Request::Native { tool, args } => {
                if matches!(tool, Native::Sbatch) {
                    return Err("use the sbatch operation".into());
                }
                let plan = Plan::native(tool, args, None)?;
                let output = self
                    .login
                    .run(&plan, None, Some(Duration::from_secs(60)), 4 * 1024 * 1024)
                    .await?;
                serde_json::to_value(output).map_err(|e| e.to_string())
            }
            Request::ShellOpen(input) => self.sessions.open(input).await,
            Request::ShellRead(input) => self.sessions.read(input).await,
            Request::ShellWrite(input) => self.sessions.write(input).await,
            Request::ShellClose(input) => self.sessions.close(input).await,
            Request::ProbeDtn => self.transfers.probe().await.map(|_| Value::Null),
            Request::Transfer(input) => self.transfers.start(input).await,
            Request::Transfers(input) => self.transfers.manage(input).await,
            Request::Files(input) => self.queries.files(input, max_file_bytes).await,
            Request::Edit(input) => self.transfers.edit(input).await,
            Request::Jobs(input) => self.queries.jobs(input, max_file_bytes).await,
            Request::Usage(input) => self.queries.usage(&input.id).await,
            Request::Why(input) => self.queries.why(&input.id).await,
            Request::Tunnel(input) => self.tunnels.manage(config, input).await,
            Request::ExperimentOutputs { group } => self
                .queries
                .experiment_outputs(&group)
                .await
                .map(|paths| json!(paths)),
            Request::Logs(input) => self.queries.logs(input, max_file_bytes).await,
            Request::Resources(input) => self.queries.resources(input).await,
            Request::Sbatch(input) => self.queries.sbatch(input).await,
            Request::Scancel(input) => self.queries.scancel(input).await,
        }
    }
}

/// Run the same early permission check before auto-start and inside the daemon.
/// The login transport also checks the resolved plan, including native arguments.
pub fn authorize(config: &Config, request: &Request) -> Result<(), String> {
    let p = &config.permissions;
    let (allowed, name) = match request {
        Request::Exec(_)
        | Request::ShellOpen(_)
        | Request::ShellRead(_)
        | Request::ShellWrite(_)
        | Request::ShellClose(_) => (p.shell, "shell"),
        Request::Tunnel(Tunnel::Open { .. }) if !p.query => (false, "query"),
        Request::Tunnel(_) => (p.tunnel, "tunnel"),
        Request::Edit(_) if !p.query => (false, "query"),
        Request::Edit(_) if !p.transfer => (false, "transfer"),
        Request::Edit(_) => (p.edit, "edit"),
        Request::ProbeDtn
        | Request::Transfer(_)
        | Request::Transfers(Transfers {
            action: TransferAction::Cancel | TransferAction::Resume,
            ..
        }) => (p.transfer, "transfer"),
        Request::Sbatch(_) => (p.submit, "submit"),
        Request::Scancel(_) => (p.control, "control"),
        Request::Native { tool, args } => {
            return Plan::native(*tool, args.clone(), None)?.authorize(p);
        }
        Request::Jobs(_)
        | Request::Usage(_)
        | Request::Why(_)
        | Request::ExperimentOutputs { .. }
        | Request::Files(_)
        | Request::Resources(_)
        | Request::Logs(_) => (p.query, "query"),
        Request::Connect => (p.shell || p.query || p.submit || p.control, "login"),
        _ => return Ok(()),
    };
    if allowed {
        Ok(())
    } else {
        Err(format!(
            "permission denied: enable permissions.{name} in trusted user configuration"
        ))
    }
}
