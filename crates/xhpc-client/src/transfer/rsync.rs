use super::sftp::PREVIEW_LIMIT;
use super::{Job, Location, Meter, Result, message, sftp::Plan};
use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufWriter},
    process::{Child, ChildStdin, ChildStdout, Command},
    task::spawn_blocking,
    time::timeout,
};
use xhpc_config::Config;

// The DTN SFTP preflight has already checked each path and computed the exact
// allowlist. Never enable recursion, even for a directory-only upload.
async fn manifest(stdin: ChildStdin, plan: &Plan) -> Result<()> {
    let mut writer = BufWriter::new(stdin);
    if plan.directory {
        for relative in plan
            .folders
            .iter()
            .chain(plan.files.iter().map(|item| &item.relative))
        {
            if relative.is_empty() {
                continue;
            }
            // With --files-from, unprefixed '#' and ';' start a comment.
            writer.write_all(b"./").await.map_err(message)?;
            writer
                .write_all(relative.as_bytes())
                .await
                .map_err(message)?;
            writer.write_all(&[0]).await.map_err(message)?;
        }
    }
    writer.shutdown().await.map_err(message)
}

fn argument(
    endpoint: &Location,
    host: &str,
    directory: bool,
    command: &mut std::process::Command,
) -> Result<String> {
    let mut arg = match endpoint {
        Location::Remote(path) => format!("{host}:{path}"),
        Location::Local(path) => {
            // A Windows drive colon would be parsed as a remote host by rsync.
            let cwd = path
                .ancestors()
                .skip(1)
                .find(|p| p.is_dir())
                .unwrap_or(path);
            command.current_dir(cwd);
            let relative = path.strip_prefix(cwd).map_err(message)?;
            if relative == Path::new("") {
                ".".into()
            } else {
                format!("./{}", relative.to_string_lossy().replace('\\', "/"))
            }
        }
    };
    if directory && !arg.ends_with('/') {
        arg.push('/');
    }
    Ok(arg)
}

fn command(config: &Config, job: &Job, plan: &Plan) -> Result<std::process::Command> {
    let mut cmd = crate::ssh::rsync_command(config)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.env("LC_ALL", "C")
        .env_remove("RSYNC_OLD_ARGS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .args([
            "-s",
            "--times",
            "--omit-dir-times",
            "--no-links",
            "--no-devices",
            "--no-specials",
            "--info=progress2",
            "--no-human-readable",
            "--no-inc-recursive",
            "--outbuf=L",
        ])
        .arg(format!("--partial-dir=.xhpc-{}.rsync", job.id));
    if job.input.dry_run {
        cmd.arg("--dry-run");
    }
    if job.input.verify {
        cmd.arg("--checksum");
        // Only the endpoints know which candidates actually differ after --checksum.
        cmd.arg(if job.input.dry_run {
            "--out-format=xhpc %i %l %n"
        } else {
            "--out-format=xhpc %i %l"
        });
    } else {
        cmd.arg("--ignore-times");
    }
    if plan.directory {
        cmd.args(["--from0", "--files-from=-"]);
    }
    let host = &config.transfer.host;
    let source = argument(&plan.source, host, plan.directory, &mut cmd)?;
    let dest = argument(&plan.target, host, plan.directory, &mut cmd)?;
    cmd.arg("--").arg(source).arg(dest);
    Ok(cmd)
}

pub(super) fn progress_bytes(line: &[u8]) -> Option<u64> {
    let mut fields = std::str::from_utf8(line).ok()?.split_ascii_whitespace();
    let bytes = fields.next()?;
    fields.next()?.strip_suffix('%')?.parse::<u8>().ok()?;
    let bytes = bytes.strip_suffix('B').unwrap_or(bytes);
    if bytes.contains(',') {
        bytes.replace(',', "").parse().ok()
    } else {
        bytes.parse().ok()
    }
}

// In the C locale rsync escapes individual non-printable bytes as \#ooo.
// Decode for display only. Paths used to transfer data always come from Plan.
fn display_name(mut encoded: &[u8]) -> Result<String> {
    let mut name = Vec::with_capacity(encoded.len());
    while let Some((&byte, rest)) = encoded.split_first() {
        if let [
            b'\\',
            b'#',
            a @ b'0'..=b'3',
            b @ b'0'..=b'7',
            c @ b'0'..=b'7',
            tail @ ..,
        ] = encoded
        {
            name.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
            encoded = tail;
        } else {
            name.push(byte);
            encoded = rest;
        }
    }
    String::from_utf8(name).map_err(message)
}

#[derive(Default)]
struct Changes {
    files: usize,
    bytes: u64,
    preview: Vec<String>,
}

impl Changes {
    fn record(&mut self, line: &[u8], plan: &Plan, preview: bool) -> Result<()> {
        let mut fields = line.splitn(3, |&b| b == b' ');
        let item = fields.next().unwrap();
        if item.get(1) != Some(&b'f') {
            return Ok(());
        }
        self.files += 1;
        // A timestamp-only change updates the file but sends no file data.
        if matches!(item[0], b'<' | b'>') {
            let size = fields
                .next()
                .and_then(|v| std::str::from_utf8(v).ok())
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or("invalid rsync file length")?;
            self.bytes = self
                .bytes
                .checked_add(size)
                .ok_or("transfer size overflow")?;
        } else {
            fields.next();
        }
        if preview && self.preview.len() < PREVIEW_LIMIT {
            let path = if plan.directory {
                let name = display_name(fields.next().ok_or("missing rsync filename")?)?;
                plan.target.join(&name)
            } else {
                plan.target.clone()
            };
            self.preview.push(path.text().to_owned());
        }
        Ok(())
    }
}

async fn progress(mut stdout: ChildStdout, job: &Arc<Job>, plan: &Plan) -> Result<Changes> {
    let mut changes = Changes::default();
    let mut meter = Meter::new(job);
    let mut buffer = [0; 4096];
    let mut line = Vec::with_capacity(256);
    loop {
        let len = stdout.read(&mut buffer).await.map_err(message)?;
        if len == 0 {
            return Ok(changes);
        }
        for &byte in &buffer[..len] {
            if matches!(byte, b'\r' | b'\n') {
                if job.input.verify
                    && let Some(item) = line.strip_prefix(b"xhpc ")
                {
                    changes.record(item, plan, job.input.dry_run)?;
                } else if !job.input.dry_run
                    && let Some(bytes) = progress_bytes(&line)
                {
                    meter.update(bytes).await?;
                }
                line.clear();
            } else if line.len() < 32 * 1024 {
                line.push(byte);
            }
        }
    }
}

async fn terminate(child: &mut Child) {
    if let Some(id) = child.id() {
        #[cfg(unix)]
        if let Some(group) = rustix::process::Pid::from_raw(id as i32) {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::INT);
        }
        #[cfg(windows)]
        {
            let _ = timeout(
                Duration::from_secs(2),
                Command::new("taskkill.exe")
                    .args(["/F", "/T", "/PID"])
                    .arg(id.to_string())
                    .kill_on_drop(true)
                    .output(),
            )
            .await;
        }
        if timeout(Duration::from_secs(2), child.wait()).await.is_err() {
            let _ = child.kill().await;
        }
    }
}

async fn cancellation(job: &Job) {
    job.cancel.cancelled().await;
    // The last progress report can precede rename and the SSH exit status.
    // Give rsync a bounded chance to confirm completion before interrupting it.
    let finishing = {
        let progress = job.progress.lock().unwrap();
        progress.total > 0 && progress.bytes == progress.total
    };
    if finishing {
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

pub(super) async fn run(job: &Arc<Job>, config: Arc<Config>, plan: Plan) -> Result<super::Status> {
    let worker = job.clone();
    let (cmd, plan) =
        spawn_blocking(move || command(&config, &worker, &plan).map(|cmd| (cmd, plan)))
            .await
            .map_err(message)??;
    if job.cancel.is_cancelled() {
        return Ok(super::Status::Cancelled);
    }
    let mut child = Command::from(cmd)
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| format!("starting rsync: {err}"))?;
    job.connected.store(true, Ordering::Relaxed);
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let result = tokio::select! {
        biased;
        value = async {
            tokio::try_join!(manifest(stdin, &plan), progress(stdout, job, &plan), async { child.wait().await.map_err(message) })
        } => Some(value),
        _ = cancellation(job) => None,
    };
    match result {
        Some(Ok(((), mut changes, status))) if status.success() => {
            let mut progress = job.progress.lock().unwrap();
            if job.input.verify {
                progress.skipped += plan.files.len().saturating_sub(changes.files);
                progress.files = changes.files;
                progress.total = changes.bytes;
                if job.input.dry_run {
                    for dir in plan
                        .folders
                        .iter()
                        .take(PREVIEW_LIMIT - changes.preview.len())
                    {
                        changes
                            .preview
                            .push(plan.target.join(dir).text().to_owned());
                    }
                    progress.preview_truncated =
                        changes.preview.len() < changes.files + plan.folders.len();
                    progress.preview = changes.preview;
                }
            }
            if !job.input.dry_run {
                progress.bytes = progress.total;
            }
            Ok(super::Status::Completed)
        }
        Some(Ok(((), _, status))) => Err(format!(
            "DTN rsync failed ({status}), check transport and rsync compatibility"
        )),
        Some(Err(err)) => {
            terminate(&mut child).await;
            Err(err)
        }
        None => {
            terminate(&mut child).await;
            Ok(super::Status::Cancelled)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_preview_counts_data_and_metadata_separately() {
        let plan = Plan {
            source: Location::Local("data".into()),
            target: Location::Remote("/lab".into()),
            directory: true,
            files: vec![],
            folders: vec![],
        };
        let mut changes = Changes::default();
        changes.record(b"cd+++++++++ 96 sub/", &plan, true).unwrap();
        changes
            .record(br"<fc........ 42 sub/\#346\#225\#260 1", &plan, true)
            .unwrap();
        changes.record(b".f..t...... 10 same", &plan, true).unwrap();
        assert_eq!(changes.files, 2);
        assert_eq!(changes.bytes, 42);
        assert_eq!(changes.preview, ["/lab/sub/数 1", "/lab/same"]);
    }
}
