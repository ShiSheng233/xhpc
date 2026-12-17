use crate::ipc::Client;
use serde::Serialize;
use serde_json::{Value, json};
use xhpc_client::api::{Direction, FileAction, Files, Jobs, Request, ResourceQuery, Transfer};

#[derive(Default, Serialize)]
struct Directives {
    partition: Option<String>,
    qos: Option<String>,
    account: Option<String>,
    job_name: Option<String>,
    gpu: Option<Gpu>,
}

#[derive(Serialize)]
struct Gpu {
    kind: Option<String>,
    count: u32,
    per_node: bool,
}

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
}

fn gpu_spec(spec: &str) -> Option<(Option<&str>, u32)> {
    let (kind, count) = match spec.split_once(':') {
        Some((kind, count)) if identifier(kind) => (Some(kind), count),
        Some(_) => return None,
        None => (None, spec),
    };
    Some((kind, count.parse::<u32>().ok().filter(|n| *n > 0)?))
}

fn gpu_request(flag: &str, value: &str, gpu: &mut Option<Gpu>) -> Result<(), &'static str> {
    for item in value.split(',') {
        let spec = if flag != "--gres" {
            item
        } else if item == "gpu" {
            "1"
        } else if let Some(spec) = item.strip_prefix("gpu:") {
            spec
        } else {
            continue;
        };
        let (kind, count) = gpu_spec(spec).ok_or("unsupported GPU type or count")?;
        if gpu.is_some() {
            return Err("multiple GPU requests require manual review");
        }
        *gpu = Some(Gpu {
            kind: kind.map(str::to_owned),
            count,
            per_node: matches!(flag, "--gres" | "--gpus-per-node"),
        });
    }
    Ok(())
}

// Parse only the initial comment block. Never expand variables or execute script text.
fn directives(text: &str, eof: bool) -> Result<Directives, &'static str> {
    let mut result = Directives::default();
    for line in text.lines() {
        let line = line.trim_start();
        if !line.is_empty() && !line.starts_with('#') {
            return Ok(result);
        }
        let Some(args) = line.strip_prefix("#SBATCH") else {
            continue;
        };
        if !args.starts_with(char::is_whitespace) {
            continue;
        }
        let mut words = shell_words::split(args)
            .map_err(|_| "unbalanced quotes in #SBATCH")?
            .into_iter();
        while let Some(word) = words.next() {
            let (flag, inline) = if word.starts_with('#') {
                break;
            } else if word.starts_with("--") {
                word.split_once('=')
                    .map_or((word.as_str(), None), |(k, v)| (k, Some(v)))
            } else if word.starts_with('-') && word.len() > 2 && word.is_char_boundary(2) {
                (&word[..2], Some(word[2..].trim_start_matches('=')))
            } else {
                (word.as_str(), None)
            };
            let mut argument = || {
                inline
                    .map(str::to_owned)
                    .or_else(|| words.next())
                    .filter(|v| !v.is_empty() && !v.starts_with('-'))
                    .ok_or("missing #SBATCH argument")
            };
            match flag {
                "-J" | "--job-name" => result.job_name = Some(argument()?),
                "-p" | "--partition" => {
                    let names = argument()?;
                    if !names.split(',').all(identifier) {
                        return Err("unsupported partition name");
                    }
                    result.partition = Some(names);
                }
                "-q" | "--qos" | "-A" | "--account" => {
                    let name = argument()?;
                    if !identifier(&name) {
                        return Err("unsupported account or QoS name");
                    }
                    if matches!(flag, "-q" | "--qos") {
                        result.qos = Some(name);
                    } else {
                        result.account = Some(name);
                    }
                }
                "--gres" | "-G" | "--gpus" | "--gpus-per-node" => {
                    gpu_request(flag, &argument()?, &mut result.gpu)?;
                }
                "hetjob" | "--gpus-per-task" | "--gpus-per-socket" => {
                    return Err("unsupported heterogeneous or GPU layout");
                }
                _ => (),
            }
        }
    }
    eof.then_some(result)
        .ok_or("script header exceeds the read limit")
}

fn report(status: &str, detail: impl Into<Value>) -> Value {
    let mut check = json!({"status":status});
    check["detail"] = detail.into();
    check
}

fn remote_script(cwd: &str, script: String) -> String {
    if script.starts_with('/') || script.starts_with("~/") {
        script
    } else {
        format!("{}/{script}", cwd.trim_end_matches('/'))
    }
}

fn file(action: FileAction, path: String) -> Request {
    Request::Files(Files {
        action,
        path,
        offset: None,
        limit: None,
    })
}

fn file_error(error: String) -> Value {
    let status = if error.starts_with("remote file read failed") {
        "fail"
    } else {
        "unknown"
    };
    report(status, error)
}

async fn preview(client: &Client, local: &std::path::Path, remote: &str) -> Result<Value, String> {
    let start = client
        .call(Request::Transfer(Transfer {
            direction: Direction::Sync,
            local: local.to_str().ok_or("local path must be UTF-8")?.into(),
            remote: remote.into(),
            single_file: false,
            max_file_bytes: None,
            include: Vec::new(),
            exclude: Vec::new(),
            dry_run: true,
            verify: false,
            rsync: false,
        }))
        .await?;
    let id = start["id"].as_str().ok_or("missing transfer ID")?;
    let data = crate::transfer_result(client, id).await?;
    if data["status"] != "completed" {
        return Err(format!(
            "sync preview {id} {}: {}",
            data["status"],
            data["error"].as_str().unwrap_or("no details")
        ));
    }
    Ok(data)
}

async fn sync_checks(client: &Client) -> (Value, Value) {
    let Some((local, remote)) = client
        .project
        .local
        .as_deref()
        .zip(client.project.remote.as_deref())
    else {
        let dtn = match client.call(Request::ProbeDtn).await {
            Ok(_) => report("pass", "SFTP home accessible"),
            Err(error) => report("unknown", error),
        };
        return (
            dtn,
            report(
                "unknown",
                "project local and remote paths are required for a sync preview",
            ),
        );
    };
    match preview(client, local, remote).await {
        Ok(mut data) => {
            // `files` excludes new directories. `skipped` includes excluded paths.
            let changes = data["preview"].as_array().is_some_and(|p| !p.is_empty());
            let mut sync = report(
                if changes { "warn" } else { "pass" },
                json!({
                    "comparison":"filtered SFTP upload by size and modification time, no checksums",
                    "id":data["id"], "files":data["files"], "bytes":data["total"],
                    "skipped":data["skipped"],
                    "preview_truncated":data["preview_truncated"]
                }),
            );
            sync["detail"]["preview"] = data["preview"].take();
            (report("pass", "SFTP preview completed"), sync)
        }
        Err(error) => {
            // The daemon reports active sessions, not a connectivity test. A local
            // filter or path error may prevent a preview from reaching the DTN.
            let dtn = match client.daemon_status().await {
                Ok(s) if s["dtn"].as_u64().is_some_and(|n| n > 0) => {
                    report("pass", "active DTN session")
                }
                Ok(_) => report("unknown", "no active DTN session or successful preview"),
                Err(e) => report("unknown", e),
            };
            (dtn, report("unknown", error))
        }
    }
}

pub(crate) fn quantity(value: &Value) -> Option<f64> {
    let s = value.as_str()?.trim_end_matches('*');
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let (number, unit) = s.split_at(split);
    let power = match unit {
        "" | "B" => 0,
        "K" | "KB" | "KiB" => 1,
        "M" | "MB" | "MiB" => 2,
        "G" | "GB" | "GiB" => 3,
        "T" | "TB" | "TiB" => 4,
        "P" | "PB" | "PiB" => 5,
        _ => return None,
    };
    Some(number.parse::<f64>().ok()? * 1024_f64.powi(power))
}

fn quota(rows: &Value) -> Value {
    let Some(rows) = rows.as_array().filter(|r| !r.is_empty()) else {
        return report("unknown", "no storage quota rows");
    };
    let mut status = "pass";
    for row in rows {
        for resource in [&row["blocks"], &row["files"]] {
            let used = quantity(&resource["used"]);
            for key in ["quota", "limit"] {
                match (used, quantity(&resource[key])) {
                    (Some(used), Some(cap)) if cap > 0.0 && used >= cap => {
                        // The report can cover filesystems unrelated to this job.
                        return report("warn", json!({"at_or_over":key, "rows":rows}));
                    }
                    (Some(_), Some(_)) => (),
                    _ => status = "unknown",
                }
            }
        }
    }
    report(status, json!(rows))
}

fn policy(rows: &Value, requested: Option<&str>) -> Value {
    let Some(name) = requested else {
        return report("unknown", "scheduler default not specified in script");
    };
    let Some(rows) = rows.as_array().filter(|r| !r.is_empty()) else {
        return report("unknown", "no policy rows returned");
    };
    if rows.iter().any(|r| r["name"] == name) {
        report("pass", name)
    } else if rows
        .iter()
        .any(|r| r["name"].as_str().is_some_and(|s| s.ends_with('+')))
    {
        report("unknown", "truncated policy names")
    } else {
        report("fail", format!("{name} is absent from the report"))
    }
}

fn qos(summary: &Value, request: &Directives) -> Value {
    let mut check = policy(&summary["qos"], request.qos.as_deref());
    if let Some(name) = request.qos.as_deref()
        && let Some(accounts) = summary["accounts"].as_array()
    {
        let mut available = accounts
            .iter()
            .filter(|a| request.account.as_ref().is_none_or(|n| a["name"] == *n))
            .filter_map(|a| a["qos"].as_array())
            .flatten()
            .filter_map(Value::as_str)
            .peekable();
        let mut incomplete = available.peek().is_none();
        if !available.any(|q| {
            incomplete |= q.ends_with('+');
            q == name
        }) && check["status"] != "fail"
        {
            check = if incomplete {
                report("unknown", "missing or truncated account QoS list")
            } else {
                report(
                    "fail",
                    format!("{name} is not listed for the selected account(s)"),
                )
            };
        }
    }
    check
}

fn partitions(data: &Value, request: &Directives) -> (Value, Vec<String>) {
    let Some(rows) = data["partitions"].as_array().filter(|r| !r.is_empty()) else {
        return (
            report("unknown", "no partitions returned for this query"),
            Vec::new(),
        );
    };
    let requested = request
        .partition
        .as_deref()
        .or_else(|| rows.iter().find(|p| p["default"] == true)?["name"].as_str());
    let Some(names) = requested else {
        return (
            report("unknown", "no default partition reported"),
            Vec::new(),
        );
    };
    let up: Vec<_> = names
        .split(',')
        .filter(|name| {
            rows.iter()
                .any(|p| p["name"] == *name && p["availability"] == "up")
        })
        .map(str::to_owned)
        .collect();
    let status = if up.is_empty() {
        "fail"
    } else if up.len() < names.split(',').count() {
        "warn"
    } else {
        "pass"
    };
    (
        report(
            status,
            json!({"partitions":names, "up":up, "qos":request.qos}),
        ),
        up,
    )
}

fn gpu_capacity(nodes: &Value, gpu: &Gpu, partitions: &[String]) -> Value {
    let mut max = 0u64;
    let mut total = 0u64;
    let mut seen = false;
    let mut uncertain = false;
    for node in nodes.as_array().into_iter().flatten() {
        if !partitions.iter().any(|p| node["partition"] == *p) {
            continue;
        }
        seen = true;
        let mut count = 0u64;
        for item in node["gres"].as_str().unwrap_or_default().split(',') {
            let Some(spec) = item.strip_prefix("gpu:") else {
                continue;
            };
            let spec = spec.split_once('(').map_or(spec, |(head, _)| head);
            let Some((kind, n)) = gpu_spec(spec) else {
                uncertain = true;
                continue;
            };
            match (gpu.kind.as_deref(), kind) {
                (Some(_), None) => uncertain = true,
                (Some(want), Some(have)) if !want.eq_ignore_ascii_case(have) => (),
                _ => count += u64::from(n),
            }
        }
        max = max.max(count);
        total += count;
    }
    // --gpus is job-wide. A job may span nodes, and sinfo can list a node
    // in several partitions. Only use the sum as an upper bound.
    let needed = u64::from(gpu.count);
    let status = if max >= needed {
        "pass"
    } else if !seen || uncertain || (!gpu.per_node && total >= needed) {
        "unknown"
    } else {
        "fail"
    };
    report(
        status,
        json!({"requested":gpu, "max_on_one_node":max,
        "scope":"configured GRES only, free GPUs and placement are not reported"}),
    )
}

async fn inventory(client: &Client, request: &Directives, checks: &mut Value) {
    let query = |kind: &str, qos| {
        client.call(Request::Resources(ResourceQuery {
            kind: Some(kind.into()),
            qos,
            name: None,
            refresh: true,
        }))
    };
    let up = match query("partitions", request.qos.clone()).await {
        Ok(data) => {
            let (check, up) = partitions(&data, request);
            checks["partition"] = check;
            up
        }
        Err(e) => {
            checks["partition"] = report("unknown", e);
            Vec::new()
        }
    };
    checks["gpu"] = match &request.gpu {
        None => report("pass", "no GPU directive"),
        Some(_) if up.is_empty() => report("unknown", "no confirmed up partition"),
        Some(gpu) => match query("nodes", None).await {
            Ok(data) => gpu_capacity(&data["nodes"], gpu, &up),
            Err(e) => report("unknown", e),
        },
    };
}

async fn related_jobs(client: &Client, name: &str) -> Value {
    let jobs = match client.call(Request::Jobs(Jobs::default())).await {
        Ok(jobs) => jobs,
        Err(e) => return report("unknown", e),
    };
    let mut matches = jobs
        .as_array()
        .into_iter()
        .flatten()
        .filter(|job| job["name"] == name);
    let rows: Vec<_> = matches
        .by_ref()
        .take(20)
        .map(|job| json!({"id":job["id"], "state":job["state"]}))
        .collect();
    let count = rows.len() + matches.count();
    report(
        if count == 0 { "pass" } else { "warn" },
        json!({"name":name, "count":count, "jobs":rows}),
    )
}

pub async fn check(client: &Client, script: String, cwd: Option<String>) -> Result<Value, String> {
    let cwd = cwd
        .as_deref()
        .or(client.project.cwd.as_deref())
        .unwrap_or(".");
    if script.is_empty() || script == "-" || script.contains('\0') {
        return Err("expected a remote script path without NUL bytes".into());
    }
    if cwd.is_empty() || cwd == "-" || cwd.contains('\0') {
        return Err("invalid remote working directory".into());
    }
    let script = remote_script(cwd, script);
    let mut checks = json!({});
    checks["submit"] = if client.config.permissions.submit {
        report("pass", "submission enabled in trusted configuration")
    } else {
        report(
            "fail",
            "permissions.submit is disabled in trusted configuration",
        )
    };
    // Stat '/.' to follow a directory symlink and require search permission.
    checks["cwd"] = match client
        .call(file(FileAction::Stat, format!("{cwd}/.")))
        .await
    {
        Ok(_) => report("pass", "directory accessible"),
        Err(e) => file_error(e),
    };
    let (read, summary, (dtn, sync)) = tokio::join!(
        client.call(file(FileAction::Read, script.clone())),
        client.call(Request::Resources(ResourceQuery {
            refresh: true,
            ..Default::default()
        })),
        sync_checks(client),
    );
    checks["dtn"] = dtn;
    checks["sync"] = sync;
    let parsed = match read {
        Ok(data) => {
            let text = data["text"].as_str().unwrap_or_default();
            checks["script"] =
                if !text.starts_with("#!") || text.contains('\0') || text.contains("\r\n") {
                    report(
                        "fail",
                        "expected a #! interpreter line and Unix text without NUL bytes",
                    )
                } else {
                    report(
                        "pass",
                        json!({"size":data["size"], "read_bytes":data["next_offset"]}),
                    )
                };
            if data["base64"].is_string() {
                Err("script preview is not valid UTF-8")
            } else {
                directives(text, data["eof"] == true)
            }
        }
        Err(e) => {
            checks["script"] = file_error(e);
            Err("script could not be read")
        }
    };
    checks["quota"] = match &summary {
        Ok(data) => quota(&data["quota"]),
        Err(e) => report("unknown", e.as_str()),
    };
    match parsed {
        Err(e) => {
            for key in [
                "directives",
                "account",
                "qos",
                "partition",
                "gpu",
                "related_jobs",
            ] {
                checks[key] = report("unknown", e);
            }
        }
        Ok(request) => {
            checks["directives"] = report("pass", json!(request));
            match summary {
                Ok(data) => {
                    checks["account"] = policy(&data["accounts"], request.account.as_deref());
                    checks["qos"] = qos(&data, &request);
                }
                Err(e) => {
                    checks["account"] = report("unknown", e.as_str());
                    checks["qos"] = report("unknown", e);
                }
            }
            let name = request
                .job_name
                .as_deref()
                .unwrap_or_else(|| script.rsplit('/').next().unwrap());
            let ((), jobs) = tokio::join!(
                inventory(client, &request, &mut checks),
                related_jobs(client, name)
            );
            checks["related_jobs"] = jobs;
        }
    }
    let ok = checks["cwd"]["status"] == "pass"
        && checks["script"]["status"] == "pass"
        && !checks
            .as_object()
            .unwrap()
            .values()
            .any(|check| check["status"] == "fail");
    let mut result = json!({"ok":ok, "campus":client.config.campus(), "login_host":client.config.login.endpoint.host, "transfer_host":client.config.transfer.host, "cwd":cwd, "script":script});
    result["checks"] = checks;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_qos_must_match_the_same_association() {
        let data = json!({"qos":[{"name":"short"}], "accounts":[
            {"name":"group1", "qos":["long"]}, {"name":"group2", "qos":["short"]}
        ]});
        let req = directives("#SBATCH --account=group1 --qos short", true).unwrap();
        assert_eq!(qos(&data, &req)["status"], "fail");
        let req = directives("#SBATCH --account=group2 --qos short", true).unwrap();
        assert_eq!(qos(&data, &req)["status"], "pass");
    }

    #[test]
    fn reads_only_initial_options_and_keeps_quoted_names() {
        let input = "#!/bin/sh\n# note\n#SBATCH -pgpu,debug -q short -Alab --job-name='test one'\n\
                     #SBATCH --gres=shard:4,gpu:a100:2 # -p other\necho run\n#SBATCH -p ignored";
        let d = directives(input, false).unwrap();
        assert_eq!(d.partition.as_deref(), Some("gpu,debug"));
        assert_eq!(d.qos.as_deref(), Some("short"));
        assert_eq!(d.account.as_deref(), Some("lab"));
        assert_eq!(d.job_name.as_deref(), Some("test one"));
        let gpu = d.gpu.unwrap();
        assert_eq!(gpu.kind.as_deref(), Some("a100"));
        assert!(gpu.per_node && gpu.count == 2);
    }

    #[test]
    fn incomplete_or_ambiguous_headers_are_not_defaults() {
        assert!(directives("#!/bin/sh\n#SBATCH -p test", false).is_err());
        for bad in [
            "-p",
            "-q $QOS",
            "--job-name='open",
            "--gres=gpu:0",
            "--gpus=foo:1,bar:2",
        ] {
            assert!(directives(&format!("#SBATCH {bad}"), true).is_err());
        }
    }

    #[test]
    fn gres_capacity_respects_type_partition_and_scope() {
        let nodes = json!([
            {"partition":"other", "gres":"gpu:a100:8"},
            {"partition":"p", "gres":"gpu:a100:2(S:0-1),gpu:v100:4"},
            {"partition":"p", "gres":"gpu:a100:2"}
        ]);
        let check = |arg| {
            let gpu = directives(&format!("#SBATCH {arg}"), true)
                .unwrap()
                .gpu
                .unwrap();
            gpu_capacity(&nodes, &gpu, &["p".into()])["status"].clone()
        };
        assert_eq!(check("--gres=gpu:a100:4"), "fail");
        assert_eq!(check("-G a100:4"), "unknown");
        assert_eq!(check("--gpus-per-node=6"), "pass");
    }

    #[test]
    fn remote_paths_are_posix_even_on_windows() {
        assert_eq!(remote_script("~/lab/", "sub/a b".into()), "~/lab/sub/a b");
        assert_eq!(remote_script("/", "job".into()), "/job");
        for path in ["/abs/job", "~/job"] {
            assert_eq!(remote_script("relative", path.into()), path);
        }
    }

    #[test]
    fn compares_mixed_quota_units_and_ignores_zero_limits() {
        let mut rows = json!([{"blocks":{"used":"1.5G", "quota":"1600M", "limit":"2G"},
            "files":{"used":"40", "quota":"0", "limit":"0"}}]);
        assert_eq!(quota(&rows)["status"], "pass");
        rows[0]["blocks"]["used"] = json!("unknown");
        assert_eq!(quota(&rows)["status"], "unknown");
        rows[0]["files"]["limit"] = json!("40");
        assert_eq!(quota(&rows)["status"], "warn");
    }
}
