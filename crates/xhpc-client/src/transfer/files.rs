use super::{Result, message, policy};
use russh_sftp::{
    client::{SftpSession, error::Error},
    protocol::{FileAttributes, StatusCode},
};
use serde::{Deserialize, Serialize};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use tokio::{fs, io::AsyncRead};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Location {
    Local(PathBuf),
    Remote(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Stamp {
    pub size: u64,
    pub seconds: u64,
    pub nanos: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Directory,
    File(Stamp),
    Other,
}

fn local_kind(meta: &std::fs::Metadata) -> Result<Kind> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Ok(Kind::Other);
        }
    }
    if meta.is_dir() {
        return Ok(Kind::Directory);
    }
    if !meta.is_file() {
        return Ok(Kind::Other);
    }
    let time = meta
        .modified()
        .map_err(message)?
        .duration_since(UNIX_EPOCH)
        .map_err(message)?;
    Ok(Kind::File(Stamp {
        size: meta.len(),
        seconds: time.as_secs(),
        nanos: time.subsec_nanos(),
    }))
}

fn remote_kind(meta: &FileAttributes) -> Result<Kind> {
    if meta.is_dir() {
        return Ok(Kind::Directory);
    }
    if !meta.is_regular() {
        return Ok(Kind::Other);
    }
    Ok(Kind::File(Stamp {
        size: meta.size.ok_or("DTN did not return file size")?,
        seconds: meta
            .mtime
            .ok_or("DTN did not return modification time")?
            .into(),
        nanos: 0,
    }))
}

impl Location {
    pub(super) fn text(&self) -> &str {
        match self {
            Self::Local(path) => path.to_str().unwrap(),
            Self::Remote(path) => path,
        }
    }

    pub(super) fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(a), Self::Local(b)) => {
                let a = policy::folded(a);
                let b = policy::folded(b);
                a.starts_with(&b) || b.starts_with(&a)
            }
            (Self::Remote(a), Self::Remote(b)) => {
                Path::new(a).starts_with(b) || Path::new(b).starts_with(a)
            }
            _ => false,
        }
    }

    pub(super) fn join(&self, relative: &str) -> Self {
        if relative.is_empty() {
            return self.clone();
        }
        match self {
            Self::Local(path) => Self::Local(path.join(relative)),
            Self::Remote(path) => {
                Self::Remote(format!("{}/{relative}", path.trim_end_matches('/')))
            }
        }
    }

    pub(super) fn basename(&self) -> Result<&str> {
        Path::new(self.text())
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "expected a filename".into())
    }

    pub(super) fn parent(&self) -> Result<Self> {
        match self {
            Self::Local(path) => path.parent().map(|p| Self::Local(p.into())),
            Self::Remote(path) => path
                .rsplit_once('/')
                .filter(|(_, name)| !name.is_empty())
                .map(|(parent, _)| {
                    Self::Remote(if parent.is_empty() {
                        "/".into()
                    } else {
                        parent.into()
                    })
                }),
        }
        .ok_or_else(|| "expected a parent directory".into())
    }

    pub(super) async fn stat(&self, session: &SftpSession) -> Result<Option<Kind>> {
        match self {
            Self::Local(path) => match fs::symlink_metadata(path).await {
                Ok(meta) => local_kind(&meta).map(Some),
                Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
                Err(err) => Err(format!("{}: {err}", path.display())),
            },
            Self::Remote(path) => match session.symlink_metadata(path.as_str()).await {
                Ok(meta) => remote_kind(&meta).map(Some),
                Err(Error::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
                    Ok(None)
                }
                Err(err) => Err(format!("{path}: {err}")),
            },
        }
    }

    pub(super) async fn file(&self, session: &SftpSession) -> Result<Option<Stamp>> {
        match self.stat(session).await? {
            Some(Kind::File(stamp)) => Ok(Some(stamp)),
            None => Ok(None),
            _ => Err(format!("expected a regular file at {}", self.text())),
        }
    }

    // lstat each component before descending. Never treat permission errors,
    // symlinks (including dangling ones), or special files as missing paths.
    pub(super) async fn directory(&self, session: &SftpSession, create: bool) -> Result<bool> {
        let mut ancestors = Vec::new();
        let mut path = self.clone();
        while let Ok(parent) = path.parent() {
            ancestors.push(path);
            path = parent;
        }
        for dir in ancestors.into_iter().rev() {
            match dir.stat(session).await? {
                Some(Kind::Directory) => continue,
                Some(_) => return Err(format!("unsafe directory component {}", dir.text())),
                None if !create => return Ok(false),
                None => {}
            }
            let made = match &dir {
                Self::Local(path) => fs::create_dir(path).await.map_err(message),
                Self::Remote(path) => session.create_dir(path.as_str()).await.map_err(message),
            };
            // Independent transfers can need the same parent at the same time.
            if let Err(err) = made
                && dir.stat(session).await? != Some(Kind::Directory)
            {
                return Err(err);
            }
        }
        Ok(true)
    }

    pub(super) async fn children(&self, session: &SftpSession) -> Result<Vec<(String, Kind)>> {
        let mut children = Vec::new();
        match self {
            Self::Local(path) => {
                let mut entries = fs::read_dir(path).await.map_err(message)?;
                while let Some(entry) = entries.next_entry().await.map_err(message)? {
                    let name = entry
                        .file_name()
                        .into_string()
                        .map_err(|_| "non-UTF-8 filename")?;
                    policy::name(&name)?;
                    let meta = entry.metadata().await.map_err(message)?;
                    children.push((name, local_kind(&meta)?));
                }
            }
            Self::Remote(path) => {
                for entry in session.read_dir(path.as_str()).await.map_err(message)? {
                    let name = entry.file_name();
                    policy::name(&name)?;
                    children.push((name, remote_kind(&entry.metadata())?));
                }
            }
        }
        children.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        if children.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err("duplicate directory entry".into());
        }
        Ok(children)
    }

    pub(super) async fn reader(
        &self,
        session: &SftpSession,
    ) -> Result<Box<dyn AsyncRead + Unpin + Send>> {
        match self {
            Self::Local(path) => Ok(Box::new(fs::File::open(path).await.map_err(message)?)),
            Self::Remote(path) => Ok(Box::new(
                session.open(path.as_str()).await.map_err(message)?,
            )),
        }
    }

    pub(super) async fn publish(&self, session: &SftpSession, dest: &Self) -> Result<()> {
        match (self, dest) {
            (Self::Local(from), Self::Local(to)) => fs::rename(from, to).await.map_err(message),
            (Self::Remote(from), Self::Remote(to)) => {
                if !session
                    .posix_rename(from.as_str(), to.as_str())
                    .await
                    .map_err(message)?
                {
                    // Plain SFTP v3 rename cannot replace an existing file. Let
                    // that fail without ever removing the previous destination.
                    session
                        .rename(from.as_str(), to.as_str())
                        .await
                        .map_err(message)?;
                }
                Ok(())
            }
            _ => unreachable!(),
        }
    }
}
