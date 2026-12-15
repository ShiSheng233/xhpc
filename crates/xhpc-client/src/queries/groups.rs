use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::task::spawn_blocking;
use xhpc_slurm::jobs::validate_job_id;

use super::experiment::Experiment;

pub(super) struct Groups(PathBuf);
pub(super) type Labels = BTreeMap<String, Membership>;

// Label-only assignments keep the original groups.json representation.
#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum Membership {
    Label(String),
    Submission {
        group: String,
        experiment: Box<Experiment>,
    },
}

impl Membership {
    pub(super) fn group(&self) -> &str {
        match self {
            Self::Label(group) | Self::Submission { group, .. } => group,
        }
    }

    fn experiment(&self) -> Option<&Experiment> {
        match self {
            Self::Label(_) => None,
            Self::Submission { experiment, .. } => Some(experiment),
        }
    }
}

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
        .map(Membership::group)
}

// Relabeling an individual task changes its group, not its submission.
pub(super) fn experiment<'a>(labels: &'a Labels, id: &str) -> Option<&'a Experiment> {
    labels.get(id).and_then(Membership::experiment).or_else(|| {
        let (parent, _) = id.split_once('_')?;
        labels.get(parent)?.experiment()
    })
}

fn load(path: &Path) -> Result<Labels, String> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Labels::new()),
        Err(error) => return Err(format!("cannot read local job groups: {error}")),
    };
    let labels: Labels =
        serde_json::from_slice(&data).map_err(|e| format!("invalid local job groups: {e}"))?;
    for (id, membership) in &labels {
        validate_job_id(id)?;
        validate(membership.group())?;
        if let Some(experiment) = membership.experiment() {
            experiment.validate()?;
        }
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

    pub(super) async fn outputs(&self, group: &str) -> Result<Vec<String>, String> {
        validate(group)?;
        let labels = self.load().await?;
        let paths: BTreeSet<_> = labels
            .iter()
            .filter(|(_, membership)| membership.group() == group)
            .filter_map(|(id, _)| experiment(&labels, id)?.output_dir.as_deref())
            .collect();
        Ok(paths.into_iter().map(str::to_owned).collect())
    }

    pub(super) async fn record(
        &self,
        id: String,
        group: String,
        experiment: Experiment,
    ) -> Result<(), String> {
        self.update(move |labels| {
            labels.insert(
                id,
                Membership::Submission {
                    group,
                    experiment: Box::new(experiment),
                },
            );
        })
        .await
    }

    pub(super) async fn assign(&self, ids: Vec<String>, group: String) -> Result<(), String> {
        validate(&group)?;
        if ids.is_empty() {
            return Err("assigning a group requires explicit job IDs".into());
        }
        for id in &ids {
            validate_job_id(id)?;
        }
        self.update(move |labels| {
            for id in ids {
                match labels
                    .entry(id)
                    .or_insert_with(|| Membership::Label(String::new()))
                {
                    Membership::Label(label) | Membership::Submission { group: label, .. } => {
                        label.clone_from(&group);
                    }
                }
            }
        })
        .await
    }

    async fn update(&self, edit: impl FnOnce(&mut Labels) + Send + 'static) -> Result<(), String> {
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
            edit(&mut labels);
            let mut staged = NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
            serde_json::to_writer(&mut staged, &labels).map_err(|e| e.to_string())?;
            staged.as_file().sync_all().map_err(|e| e.to_string())?;
            staged.persist(path).map_err(|e| e.to_string())?;
            Ok(())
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
        assert_eq!(label(&groups.load().await.unwrap(), "77"), Some("team"));
    }

    #[tokio::test]
    async fn relabeling_preserves_submissions_and_task_outputs_across_reopen() {
        use crate::api::Sbatch;

        let dir = tempfile::tempdir().unwrap();
        let groups = Groups::new(dir.path());
        fs::write(&groups.0, r#"{"41":"old"}"#).unwrap();
        for (id, path) in [
            ("42", "~/runs/b"),
            ("43", "/scratch/a"),
            ("44", "/scratch/a"),
        ] {
            let mut input = Sbatch {
                group: Some("old".into()),
                revision: Some("abc123".into()),
                cwd: Some("~/work".into()),
                script: Some("run.sh".into()),
                output_dir: Some(path.into()),
                ..Default::default()
            };
            let (group, data) = Experiment::prepare(&mut input).unwrap().unwrap();
            groups.record(id.into(), group, data).await.unwrap();
        }
        groups
            .assign(vec!["42_1".into()], "task".into())
            .await
            .unwrap();
        let reopened = Groups::new(dir.path());
        let labels = reopened.load().await.unwrap();
        assert_eq!(label(&labels, "41"), Some("old"));
        assert!(experiment(&labels, "41").is_none());
        assert_eq!(label(&labels, "42_1"), Some("task"));
        let saved = serde_json::json!(experiment(&labels, "42_1").unwrap());
        assert_eq!(saved["revision"], "abc123");
        assert_eq!(saved["cwd"], "~/work");
        assert_eq!(saved["script"], "run.sh");
        assert!(saved["submitted_at"].as_u64().unwrap() > 0);
        assert_eq!(reopened.outputs("task").await.unwrap(), ["~/runs/b"]);
        assert_eq!(
            reopened.outputs("old").await.unwrap(),
            ["/scratch/a", "~/runs/b"]
        );
        reopened
            .assign(vec!["42".into()], "new".into())
            .await
            .unwrap();
        assert_eq!(groups.outputs("old").await.unwrap(), ["/scratch/a"]);
        assert_eq!(groups.outputs("new").await.unwrap(), ["~/runs/b"]);
        assert_eq!(groups.outputs("task").await.unwrap(), ["~/runs/b"]);
        assert!(groups.outputs("none").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn invalid_output_in_saved_record_cannot_be_pulled() {
        let dir = tempfile::tempdir().unwrap();
        let groups = Groups::new(dir.path());
        fs::write(&groups.0, r#"{"7":{"group":"lab","experiment":{"resources":{},"submitted_at":1,"output_dir":"~/unsafe/.."}}}"#).unwrap();
        assert!(groups.outputs("lab").await.is_err());
        assert!(groups.assign(vec!["8".into()], "lab".into()).await.is_err());
    }
}
