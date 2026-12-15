use std::collections::HashMap;

use serde_json::{Value, json};
use xhpc_slurm::jobs::{merge_jobs, validate_job_id};

use super::{Queries, jobs::upstream};
use crate::{Plan, api::ResourceQuery};

// Keep the active job, its peers and the start estimate in one user-scoped
// snapshot. The free-form reason (e.g. unavailable node names) comes last.
const QUEUE: [&str; 5] = [
    "squeue",
    "--me",
    "--array",
    "--noheader",
    "--format=%i|%T|%P|%q|%S|%E|%b|%r",
];

#[derive(Default)]
struct Entry<'a> {
    state: &'a str,
    partition: Option<&'a str>,
    qos: Option<&'a str>,
    start: Option<&'a str>,
    dependency: Option<&'a str>,
    gres: Option<&'a str>,
    reason: Option<&'a str>,
}

fn field(value: &str) -> Option<&str> {
    match value {
        "" | "(null)" | "NULL" | "None" | "none" | "Unknown" | "N/A" => None,
        _ => Some(value),
    }
}

fn snapshot(text: &str) -> Result<HashMap<&str, Entry<'_>>, String> {
    let mut queue = HashMap::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let mut cells = line.splitn(8, '|').map(str::trim);
        let mut next = || {
            cells
                .next()
                .ok_or_else(|| format!("malformed squeue output at line {}", index + 1))
        };
        let id = next()?;
        let entry = Entry {
            state: next()?,
            partition: field(next()?),
            qos: field(next()?),
            start: field(next()?),
            dependency: field(next()?),
            gres: field(next()?),
            reason: field(next()?),
        };
        queue.insert(id, entry);
    }
    Ok(queue)
}

// Category, explanation and action in English, then the same pair in Chinese.
type Guidance = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

fn guidance(state: &str, reason: Option<&str>) -> Guidance {
    match state {
        "UNKNOWN" => {
            return (
                "unknown",
                "No confirmed state in your current queue.",
                "Check the exact job or task ID and job history. A queue gap does not confirm completion.",
                "当前用户队列中没有可确认的状态。",
                "请核对作业或任务 ID 并查看历史记录。队列中查不到作业并不代表作业已完成。",
            );
        }
        "PENDING" => {}
        _ => {
            return (
                "not_pending",
                "The job is no longer pending.",
                "Check the current job state and allocation in job details.",
                "作业当前不在排队。",
                "请在作业详情中查看当前状态和资源分配。",
            );
        }
    }
    let code = reason
        .unwrap_or_default()
        .split([',', ' ', ':'])
        .next()
        .unwrap_or_default();
    let policy = code.starts_with("QOS") || code.starts_with("Assoc");
    match code {
        "Priority" => (
            "priority",
            "Higher-priority jobs are ahead in the queue.",
            "Check the estimated start again later. A shorter realistic time limit may allow backfill.",
            "有更高优先级的作业在前面排队。",
            "稍后查看预计开始时间。如果能缩短实际所需时限，作业可能获得回填调度机会。",
        ),
        "Resources" => (
            "resources",
            "Slurm cannot currently allocate the requested resources together.",
            "Check the partition, GPUs, CPUs and memory per node. Idle node counts alone cannot confirm a fit.",
            "Slurm 暂时无法同时满足所申请的资源。",
            "核对分区、每节点 GPU、CPU 和内存需求。仅凭空闲节点数无法判断能否满足申请。",
        ),
        "ReqNodeNotAvail" | "NodeDown" | "PartitionDown" | "PartitionInactive" | "Maintenance" => (
            "nodes",
            "A required node or partition is unavailable or reserved.",
            "Check node states and reservations. Relax the node list or choose another permitted partition if possible.",
            "所需节点或分区暂不可用，或已被预留。",
            "查看节点状态和预留信息。如条件允许，放宽节点限制或选择其他有权限的分区。",
        ),
        "BadConstraints" | "PartitionNodeLimit" | "InvalidNodeCount" | "PartitionConfig" => (
            "constraints",
            "The requested placement conflicts with node or partition constraints.",
            "Check the node count, features and per-node requests against the partition configuration.",
            "作业的节点要求与节点或分区限制冲突。",
            "对照分区配置核对节点数量、特性及每节点资源申请。",
        ),
        "DependencyNeverSatisfied" => (
            "dependency_never",
            "The dependency can no longer be satisfied.",
            "Check upstream failures and dependency conditions. Repair the workflow and submit with valid dependencies.",
            "依赖条件已无法满足。",
            "检查上游失败情况和依赖条件，修复工作流后使用有效的依赖重新提交。",
        ),
        "Dependency" => (
            "dependency",
            "Slurm is waiting for a dependency condition.",
            "Check upstream states and the dependency expression. For singleton, check earlier jobs with the same name.",
            "Slurm 正在等待依赖条件满足。",
            "核对上游状态和依赖表达式。若使用 singleton，请检查之前提交的同名作业。",
        ),
        "JobArrayTaskLimit" => (
            "array_limit",
            "The array has reached its concurrency limit.",
            "Wait for active tasks to finish or review the array's % limit.",
            "作业数组已达到并发上限。",
            "等待运行中的任务结束，或核对数组的 % 并发限制。",
        ),
        "JobHeldUser" | "JobHeldAdmin" => (
            "held",
            "The job is on hold.",
            "Review who placed the hold. Release a user hold when ready or contact the administrator.",
            "作业已被暂缓调度。",
            "核对暂缓原因。准备就绪后解除用户设置的暂缓，或联系管理员。",
        ),
        "BeginTime" | "Reservation" => (
            "start_window",
            "The job is waiting for its start or reservation window.",
            "Check the requested begin time and reservation dates.",
            "作业正在等待开始时间或预留时段。",
            "核对指定的开始时间和预留日期。",
        ),
        "PartitionTimeLimit"
        | "QOSMaxWallDurationPerJobLimit"
        | "AssocMaxWallDurationPerJobLimit" => (
            "time_limit",
            "The requested wall time exceeds a scheduling limit.",
            "Reduce the time limit if feasible or select a permitted partition and QoS with a longer limit.",
            "申请的运行时限超出调度限制。",
            "如可行，请缩短时限，或选择允许更长时限且有权限的分区和 QoS。",
        ),
        "InvalidQOS" | "QOSNotAllowed" | "InvalidAccount" | "AccountNotAllowed" => (
            "access",
            "The account or QoS is invalid for this job.",
            "Check the allowed account, partition and QoS combinations.",
            "当前作业的账户或 QoS 无效。",
            "核对有权限的账户、分区和 QoS 组合。",
        ),
        _ if policy && code.contains("Submit") => (
            "submit_limit",
            "A submitted-job limit has been reached.",
            "Review pending and running jobs in the affected QoS or account before submitting more.",
            "已达到作业提交数量上限。",
            "继续提交前，请核对相关 QoS 或账户中排队和运行的作业总数。",
        ),
        _ if policy && code.contains("Jobs") => (
            "job_limit",
            "A running-job limit blocks this job.",
            "Check the limit's user, account or group scope and wait for a slot. The count shown covers only your running jobs in this QoS.",
            "作业受运行数量上限限制。",
            "核对上限针对用户、账户还是组，等待名额释放。此处仅统计本人在该 QoS 下运行的作业。",
        ),
        _ if policy && code.contains("GRES") => (
            "gres_limit",
            "A generic resource (GRES) limit blocks this job.",
            "Compare the GPU or other GRES request with per-job and shared limits. Reduce the request or wait for shared usage to drop.",
            "作业受通用资源（GRES）配额限制。",
            "将 GPU 等 GRES 申请与单作业上限和共享配额对照，减少申请或等待共享额度释放。",
        ),
        _ if policy => (
            "policy",
            "A QoS or account association policy blocks the job.",
            "Check resource and time limits for the job, user and account against the reported reason.",
            "作业受 QoS 或账户关联策略限制。",
            "根据调度原因，核对作业、用户和账户的资源与时限配额。",
        ),
        _ => (
            "other",
            "Slurm has not reported a recognized pending reason.",
            "Check the raw reason and job details again after the next scheduling cycle.",
            "Slurm 尚未给出可识别的排队原因。",
            "请在下一轮调度后再次查看原始原因和作业详情。",
        ),
    }
}

fn gpu_request(gres: &str) -> Option<&str> {
    gres.split(',').find(|item| {
        let spec = item
            .strip_prefix("gres/")
            .or_else(|| item.strip_prefix("gres:"))
            .unwrap_or(item);
        spec == "gpu" || spec.starts_with("gpu:") || spec.starts_with("gpu=")
    })
}

// sinfo can report multiple GPU configurations for the same partition.
// This is configured hardware, independent of current load and QoS access.
fn gpu_partitions(text: &str, request: &str) -> Vec<Value> {
    let spec = request
        .strip_prefix("gres/")
        .or_else(|| request.strip_prefix("gres:"))
        .unwrap_or(request);
    let model = spec
        .strip_prefix("gpu:")
        .and_then(|tail| tail.split([':', '=']).next())
        .filter(|model| !model.is_empty() && model.parse::<u32>().is_err());
    let mut seen = std::collections::BTreeSet::new();
    for line in text.lines() {
        let Some((partition, resources)) = line.trim().split_once('|') else {
            continue;
        };
        for gres in resources.split(',').filter(|item| item.starts_with("gpu:")) {
            if model.is_none_or(|name| {
                gres.split(':')
                    .nth(1)
                    .is_some_and(|gpu| gpu.eq_ignore_ascii_case(name))
            }) {
                seen.insert((partition.trim_end_matches('*'), gres));
            }
        }
    }
    seen.into_iter()
        .map(|(partition, gres)| json!({"partition":partition,"gres":gres}))
        .collect()
}

fn explain(id: &str, queue: &HashMap<&str, Entry<'_>>) -> Value {
    let absent = Entry {
        state: "UNKNOWN",
        ..Entry::default()
    };
    let job = queue.get(id).unwrap_or(&absent);
    let (category, explanation, advice, explanation_zh, advice_zh) = if job.state == "UNKNOWN"
        && queue
            .keys()
            .any(|key| key.split_once('_').is_some_and(|(base, _)| base == id))
    {
        (
            "array_parent",
            "The array has multiple possible task states.",
            "Specify one task ID, for example 123_4.",
            "数组中的任务可能处于不同状态。",
            "请指定一个任务 ID，例如 123_4。",
        )
    } else {
        guidance(job.state, job.reason)
    };
    let running = job.qos.map(|qos| {
        queue
            .values()
            .filter(|row| row.state == "RUNNING" && row.qos == Some(qos))
            .count()
    });
    let estimate = if job.state == "PENDING" {
        job.start
    } else {
        None
    };
    json!({
        "id":id, "state":job.state, "reason":job.reason, "category":category,
        "explanation":explanation, "advice":advice, "explanation_zh":explanation_zh, "advice_zh":advice_zh,
        "partition":job.partition, "qos":job.qos, "estimated_start":estimate,
        "running_same_qos":running, "dependency":job.dependency, "upstream":[],
        "gpu_request":job.gres.and_then(gpu_request), "matching_partitions":[], "gpu_partitions":[], "warnings":[],
    })
}

impl Queries {
    pub async fn why(&self, id: &str) -> Result<Value, String> {
        validate_job_id(id)?;
        let text = self
            .query("squeue", Plan::query(&QUEUE.map(String::from))?)
            .await?;
        let queue = snapshot(&text)?;
        let mut result = explain(id, &queue);
        let Some(job) = queue.get(id).filter(|job| job.state == "PENDING") else {
            return Ok(result);
        };
        let mut warnings = Vec::new();
        if let Some(expression) = job.dependency {
            let mut ids = Vec::new();
            for source in upstream(id, expression) {
                if ids.iter().any(|other| source == *other) {
                    continue;
                }
                if ids.len() == 32 {
                    warnings.push("Showing the first 32 distinct dependencies".into());
                    break;
                }
                ids.push(source.into_owned());
            }
            let missing: Vec<_> = ids
                .iter()
                .filter(|id| !queue.contains_key(id.as_str()))
                .cloned()
                .collect();
            let mut history = Vec::new();
            if !missing.is_empty() {
                match self
                    .query("sacct", Plan::accounting(&missing)?)
                    .await
                    .and_then(|text| merge_jobs(&missing, Vec::new(), &text))
                {
                    Ok(rows) => history = rows,
                    Err(e) => warnings.push(e),
                }
            }
            result["upstream"] = ids
                .iter()
                .map(|source| {
                    let state = queue
                        .get(source.as_str())
                        .map(|entry| entry.state)
                        .or_else(|| {
                            history
                                .iter()
                                .find(|row| row.id == *source)
                                .map(|row| row.state.as_str())
                        })
                        .unwrap_or("UNKNOWN");
                    json!({"id":source,"state":state})
                })
                .collect();
        }
        let capacity = matches!(
            result["category"].as_str(),
            Some("resources" | "nodes" | "constraints")
        );
        if (capacity || result["category"] == "gres_limit") && result["gpu_request"].is_null() {
            // %b covers per-node GRES. Job-wide GPUs may only appear in ReqTRES.
            match self.control_info(id).await {
                Ok(Some(info)) => {
                    result["gpu_request"] = json!(info.get("ReqTRES").and_then(gpu_request))
                }
                Ok(None) => {}
                Err(e) => warnings.push(e),
            }
        }
        if capacity && let Some(names) = job.partition {
            let request = ResourceQuery {
                kind: Some("partitions".into()),
                name: (!names.contains(',')).then(|| names.to_owned()),
                qos: None,
            };
            match self.resources(request).await {
                Ok(mut data) => {
                    if let Some(rows) = data["partitions"].as_array_mut() {
                        rows.retain(|row| names.split(',').any(|name| row["name"] == name));
                        result["matching_partitions"] = data["partitions"].take();
                    }
                }
                Err(e) => warnings.push(e),
            }
        }
        if let Some(request) = result["gpu_request"].as_str() {
            let plan =
                Plan::query(&["sinfo".into(), "--noheader".into(), "--format=%P|%G".into()])?;
            match self.query("sinfo", plan).await {
                Ok(text) => result["gpu_partitions"] = Value::Array(gpu_partitions(&text, request)),
                Err(e) => warnings.push(e),
            }
        }
        result["warnings"] = json!(warnings);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_requested_gpu_model_without_claiming_free_capacity() {
        let raw = "train*|gpu:a800:4\ntrain|gpu:a800:4\nother|gpu:a100:8\ncpu|(null)";
        assert_eq!(
            gpu_partitions(raw, "gres:gpu:A800:1"),
            vec![json!({"partition":"train","gres":"gpu:a800:4"})]
        );
        assert_eq!(gpu_partitions(raw, "gres/gpu=2").len(), 2);
    }

    #[test]
    fn exact_task_and_running_count_exclude_siblings_in_other_states_or_qos() {
        let queue = snapshot(
            "10_1|PENDING|p,q|fast|2026-12-15T15:00:00|(null)|gres:gpu:a100:2|Resources\n\
            10_11|RUNNING|p|fast|2026-12-15T14:00:00|(null)|N/A|None\n\
            11|RUNNING|q|slow|N/A|||\n12|PENDING|p|fast|N/A|||Priority",
        )
        .unwrap();
        let job = explain("10_1", &queue);
        assert_eq!(job["running_same_qos"], 1);
        assert_eq!(job["estimated_start"], "2026-12-15T15:00:00");
        assert_eq!(job["gpu_request"], "gres:gpu:a100:2");
        assert_eq!(explain("10", &queue)["category"], "array_parent");
        assert_eq!(explain("10_2", &queue)["state"], "UNKNOWN");
        let running = explain("10_11", &queue);
        assert!(running["estimated_start"].is_null());
        assert_eq!(running["category"], "not_pending");
        assert!(explain("12", &queue)["estimated_start"].is_null());
    }

    #[test]
    fn reason_detail_and_policy_scope_survive_parsing() {
        let raw = "ReqNodeNotAvail, UnavailableNodes:n[1-9]|maintenance";
        let text = format!("9|PENDING|p|(null)|Unknown|(null)|N/A|{raw}");
        let job = explain("9", &snapshot(&text).unwrap());
        assert_eq!(job["reason"], raw);
        assert_eq!(job["category"], "nodes");
        assert!(job["running_same_qos"].is_null());
        for (reason, category) in [
            ("DependencyNeverSatisfied", "dependency_never"),
            ("Dependency", "dependency"),
            ("QOSMaxJobsPerUserLimit", "job_limit"),
            ("QOSMaxSubmitJobPerUserLimit", "submit_limit"),
            ("QOSMaxGRESPerUser", "gres_limit"),
            ("AssocGrpGRES", "gres_limit"),
            ("FutureReason", "other"),
        ] {
            assert_eq!(guidance("PENDING", Some(reason)).0, category);
        }
        assert_eq!(gpu_request("cpu=4,gres/gpu=2,node=1"), Some("gres/gpu=2"));
        assert_eq!(gpu_request("cpu=4,gres/gpumem=12G"), None);
        assert!(snapshot("9|PENDING|p|truncated").is_err());
    }
}
