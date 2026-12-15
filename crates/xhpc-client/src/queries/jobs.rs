use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap, HashSet},
};

use serde_json::{Value, json};
use xhpc_slurm::jobs::{Job, merge_jobs, queue_jobs, validate_job_id};

use super::{Queries, groups};
use crate::{Plan, api::Jobs};

// Slurm annotates live IDs with time offsets and the dependency state. Only
// aftercorr implicitly refers to the corresponding upstream array index.
pub(super) fn upstream<'a>(id: &'a str, dependency: &'a str) -> impl Iterator<Item = Cow<'a, str>> {
    let task = id.split_once('_').map(|(_, task)| task);
    dependency.split([',', '?']).flat_map(move |clause| {
        let clause = clause.trim();
        let (kind, sources) = clause.split_once(':').unwrap_or(("", clause));
        sources.split(':').filter_map(move |field| {
            let source = field.trim().split(['+', '(']).next()?;
            validate_job_id(source).ok()?;
            if kind == "aftercorr"
                && !source.contains('_')
                && let Some(index) = task
            {
                Some(Cow::Owned(format!("{source}_{index}")))
            } else {
                Some(Cow::Borrowed(source))
            }
        })
    })
}

// Keep dependencies on a whole array separate from dependencies on an
// individual task. A failed sibling should not implicate an unrelated task.
#[derive(Default)]
struct Downstream {
    direct: HashMap<String, BTreeSet<String>>,
    children: HashMap<String, BTreeSet<String>>,
}

impl Downstream {
    fn from_queue(queue: &[Job]) -> Self {
        let mut result = Self::default();
        for job in queue {
            let Some(dependency) = job.dependency.as_deref() else {
                continue;
            };
            for key in upstream(&job.id, dependency) {
                if let Some((parent, _)) = key.split_once('_') {
                    result
                        .children
                        .entry(parent.into())
                        .or_default()
                        .insert(job.id.clone());
                }
                result
                    .direct
                    .entry(key.into_owned())
                    .or_default()
                    .insert(job.id.clone());
            }
        }
        result
    }

    fn visible(&self, id: &str) -> Vec<&str> {
        let extra = match id.split_once('_') {
            Some((parent, _)) => self.direct.get(parent),
            None => self.children.get(id),
        };
        let mut related: Vec<_> = self
            .direct
            .get(id)
            .into_iter()
            .chain(extra)
            .flatten()
            .map(String::as_str)
            .collect();
        related.sort_unstable();
        related.dedup();
        related
    }
}

fn job_row(job: &Job, labels: &groups::Labels) -> Result<Value, String> {
    let mut row = serde_json::to_value(job).map_err(|e| e.to_string())?;
    let experiment = groups::experiment(labels, &job.id);
    if let Some(data) = experiment {
        row["experiment"] = json!(data);
    }
    // A requested dependency may already have cleared. Never put it into the
    // scheduler's live dependency field or count it as a blocked downstream job.
    let dependency = job.dependency.as_deref().or_else(|| {
        if job.is_finished() {
            experiment?.dependency.as_deref()
        } else {
            None
        }
    });
    if let Some(expression) = dependency {
        row["upstream"] = upstream(&job.id, expression)
            .map(|id| Value::String(id.into_owned()))
            .collect();
    }
    Ok(row)
}

fn failed(job: &Job) -> bool {
    job.is_finished()
        && (job.state != "COMPLETED" || job.exit_code.as_deref().is_some_and(|code| code != "0:0"))
}

fn accounting_plan(
    input: &Jobs,
    labels: &groups::Labels,
    queue: &[Job],
) -> Result<Option<Plan>, String> {
    if !input.ids.is_empty() {
        if !input.history {
            let live: HashSet<_> = queue.iter().map(|job| job.id.as_str()).collect();
            if input.ids.iter().all(|id| live.contains(id.as_str())) {
                return Ok(None);
            }
        }
        return Plan::accounting(&input.ids).map(Some);
    }
    if !input.history {
        return Ok(None);
    }
    if let Some(group) = &input.group {
        let ids: Vec<_> = labels
            .iter()
            .filter(|(_, membership)| membership.group() == group)
            .map(|(id, _)| id.clone())
            .collect();
        if ids.is_empty() {
            return Ok(None);
        }
        return Plan::accounting(&ids).map(Some);
    }
    Plan::history().map(Some)
}

impl Queries {
    pub async fn jobs(&self, input: Jobs, max_file_bytes: Option<u64>) -> Result<Value, String> {
        let plan = Plan::queue(&input.ids)?;
        plan.authorize(&self.login.config().permissions)?;
        if let Some(group) = input.group.as_deref() {
            groups::validate(group)?;
        }
        if input.assign {
            let group = input.group.ok_or("assign requires a group label")?;
            self.groups.assign(input.ids.clone(), group.clone()).await?;
            return Ok(json!({"ids":input.ids, "group":group}));
        }
        let labels = self.groups.load().await?;
        if let Some(group) = &input.group
            && !labels
                .values()
                .any(|membership| membership.group() == group)
        {
            return Ok(Value::Array(Vec::new()));
        }
        let queue = queue_jobs(&self.query("squeue", plan).await?)?;
        let downstream = Downstream::from_queue(&queue);
        let accounting = match accounting_plan(&input, &labels, &queue)? {
            Some(plan) => self.query("sacct", plan).await?,
            None => String::new(),
        };
        let mut jobs = merge_jobs(&input.ids, queue, &accounting)?;
        jobs.retain_mut(|job| {
            let label = groups::label(&labels, &job.id);
            if input
                .group
                .as_deref()
                .is_some_and(|group| Some(group) != label)
            {
                return false;
            }
            job.group = label.map(str::to_owned);
            true
        });

        // Query historical metadata in one batch even if many jobs failed.
        // A missing log must never discard a confirmed scheduler state.
        let inspect_failures = input.details || !input.ids.is_empty();
        let history_ids: Vec<_> = jobs
            .iter()
            .filter(|job| {
                ((inspect_failures && failed(job)) || (input.details && job.is_finished()))
                    && validate_job_id(&job.id).is_ok()
            })
            .map(|job| job.id.clone())
            .collect();
        let mut history = self.accounting_info(&history_ids).await;
        let mut rows = Vec::with_capacity(jobs.len());
        for mut job in jobs {
            let failure = inspect_failures && failed(&job);
            let mut details = None;
            if !job.is_array_parent() && (input.details || failure) {
                let mut info = history
                    .as_mut()
                    .ok()
                    .and_then(|records| records.remove(&job.id));
                let mut error = history.as_ref().err().cloned();
                // Use live details for a requested inspection and for recently
                // finished jobs whose accounting server lacks log path fields.
                if !job.is_finished()
                    || input.details && !input.ids.is_empty()
                    || info
                        .as_ref()
                        .is_none_or(|data| data.get("StdOut").is_none())
                {
                    match self.control_info(&job.id).await {
                        Ok(Some(live)) => info = Some(live),
                        Ok(None) => {}
                        Err(e) => error = Some(e),
                    }
                }
                let mut data = if let Some(info) = info {
                    if job.dependency.is_none() {
                        job.dependency = info.get("Dependency").map(str::to_owned);
                    }
                    if job.reason.is_none() {
                        job.reason = info.get("Reason").map(str::to_owned);
                    }
                    info.details(&job.id)
                } else {
                    json!({"error":error.unwrap_or_else(|| "No detailed job record available from Slurm".into())})
                };
                if failure {
                    self.diagnose(&job.id, &mut data, max_file_bytes).await;
                }
                details = Some(data);
            }
            let mut row = job_row(&job, &labels)?;
            if let Some(details) = details {
                row["details"] = details;
            }
            let related = downstream.visible(&job.id);
            if failure || input.details || !related.is_empty() {
                row["downstream"] = json!(related);
            }
            rows.push(row);
        }
        Ok(Value::Array(rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_dependencies_respects_alternatives_offsets_and_exact_array_tasks() {
        let queue = queue_jobs("91|PENDING|Dependency|afterok:8_3:18?after:14+2(unfulfilled)|||\n92_2|PENDING|Dependency|aftercorr:8|||\n93|PENDING|DependencyNeverSatisfied|afterok:8(failed),afterany:14|||").unwrap();
        let downstream = Downstream::from_queue(&queue);
        assert_eq!(downstream.visible("8_2"), ["92_2", "93"]);
        assert_eq!(downstream.visible("8_3"), ["91", "93"]);
        assert_eq!(downstream.visible("8"), ["91", "92_2", "93"]);
        assert_eq!(downstream.visible("14"), ["91", "93"]);
        assert!(downstream.visible("1").is_empty());
    }

    #[test]
    fn distinguishes_requested_dependencies_from_active_and_completed_edges() {
        let labels: groups::Labels = serde_json::from_value(json!({
            "92": {"group":"train", "experiment":{
                "submitted_at":1, "resources":{}, "dependency":"aftercorr:8:9?afterok:12_5"
            }},
            "92_02":"other"
        }))
        .unwrap();
        let mut job = Job {
            id: "92_02".into(),
            state: "RUNNING".into(),
            ..Job::default()
        };
        let row = job_row(&job, &labels).unwrap();
        assert_eq!(
            row["experiment"]["dependency"],
            "aftercorr:8:9?afterok:12_5"
        );
        assert!(row.get("upstream").is_none());
        job.state = "COMPLETED".into();
        let row = job_row(&job, &labels).unwrap();
        assert_eq!(row["upstream"], json!(["8_02", "9_02", "12_5"]));
        assert!(row["dependency"].is_null());
        job.dependency = Some("afterok:17_04(unfulfilled):20,after:45+10?singleton".into());
        assert_eq!(
            job_row(&job, &labels).unwrap()["upstream"],
            json!(["17_04", "20", "45"])
        );
        job.state = "PENDING".into();
        job.dependency = Some("aftercorr:11:12_3".into());
        assert_eq!(
            job_row(&job, &labels).unwrap()["upstream"],
            json!(["11_02", "12_3"])
        );
        job.id = "101".into();
        let row = job_row(&job, &labels).unwrap();
        assert_eq!(row["upstream"], json!(["11", "12_3"]));
        assert!(row.get("experiment").is_none());
    }

    #[test]
    fn history_query_is_batched_and_skips_fully_live_selections() {
        let queue = queue_jobs("75_1|RUNNING|||||\n75_2|PENDING|Priority||||").unwrap();
        let mut request = Jobs {
            ids: vec!["75_1".into(), "75_2".into()],
            ..Jobs::default()
        };
        let labels = groups::Labels::new();
        assert!(
            accounting_plan(&request, &labels, &queue)
                .unwrap()
                .is_none()
        );
        request.ids.push("76".into());
        let plan = accounting_plan(&request, &labels, &queue).unwrap().unwrap();
        assert!(plan.preview().contains("--jobs 75_1,75_2,76"));
        let rows = merge_jobs(&request.ids, queue, "76|COMPLETED||1:0|||").unwrap();
        assert!(!failed(&rows[0]));
        assert!(failed(&rows[2]));
    }
}
