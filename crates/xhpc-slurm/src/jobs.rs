//! Machine-readable Slurm queries. Array tasks retain their full textual IDs.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Job {
    pub id: String,
    pub state: String,
    pub reason: Option<String>,
    pub dependency: Option<String>,
    pub exit_code: Option<String>,
    pub name: Option<String>,
    pub partition: Option<String>,
    pub duration: Option<String>,
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub array_tasks: Vec<String>,
}

impl Job {
    pub fn is_array_parent(&self) -> bool {
        !self.array_tasks.is_empty()
    }

    pub fn is_finished(&self) -> bool {
        !self.is_array_parent()
            && matches!(
                self.state.as_str(),
                "BOOT_FAIL"
                    | "CANCELLED"
                    | "COMPLETED"
                    | "DEADLINE"
                    | "FAILED"
                    | "NODE_FAIL"
                    | "OUT_OF_MEMORY"
                    | "PREEMPTED"
                    | "REVOKED"
                    | "TIMEOUT"
            )
    }
}

pub fn validate_job_id(id: &str) -> Result<(), String> {
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let valid = match id.split_once('_') {
        Some((job, task)) => numeric(job) && numeric(task),
        None => numeric(id),
    };
    if valid {
        Ok(())
    } else {
        Err(format!(
            "invalid Slurm job ID {id:?}: expected digits or digits_digits"
        ))
    }
}

pub fn parse_submission(stdout: &str) -> Result<String, String> {
    let line = stdout.trim();
    let id = match line.split_once(';') {
        Some((id, cluster))
            if !cluster.is_empty()
                && !cluster.contains(';')
                && !cluster.contains(char::is_whitespace) =>
        {
            id
        }
        Some(_) => return Err("ambiguous sbatch response".into()),
        None => line,
    };
    validate_job_id(id)?;
    Ok(id.into())
}

pub fn queue_args(ids: &[String]) -> Result<Vec<String>, String> {
    for id in ids {
        validate_job_id(id)?;
    }
    // A completed ID may cause squeue -j to fail instead of returning an empty
    // result. One user-scoped query also handles mixed active and expired IDs.
    Ok([
        "squeue",
        "--me",
        "--array",
        "--noheader",
        "--format=%i|%T|%r|%E|%P|%M|%j",
    ]
    .map(String::from)
    .into())
}

fn accounting_base() -> Vec<String> {
    [
        "sacct",
        "-X",
        "-P",
        "--array",
        "--noheader",
        "--format=JobID,State,Reason,ExitCode,Partition,Elapsed,JobName",
    ]
    .map(String::from)
    .into()
}

pub fn history_args() -> Vec<String> {
    let mut args = accounting_base();
    args.push("--starttime=now-7days".into());
    args
}

pub fn accounting_args(ids: &[String]) -> Result<Vec<String>, String> {
    if ids.is_empty() {
        return Err("sacct requires explicit job IDs".into());
    }
    for id in ids {
        validate_job_id(id)?;
    }
    let mut args = accounting_base();
    args.push("--jobs".into());
    args.push(ids.join(","));
    Ok(args)
}

fn field(raw: &str) -> Option<String> {
    match raw.trim() {
        "" | "(null)" | "NULL" | "None" | "none" => None,
        value => Some(value.into()),
    }
}

fn normalize_state(raw: &str) -> String {
    // sacct can include a UID (CANCELLED by ...) or truncate with a '+'.
    let state = raw.split_whitespace().next().unwrap_or("UNKNOWN");
    match state.strip_suffix('+') {
        Some("OUT_OF_ME" | "OUT_OF_MEM" | "OUT_OF_MEMO" | "OUT_OF_MEMOR") => "OUT_OF_MEMORY".into(),
        Some(s) => s.into(),
        None => state.into(),
    }
}

fn records(text: &str, live: bool) -> impl Iterator<Item = Result<Job, String>> + '_ {
    text.lines()
        .enumerate()
        .filter(|(_, s)| !s.trim().is_empty())
        .filter_map(move |(index, line)| {
            // JobName is last because it can contain the delimiter.
            let mut parts = line.splitn(7, '|').map(str::trim);
            let id = parts.next()?;
            if !live && id.contains('.') {
                return None;
            }
            let (
                Some(state),
                Some(reason),
                Some(last),
                Some(partition),
                Some(duration),
                Some(name),
            ) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            )
            else {
                let source = if live { "squeue" } else { "sacct" };
                return Some(Err(format!(
                    "malformed {source} output at line {}",
                    index + 1
                )));
            };
            if validate_job_id(id).is_err()
                && !id.split_once('+').is_some_and(|(job, component)| {
                    validate_job_id(job).is_ok() && component.parse::<u32>().is_ok()
                })
            {
                return Some(Err(format!("malformed Slurm job ID at line {}", index + 1)));
            }
            let (dependency, exit_code) = if live {
                (field(last), None)
            } else {
                (None, field(last))
            };
            Some(Ok(Job {
                id: id.into(),
                state: normalize_state(state),
                reason: field(reason),
                dependency,
                exit_code,
                partition: field(partition),
                duration: field(duration),
                name: (!name.is_empty()).then(|| name.to_owned()),
                ..Job::default()
            }))
        })
}

pub fn queue_jobs(queue: &str) -> Result<Vec<Job>, String> {
    records(queue, true).collect()
}

/// Live records win over accounting. A queue gap before accounting has caught
/// up is never a terminal state. An array's original membership cannot be
/// inferred from the tasks still visible in either service.
pub fn merge_jobs(ids: &[String], queue: Vec<Job>, accounting: &str) -> Result<Vec<Job>, String> {
    if ids.is_empty() {
        if accounting.is_empty() {
            return Ok(queue);
        }
        let mut jobs = queue;
        let mut seen: HashSet<_> = jobs.iter().map(|job| job.id.clone()).collect();
        for job in records(accounting, false) {
            let job = job?;
            if seen.insert(job.id.clone()) {
                jobs.push(job);
            }
        }
        return Ok(jobs);
    }
    let mut selected: HashMap<&str, Option<Job>> =
        ids.iter().map(|id| (id.as_str(), None)).collect();
    let mut arrays: HashMap<String, Vec<String>> = HashMap::new();
    for job in records(accounting, false).chain(queue.into_iter().map(Ok)) {
        let job = job?;
        if let Some((base, _)) = job.id.split_once('_')
            && selected.contains_key(base)
        {
            arrays
                .entry(base.to_owned())
                .or_default()
                .push(job.id.clone());
        }
        if let Some(slot) = selected.get_mut(job.id.as_str()) {
            *slot = Some(job);
        }
    }
    let mut result = Vec::with_capacity(selected.len());
    for id in ids {
        let Some(job) = selected.remove(id.as_str()) else {
            continue;
        };
        if let Some(mut tasks) = arrays.remove(id) {
            tasks.sort_unstable();
            tasks.dedup();
            result.push(Job {
                id: id.clone(),
                state: "UNKNOWN".into(),
                reason: Some(
                    "Array membership may be incomplete. Query or wait for explicit task IDs."
                        .into(),
                ),
                array_tasks: tasks,
                ..Job::default()
            });
        } else {
            result.push(job.unwrap_or_else(|| Job {
                id: id.clone(),
                state: "UNKNOWN".into(),
                reason: Some("Absent from squeue and not yet confirmed by sacct".into()),
                ..Job::default()
            }));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unambiguous_parsable_receipts_are_accepted() {
        assert_eq!(parse_submission("\n4820_0;venus\r\n").unwrap(), "4820_0");
        assert_eq!(parse_submission("4820\n").unwrap(), "4820");
        for bad in [
            "",
            "Submitted batch job 4820",
            "123\n456",
            "55;",
            "55;demo;more",
            "12_1_2",
            "-9",
            "2.batch",
        ] {
            assert!(parse_submission(bad).is_err());
        }
    }

    #[test]
    fn invalid_ids_never_reach_scheduler_filters() {
        for id in ["1 2", "1,2", "3;hostname", "1_", "_7", "5.batch", "--help"] {
            assert!(queue_args(&[id.into()]).is_err());
            assert!(accounting_args(&[id.into()]).is_err());
        }
        assert!(accounting_args(&[]).is_err());
    }

    #[test]
    fn unfiltered_queue_retains_reasons_dependencies_and_array_ids() {
        let jobs = queue_jobs(
            "905_2|PENDING|Dependency|afterok:904|demo|0:00|two|parts\r\n905_3|RUNNING|None|(null)|demo|1:30|third\n",
        )
        .unwrap();
        assert_eq!(jobs[0].id, "905_2");
        assert_eq!(jobs[0].reason.as_deref(), Some("Dependency"));
        assert_eq!(jobs[0].name.as_deref(), Some("two|parts"));
        assert_eq!(jobs[1].duration.as_deref(), Some("1:30"));
        assert_eq!(jobs[0].dependency.as_deref(), Some("afterok:904"));
        assert_eq!(jobs[1].reason, None);
        assert_eq!(jobs[1].dependency, None);
    }

    #[test]
    fn live_queue_wins_over_stale_history_and_missing_ids_remain_unknown() {
        let jobs = merge_jobs(&["51", "52", "50", "5", "52"].map(String::from), queue_jobs("52|COMPLETING|None|(null)|demo|1:30|job\n").unwrap(), "52|FAILED||1:0|||\n51|CANCELLED by 74|None|0:15|||\n50.batch|COMPLETED||0:0|||\n50_0|COMPLETED||0:0|||").unwrap();
        assert_eq!(jobs.len(), 4);
        assert_eq!(jobs[0].state, "CANCELLED");
        assert_eq!(jobs[0].exit_code.as_deref(), Some("0:15"));
        assert!(jobs[0].is_finished());
        assert_eq!(jobs[1].state, "COMPLETING");
        assert_eq!(jobs[1].exit_code, None);
        assert_eq!(jobs[2].state, "UNKNOWN");
        assert!(jobs[2].is_array_parent());
        assert_eq!(jobs[2].array_tasks, ["50_0"]);
        assert_eq!(jobs[3].state, "UNKNOWN");
        assert!(!jobs[1..].iter().any(Job::is_finished));
    }

    #[test]
    fn malformed_and_ambiguous_states_do_not_signal_success() {
        assert!(queue_jobs("bad row").is_err());
        let jobs = merge_jobs(
            &["11".into(), "12".into()],
            Vec::new(),
            "11|COMP+||0:0|||\n12|OUT_OF_ME+||0:9|||\n",
        )
        .unwrap();
        assert!(!jobs[0].is_finished());
        assert_eq!(jobs[1].state, "OUT_OF_MEMORY");
        assert!(jobs[1].is_finished());
    }

    #[test]
    fn parent_never_finishes_based_on_a_partial_accounting_snapshot() {
        let queue = queue_jobs("62_4|PENDING|Priority||demo|0:00|task").unwrap();
        let jobs = merge_jobs(
            &["62", "62_3", "62_4"].map(String::from),
            queue,
            "62|COMPLETED||0:0|||\n62_3|COMPLETED||0:0|||\n62_4|FAILED||1:0|||",
        )
        .unwrap();
        assert!(!jobs[0].is_finished());
        assert_eq!(jobs[0].array_tasks, ["62_3", "62_4"]);
        assert!(jobs[1].is_finished());
        assert_eq!(jobs[2].state, "PENDING");
    }

    #[test]
    fn unfiltered_history_merges_live_and_past_jobs_without_duplicate_steps() {
        let queue = queue_jobs("73|RUNNING|||demo|0:30|job").unwrap();
        let jobs = merge_jobs(
            &[],
            queue,
            "73|PENDING|||||\n72|FAILED||1:0|test|0:02|test\n72.batch|FAILED||1:0|||",
        )
        .unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].state, "RUNNING");
        assert_eq!(jobs[1].id, "72");
        assert_eq!(jobs[1].partition.as_deref(), Some("test"));
    }
}
