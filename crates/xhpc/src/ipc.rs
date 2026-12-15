use crate::service::{Service, authorize};
use interprocess::local_socket::{
    ListenerOptions, Name,
    tokio::{Listener, Stream, prelude::*},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use xhpc_client::api::{Direction, Edit, Request};
use xhpc_config::{Config, Project};

const MAX_FRAME: usize = 64 * 1024 * 1024;
const STARTUP: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct Client {
    pub config: Arc<Config>,
    pub project: Arc<Project>,
    file: Option<PathBuf>,
    dir: PathBuf,
    fingerprint: String,
}

fn private_dir(path: &Path) -> Result<(), String> {
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if let Err(e) = builder.create(path)
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(format!("cannot create state directory: {e}"));
    }
    let metadata = path.symlink_metadata().map_err(|e| e.to_string())?;
    if !metadata.is_dir() {
        return Err("invalid xhpc state directory".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.mode() & 0o077 != 0 {
            return Err("xhpc state directory must be private (0700)".into());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn name(dir: &Path) -> io::Result<Name<'static>> {
    dir.join("daemon.sock")
        .to_fs_name::<interprocess::local_socket::GenericFilePath>()
}
#[cfg(windows)]
fn name(dir: &Path) -> io::Result<Name<'static>> {
    let endpoint = fs::read_to_string(dir.join("endpoint"))?;
    format!(
        "xhpc-{}",
        uuid::Uuid::parse_str(&endpoint).map_err(io::Error::other)?
    )
    .to_ns_name::<interprocess::local_socket::GenericNamespaced>()
}

fn listen(dir: &Path) -> io::Result<Listener> {
    #[cfg(unix)]
    let options = ListenerOptions::new().name(name(dir)?).try_overwrite(true);
    #[cfg(windows)]
    let options = {
        use interprocess::os::windows::{
            local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor,
        };
        use widestring::U16CString;
        // Bind the ACL to the logon user, including when running elevated.
        let whoami = Path::new(
            &std::env::var_os("SystemRoot")
                .ok_or_else(|| io::Error::other("missing SystemRoot"))?,
        )
        .join("System32/whoami.exe");
        let reply = std::process::Command::new(whoami)
            .args(["/user", "/fo", "csv", "/nh"])
            .output()?;
        let text = String::from_utf8_lossy(&reply.stdout);
        let sid = text
            .trim()
            .rsplit(',')
            .next()
            .unwrap_or("")
            .trim_matches('"');
        if !reply.status.success()
            || !sid.starts_with("S-1-")
            || !sid[2..].bytes().all(|b| b.is_ascii_digit() || b == b'-')
        {
            return Err(io::Error::other("unable to determine user SID"));
        }
        let sddl = U16CString::from_str(format!("D:P(A;;GA;;;{sid})")).map_err(io::Error::other)?;
        let sd = SecurityDescriptor::deserialize(&sddl)?;
        fs::write(dir.join("endpoint"), uuid::Uuid::new_v4().to_string())?;
        ListenerOptions::new()
            .name(name(dir)?)
            .security_descriptor(sd)
    };
    options.create_tokio()
}

fn check_peer(stream: &Stream) -> io::Result<()> {
    #[cfg(unix)]
    if stream.peer_creds()?.euid() != Some(rustix::process::geteuid().as_raw()) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    #[cfg(windows)]
    let _ = stream;
    Ok(())
}

async fn send(stream: &mut Stream, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.len() > MAX_FRAME {
        return Err(io::Error::other("IPC response exceeds 64 MiB"));
    }
    stream.write_u32(bytes.len() as u32).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}
async fn receive<T: DeserializeOwned>(stream: &mut Stream) -> io::Result<T> {
    let size = stream.read_u32().await? as usize;
    if size > MAX_FRAME {
        return Err(io::Error::other("IPC request exceeds 64 MiB"));
    }
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

impl Client {
    pub fn new(file: Option<PathBuf>, project: Option<PathBuf>) -> Result<Self, String> {
        let file = file
            .map(fs::canonicalize)
            .transpose()
            .map_err(|e| format!("cannot open config: {e}"))?;
        let config = Config::load(file.as_deref())?;
        let project = Project::load(project.as_deref())?;
        project.check_campus(&config)?;
        let home = dirs::home_dir().ok_or("no home directory")?;
        let profile = hex::encode(Sha256::digest(
            file.as_deref()
                .unwrap_or(Path::new("default"))
                .as_os_str()
                .as_encoded_bytes(),
        ));
        let dir = home.join(".xhpc").join(&profile[..24]);
        let fingerprint = hex::encode(Sha256::digest(
            serde_json::to_vec(&config).map_err(|e| e.to_string())?,
        ));
        Ok(Self {
            config: Arc::new(config),
            project: Arc::new(project),
            dir,
            file,
            fingerprint,
        })
    }
    pub fn prepare(&self) -> Result<(), String> {
        private_dir(self.dir.parent().unwrap())?;
        private_dir(&self.dir)
    }
    async fn dial(&self) -> io::Result<Stream> {
        let stream = Stream::connect(name(&self.dir)?).await?;
        check_peer(&stream)?;
        Ok(stream)
    }
    pub async fn daemon_status(&self) -> Result<Value, String> {
        match self.dial().await {
            Ok(mut stream) => {
                send(&mut stream, &(&self.fingerprint, Request::Status))
                    .await
                    .map_err(|e| e.to_string())?;
                receive::<Result<Value, String>>(&mut stream)
                    .await
                    .map_err(|e| e.to_string())?
            }
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                Ok(json!({"daemon":false,"login":false,"transfers":[],"dtn":0}))
            }
            Err(e) => Err(e.to_string()),
        }
    }
    async fn start(&self) -> Result<Stream, String> {
        self.prepare()?;
        let lock = File::create(self.dir.join("start.lock")).map_err(|e| e.to_string())?;
        let mut child = None;
        let mut spawning = false;
        let deadline = tokio::time::Instant::now() + STARTUP;
        loop {
            if let Ok(stream) = self.dial().await {
                return Ok(stream);
            }
            if !spawning && lock.try_lock().is_ok() {
                if let Ok(stream) = self.dial().await {
                    return Ok(stream);
                }
                let mut cmd = tokio::process::Command::new(
                    std::env::current_exe().map_err(|e| e.to_string())?,
                );
                if let Some(file) = &self.file {
                    cmd.arg("--config").arg(file);
                }
                cmd.args(["daemon", "run"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                #[cfg(unix)]
                cmd.process_group(0);
                #[cfg(windows)]
                cmd.creation_flags(0x08000000 | 0x00000200);
                child = Some(
                    cmd.spawn()
                        .map_err(|e| format!("cannot launch daemon: {e}"))?,
                );
                spawning = true;
            }
            if let Some(child) = &mut child
                && let Some(status) = child.try_wait().map_err(|e| e.to_string())?
            {
                return Err(format!(
                    "daemon exited ({status}), run xhpc daemon run to see startup errors"
                ));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("daemon did not start within 10 seconds".into());
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }
    pub async fn call(&self, mut request: Request) -> Result<Value, String> {
        authorize(&self.config, &request)?;
        match &mut request {
            Request::Exec(input) if input.cwd.is_none() => input.cwd.clone_from(&self.project.cwd),
            Request::ShellOpen(input) if input.cwd.is_none() => {
                input.cwd.clone_from(&self.project.cwd)
            }
            Request::Sbatch(input) if input.cwd.is_none() => {
                input.cwd.clone_from(&self.project.cwd)
            }
            Request::Transfer(input) => {
                if input.local.is_empty() {
                    return Err("empty local transfer path".into());
                }
                let path = std::path::absolute(&input.local).map_err(|e| e.to_string())?;
                input.local = path
                    .into_os_string()
                    .into_string()
                    .map_err(|_| "local path must be UTF-8")?;
                let (include, exclude) = self.project.filters(input.direction == Direction::Pull);
                if input.include.is_empty() {
                    input.include.extend_from_slice(include);
                }
                input.exclude.extend_from_slice(exclude);
            }
            _ => (),
        }
        let mut stream = match self.dial().await {
            Ok(stream) => stream,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                if matches!(request, Request::Stop { .. } | Request::Disconnect) {
                    return Ok(json!({"daemon":false,"login":false}));
                }
                self.start().await?
            }
            Err(e) => return Err(format!("cannot connect to daemon: {e}")),
        };
        let submission = matches!(&request, Request::Sbatch(_));
        let saving = matches!(&request, Request::Edit(Edit::Save { .. }));
        let failure = |e: io::Error| {
            if submission {
                format!("submission_unknown: daemon communication lost ({e})")
            } else if saving {
                format!("save_unknown: daemon communication lost ({e})")
            } else {
                format!("daemon communication failed: {e}")
            }
        };
        send(&mut stream, &(&self.fingerprint, request))
            .await
            .map_err(failure)?;
        receive::<Result<Value, String>>(&mut stream)
            .await
            .map_err(failure)?
    }
    pub async fn serve(&self) -> Result<Arc<Service>, String> {
        self.prepare()?;
        let lock = File::create(self.dir.join("daemon.lock")).map_err(|e| e.to_string())?;
        lock.try_lock().map_err(|_| "daemon already running")?;
        // Permission and timeout edits must not orphan groups or resumable files.
        let identity = serde_json::to_vec(&(
            &self.config.login.endpoint,
            &self.config.transfer,
            &self.config.auth,
        ))
        .map_err(|e| e.to_string())?;
        let state = self.dir.join(&hex::encode(Sha256::digest(identity))[..24]);
        private_dir(&state)?;
        let service = Service::new(self.config.clone(), &state, self.file.as_deref())?;
        #[cfg(feature = "dashboard")]
        {
            let url = crate::dashboard::start(service.clone(), service.cancel.clone()).await?;
            service
                .url
                .set(url)
                .map_err(|_| "dashboard already running")?;
        }
        let listener = listen(&self.dir).map_err(|e| format!("cannot bind IPC: {e}"))?;
        let fingerprint = self.fingerprint.clone();
        let server = service.clone();
        tokio::spawn(async move {
            let _guard = lock;
            loop {
                let mut stream = tokio::select! {
                    _=server.cancel.cancelled()=>break,
                    incoming=listener.accept()=>match incoming {Ok(s)=>s,Err(_)=>{server.cancel.cancel();break;}}
                };
                if check_peer(&stream).is_err() {
                    continue;
                }
                let service = server.clone();
                let fingerprint = fingerprint.clone();
                tokio::spawn(async move {
                    let Ok(Ok((version, request))) =
                        tokio::time::timeout(STARTUP, receive::<(String, Request)>(&mut stream))
                            .await
                    else {
                        return;
                    };
                    let stop = matches!(&request, Request::Stop { .. });
                    let result = if !stop && version != fingerprint {
                        Err("trusted settings changed, stop the daemon before using the new configuration".into())
                    } else {
                        service.call(request).await
                    };
                    let _ = send(&mut stream, &result).await;
                    if stop && result.is_ok() {
                        service.cancel.cancel();
                    }
                });
            }
            drop(listener);
            server.shutdown().await;
            server.stopped.cancel();
        });
        Ok(service)
    }
}
