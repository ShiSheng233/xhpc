use super::{
    Inner, Job, Location, Meter, Result, Stamp,
    files::Kind,
    message,
    policy::{self, Filters},
};
use crate::api::Direction;
use futures_util::{StreamExt, stream::FuturesOrdered};
use russh_sftp::{
    client::SftpSession,
    protocol::{FileAttributes, OpenFlags},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io::SeekFrom,
    path::Path,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWrite, AsyncWriteExt},
    task::spawn_blocking,
};

const CHUNK: usize = 128 * 1024;
pub(super) const PREVIEW_LIMIT: usize = 256;

pub(super) struct Item {
    pub relative: String,
    source: Stamp,
    target: Option<Stamp>,
}

pub(super) struct Plan {
    pub source: Location,
    pub target: Location,
    pub directory: bool,
    pub folders: Vec<String>,
    pub files: Vec<Item>,
}

impl Plan {
    async fn roots(session: &SftpSession, job: &Job, home: String) -> Result<(Self, Kind)> {
        let input = &job.input;
        let local = Location::Local(Path::new(&input.local).components().collect());
        let remote = Location::Remote(policy::remote_path(&input.remote, &home)?);
        let (source, mut target, trailing_slash) = if input.direction == Direction::Pull {
            (
                remote,
                local,
                input.local.ends_with(std::path::is_separator),
            )
        } else {
            (local, remote, input.remote.ends_with('/'))
        };
        if let Ok(parent) = source.parent() {
            parent.directory(session, false).await?;
        }
        if let Ok(parent) = target.parent() {
            parent.directory(session, false).await?;
        }
        let kind = source
            .stat(session)
            .await?
            .ok_or("transfer source does not exist")?;
        if kind == Kind::Other {
            return Err("source must be a regular file or directory, not a link".into());
        }
        let directory = kind == Kind::Directory;
        if directory && input.single_file {
            return Err("expected a single source file".into());
        }
        if !directory && (trailing_slash || target.stat(session).await? == Some(Kind::Directory)) {
            if input.single_file && input.direction == Direction::Pull {
                return Err("expected a local filename, not a directory".into());
            }
            target.directory(session, false).await?;
            target = target.join(source.basename()?);
        }
        // -s suppresses shell evaluation but remote rsync can still glob.
        if input.rsync {
            let remote = if input.direction == Direction::Pull {
                &source
            } else {
                &target
            };
            if remote.text().contains(['*', '?', '[']) {
                return Err("rsync requires a literal remote path".into());
            }
        }
        Ok((
            Self {
                source,
                target,
                directory,
                folders: Vec::new(),
                files: Vec::new(),
            },
            kind,
        ))
    }
}

impl Inner {
    pub(super) async fn prepare(
        &self,
        job: &Arc<Job>,
        session: &SftpSession,
        filters: Filters,
    ) -> Result<Option<Plan>> {
        let home = session.canonicalize(".").await.map_err(message)?;
        let mut manifest = Sha256::new();
        manifest.update(home.as_bytes());
        manifest.update([0]);
        let (mut plan, root) = Plan::roots(session, job, home).await?;
        self.reserve(job, plan.source.clone(), plan.target.clone())?;
        let upload = job.input.direction != Direction::Pull;
        let mut gitignore = if job.input.direction == Direction::Sync {
            Some(
                super::gitignore::Rules::parents(
                    Path::new(plan.source.text()),
                    plan.directory,
                    &self.protected,
                )
                .await?,
            )
        } else {
            None
        };
        manifest.update(self.config.transfer.host.as_bytes());
        manifest.update(self.config.transfer.port.to_be_bytes());
        for root in [&plan.source, &plan.target] {
            manifest.update(root.text().as_bytes());
            manifest.update([0]);
        }
        let mut pending = vec![(String::new(), root, true)];
        // Preserve traversal order for checkpoints and previews, but overlap DTN requests.
        // A SHA-256 comparison opens a pipelined reader, so bound those more tightly.
        let hash_files = job.input.verify && !job.input.rsync;
        let window = if hash_files { 2 } else { 16 };
        let previous = job.checkpoint.lock().unwrap().writing.clone();
        let mut checks = FuturesOrdered::new();
        let mut total = 0u64;
        let mut skipped = 0;
        let mut local_names = HashSet::new();
        while !pending.is_empty() || !checks.is_empty() {
            if pending.is_empty() || checks.len() == window {
                let next: Result<Option<Item>> = checks.next().await.unwrap();
                if let Some(item) = next? {
                    total = total
                        .checked_add(item.source.size)
                        .ok_or("transfer size overflow")?;
                    plan.files.push(item);
                } else {
                    skipped += 1;
                }
                continue;
            }
            let (relative, kind, parent_exists) = pending.pop().unwrap();
            let source = plan.source.join(&relative);
            let target = plan.target.join(&relative);
            let directory = kind == Kind::Directory;
            let (local, remote) = if upload {
                (&source, &target)
            } else {
                (&target, &source)
            };
            if self.protected.contains(local.text())
                || kind == Kind::Other
                || !filters.allowed(&relative, local.text(), remote.text(), directory, upload)
                || gitignore
                    .as_mut()
                    .is_some_and(|rules| rules.ignored(Path::new(local.text()), directory))
            {
                if relative.is_empty() {
                    return Err("protected, excluded or gitignored transfer path".into());
                }
                skipped += 1;
                continue;
            }
            let filter_path = if plan.directory {
                relative.as_str()
            } else {
                source.basename()?
            };
            let selected = filters.include(filter_path, directory);
            if !directory && !selected {
                skipped += 1;
                continue;
            }
            if !upload && !local_names.insert(relative.to_lowercase()) {
                return Err(format!("ambiguous local destination: {relative}"));
            }
            manifest.update(relative.as_bytes());
            manifest.update([0]);
            if directory {
                manifest.update([0]);
                let exists = if parent_exists {
                    match target.stat(session).await? {
                        Some(Kind::Directory) => true,
                        None => false,
                        _ => return Err(format!("unsafe directory destination {}", target.text())),
                    }
                } else {
                    false
                };
                if !exists && selected {
                    plan.folders.push(relative.clone());
                }
                let children = source.children(session).await?;
                if let Some(rules) = &mut gitignore {
                    rules
                        .descend(Path::new(source.text()), &children, &self.protected)
                        .await?;
                }
                for (name, child) in children.into_iter().rev() {
                    let child_path = if relative.is_empty() {
                        name
                    } else {
                        format!("{relative}/{name}")
                    };
                    pending.push((child_path, child, exists));
                }
                continue;
            }
            let Kind::File(stamp) = kind else {
                unreachable!()
            };
            if let Some(limit) = job.input.max_file_bytes
                && stamp.size > limit
            {
                return Err(format!(
                    "File exceeds the {limit}-byte limit. Start a new transfer with CLI or MCP."
                ));
            }
            manifest.update([1]);
            manifest.update(stamp.size.to_be_bytes());
            manifest.update(stamp.seconds.to_be_bytes());
            manifest.update(stamp.nanos.to_be_bytes());
            let previous = previous.as_ref();
            checks.push_back(async move {
                let existing = if parent_exists {
                    target.file(session).await?
                } else {
                    None
                };
                if let Some((writing, original)) = previous
                    && writing == &relative
                    && *original != existing
                {
                    let part = target.parent()?.join(&format!(".xhpc-{}.part", job.id));
                    if part.file(session).await?.is_some() {
                        return Err("destination changed while a partial was pending".into());
                    }
                }
                // rsync --checksum compares at each end without downloading the remote file.
                let same_stamp = existing.is_some_and(|other| {
                    other.size == stamp.size && other.seconds == stamp.seconds
                });
                if same_stamp
                    && (!job.input.verify
                        || hash_files && same_content(&source, &target, session).await?)
                {
                    return Ok(None);
                }
                Ok(Some(Item {
                    relative,
                    source: stamp,
                    target: existing,
                }))
            });
        }
        let fingerprint = hex::encode(manifest.finalize());
        {
            let mut checkpoint = job.checkpoint.lock().unwrap();
            if checkpoint
                .manifest
                .as_ref()
                .is_some_and(|saved| saved != &fingerprint)
            {
                return Err(
                    "source or DTN changed since interruption, start a new transfer".into(),
                );
            }
            checkpoint.manifest = Some(fingerprint);
        }
        {
            let mut progress = job.progress.lock().unwrap();
            progress.files = plan.files.len();
            progress.total = total;
            progress.skipped = skipped;
            if job.input.dry_run {
                for item in plan.files.iter().take(PREVIEW_LIMIT) {
                    progress
                        .preview
                        .push(plan.target.join(&item.relative).text().to_owned());
                }
                for dir in plan
                    .folders
                    .iter()
                    .take(PREVIEW_LIMIT - progress.preview.len())
                {
                    progress
                        .preview
                        .push(plan.target.join(dir).text().to_owned());
                }
                progress.preview_truncated =
                    progress.preview.len() < plan.files.len() + plan.folders.len();
            }
        }
        if plan.files.is_empty() && plan.folders.is_empty() {
            return Ok(None);
        }
        if !job.input.dry_run {
            job.save().await?;
        }
        if job.input.rsync {
            rsync_partials(job, session, &plan).await?;
            // DTN rsync 3.1.3 lacks --mkpath. Let --files-from handle descendants.
            if plan.directory {
                if !job.input.dry_run {
                    plan.target.directory(session, true).await?;
                }
            } else if !plan
                .target
                .parent()?
                .directory(session, !job.input.dry_run)
                .await?
            {
                // A dry run cannot chdir to a missing parent. The preview is complete.
                return Ok(None);
            }
            return Ok(Some(plan));
        }
        if !job.input.dry_run {
            for folder in &plan.folders {
                plan.target.join(folder).directory(session, true).await?;
            }
            let mut meter = Meter::new(job);
            let mut base = 0;
            for item in &plan.files {
                let source = plan.source.join(&item.relative);
                let target = plan.target.join(&item.relative);
                copy(session, &source, &target, item, &mut meter, base)
                    .await
                    .map_err(|e| format!("{}: {e}", source.text()))?;
                base += item.source.size;
            }
        }
        Ok(None)
    }
}

async fn rsync_partials(job: &Job, session: &SftpSession, plan: &Plan) -> Result<()> {
    let partial = format!(".xhpc-{}.rsync", job.id);
    let mut absent = HashSet::new();
    for item in &plan.files {
        let parent = item.relative.rsplit_once('/').map_or("", |(dir, _)| dir);
        if absent.contains(parent) {
            continue;
        }
        let target = plan.target.join(&item.relative);
        let dir = target.parent()?.join(&partial);
        match dir.stat(session).await? {
            None => {
                absent.insert(parent);
                continue;
            }
            Some(Kind::Directory) => {}
            _ => return Err("unsafe rsync partial directory".into()),
        }
        let part = dir.join(target.basename()?);
        if let Some(stamp) = part.file(session).await? {
            let mut source = plan.source.join(&item.relative).reader(session).await?;
            let mut dest = part.reader(session).await?;
            prefix(
                &mut source,
                &mut dest,
                stamp.size,
                item.source.size,
                &mut None,
            )
            .await?;
        }
    }
    Ok(())
}

async fn same_content(source: &Location, target: &Location, session: &SftpSession) -> Result<bool> {
    let (left, right) = tokio::try_join!(digest(source, session), digest(target, session))?;
    Ok(left == right)
}

async fn digest(location: &Location, session: &SftpSession) -> Result<[u8; 32]> {
    let mut reader = location.reader(session).await?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    loop {
        let len = reader.read(&mut buffer).await.map_err(message)?;
        if len == 0 {
            break;
        }
        hash.update(&buffer[..len]);
    }
    Ok(hash.finalize().into())
}

// A partial is never inferred from the length of the actual destination. Only
// our own staging file is eligible, and every existing byte must still match.
pub(super) async fn prefix(
    source: &mut (impl AsyncRead + Unpin),
    dest: &mut (impl AsyncRead + Unpin),
    mut offset: u64,
    size: u64,
    hash: &mut Option<Sha256>,
) -> Result<()> {
    if offset > size {
        return Err("partial file exceeds source size".into());
    }
    if offset == 0 {
        return Ok(());
    }
    let mut left = vec![0; CHUNK];
    let mut right = vec![0; CHUNK];
    while offset > 0 {
        let count = offset.min(CHUNK as u64) as usize;
        tokio::try_join!(
            source.read_exact(&mut left[..count]),
            dest.read_exact(&mut right[..count])
        )
        .map_err(message)?;
        if left[..count] != right[..count] {
            return Err("partial bytes do not match source".into());
        }
        if let Some(hash) = hash {
            hash.update(&left[..count]);
        }
        offset -= count as u64;
    }
    Ok(())
}

async fn stream(
    source: &mut (impl AsyncRead + Unpin),
    dest: &mut (impl AsyncRead + AsyncWrite + AsyncSeek + Unpin),
    size: u64,
    mut offset: u64,
    meter: &mut Meter<'_>,
    base: u64,
) -> Result<Option<Sha256>> {
    let mut hash = meter.job.input.verify.then(Sha256::new);
    prefix(source, dest, offset, size, &mut hash).await?;
    if offset > 0 {
        dest.seek(SeekFrom::Start(offset)).await.map_err(message)?;
        meter.resumed += offset;
        meter.update(base + offset).await?;
    }
    let mut buffer = vec![0; CHUNK];
    while offset < size {
        let count = (size - offset).min(CHUNK as u64) as usize;
        let len = source.read(&mut buffer[..count]).await.map_err(message)?;
        if len == 0 {
            return Err("source truncated during transfer".into());
        }
        dest.write_all(&buffer[..len]).await.map_err(message)?;
        if let Some(hash) = &mut hash {
            hash.update(&buffer[..len]);
        }
        offset += len as u64;
        meter.update(base + offset).await?;
    }
    Ok(hash)
}

async fn copy(
    session: &SftpSession,
    source: &Location,
    target: &Location,
    item: &Item,
    meter: &mut Meter<'_>,
    base: u64,
) -> Result<()> {
    let job = meter.job;
    let source_parent = source.parent()?;
    let parent = target.parent()?;
    let (_, parent_exists) = tokio::try_join!(
        source_parent.directory(session, false),
        parent.directory(session, false)
    )?;
    if source.file(session).await? != Some(item.source) {
        return Err("source changed during transfer".into());
    }
    if !parent_exists {
        parent.directory(session, true).await?;
    }
    let part = parent.join(&format!(".xhpc-{}.part", job.id));
    let partial = part.file(session).await?;
    let writing = (item.relative.clone(), item.target);
    if partial.is_some() {
        if job.checkpoint.lock().unwrap().writing.as_ref() != Some(&writing) {
            return Err("partial no longer matches destination".into());
        }
    } else {
        job.checkpoint.lock().unwrap().writing = Some(writing);
        job.save().await?;
    }
    let mut reader = source.reader(session).await?;
    let size = item.source.size;
    let offset = partial.map_or(0, |s| s.size);
    let hash = match &part {
        Location::Local(path) => {
            let mut options = fs::OpenOptions::new();
            options.read(true).write(true).create_new(partial.is_none());
            #[cfg(unix)]
            options.mode(0o600);
            let mut writer = options.open(path).await.map_err(message)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if writer.metadata().await.map_err(message)?.nlink() != 1 {
                    return Err("unsafe linked partial file".into());
                }
            }
            let hash = stream(&mut reader, &mut writer, size, offset, meter, base).await?;
            writer.flush().await.map_err(message)?;
            let file = writer.into_std().await;
            let time = UNIX_EPOCH + Duration::from_secs(item.source.seconds);
            spawn_blocking(move || file.set_modified(time))
                .await
                .map_err(message)?
                .map_err(message)?;
            hash
        }
        Location::Remote(path) => {
            let mut flags = OpenFlags::READ | OpenFlags::WRITE;
            if partial.is_none() {
                flags |= OpenFlags::CREATE | OpenFlags::EXCLUDE;
            }
            let mut attrs = FileAttributes::empty();
            attrs.permissions = Some(0o600);
            let mut writer = session
                .open_with_flags_and_attributes(path.as_str(), flags, attrs)
                .await
                .map_err(message)?;
            let hash = stream(&mut reader, &mut writer, size, offset, meter, base).await?;
            let mut times = FileAttributes::empty();
            let seconds = u32::try_from(item.source.seconds).map_err(message)?;
            times.atime = Some(seconds);
            times.mtime = Some(seconds);
            writer.set_metadata(times).await.map_err(message)?;
            // close checks every pending WRITE and CLOSE reply. SFTP flush would
            // additionally force a GPFS sync for each file in a bulk upload.
            writer.close().await.map_err(message)?;
            hash
        }
    };
    if source.file(session).await? != Some(item.source) {
        return Err("source changed during transfer".into());
    }
    if part
        .file(session)
        .await?
        .is_none_or(|stamp| stamp.size != size)
    {
        return Err("incomplete destination file".into());
    }
    if let Some(hash) = hash
        && digest(&part, session).await? != <[u8; 32]>::from(hash.finalize())
    {
        return Err("SHA-256 verification failed".into());
    }
    if target.file(session).await? != item.target {
        return Err("destination changed during transfer".into());
    }
    part.publish(session, target).await
}
