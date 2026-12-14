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
        Location::Remote(path) => {
            // -s suppresses shell evaluation but remote rsync can still glob.
            if path.contains(['*', '?', '[']) {
                return Err("rsync requires a literal remote path".into());
            }
            format!("{host}:{path}")
        }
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
            "--mkpath",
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
    bytes.replace(',', "").parse().ok()
}

async fn progress(mut stdout: ChildStdout, job: &Arc<Job>) -> Result<()> {
    let mut meter = Meter::new(job);
    let mut buffer = [0; 4096];
    let mut line = Vec::with_capacity(256);
    loop {
        let len = stdout.read(&mut buffer).await.map_err(message)?;
        if len == 0 {
            return Ok(());
        }
        for &byte in &buffer[..len] {
            if matches!(byte, b'\r' | b'\n') {
                if !job.input.dry_run
                    && let Some(bytes) = progress_bytes(&line)
                {
                    meter.update(bytes).await?;
                }
                line.clear();
            } else if line.len() < 256 {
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

pub(super) async fn run(job: &Arc<Job>, config: Arc<Config>, plan: Plan) -> Result<()> {
    let worker = job.clone();
    let (cmd, plan) =
        spawn_blocking(move || command(&config, &worker, &plan).map(|cmd| (cmd, plan)))
            .await
            .map_err(message)??;
    if job.cancel.is_cancelled() {
        return Ok(());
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
        _ = job.cancel.cancelled() => None,
        value = async {
            tokio::try_join!(manifest(stdin, &plan), progress(stdout, job), async { child.wait().await.map_err(message) })
        } => Some(value),
    };
    match result {
        Some(Ok(((), (), status))) if status.success() => {
            if !job.input.dry_run {
                let mut progress = job.progress.lock().unwrap();
                progress.bytes = progress.total;
            }
            Ok(())
        }
        Some(Ok(((), (), status))) => Err(format!(
            "DTN rsync failed ({status}), check transport and rsync compatibility"
        )),
        Some(Err(err)) => {
            terminate(&mut child).await;
            Err(err)
        }
        None => {
            terminate(&mut child).await;
            Ok(())
        }
    }
}
