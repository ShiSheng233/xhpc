use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;

use super::{MAX_OUTPUT, Queries, TIMEOUT, check_query, check_result};
use crate::{Output, Plan, api::ResourceQuery};

const PARTITIONS: [&str; 3] = ["sinfo", "--noheader", "--format=%P|%a|%l|%F|%N"];
const NODES: [&str; 4] = [
    "sinfo",
    "--noheader",
    "--Node",
    "--format=%N|%R|%T|%C|%m|%G|%E",
];

const SPEC_TTL: Duration = Duration::from_secs(600);
const SUMMARY_TTL: Duration = Duration::from_secs(30);

type Report = Arc<AsyncMutex<Option<(Instant, Output)>>>;

// One cache per SSH session. Each command has its own lock so concurrent
// readers share a fetch without blocking unrelated QoS or GPU lookups.
#[derive(Default)]
pub(crate) struct ResourceCache(Mutex<VecDeque<(String, Report)>>);

impl ResourceCache {
    fn report(&self, command: &str) -> Report {
        let mut reports = self.0.lock().unwrap();
        if let Some((_, report)) = reports.iter().find(|(key, _)| key == command) {
            return report.clone();
        }
        if reports.len() == 16 {
            reports.pop_front();
        }
        let report = Report::default();
        reports.push_back((command.to_owned(), report.clone()));
        report
    }

    async fn read<T>(
        &self,
        command: &str,
        ttl: Duration,
        fetch: impl Future<Output = Result<Output, String>>,
        select: impl FnOnce(&Output) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        let report = self.report(command);
        let mut entry = report.lock().await;
        if let Some((saved, output)) = entry.as_ref()
            && saved.elapsed() < ttl
        {
            return select(output).map(|(value, _)| value);
        }
        *entry = None;
        let output = fetch.await?;
        let (value, complete) = select(&output)?;
        if complete
            && output.stderr.is_empty()
            && !output.stderr_truncated
            && output.stdout.len() <= 256 * 1024
        {
            *entry = Some((Instant::now(), output));
        }
        Ok(value)
    }
}

fn summary_ttl(kind: &str) -> Duration {
    match kind {
        "accounts" | "qos" => SPEC_TTL,
        "quota" => Duration::ZERO,
        _ => SUMMARY_TTL,
    }
}

// slurm-tool may itself call command-line utilities. Pass only a single QoS
// identifier to it. Name filters are applied locally, never sent as options.
fn validate_qos(qos: &str) -> Result<(), String> {
    if qos.is_empty()
        || qos.starts_with('-')
        || !qos
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
    {
        return Err("invalid QoS name".into());
    }
    Ok(())
}

fn counts(value: &str) -> Value {
    let mut parts = value.split('/').map(|v| v.parse::<u64>().ok());
    json!({"allocated":parts.next(), "idle":parts.next(), "other":parts.next(), "total":parts.next()})
}

fn sinfo(
    text: &str,
    nodes: bool,
    name: Option<&str>,
    allowed: Option<&[String]>,
) -> Result<Value, String> {
    let mut entries = Vec::new();
    for (index, line) in text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
    {
        let fields: Vec<_> = line
            .splitn(if nodes { 7 } else { 5 }, '|')
            .map(str::trim)
            .collect();
        let row = match (nodes, fields.as_slice()) {
            (true, [node, partition, state, cpus, memory, gres, reason]) => {
                if name.is_some_and(|n| n != *node)
                    || allowed.is_some_and(|a| !a.iter().any(|p| p == partition))
                {
                    continue;
                }
                json!({"name":node,"partition":partition,"state":state,"cpus":counts(cpus),
                    "memory_mb":memory.parse::<u64>().ok(),"gres":gres,"reason":reason})
            }
            (false, [partition, availability, time, count, hosts]) => {
                let plain = partition.trim_end_matches('*');
                if name.is_some_and(|n| n != plain)
                    || allowed.is_some_and(|a| !a.iter().any(|p| p == plain))
                {
                    continue;
                }
                json!({"name":plain,"default":partition.ends_with('*'),"availability":availability,
                    "time_limit":time,"nodes":counts(count),"nodelist":hosts})
            }
            _ => return Err(format!("malformed sinfo output at line {}", index + 1)),
        };
        entries.push(row);
    }
    Ok(Value::Array(entries))
}

fn matches_name(name: Option<&str>, value: &str) -> bool {
    name.is_none_or(|name| name == value)
}

// Empty limits are left blank by sacctmgr. The separator line preserves their
// column widths even when a default QoS has no limits at all.
fn limits(line: &str, widths: &[usize]) -> Option<Value> {
    let fields: Vec<_> = line.split_whitespace().collect();
    if fields.is_empty() || fields[0] == "Name" {
        return None;
    }
    let fixed;
    let columns = if fields.len() == 5 {
        &fields
    } else if widths.len() == 5 && line.is_ascii() {
        let mut pos = 0;
        fixed = widths
            .iter()
            .map(|width| {
                let end = (pos + width).min(line.len());
                let value = line.get(pos..end).unwrap_or_default().trim();
                pos += width + 1;
                value
            })
            .collect::<Vec<_>>();
        &fixed
    } else {
        return None;
    };
    let value = |i: usize| (!columns[i].is_empty()).then_some(columns[i]);
    Some(
        json!({ "name": columns[0], "max_wall": value(1), "max_tres_per_user": value(2),
        "max_jobs_per_user": value(3), "max_submit_per_user": value(4) }),
    )
}

fn summary(
    result: &mut Value,
    output: &Output,
    kind: &str,
    name: Option<&str>,
    qos: Option<&str>,
) -> Result<bool, String> {
    // The site's no-argument wrapper can exit 1 after printing all three tables.
    // Never apply that convention to sinfo, slurm-tool -q, or incomplete reports.
    let report_exit = output.exit_code == 1
        && !output.timed_out
        && !output.stderr_truncated
        && output.stderr.trim().is_empty();
    if !report_exit {
        check_result("slurm-tool", output)?;
    }
    if output.stdout_truncated {
        return Err("slurm-tool report exceeded the output limit".into());
    }
    let mut accounts = Vec::new();
    let mut quota = Vec::new();
    let mut policies = Vec::new();
    let mut section = "";
    let mut widths = Vec::new();
    for raw in output.stdout.lines() {
        let line = raw.trim();
        if let Some(user) = line.strip_prefix("user:") {
            result["user"] = user.trim().into();
        } else if line.starts_with('#') {
            widths.clear();
            let heading = line.trim_matches('#').trim().to_ascii_lowercase();
            section = if heading.starts_with("storage") {
                "quota"
            } else if heading.starts_with("resource") {
                "accounts"
            } else if heading.starts_with("qos") {
                "qos"
            } else {
                ""
            };
        } else if line.starts_with("---") {
            widths = line.split_whitespace().map(str::len).collect();
        } else if !line.is_empty() {
            match section {
                "accounts" if !line.starts_with("sacctmgr ") => {
                    let mut cells = line.split_whitespace();
                    if let (Some(account), Some(user)) = (cells.next(), cells.next())
                        && account != "Account"
                        && result["user"]
                            .as_str()
                            .is_none_or(|expected| user == expected)
                    {
                        let policies: Vec<_> = cells
                            .flat_map(|col| col.split(','))
                            .filter(|p| !p.is_empty())
                            .collect();
                        accounts.push(json!({"name":account,"user":user,"qos":policies}));
                    }
                }
                "quota" => {
                    let Some((blocks, files)) = line.split_once('|') else {
                        continue;
                    };
                    let b: Vec<_> = blocks.split_whitespace().collect();
                    let f: Vec<_> = files.split_whitespace().collect();
                    if b.len() >= 8 && f.len() >= 5 && b[0] != "Filesystem" {
                        quota.push(json!({"filesystem":b[0],"fileset":b[1],"type":b[2],
                            "blocks":{"used":b[3],"quota":b[4],"limit":b[5],"in_doubt":b[6],"grace":b[7]},
                            "files":{"used":f[0],"quota":f[1],"limit":f[2],"in_doubt":f[3],"grace":f[4]},
                            "remarks":f[5..].join(" ")}));
                    }
                }
                "qos" => {
                    if let Some(policy) = limits(raw, &widths)
                        && policy["name"].as_str().is_some_and(|n| !n.is_empty())
                    {
                        policies.push(policy);
                    }
                }
                _ => {}
            }
        }
    }
    let complete = !accounts.is_empty()
        && !policies.is_empty()
        && !quota.is_empty()
        && result["user"].is_string();
    if report_exit && !complete {
        return Err(
            "slurm-tool failed (exit 1) without a complete account, QoS and storage report".into(),
        );
    }
    accounts.retain(|row| {
        name.is_none_or(|n| row["name"] == n)
            && qos.is_none_or(|q| {
                row["qos"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item == q))
            })
    });
    policies.retain(|row| {
        name.is_none_or(|n| row["name"] == n) && qos.is_none_or(|q| row["name"] == q)
    });
    quota.retain(|row| name.is_none_or(|n| row["filesystem"] == n || row["fileset"] == n));
    for (key, rows) in [("accounts", accounts), ("qos", policies), ("quota", quota)] {
        if kind == key || matches!(kind, "summary" | "all") {
            result[key] = Value::Array(rows);
        }
    }
    Ok(complete)
}

fn append_raw(raw: &mut String, text: &str) {
    if !raw.is_empty() && !raw.ends_with('\n') {
        raw.push('\n');
    }
    raw.push_str(text);
}

enum Source {
    Available,
    Summary,
    Partitions,
    Nodes,
}

fn inventory<const N: usize>(
    args: [&str; N],
    selector: &str,
    name: Option<&str>,
) -> Result<Plan, String> {
    let mut argv = Vec::from(args.map(String::from));
    if let Some(name) = name {
        // Slurm can also read host lists from a file. This interface selects
        // only one literal node or partition, never a file or an expression.
        if name.is_empty()
            || name.starts_with('-')
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
        {
            return Err(format!("invalid {selector} name"));
        }
        argv.push(format!("--{selector}={name}"));
    }
    Plan::query(&argv)
}

fn selection(input: &ResourceQuery) -> Result<Vec<(Source, Plan)>, String> {
    let kind = input.kind.as_deref().unwrap_or("summary");
    let qos = input.qos.as_deref();
    if !matches!(
        kind,
        "summary" | "partitions" | "nodes" | "accounts" | "quota" | "qos" | "all"
    ) {
        return Err(format!("unknown resource kind {kind:?}"));
    }
    if let Some(q) = qos {
        validate_qos(q)?;
    }
    let mut plans = Vec::new();
    if qos.is_some() && matches!(kind, "summary" | "partitions" | "nodes" | "all") {
        plans.push((Source::Available, Plan::resources(qos)?));
    }
    if matches!(kind, "all" | "quota" | "accounts" | "qos") || (kind == "summary" && qos.is_none())
    {
        plans.push((Source::Summary, Plan::resources(None)?));
    }
    // In an aggregate request a name may identify one of the other sections.
    let inventory_name = if kind == "all" {
        None
    } else {
        input.name.as_deref()
    };
    if matches!(kind, "partitions" | "all") {
        plans.push((
            Source::Partitions,
            inventory(PARTITIONS, "partition", inventory_name)?,
        ));
    }
    if matches!(kind, "nodes" | "all") {
        plans.push((Source::Nodes, inventory(NODES, "nodes", inventory_name)?));
    }
    Ok(plans)
}

pub fn resource_plans(input: &ResourceQuery) -> Result<Vec<Plan>, String> {
    Ok(selection(input)?
        .into_iter()
        .map(|(_, plan)| plan)
        .collect())
}

impl Queries {
    async fn resource_report<T>(
        &self,
        plan: &Plan,
        ttl: Duration,
        select: impl FnOnce(&Output) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        plan.authorize(&self.login.config().permissions)?;
        let cache = self.login.resource_cache().await;
        let fetch = self.login.run(plan, None, TIMEOUT, MAX_OUTPUT);
        cache.read(plan.preview(), ttl, fetch, select).await
    }

    pub(super) async fn gpu_inventory<T>(
        &self,
        select: impl FnOnce(&str) -> T,
    ) -> Result<T, String> {
        let plan = Plan::query(&["sinfo".into(), "--noheader".into(), "--format=%P|%G".into()])?;
        self.resource_report(&plan, SPEC_TTL, |output| {
            check_query("sinfo", output)?;
            let text = &output.stdout;
            Ok((
                select(text),
                !text.is_empty() && text.lines().all(|line| line.contains('|')),
            ))
        })
        .await
    }

    pub async fn resources(&self, input: ResourceQuery) -> Result<Value, String> {
        let kind = input.kind.as_deref().unwrap_or("summary");
        let qos = input.qos.as_deref();
        let name = input.name.as_deref();
        let ttl = |duration| {
            if input.refresh {
                Duration::ZERO
            } else {
                duration
            }
        };
        let mut result = json!({"kind":kind});
        let mut raw = String::new();
        let mut allowed = None;
        for (source, plan) in selection(&input)? {
            let text = match source {
                Source::Summary => {
                    self.resource_report(&plan, ttl(summary_ttl(kind)), |output| {
                        let complete = summary(&mut result, output, kind, name, qos)?;
                        Ok((output.stdout.clone(), complete))
                    })
                    .await?
                }
                Source::Available => {
                    let text = self
                        .resource_report(&plan, ttl(SPEC_TTL), |output| {
                            check_query("slurm-tool", output)?;
                            let complete = output.stdout.split_whitespace().any(|field| {
                                field
                                    .strip_prefix("PartitionName=")
                                    .is_some_and(|p| !p.is_empty())
                            });
                            Ok((output.stdout.clone(), complete))
                        })
                        .await?;
                    let names: Vec<_> = text
                        .split_whitespace()
                        .filter_map(|item| item.strip_prefix("PartitionName="))
                        .filter(|p| !p.is_empty() && (kind != "summary" || matches_name(name, p)))
                        .map(str::to_owned)
                        .collect();
                    result["available_partitions"] = json!(names);
                    result["requested_qos"] = json!(qos);
                    allowed = Some(names);
                    text
                }
                Source::Partitions | Source::Nodes => {
                    let text = self.query("sinfo", plan).await?;
                    let nodes = matches!(source, Source::Nodes);
                    result[if nodes { "nodes" } else { "partitions" }] =
                        sinfo(&text, nodes, name, allowed.as_deref())?;
                    text
                }
            };
            if raw.is_empty() {
                raw = text;
            } else {
                append_raw(&mut raw, &text);
            }
        }
        result["raw"] = raw.into();
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn partitions(output: &Output) -> Result<(String, bool), String> {
        check_query("slurm-tool", output)?;
        Ok((output.stdout.clone(), !output.stdout.is_empty()))
    }

    #[tokio::test]
    async fn concurrent_reads_share_a_report_until_expiry_or_refresh() {
        let cache = ResourceCache::default();
        let read = |key: &'static str, ttl, value: &'static str| {
            cache.read(
                key,
                ttl,
                async move {
                    tokio::task::yield_now().await;
                    Ok(report(value, 0))
                },
                partitions,
            )
        };
        let (first, second) = tokio::join!(biased;
            read("-q blue", SPEC_TTL, "gpu"),
            read("-q blue", SPEC_TTL, "cpu"),
        );
        assert_eq!(first.unwrap(), "gpu");
        assert_eq!(second.unwrap(), "gpu");
        assert_eq!(read("-q red", SPEC_TTL, "cpu").await.unwrap(), "cpu");
        assert_eq!(read("-q blue", Duration::ZERO, "new").await.unwrap(), "new");
        assert_eq!(read("-q blue", SPEC_TTL, "old").await.unwrap(), "new");
        cache.report("-q blue").lock().await.as_mut().unwrap().0 -= SPEC_TTL;
        assert_eq!(read("-q blue", SPEC_TTL, "after").await.unwrap(), "after");
    }

    #[tokio::test]
    async fn failed_or_incomplete_refreshes_are_not_reused() {
        let cache = ResourceCache::default();
        let read = |ttl, output| cache.read("report", ttl, async move { Ok(output) }, partitions);
        assert_eq!(read(SPEC_TTL, report("old", 0)).await.unwrap(), "old");
        assert!(read(Duration::ZERO, report("error", 2)).await.is_err());
        let mut truncated = report("partial", 0);
        truncated.stdout_truncated = true;
        assert!(read(SPEC_TTL, truncated).await.is_err());
        assert_eq!(read(SPEC_TTL, report("", 0)).await.unwrap(), "");
        assert_eq!(
            read(SPEC_TTL, report("recovered", 0)).await.unwrap(),
            "recovered"
        );
    }

    #[tokio::test]
    async fn account_filters_share_unfiltered_data_but_quota_and_new_logins_read_again() {
        let login = crate::Login::new(Arc::default()).unwrap();
        let cache = login.resource_cache().await;
        let read = |kind: &'static str, name: &'static str, used: &'static str| {
            cache.read("slurm-tool", summary_ttl(kind), async move {
                let text = format!("user: test\n### Storage ###\ndisk home USR {used} 9G 10G 0 none | 22 99 100 0 none\n### Resource ###\nlab test blue,green\n### QoS ###\nblue 00:30:00 cpu=1 2 8\ngreen 01:00:00 cpu=2 4 8");
                Ok(report(&text, 1))
            }, move |output| {
                let mut data = json!({});
                let complete = summary(&mut data, output, kind, Some(name), None)?;
                Ok((data, complete))
            })
        };
        let accounts = read("accounts", "lab", "1G").await.unwrap();
        assert_eq!(accounts["accounts"][0]["qos"], json!(["blue", "green"]));
        let qos = read("qos", "green", "2G").await.unwrap();
        assert_eq!(qos["qos"][0]["max_tres_per_user"], "cpu=2");
        let used = |data: Value| data["quota"][0]["blocks"]["used"].clone();
        assert_eq!(used(read("summary", "home", "3G").await.unwrap()), "1G");
        cache.report("slurm-tool").lock().await.as_mut().unwrap().0 -= SUMMARY_TTL;
        assert_eq!(used(read("all", "home", "4G").await.unwrap()), "4G");
        assert_eq!(used(read("quota", "home", "5G").await.unwrap()), "5G");
        login.disconnect(false).await.unwrap();
        let next = login.resource_cache().await;
        let fresh = next
            .read(
                "slurm-tool",
                SPEC_TTL,
                async { Ok(report("new user", 0)) },
                partitions,
            )
            .await;
        assert_eq!(fresh.unwrap(), "new user");
    }

    fn report(text: &str, exit_code: i32) -> Output {
        Output {
            stdout: text.into(),
            stderr: String::new(),
            exit_code,
            elapsed_ms: 0,
            stdout_truncated: false,
            stderr_truncated: false,
            timed_out: false,
        }
    }

    #[test]
    fn exit_one_requires_a_complete_clean_report_before_applying_filters() {
        let text = "user: guest\n########   Storage  info: ####\nFilesystem Fileset type blocks quota limit in_doubt grace | files quota limit in_doubt grace Remarks\ndisk lab USR 1.5G 4G 5G 0 none | 42 0 0 0 none\n###### Resource info: ####\nsacctmgr list assoc user=guest format=Account%20,User%20,QOS%60\n Account User QOS\n ---- ---- ----\n lab guest sky,sea\n###### QoS info: ####\n Name MaxWall MaxTRESPU MaxJobsPU MaxSubmitPU\n---------- ----------- ------------- --------- -----------\n sky 00:30:00 gres/gpu=1 2 8\n sea 1-00:00:00 cpu=12 3 6";
        let mut output = report(text, 1);
        for kind in ["summary", "qos", "accounts", "quota"] {
            let mut data = json!({});
            summary(&mut data, &output, kind, None, Some("sky")).unwrap();
            for (key, field, value) in [
                ("accounts", "user", "guest"),
                ("quota", "fileset", "lab"),
                ("qos", "max_tres_per_user", "gres/gpu=1"),
            ] {
                if kind == key || kind == "summary" {
                    assert_eq!(data[key][0][field], value);
                    assert_eq!(data[key].as_array().unwrap().len(), 1);
                } else {
                    assert!(data.get(key).is_none());
                }
            }
        }
        let failed = |out: &Output| summary(&mut json!({}), out, "summary", None, None).is_err();
        assert!(failed(&report("", 1)));
        assert!(failed(&report(text.split("###### QoS").next().unwrap(), 1)));
        assert!(failed(&report(text, 2)));
        output.timed_out = true;
        assert!(failed(&output));
        output.timed_out = false;
        output.stdout_truncated = true;
        assert!(failed(&output));
        output.stdout_truncated = false;
        output.stderr = "accounting unavailable".into();
        assert!(failed(&output));
    }

    #[test]
    fn separates_quota_types_and_account_policies() {
        let text = "user: test-user\n### Storage  info: ###\nvirtual home USR 6G 9G 10G 0 none | 22 99 100 0 none lab data\n### Resource info: ###\nsacctmgr list assoc user=test-user\nAccount User QOS\n---------- ---------- ----------\ndemo test-user blue,green\n### QoS info: ###\nName MaxWall MaxTRESPU MaxJobsPU MaxSubmitPU\n----- ------- --------- --------- -----------\nblue 01:00:00 cpu=8 2 5\ngreen           cpu=3         4           8";
        let mut result = json!({});
        summary(&mut result, &report(text, 0), "summary", None, None).unwrap();
        assert_eq!(result["quota"][0]["blocks"]["limit"], "10G");
        assert_eq!(result["quota"][0]["files"]["limit"], "100");
        assert_eq!(result["accounts"][0]["qos"], json!(["blue", "green"]));
        assert_eq!(result["qos"][0]["max_tres_per_user"], "cpu=8");
        assert!(result["qos"][1]["max_wall"].is_null());
    }

    #[test]
    fn resource_filters_preserve_default_marker_and_node_reason() {
        let partitions = sinfo(
            "violet*|up|01:00:00|2/3/1/6|compute[1-6]\nother|up|infinite|1/0/0/1|remote",
            false,
            Some("violet"),
            None,
        )
        .unwrap();
        assert_eq!(partitions[0]["default"], true);
        assert_eq!(partitions[0]["nodes"]["idle"], 3);
        assert_eq!(partitions.as_array().unwrap().len(), 1);
        let nodes = sinfo(
            "test|violet|drain|0/0/4/4|1000|(null)|owner | maintenance",
            true,
            None,
            Some(&["violet".into()]),
        )
        .unwrap();
        assert_eq!(nodes[0]["reason"], "owner | maintenance");
        for invalid in ["-j", "a;b", "one two", "$(id)"] {
            assert!(validate_qos(invalid).is_err());
        }
    }
}
