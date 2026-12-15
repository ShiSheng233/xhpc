use std::collections::{HashMap, HashSet};
use std::time::Duration;

use futures_util::{StreamExt, stream, stream::BoxStream};
use serde::Deserialize;
use serde_json::Value;
use tokio::time::{MissedTickBehavior, interval};
use xhpc_client::api::{Jobs, Request, ResourceQuery, TransferAction, Transfers};
use xhpc_slurm::jobs::{Job, validate_job_id};

use crate::{preflight::quantity, service::Service};

#[derive(Default, Deserialize)]
pub(super) struct Settings {
    ids: Vec<String>,
    group: Option<String>,
    transfers: bool,
    quota: bool,
}

type Source<'a> = Option<BoxStream<'a, String>>;

#[derive(Default)]
pub(super) struct Notifications<'a> {
    settings: Settings,
    jobs: Source<'a>,
    transfers: Source<'a>,
    quota: Source<'a>,
}

impl<'a> Notifications<'a> {
    // Keep the baseline and the next poll time for unchanged subscriptions.
    pub(super) fn configure(&mut self, service: &'a Service, next: Settings) {
        if self.settings.ids != next.ids || self.settings.group != next.group {
            self.jobs = (!next.ids.is_empty() || next.group.is_some()).then(|| {
                let query = Jobs {
                    ids: next.ids.clone(),
                    history: next.group.is_some(),
                    group: next.group.clone(),
                    ..Jobs::default()
                };
                Monitor::Jobs(query, JobHistory::default()).poll(service, 60)
            });
        }
        if self.settings.transfers != next.transfers {
            self.transfers = next
                .transfers
                .then(|| Monitor::Transfers(None).poll(service, 10));
        }
        if self.settings.quota != next.quota {
            self.quota = next.quota.then(|| Monitor::Quota(false).poll(service, 900));
        }
        self.settings = next;
    }

    pub(super) async fn next(&mut self) -> String {
        async fn receive(source: &mut Source<'_>) -> String {
            if let Some(stream) = source {
                if let Some(message) = stream.next().await {
                    return message;
                }
                *source = None;
            }
            std::future::pending().await
        }
        tokio::select! {
            message = receive(&mut self.jobs) => message,
            message = receive(&mut self.transfers) => message,
            message = receive(&mut self.quota) => message,
        }
    }
}

enum Monitor {
    Jobs(Jobs, JobHistory),
    Transfers(Option<HashSet<String>>),
    Quota(bool),
}

impl Monitor {
    // Each stream owns its in-flight request. Dropping the streams on a settings
    // change or tray exit cancels the polls without leaving a background task.
    fn poll(self, service: &Service, seconds: u64) -> BoxStream<'_, String> {
        let mut ticks = interval(Duration::from_secs(seconds));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        stream::unfold((self, ticks), move |(mut monitor, mut ticks)| async move {
            loop {
                let request = monitor.request()?;
                ticks.tick().await;
                if let Ok(data) = service.call(request).await
                    && let Some(message) = monitor.observe(data)
                {
                    return Some((message, (monitor, ticks)));
                }
            }
        })
        .boxed()
    }

    fn request(&self) -> Option<Request> {
        Some(match self {
            // An empty ID filter would query the whole queue.
            Self::Jobs(query, _) if query.ids.is_empty() && query.group.is_none() => return None,
            Self::Jobs(query, _) => Request::Jobs(query.clone()),
            Self::Transfers(_) => Request::Transfers(Transfers {
                action: TransferAction::List,
                id: None,
            }),
            Self::Quota(_) => Request::Resources(ResourceQuery {
                kind: Some("quota".into()),
                ..ResourceQuery::default()
            }),
        })
    }

    fn observe(&mut self, data: Value) -> Option<String> {
        match self {
            Self::Jobs(query, history) => {
                let message = history.update(serde_json::from_value(data).ok()?);
                query
                    .ids
                    .retain(|id| !history.seen.get(id).is_some_and(|job| job.finished));
                message
            }
            Self::Transfers(completed) => {
                let rows = data.as_array()?;
                let baseline = completed.is_none();
                let completed = completed.get_or_insert_default();
                let before = completed.len();
                for row in rows {
                    if row["status"] == "completed"
                        && row["dry_run"] != true
                        && let Some(id) = row["id"].as_str()
                        && !completed.contains(id)
                    {
                        completed.insert(id.to_owned());
                    }
                }
                match completed.len() - before {
                    0 => None,
                    _ if baseline => None,
                    1 => Some("Transfer completed.".into()),
                    count => Some(format!("{count} transfers completed.")),
                }
            }
            Self::Quota(low) => {
                let current = low_quota(&data["quota"])?;
                let notify = current && !*low;
                *low = current;
                notify.then(|| "At least 90% of a storage or file quota is in use.".into())
            }
        }
    }
}

fn low_quota(rows: &Value) -> Option<bool> {
    let mut known = false;
    let mut incomplete = false;
    for row in rows.as_array()? {
        for counter in [&row["blocks"], &row["files"]] {
            let used = quantity(&counter["used"]);
            for key in ["quota", "limit"] {
                let Some(cap) = quantity(&counter[key]) else {
                    incomplete = true;
                    continue;
                };
                if cap > 0.0 {
                    let Some(used) = used else {
                        incomplete = true;
                        continue;
                    };
                    if used >= cap * 0.9 {
                        return Some(true);
                    }
                    known = true;
                }
            }
        }
    }
    (known && !incomplete).then_some(false)
}

#[derive(Default)]
struct JobHistory {
    seeded: bool,
    seen: HashMap<String, Events>,
}

#[derive(Default)]
struct Events {
    started: bool,
    blocked: bool,
    finished: bool,
}

impl Events {
    fn update(&mut self, job: &Job) -> Option<&'static str> {
        if self.finished || job.is_array_parent() {
            return None;
        }
        if job.is_finished() {
            self.finished = true;
            return Some(match job.state.as_str() {
                "COMPLETED" if job.exit_code.as_deref().is_none_or(|code| code == "0:0") => {
                    "completed"
                }
                "CANCELLED" => "was cancelled",
                "TIMEOUT" => "timed out",
                "OUT_OF_MEMORY" => "ran out of memory",
                _ => "failed",
            });
        }
        if !self.started && job.state == "RUNNING" {
            self.started = true;
            return Some("started");
        }
        if !self.blocked
            && job.state == "PENDING"
            && (job.reason.as_deref() == Some("DependencyNeverSatisfied")
                || job
                    .dependency
                    .as_deref()
                    .is_some_and(|expr| expr.split('?').all(|clause| clause.contains("(failed)"))))
        {
            self.blocked = true;
            return Some("has an unsatisfiable dependency");
        }
        None
    }
}

impl JobHistory {
    fn update(&mut self, jobs: Vec<Job>) -> Option<String> {
        use std::{collections::hash_map::Entry, fmt::Write};

        let mut message = String::new();
        let mut count = 0;
        for mut job in jobs {
            // Notification text only includes scheduler IDs and fixed phrases.
            if validate_job_id(&job.id).is_err() {
                continue;
            }
            let mut entry = match self.seen.entry(std::mem::take(&mut job.id)) {
                Entry::Occupied(entry) => entry,
                Entry::Vacant(slot) => slot.insert_entry(Events::default()),
            };
            if let Some(event) = entry.get_mut().update(&job)
                && self.seeded
            {
                if count < 3 {
                    if count > 0 {
                        message.push(' ');
                    }
                    let _ = write!(message, "Job {} {event}.", entry.key());
                }
                count += 1;
            }
        }
        self.seeded = true;
        if count > 3 {
            let _ = write!(message, " {} more job updates.", count - 3);
        }
        (count > 0).then_some(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn job(id: &str, state: &str) -> Value {
        json!({"id":id,"state":state,"name":"/private/job","details":{"stdout":"/private/log"}})
    }

    #[test]
    fn accounting_gaps_do_not_repeat_starts_or_finish_array_parents() {
        let mut monitor = Monitor::Jobs(
            Jobs {
                ids: vec!["4".into(), "4_1".into()],
                ..Jobs::default()
            },
            JobHistory::default(),
        );
        let mut parent = job("4", "UNKNOWN");
        parent["array_tasks"] = json!(["4_1"]);
        let mut observe = |state| monitor.observe(json!([parent, job("4_1", state)]));
        assert_eq!(observe("PENDING"), None);
        assert_eq!(observe("RUNNING").as_deref(), Some("Job 4_1 started."));
        assert_eq!(observe("UNKNOWN"), None);
        assert_eq!(observe("RUNNING"), None);
        assert_eq!(observe("COMPLETING"), None);
        assert_eq!(observe("COMPLETED").as_deref(), Some("Job 4_1 completed."));
        assert_eq!(observe("COMPLETED"), None);
        let Some(Request::Jobs(query)) = monitor.request() else {
            panic!("parent still has unknown state");
        };
        assert_eq!(query.ids, ["4"]);
    }

    #[test]
    fn explicit_watch_stops_after_last_terminal_record_even_on_initial_sample() {
        let mut monitor = Monitor::Jobs(
            Jobs {
                ids: vec!["9".into(), "10".into()],
                ..Jobs::default()
            },
            JobHistory::default(),
        );
        assert_eq!(
            monitor.observe(json!([job("9", "TIMEOUT"), job("10", "RUNNING")])),
            None
        );
        let mut failed = job("10", "COMPLETED");
        failed["exit_code"] = json!("1:0");
        assert_eq!(
            monitor.observe(json!([failed])).as_deref(),
            Some("Job 10 failed.")
        );
        assert!(monitor.request().is_none());
    }

    #[test]
    fn group_history_is_silent_and_an_alternative_dependency_can_still_succeed() {
        let mut monitor = Monitor::Jobs(
            Jobs {
                group: Some("lab".into()),
                history: true,
                ..Jobs::default()
            },
            JobHistory::default(),
        );
        assert_eq!(monitor.observe(json!([job("1", "FAILED")])), None);
        assert!(monitor.request().is_some());
        let mut pending = job("2", "PENDING");
        pending["dependency"] = json!("afterok:1(failed)?afterok:3(unfulfilled)");
        assert_eq!(monitor.observe(json!([pending])), None);
        pending["reason"] = json!("DependencyNeverSatisfied");
        assert_eq!(
            monitor.observe(json!([pending])).as_deref(),
            Some("Job 2 has an unsatisfiable dependency.")
        );
        assert_eq!(monitor.observe(json!([pending])), None);
        assert_eq!(
            monitor
                .observe(json!([job("1", "FAILED"), job("2", "CANCELLED")]))
                .as_deref(),
            Some("Job 2 was cancelled.")
        );
    }

    #[test]
    fn transfers_include_short_copies_but_exclude_previews_and_history() {
        let mut monitor = Monitor::Transfers(None);
        let old = json!({"id":"old","status":"completed"});
        let copy = json!({"id":"copy","status":"completed","local":"/private/file"});
        let preview = json!({"id":"preview","status":"completed","dry_run":true});
        assert_eq!(monitor.observe(json!([old])), None);
        assert_eq!(
            monitor.observe(json!([preview, old, copy])).as_deref(),
            Some("Transfer completed.")
        );
        assert_eq!(monitor.observe(json!([copy, old])), None);
    }

    #[test]
    fn only_confirmed_quota_recovery_rearms_alerts() {
        let mut monitor = Monitor::Quota(false);
        let mut report = |used: &str| {
            monitor.observe(json!({"quota":[{
                "blocks":{"used":used,"quota":"1G","limit":"2G"},
                "files":{"used":"42","quota":"0","limit":"0"}
            }]}))
        };
        assert_eq!(report("919M"), None);
        assert!(report("922M").is_some());
        assert_eq!(report("?"), None);
        assert_eq!(report("1G*"), None);
        assert_eq!(report("500M"), None);
        assert!(report("0.9G").is_some());
    }
}
