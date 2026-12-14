use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;
use tokio::task::spawn_blocking;
use xhpc_slurm::jobs::validate_job_id;

pub(super) struct Groups(PathBuf);
pub(super) type Labels = BTreeMap<String, String>;

pub(super) fn validate(group: &str) -> Result<(), String> {
    if group.trim().is_empty() || group.chars().any(char::is_control) {
        return Err("expected a non-blank group label without control characters".into());
    }
    Ok(())
}

/// An explicit task label overrides the label inherited from the array.
pub(super) fn label<'a>(labels: &'a Labels, id: &str) -> Option<&'a str> {
    labels
        .get(id)
        .or_else(|| labels.get(id.split_once('_')?.0))
        .map(String::as_str)
}

fn load(path: &Path) -> Result<Labels, String> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Labels::new()),
        Err(error) => return Err(format!("cannot read local job groups: {error}")),
    };
    let labels: Labels =
        serde_json::from_slice(&data).map_err(|e| format!("invalid local job groups: {e}"))?;
    for (id, group) in &labels {
        validate_job_id(id)?;
        validate(group)?;
    }
    Ok(labels)
}

impl Groups {
    pub(super) fn new(dir: &Path) -> Self {
        Self(dir.join("groups.json"))
    }

    pub(super) async fn load(&self) -> Result<Labels, String> {
        let path = self.0.clone();
        spawn_blocking(move || load(&path))
            .await
            .map_err(|e| e.to_string())?
    }

    pub(super) async fn assign(&self, ids: Vec<String>, group: String) -> Result<Labels, String> {
        validate(&group)?;
        if ids.is_empty() {
            return Err("assigning a group requires explicit job IDs".into());
        }
        for id in &ids {
            validate_job_id(id)?;
        }
        let path = self.0.clone();
        spawn_blocking(move || {
            let dir = path.parent().expect("group file has a parent");
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            // Lock a stable sibling. Replacing the label file must not replace
            // the lock another process is waiting on.
            let lock = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path.with_extension("lock"))
                .map_err(|e| e.to_string())?;
            lock.lock().map_err(|e| e.to_string())?;
            let mut labels = load(&path)?;
            for id in ids {
                labels.insert(id, group.clone());
            }
            let mut staged = NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
            serde_json::to_writer(&mut staged, &labels).map_err(|e| e.to_string())?;
            staged.as_file().sync_all().map_err(|e| e.to_string())?;
            staged.persist(path).map_err(|e| e.to_string())?;
            Ok(labels)
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_labels_survive_reopen_and_tasks_override_their_parent() {
        let dir = tempfile::tempdir().unwrap();
        let first = Groups::new(dir.path());
        let other = Groups::new(dir.path());
        let (a, b) = tokio::join!(
            first.assign(vec!["81".into()], "alpha".into()),
            other.assign(vec!["81_2".into()], "beta".into())
        );
        a.unwrap();
        b.unwrap();
        let labels = Groups::new(dir.path()).load().await.unwrap();
        assert_eq!(label(&labels, "81_2"), Some("beta"));
        assert_eq!(label(&labels, "81_3"), Some("alpha"));
        assert_eq!(label(&labels, "810_2"), None);
    }

    #[tokio::test]
    async fn invalid_assignment_leaves_existing_membership_intact() {
        let dir = tempfile::tempdir().unwrap();
        let groups = Groups::new(dir.path());
        groups
            .assign(vec!["77".into()], "team".into())
            .await
            .unwrap();
        assert!(
            groups
                .assign(vec!["77".into(), "--bad".into()], "other".into())
                .await
                .is_err()
        );
        assert_eq!(groups.load().await.unwrap()["77"], "team");
    }
}
