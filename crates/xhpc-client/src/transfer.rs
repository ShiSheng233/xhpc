//! One background worker and one independent DTN session per active transfer.
mod edit;
mod files;
mod gitignore;
mod policy;
mod rsync;
mod sftp;

pub use edit::{EDIT_LIMIT, EDIT_TOO_LARGE};
pub use policy::{edit_allowed, preview_allowed};

use crate::api::{Transfer, TransferAction, Transfers as Request};
use crate::native::Connection;
use files::{Location, Stamp};
use russh_sftp::client::SftpSession;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;
use tokio::{sync::oneshot, task::spawn_blocking};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use xhpc_config::Config;

type Result<T, E = String> = std::result::Result<T, E>;

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl Status {
    fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Progress {
    status: Status,
    bytes: u64,
    total: u64,
    speed: u64,
    eta: Option<u64>,
    files: usize,
    skipped: usize,
    error: Option<String>,
    preview: Vec<String>,
    preview_truncated: bool,
}

impl Progress {
    fn queued() -> Self {
        Self {
            status: Status::Queued,
            bytes: 0,
            total: 0,
            speed: 0,
            eta: None,
            files: 0,
            skipped: 0,
            error: None,
            preview: Vec::new(),
            preview_truncated: false,
        }
    }

    fn stop(&mut self, status: Status, error: Option<String>) {
        self.status = status;
        self.error = error;
        self.speed = 0;
        self.eta = None;
    }
}

// Keep the resume guard private. No SSH credentials, file data or file listings
// are needed to recover a transfer after a daemon restart.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Checkpoint {
    manifest: Option<String>,
    writing: Option<(String, Option<Stamp>)>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    id: String,
    input: Transfer,
    progress: Progress,
    checkpoint: Checkpoint,
}

struct Job {
    id: String,
    input: Transfer,
    dir: PathBuf,
    progress: Mutex<Progress>,
    checkpoint: Mutex<Checkpoint>,
    saving: Mutex<()>,
    connected: AtomicBool,
    cancel: CancellationToken,
    finished: CancellationToken,
    paths: Mutex<Option<(Location, Location)>>,
}

impl Job {
    fn new(dir: PathBuf, record: Record) -> Arc<Self> {
        let finished = CancellationToken::new();
        if !record.progress.status.active() {
            finished.cancel();
        }
        Arc::new(Self {
            id: record.id,
            input: record.input,
            dir,
            progress: Mutex::new(record.progress),
            checkpoint: Mutex::new(record.checkpoint),
            saving: Mutex::new(()),
            connected: AtomicBool::new(false),
            cancel: CancellationToken::new(),
            finished,
            paths: Mutex::new(None),
        })
    }

    fn view(&self) -> Value {
        #[derive(Serialize)]
        struct View<'a> {
            id: &'a str,
            #[serde(flatten)]
            input: &'a Transfer,
            #[serde(flatten)]
            progress: &'a Progress,
        }
        serde_json::json!(View {
            id: &self.id,
            input: &self.input,
            progress: &self.progress.lock().unwrap()
        })
    }

    fn persist(&self, terminal: Option<(Status, Option<String>)>) -> Result<()> {
        use std::io::Write;
        // A cancelled async write may still be running in the blocking pool.
        // Serialize snapshots at the time of writing so it cannot undo shutdown.
        let _guard = self.saving.lock().unwrap();
        if terminal.is_none() && self.finished.is_cancelled() {
            return Ok(());
        }
        let mut progress = self.progress.lock().unwrap().clone();
        if let Some((status, error)) = &terminal {
            progress.stop(*status, error.clone());
        }
        progress.preview_truncated |= !progress.preview.is_empty();
        progress.preview.clear();
        let record = Record {
            id: self.id.clone(),
            input: self.input.clone(),
            progress,
            checkpoint: self.checkpoint.lock().unwrap().clone(),
        };
        let mut temp = NamedTempFile::new_in(&self.dir).map_err(message)?;
        let mut writer = std::io::BufWriter::new(&mut temp);
        serde_json::to_writer(&mut writer, &record).map_err(message)?;
        writer.flush().map_err(message)?;
        drop(writer);
        temp.as_file().sync_all().map_err(message)?;
        temp.persist(self.dir.join(format!("{}.json", self.id)))
            .map_err(message)?;
        if let Some((status, error)) = terminal {
            let mut progress = self.progress.lock().unwrap();
            progress.stop(status, error);
            self.finished.cancel();
        }
        Ok(())
    }

    async fn save(self: &Arc<Self>) -> Result<()> {
        let job = self.clone();
        spawn_blocking(move || job.persist(None))
            .await
            .map_err(message)?
    }
}

struct Meter<'a> {
    job: &'a Arc<Job>,
    started: Instant,
    saved: Instant,
    resumed: u64,
}

impl<'a> Meter<'a> {
    fn new(job: &'a Arc<Job>) -> Self {
        let started = Instant::now();
        Self {
            job,
            started,
            saved: started,
            resumed: 0,
        }
    }

    async fn update(&mut self, bytes: u64) -> Result<()> {
        {
            let mut progress = self.job.progress.lock().unwrap();
            progress.bytes = bytes.min(progress.total);
            let seconds = self.started.elapsed().as_secs_f64();
            if seconds > 0.0 {
                progress.speed =
                    (progress.bytes.saturating_sub(self.resumed) as f64 / seconds) as u64;
                progress.eta = (progress.speed > 0)
                    .then(|| (progress.total - progress.bytes).div_ceil(progress.speed));
            }
        }
        if self.saved.elapsed() >= Duration::from_secs(2) {
            self.job.save().await?;
            self.saved = Instant::now();
        }
        Ok(())
    }
}

#[derive(Default)]
struct Registry {
    jobs: BTreeMap<String, Arc<Job>>,
    edits: BTreeMap<Uuid, edit::Active>,
    closing: bool,
}

struct Inner {
    config: Arc<Config>,
    dir: PathBuf,
    protected: policy::Protected,
    registry: Mutex<Registry>,
    slots: tokio::sync::Semaphore,
    edit_key: ring::hmac::Key,
}

pub struct Transfers(Arc<Inner>);

impl Transfers {
    pub fn new(config: Arc<Config>, state_dir: &Path, config_path: Option<&Path>) -> Result<Self> {
        let dir = state_dir.join("transfers");
        fs::create_dir_all(&dir).map_err(message)?;
        if fs::symlink_metadata(&dir)
            .map_err(message)?
            .file_type()
            .is_symlink()
        {
            return Err("transfer state directory is a symlink".into());
        }
        let mut registry = Registry::default();
        for entry in fs::read_dir(&dir).map_err(message)? {
            let entry = entry.map_err(message)?;
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json")
                || !entry.file_type().map_err(message)?.is_file()
            {
                continue;
            }
            let mut record: Record =
                serde_json::from_slice(&fs::read(&path).map_err(message)?).map_err(message)?;
            if path.file_stem().and_then(|s| s.to_str()) != Some(record.id.as_str())
                || record
                    .id
                    .strip_prefix("tx_")
                    .is_none_or(|s| Uuid::parse_str(s).is_err())
            {
                return Err("invalid transfer state file".into());
            }
            let interrupted = record.progress.status.active();
            if interrupted {
                record.progress.stop(Status::Interrupted, None);
            }
            let job = Job::new(dir.clone(), record);
            if interrupted {
                job.persist(Some((Status::Interrupted, None)))?;
            }
            registry.jobs.insert(job.id.clone(), job);
        }
        let protected = policy::Protected::new(&config, state_dir, config_path);
        Ok(Self(Arc::new(Inner {
            config,
            dir,
            protected,
            registry: Mutex::new(registry),
            slots: tokio::sync::Semaphore::new(4),
            edit_key: ring::hmac::Key::new(ring::hmac::HMAC_SHA256, Uuid::new_v4().as_bytes()),
        })))
    }

    pub fn list(&self) -> Value {
        Value::Array(
            self.0
                .registry
                .lock()
                .unwrap()
                .jobs
                .values()
                .map(|job| job.view())
                .collect(),
        )
    }

    pub fn active(&self) -> usize {
        let registry = self.0.registry.lock().unwrap();
        registry.edits.len()
            + registry
                .jobs
                .values()
                .filter(|job| !job.finished.is_cancelled())
                .count()
    }

    pub fn connected(&self) -> usize {
        let registry = self.0.registry.lock().unwrap();
        registry.edits.values().filter(|e| e.connected).count()
            + registry
                .jobs
                .values()
                .filter(|job| job.connected.load(Ordering::Relaxed))
                .count()
    }

    fn allowed(&self) -> Result<()> {
        if !self.0.config.permissions.transfer {
            return Err("transfer permission is disabled".into());
        }
        Ok(())
    }

    pub async fn probe(&self) -> Result<()> {
        self.allowed()?;
        let _permit = self.0.slots.acquire().await.map_err(message)?;
        let conn = Connection::connect(&self.0.config, &self.0.config.transfer).await?;
        let result = async {
            let session = open_sftp(&conn).await?;
            let home = session.canonicalize(".").await.map_err(message);
            let _ = session.close().await;
            home.map(|_| ())
        }
        .await;
        conn.close().await;
        result
    }

    pub async fn start(&self, input: Transfer) -> Result<Value> {
        self.allowed()?;
        self.enqueue(input, None).await
    }

    async fn enqueue(&self, input: Transfer, previous: Option<Arc<Job>>) -> Result<Value> {
        let filters = policy::Filters::new(&input)?;
        if self.0.protected.contains(&input.local) {
            return Err("protected transfer path".into());
        }
        let (ready, saved) = oneshot::channel();
        {
            let mut registry = self.0.registry.lock().unwrap();
            if registry.closing {
                return Err("daemon is stopping".into());
            }
            let (id, checkpoint) = match previous {
                Some(prev) => {
                    if !Arc::ptr_eq(&registry.jobs[&prev.id], &prev)
                        || !prev.finished.is_cancelled()
                        || matches!(prev.progress.lock().unwrap().status, Status::Completed)
                    {
                        return Err(
                            "only failed, cancelled or interrupted transfers may be resumed".into(),
                        );
                    }
                    (prev.id.clone(), prev.checkpoint.lock().unwrap().clone())
                }
                None => (
                    format!("tx_{}", Uuid::new_v4().simple()),
                    Checkpoint::default(),
                ),
            };
            for active in registry.edits.values() {
                if let Some((path, home)) = &active.reservation
                    && upload_overlaps(&input, path, home)?
                {
                    return Err("paths overlap an active file edit".into());
                }
            }
            let job = Job::new(
                self.0.dir.clone(),
                Record {
                    id: id.clone(),
                    input,
                    progress: Progress::queued(),
                    checkpoint,
                },
            );
            registry.jobs.insert(id, job.clone());
            let inner = self.0.clone();
            tokio::spawn(async move { inner.worker(job, filters, ready).await });
        }
        saved.await.map_err(message)?
    }

    pub async fn manage(&self, input: Request) -> Result<Value> {
        if matches!(
            input.action,
            TransferAction::Cancel | TransferAction::Resume
        ) {
            self.allowed()?;
        }
        if matches!(input.action, TransferAction::List) {
            return Ok(self.list());
        }
        let id = input.id.ok_or("transfer id is required")?;
        let job = self
            .0
            .registry
            .lock()
            .unwrap()
            .jobs
            .get(&id)
            .cloned()
            .ok_or("unknown transfer id")?;
        match input.action {
            TransferAction::Resume => return self.enqueue(job.input.clone(), Some(job)).await,
            TransferAction::Cancel => {
                job.cancel.cancel();
                job.finished.cancelled().await;
            }
            _ => {}
        }
        Ok(job.view())
    }

    pub async fn shutdown(&self) {
        let (jobs, edits) = {
            let mut registry = self.0.registry.lock().unwrap();
            registry.closing = true;
            let jobs = registry
                .jobs
                .values()
                .filter(|job| !job.finished.is_cancelled())
                .cloned()
                .collect::<Vec<_>>();
            let edits = registry
                .edits
                .values()
                .map(|edit| edit.finished.clone())
                .collect::<Vec<_>>();
            (jobs, edits)
        };
        for job in &jobs {
            job.cancel.cancel();
        }
        for job in jobs {
            job.finished.cancelled().await;
        }
        for finished in edits {
            finished.cancelled().await;
        }
    }
}

// Until SFTP resolves the exact destination, a directory upload can replace
// anything below its root. Resolve relative paths with the editing DTN's home.
fn upload_overlaps(input: &Transfer, path: &Location, home: &str) -> Result<bool> {
    if input.dry_run || input.direction == crate::api::Direction::Pull {
        return Ok(false);
    }
    let root = Location::Remote(policy::remote_path(&input.remote, home)?);
    Ok(root.overlaps(path))
}

impl Registry {
    fn reserve_edit(&mut self, id: Uuid, path: &Location, home: String) -> Result<()> {
        self.check_paths(path, path)?;
        for job in self.jobs.values() {
            if !job.finished.is_cancelled()
                && job.paths.lock().unwrap().is_none()
                && upload_overlaps(&job.input, path, &home)?
            {
                return Err(format!("paths overlap pending upload {}", job.id));
            }
        }
        self.edits.get_mut(&id).unwrap().reservation = Some((path.clone(), home));
        Ok(())
    }

    fn check_paths(&self, source: &Location, target: &Location) -> Result<()> {
        for edit in self.edits.values() {
            if let Some((path, _)) = &edit.reservation
                && (path.overlaps(source) || path.overlaps(target))
            {
                return Err("paths overlap an active file edit".into());
            }
        }
        for other in self.jobs.values() {
            if let Some((src, dst)) = &*other.paths.lock().unwrap()
                && (dst.overlaps(source) || dst.overlaps(target) || src.overlaps(target))
            {
                return Err(format!("paths overlap active transfer {}", other.id));
            }
        }
        Ok(())
    }
}

async fn open_sftp(conn: &Connection) -> Result<SftpSession> {
    let channel = conn.channel().await?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(message)?;
    // Keep up to 2 MiB of 32 KiB writes in flight on high-latency links.
    let options = russh_sftp::client::Config {
        max_concurrent_writes: 64,
        ..Default::default()
    };
    SftpSession::new_with_config(channel.into_stream(), options)
        .await
        .map_err(message)
}

impl Inner {
    fn reserve(&self, job: &Job, source: Location, target: Location) -> Result<()> {
        let registry = self.registry.lock().unwrap();
        registry.check_paths(&source, &target)?;
        *job.paths.lock().unwrap() = Some((source, target));
        Ok(())
    }

    async fn worker(
        &self,
        job: Arc<Job>,
        filters: policy::Filters,
        ready: oneshot::Sender<Result<Value>>,
    ) {
        let result = match job.save().await {
            Ok(()) => {
                let _ = ready.send(Ok(job.view()));
                tokio::select! {
                    biased;
                    _ = job.cancel.cancelled() => Ok(Status::Cancelled),
                    permit = self.slots.acquire() => {
                        let _permit = permit.expect("transfer semaphore stays open");
                        job.progress.lock().unwrap().status = Status::Running;
                        self.run(&job, filters).await
                    }
                }
            }
            Err(error) => {
                let _ = ready.send(Err(error.clone()));
                Err(error)
            }
        };
        job.connected.store(false, Ordering::Relaxed);
        *job.paths.lock().unwrap() = None;
        let status = match result {
            Ok(Status::Cancelled) if self.registry.lock().unwrap().closing => Status::Interrupted,
            Ok(status) => status,
            Err(_) => Status::Failed,
        };
        let saving = job.clone();
        let saved = spawn_blocking(move || saving.persist(Some((status, result.err()))))
            .await
            .map_err(message)
            .and_then(|r| r);
        if let Err(error) = saved {
            job.progress.lock().unwrap().stop(
                Status::Failed,
                Some(format!("saving transfer state: {error}")),
            );
            job.finished.cancel();
        }
    }

    async fn run(&self, job: &Arc<Job>, filters: policy::Filters) -> Result<Status> {
        let conn = tokio::select! {
            biased;
            _ = job.cancel.cancelled() => return Ok(Status::Cancelled),
            conn = Connection::connect(&self.config, &self.config.transfer) => conn?,
        };
        job.connected.store(true, Ordering::Relaxed);
        let result = tokio::select! {
            biased;
            result = async {
                let session = open_sftp(&conn).await?;
                let result = self.prepare(job, &session, filters).await;
                let _ = session.close().await;
                result
            } => result,
            _ = job.cancel.cancelled() => {
                conn.close().await;
                return Ok(Status::Cancelled);
            }
        };
        conn.close().await;
        job.connected.store(false, Ordering::Relaxed);
        match result? {
            Some(plan) => rsync::run(job, self.config.clone(), plan).await,
            None => Ok(Status::Completed),
        }
    }
}

#[cfg(test)]
mod tests;
