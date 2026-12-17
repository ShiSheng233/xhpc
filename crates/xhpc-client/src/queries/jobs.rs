use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap, HashSet},
};

use serde_json::{Value, json};
use xhpc_slurm::jobs::{Job, merge_jobs, queue_jobs, validate_job_id};

use super::{Queries, QuerySource, groups};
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

fn job_row(job: &Job, labels: &groups::Labels, dashboard_list: bool) -> Result<Value, String> {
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
    // A running job may have cleared some or all of its prerequisites.
    // Keep these graph edges distinct from Slurm's outstanding dependencies.
    if dashboard_list
        && let Some(requested) = experiment.and_then(|data| data.dependency.as_deref())
        && Some(requested) != dependency
    {
        row["requested_upstream"] = upstream(&job.id, requested)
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
    dashboard_list: bool,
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
    if !(input.history || dashboard_list && input.group.is_some()) {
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

// Retain local submissions during the gap between squeue and sacct. An
// expanded array already represents its parent, even if tasks were relabeled.
fn retain_submissions(jobs: &mut Vec<Job>, labels: &groups::Labels, group: &str) {
    let mut seen = HashSet::new();
    for job in jobs.iter() {
        seen.insert(job.id.as_str());
        if let Some((parent, _)) = job.id.split_once('_') {
            seen.insert(parent);
        }
    }
    let missing: Vec<_> = labels
        .iter()
        .filter(|(id, member)| member.group() == group && !seen.contains(id.as_str()))
        .map(|(id, _)| id)
        .collect();
    jobs.extend(missing.into_iter().map(|id| Job {
        id: id.clone(),
        state: "UNKNOWN".into(),
        reason: Some("Absent from squeue and not yet confirmed by sacct".into()),
        ..Job::default()
    }));
}

// A history window or a selected group may omit other locally recorded experiments.
fn job_list(rows: Vec<Value>, labels: &groups::Labels, dashboard: bool) -> Value {
    if !dashboard {
        return Value::Array(rows);
    }
    let names: BTreeSet<_> = labels.values().map(groups::Membership::group).collect();
    let mut result = json!({"groups": names});
    result["jobs"] = Value::Array(rows);
    result
}

impl Queries {
    pub async fn jobs(&self, input: Jobs, source: QuerySource) -> Result<Value, String> {
        let dashboard_list =
            matches!(source, QuerySource::Dashboard { .. }) && input.ids.is_empty();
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
        // The queue opens on the local group picker, before any SSH query.
        if dashboard_list && !input.history && input.group.is_none() {
            return Ok(job_list(Vec::new(), &labels, true));
        }
        if let Some(group) = &input.group
            && !labels
                .values()
                .any(|membership| membership.group() == group)
        {
            return Ok(job_list(Vec::new(), &labels, dashboard_list));
        }
        let queue = queue_jobs(&self.query("squeue", plan).await?)?;
        let downstream = Downstream::from_queue(&queue);
        let accounting = match accounting_plan(&input, &labels, &queue, dashboard_list)? {
            Some(plan) => self.query("sacct", plan).await?,
            None => String::new(),
        };
        let mut jobs = merge_jobs(&input.ids, queue, &accounting)?;
        if dashboard_list && let Some(group) = &input.group {
            retain_submissions(&mut jobs, &labels, group);
        }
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
                    self.diagnose(&job.id, &mut data, source.log_limit()).await;
                }
                details = Some(data);
            }
            let mut row = job_row(&job, &labels, dashboard_list)?;
            if let Some(details) = details {
                row["details"] = details;
            }
            let related = downstream.visible(&job.id);
            if failure || input.details || !related.is_empty() {
                row["downstream"] = json!(related);
            }
            rows.push(row);
        }
        Ok(job_list(rows, &labels, dashboard_list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dashboard_queue_shows_only_local_groups_until_selected() {
        let dir = tempfile::tempdir().unwrap();
        let login = crate::Login::new(Default::default()).unwrap();
        let queries = Queries::new(login.into(), dir.path()).unwrap();
        let source = QuerySource::Dashboard {
            log_limit: 1024,
            directory: None,
        };
        let empty = queries.jobs(Jobs::default(), source.clone()).await.unwrap();
        assert_eq!(empty, json!({"jobs":[], "groups":[]}));
        queries
            .groups
            .assign(vec!["42".into()], "lab".into())
            .await
            .unwrap();
        let data = queries.jobs(Jobs::default(), source).await.unwrap();
        assert_eq!(data, json!({"jobs":[], "groups":["lab"]}));
    }

    #[test]
    fn dashboard_lists_all_local_groups_even_when_no_jobs_match() {
        let labels: groups::Labels = serde_json::from_value(json!({
            "8": "train", "9": "train", "10": {"group":"实验", "experiment":{
                "submitted_at":1, "resources":{}
            }}
        }))
        .unwrap();
        assert_eq!(
            job_list(vec![], &labels, true),
            json!({"jobs":[], "groups":["train", "实验"]})
        );
        let job = json!({"id":"9", "group":"train"});
        assert_eq!(job_list(vec![job.clone()], &labels, false), json!([job]));
    }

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
        let row = job_row(&job, &labels, false).unwrap();
        assert_eq!(
            row["experiment"]["dependency"],
            "aftercorr:8:9?afterok:12_5"
        );
        assert!(row.get("upstream").is_none());
        let graph = job_row(&job, &labels, true).unwrap();
        assert_eq!(graph["requested_upstream"], json!(["8_02", "9_02", "12_5"]));
        assert!(graph.get("upstream").is_none());
        job.state = "COMPLETED".into();
        let row = job_row(&job, &labels, false).unwrap();
        assert_eq!(row["upstream"], json!(["8_02", "9_02", "12_5"]));
        assert!(row["dependency"].is_null());
        job.dependency = Some("afterok:17_04(unfulfilled):20,after:45+10?singleton".into());
        assert_eq!(
            job_row(&job, &labels, false).unwrap()["upstream"],
            json!(["17_04", "20", "45"])
        );
        job.state = "PENDING".into();
        job.dependency = Some("aftercorr:11:12_3".into());
        assert_eq!(
            job_row(&job, &labels, false).unwrap()["upstream"],
            json!(["11_02", "12_3"])
        );
        job.id = "101".into();
        let row = job_row(&job, &labels, false).unwrap();
        assert_eq!(row["upstream"], json!(["11", "12_3"]));
        assert!(row.get("experiment").is_none());
    }

    #[test]
    fn dashboard_keeps_groups_through_completion_and_accounting_gaps() {
        let labels = serde_json::from_value(json!({
            "8":"lab", "9":"lab", "10":"lab", "11":"other"
        }))
        .unwrap();
        let queue = queue_jobs("10_2|RUNNING|||||\n12|PENDING|||||").unwrap();
        let mut input = Jobs::default();
        assert!(
            accounting_plan(&input, &labels, &queue, false)
                .unwrap()
                .is_none()
        );
        input.history = true;
        let plan = accounting_plan(&input, &labels, &queue, true)
            .unwrap()
            .unwrap();
        assert!(plan.preview().contains("--starttime=now-7days"));
        input.history = false;
        input.group = Some("lab".into());
        let plan = accounting_plan(&input, &labels, &queue, true)
            .unwrap()
            .unwrap();
        assert!(plan.preview().contains("--jobs 10,8,9"));
        let mut jobs = merge_jobs(&[], queue, "8|COMPLETED||0:0|||\n10_2|PENDING|||||").unwrap();
        retain_submissions(&mut jobs, &labels, "lab");
        let states: HashMap<_, _> = jobs
            .iter()
            .map(|j| (j.id.as_str(), j.state.as_str()))
            .collect();
        assert_eq!(
            states,
            HashMap::from([
                ("8", "COMPLETED"),
                ("9", "UNKNOWN"),
                ("10_2", "RUNNING"),
                ("12", "PENDING")
            ])
        );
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
            accounting_plan(&request, &labels, &queue, false)
                .unwrap()
                .is_none()
        );
        request.ids.push("76".into());
        let plan = accounting_plan(&request, &labels, &queue, false)
            .unwrap()
            .unwrap();
        assert!(plan.preview().contains("--jobs 75_1,75_2,76"));
        let rows = merge_jobs(&request.ids, queue, "76|COMPLETED||1:0|||").unwrap();
        assert!(!failed(&rows[0]));
        assert!(failed(&rows[2]));
    }
}
