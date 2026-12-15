//! An edit version binds the entire file and its destination to this daemon.
//! No user text or long-lived session is stored in transfer history.
use super::{
    Connection, Inner, Location, Result, Transfers, edit_allowed, message, open_sftp, policy,
};
use crate::api::Edit;
use ring::hmac;
use russh_sftp::{
    client::SftpSession,
    protocol::{FileAttributes, OpenFlags},
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const EDIT_LIMIT: u64 = 2 * 1024 * 1024;
pub const EDIT_TOO_LARGE: &str = "editing is limited to 2 MiB";
const CONFLICT: &str = "edit conflict: remote file or permissions changed, reopen before saving";
const INVALID_TEXT: &str = "editing requires UTF-8 text without NUL bytes";

#[derive(Default)]
pub(super) struct Active {
    pub(super) reservation: Option<(Location, String)>,
    pub(super) connected: bool,
    pub(super) finished: CancellationToken,
}

impl Transfers {
    pub async fn edit(&self, input: Edit) -> Result<Value> {
        if !self.0.config.permissions.can_edit() {
            return Err("editing requires query, transfer and edit permissions".into());
        }
        if !edit_allowed(input.path()) {
            return Err("protected or invalid edit path".into());
        }
        if let Edit::Save { text, .. } = &input {
            check_text(text)?;
        }
        let id = Uuid::new_v4();
        {
            let mut registry = self.0.registry.lock().unwrap();
            if registry.closing {
                return Err("daemon is stopping".into());
            }
            registry.edits.insert(id, Active::default());
        }
        // Finish publication or remove the staging file even if the browser closes.
        let inner = self.0.clone();
        tokio::spawn(async move {
            let result = inner.run_edit(id, input).await;
            let active = inner.registry.lock().unwrap().edits.remove(&id).unwrap();
            active.finished.cancel();
            result
        })
        .await
        .map_err(message)?
    }
}

impl Inner {
    async fn run_edit(&self, id: Uuid, input: Edit) -> Result<Value> {
        let conn = Connection::connect(&self.config, &self.config.transfer).await?;
        self.registry
            .lock()
            .unwrap()
            .edits
            .get_mut(&id)
            .unwrap()
            .connected = true;
        let result = async {
            let session = open_sftp(&conn).await?;
            let result = self.edit_file(id, &session, input).await;
            let _ = session.close().await;
            result
        }
        .await;
        conn.close().await;
        result
    }

    pub(super) async fn edit_file(
        &self,
        id: Uuid,
        session: &SftpSession,
        input: Edit,
    ) -> Result<Value> {
        let home = session.canonicalize(".").await.map_err(message)?;
        let path = policy::remote_path(input.path(), &home)?;
        if !edit_allowed(&path) {
            return Err("protected or invalid edit path".into());
        }
        let target = Location::Remote(path.clone());
        self.registry
            .lock()
            .unwrap()
            .reserve_edit(id, &target, home)?;
        let original = attributes(session, &target).await?;
        let text = match input {
            Edit::Open { .. } => read_text(session, &path, &original).await?,
            Edit::Save { version, text, .. } => {
                self.replace(session, &target, &original, &version, &text)
                    .await?;
                text
            }
        };
        let version = self.version(&path, &original, &text);
        let mut data = serde_json::json!({});
        data["path"] = path.into();
        data["version"] = version.into();
        data["text"] = text.into();
        Ok(data)
    }

    async fn replace(
        &self,
        session: &SftpSession,
        target: &Location,
        original: &FileAttributes,
        version: &str,
        text: &str,
    ) -> Result<()> {
        let part = target
            .parent()?
            .join(&format!(".xhpc-tx_edit_{}.part", Uuid::new_v4().simple()));
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(0o600);
        let mut writer = session
            .open_with_flags_and_attributes(
                part.text(),
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                attrs,
            )
            .await
            .map_err(message)?;
        let result: Result<()> = async {
            writer.write_all(text.as_bytes()).await.map_err(message)?;
            // russh-sftp flush drains write replies and issues fsync when advertised.
            writer.flush().await.map_err(message)?;
            let staged = writer.metadata().await.map_err(message)?;
            if staged.uid != original.uid || staged.gid != original.gid {
                return Err("cannot preserve the original owner and group".into());
            }
            if read_text(session, part.text(), &staged).await? != text {
                return Err("staged file verification failed".into());
            }
            // Rename is atomic but not conditional. Check the entire old file,
            // including same-size changes, immediately before publication.
            let current = attributes(session, target).await?;
            let previous = read_text(session, target.text(), &current).await?;
            if !same_access(&current, original)
                || self.version(target.text(), &current, &previous) != version
            {
                return Err(CONFLICT.into());
            }
            let mut mode = FileAttributes::empty();
            mode.permissions = original.permissions.map(|bits| bits & 0o777);
            writer.set_metadata(mode).await.map_err(message)?;
            writer.close().await.map_err(message)?;
            let ready = session
                .symlink_metadata(part.text())
                .await
                .map_err(message)?;
            if !same_access(&ready, original) || ready.size != staged.size {
                return Err("staged file permissions or size changed".into());
            }
            match session.posix_rename(part.text(), target.text()).await {
                Ok(true) => Ok(()),
                Ok(false) => Err("DTN does not support atomic file replacement".into()),
                Err(e @ russh_sftp::client::error::Error::Status(_)) => Err(message(e)),
                Err(e) => Err(format!(
                    "save_unknown: lost DTN rename acknowledgement ({e})"
                )),
            }
        }
        .await;
        if result.is_err() {
            let _ = session.remove_file(part.text()).await;
        }
        result
    }

    fn version(&self, path: &str, attrs: &FileAttributes, text: &str) -> String {
        let mut mac = hmac::Context::with_key(&self.edit_key);
        mac.update(path.as_bytes());
        mac.update(&[0]);
        for field in [attrs.uid, attrs.gid, attrs.permissions] {
            mac.update(&field.unwrap().to_be_bytes());
        }
        mac.update(text.as_bytes());
        hex::encode(mac.sign().as_ref())
    }
}

fn same_access(a: &FileAttributes, b: &FileAttributes) -> bool {
    a.permissions == b.permissions && a.uid == b.uid && a.gid == b.gid
}

async fn attributes(session: &SftpSession, path: &Location) -> Result<FileAttributes> {
    if !path.parent()?.directory(session, false).await? {
        return Err("remote directory does not exist".into());
    }
    let attrs = session
        .symlink_metadata(path.text())
        .await
        .map_err(message)?;
    if !attrs.is_regular() || attrs.uid.is_none() || attrs.gid.is_none() {
        return Err("editing requires a regular file with known owner and group".into());
    }
    let mode = attrs.permissions.unwrap();
    if mode & 0o7000 != 0 || mode & 0o200 == 0 {
        return Err("editing requires an owner-writable file without special mode bits".into());
    }
    Ok(attrs)
}

fn check_text(text: &str) -> Result<()> {
    if text.len() as u64 > EDIT_LIMIT {
        return Err(EDIT_TOO_LARGE.into());
    }
    if text.contains('\0') {
        return Err(INVALID_TEXT.into());
    }
    Ok(())
}

async fn read_text(session: &SftpSession, path: &str, attrs: &FileAttributes) -> Result<String> {
    let size = attrs.size.ok_or("DTN did not report file size")?;
    if size > EDIT_LIMIT {
        return Err(EDIT_TOO_LARGE.into());
    }
    let mut file = session.open(path).await.map_err(message)?;
    let opened = file.metadata().await.map_err(message)?;
    if !opened.is_regular()
        || !same_access(&opened, attrs)
        || opened.size != attrs.size
        || opened.mtime != attrs.mtime
    {
        return Err(CONFLICT.into());
    }
    let mut bytes = Vec::with_capacity(size as usize + 1);
    (&mut file)
        .take(EDIT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(message)?;
    file.close().await.map_err(message)?;
    if bytes.len() as u64 != size {
        return Err(CONFLICT.into());
    }
    let text = String::from_utf8(bytes).map_err(|_| INVALID_TEXT)?;
    check_text(&text)?;
    Ok(text)
}
