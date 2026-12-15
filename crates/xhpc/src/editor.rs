use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::process::Command;
use xhpc_client::{
    api::{Edit, Request},
    transfer::EDIT_LIMIT,
};

use crate::ipc::Client;

#[derive(Deserialize)]
struct Document {
    path: String,
    version: String,
    text: String,
}

fn editor_command(value: &str) -> Result<Command, String> {
    let words = shell_words::split(value).map_err(|e| format!("invalid editor command: {e}"))?;
    let (program, args) = words
        .split_first()
        .filter(|(program, _)| !program.is_empty())
        .ok_or("empty editor command")?;
    let mut command = Command::new(program);
    command.args(args).env_remove("HPC_PASSWORD");
    Ok(command)
}

fn create_draft(remote: &str, text: &str) -> io::Result<(TempDir, PathBuf)> {
    // Editors may replace the file or leave backups alongside it.
    let mut builder = tempfile::Builder::new();
    builder.prefix("xhpc-edit-");
    let mut options = File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        builder.permissions(std::fs::Permissions::from_mode(0o700));
        options.mode(0o600);
    }
    let dir = builder.tempdir()?;
    let mut path = dir.path().join("draft");
    if let Some(ext) = Path::new(remote).extension().and_then(|e| e.to_str())
        && ext.len() <= 16
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        path.set_extension(ext);
    }
    options
        .write(true)
        .create_new(true)
        .open(&path)?
        .write_all(text.as_bytes())?;
    Ok((dir, path))
}

fn read_draft(path: &Path) -> io::Result<String> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("draft must be a regular file"));
    }
    let mut text = String::with_capacity(metadata.len().min(EDIT_LIMIT) as usize);
    File::open(path)?
        .take(EDIT_LIMIT + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > EDIT_LIMIT {
        return Err(io::Error::other("draft exceeds 2 MiB"));
    }
    Ok(text)
}

pub async fn edit(client: &Client, path: String) -> Result<i32, String> {
    let value = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|key| env::var(key).ok())
        .find(|s| !s.trim().is_empty());
    let default = if cfg!(windows) { "notepad.exe" } else { "vi" };
    let mut editor = editor_command(value.as_deref().unwrap_or(default))?;
    let data = client.call(Request::Edit(Edit::Open { path })).await?;
    let doc: Document = serde_json::from_value(data).map_err(|e| e.to_string())?;
    let (dir, draft) = create_draft(&doc.path, &doc.text)
        .map_err(|e| format!("cannot create local draft: {e}"))?;
    let status = editor
        .arg(&draft)
        .status()
        .await
        .map_err(|e| format!("cannot run editor: {e}"))?;
    let keep = |error: String| {
        let _ = dir.keep();
        format!("{error}\nLocal draft kept at {}", draft.display())
    };
    let text = match read_draft(&draft) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err("edit cancelled: local draft removed".into());
        }
        Err(e) => return Err(keep(format!("cannot read local draft: {e}"))),
    };
    if !status.success() {
        let error = format!("edit cancelled: editor exited with {status}");
        return Err(if text == doc.text { error } else { keep(error) });
    }
    if text == doc.text {
        eprintln!("xhpc: no changes");
        return Ok(0);
    }
    let submitted = Sha256::digest(text.as_bytes());
    let result = client
        .call(Request::Edit(Edit::Save {
            path: doc.path.clone(),
            version: doc.version,
            text,
        }))
        .await;
    if let Err(error) = result {
        if !error.starts_with("save_unknown:") {
            return Err(keep(error));
        }
        match client
            .call(Request::Edit(Edit::Open { path: doc.path }))
            .await
        {
            Ok(remote)
                if remote["text"]
                    .as_str()
                    .is_some_and(|s| Sha256::digest(s.as_bytes()) == submitted) =>
            {
                eprintln!("xhpc: remote content matches the submitted draft after reconnecting");
                return Ok(0);
            }
            Ok(_) => {
                return Err(keep(format!(
                    "{error}\nRemote content differs from the submitted draft. No retry was made."
                )));
            }
            Err(check) => {
                return Err(keep(format!(
                    "{error}\nCannot verify remote content: {check}"
                )));
            }
        }
    }
    eprintln!("xhpc: saved remote file");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn editor_arguments_remain_literal() {
        let command = editor_command(r#""my editor" --wait '$(echo hello)'"#).unwrap();
        let command = command.as_std();
        assert_eq!(command.get_program(), "my editor");
        assert!(command.get_args().eq(["--wait", "$(echo hello)"]));
        assert!(editor_command("editor 'unfinished").is_err());
    }

    #[test]
    fn draft_preserves_bytes_and_reads_editor_replacements() {
        let original = "\u{feff}one\r\ntwo";
        let (dir, path) = create_draft("/tmp/--unsafe name.py", original).unwrap();
        assert_eq!(path, dir.path().join("draft.py"));
        assert_eq!(read_draft(&path).unwrap(), original);
        let replacement = dir.path().join("replacement");
        fs::write(&replacement, "edited\r\n").unwrap();
        fs::rename(replacement, &path).unwrap();
        assert_eq!(read_draft(&path).unwrap(), "edited\r\n");
    }

    #[test]
    fn unsafe_extension_and_oversize_draft() {
        let (dir, path) = create_draft("/tmp/a.b:stream", "").unwrap();
        assert_eq!(path, dir.path().join("draft"));
        File::create(&path)
            .unwrap()
            .set_len(EDIT_LIMIT + 1)
            .unwrap();
        assert!(read_draft(&path).is_err());
    }
}
