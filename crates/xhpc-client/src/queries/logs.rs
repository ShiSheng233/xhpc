use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};
use xhpc_slurm::jobs::validate_job_id;

use super::{MAX_OUTPUT, Queries, TIMEOUT, check_result, experiment::sbatch_option, files::Read};
use crate::{Plan, api::Logs};

// Use a different separator from the one allowed in ordinary job names and
// paths. The first fields also exist on Slurm versions predating StdOut/StdErr.
const ACCOUNTING: [(&str, &str); 11] = [
    ("JobID", "id"),
    ("JobIDRaw", "JobId"),
    ("User", "UserId"),
    ("JobName", "JobName"),
    ("WorkDir", "WorkDir"),
    ("NodeList", "NodeList"),
    ("Start", "StartTime"),
    ("End", "EndTime"),
    ("Account", "Account"),
    ("QOS", "QOS"),
    ("Partition", "Partition"),
];

#[derive(Debug)]
pub(super) struct Info {
    source: &'static str,
    interactive: bool,
    fields: BTreeMap<String, String>,
}

fn present(value: &str) -> bool {
    !matches!(value, "" | "(null)" | "None" | "Unknown" | "N/A")
}

#[derive(Clone, Copy, PartialEq)]
enum LogFields {
    Paths,
    SubmitLine,
    None,
}

// SubmitLine may contain environment variables, script arguments and wrap
// bodies. Keep only sbatch's output options and never execute the command.
fn log_options<'a>(mut args: impl Iterator<Item = &'a str>, fields: &mut BTreeMap<String, String>) {
    while let Some(arg) = args.next() {
        let Some((option, value)) = sbatch_option(arg, &mut args) else {
            break;
        };
        let key = match option {
            "output" => "StdOut",
            "error" => "StdErr",
            "wrap" => break,
            _ => continue,
        };
        if let Some(path) = value.filter(|v| present(v) && !v.chars().any(char::is_control)) {
            fields.insert(key.into(), path.into());
        }
    }
}

fn accounting(text: &str, logs: LogFields) -> Result<HashMap<String, Info>, String> {
    let mut indexed = HashMap::new();
    for line in text.lines().filter(|line| !line.is_empty()) {
        let mut parts = line.split('\x1f');
        let id = parts.next().unwrap_or_default();
        if id.contains('.') {
            continue;
        }
        validate_job_id(id).map_err(|_| "invalid job ID in sacct metadata")?;
        let mut fields = BTreeMap::new();
        for key in ACCOUNTING[1..].iter().map(|(_, key)| *key).chain(
            ["StdOut", "StdErr"]
                .into_iter()
                .take(if logs == LogFields::Paths { 2 } else { 0 }),
        ) {
            let value = parts.next().ok_or("incomplete sacct job metadata")?;
            if present(value) {
                fields.insert(key.to_owned(), value.to_owned());
            }
        }
        let mut interactive = false;
        if logs == LogFields::SubmitLine {
            let line = parts.next().ok_or("missing sacct SubmitLine")?;
            if let Ok(words) = shell_words::split(line) {
                let mut args = words.iter().map(String::as_str);
                match args.next().and_then(|cmd| cmd.rsplit('/').next()) {
                    Some("sbatch") => log_options(args, &mut fields),
                    Some("srun" | "srun-" | "salloc") => interactive = true,
                    _ => {}
                }
            }
        }
        if parts.next().is_some() {
            return Err("ambiguous sacct job metadata".into());
        }
        indexed.insert(
            id.to_owned(),
            Info {
                source: "sacct",
                interactive,
                fields,
            },
        );
    }
    Ok(indexed)
}

// Only read the directive header of the archived script. Command-line options
// and recorded paths take precedence, even when only one stream was set.
fn script_paths(text: &str, records: &mut HashMap<String, Info>) {
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(id) = line.strip_prefix("Batch Script for ") else {
            continue;
        };
        let Some(info) = records.get_mut(id.trim()) else {
            continue;
        };
        if lines.next_if(|line| line.starts_with("----")).is_none() {
            continue;
        }
        let mut paths = BTreeMap::new();
        while let Some(line) =
            lines.next_if(|s| s.trim().is_empty() || s.trim_start().starts_with('#'))
        {
            if let Some(options) = line.trim_start().strip_prefix("#SBATCH")
                && options.starts_with(char::is_whitespace)
                && let Ok(words) = shell_words::split(options)
            {
                log_options(words.iter().map(String::as_str), &mut paths);
            }
        }
        for (key, value) in paths {
            info.fields.entry(key).or_insert(value);
        }
    }
}

fn control(text: &str, id: &str) -> Result<Option<Info>, String> {
    let mut fields = BTreeMap::new();
    for line in text.lines().map(str::trim_start) {
        if line.starts_with("JobId=") && fields.contains_key("JobId") {
            return Err("multiple Slurm records. Specify an explicit array task ID".into());
        }
        // Slurm prints these values on dedicated lines. Spaces, quotes and '='
        // inside a path or a job name are data, not additional scheduler fields.
        if let Some((key, value)) = line.split_once('=')
            && matches!(key, "StdOut" | "StdErr" | "WorkDir")
        {
            if present(value) {
                fields.insert(key.to_owned(), value.to_owned());
            }
            continue;
        }
        let (prefix, name) = line
            .split_once(" JobName=")
            .map_or((line, None), |(left, right)| (left, Some(right)));
        if let Some(name) = name {
            fields.insert("JobName".into(), name.to_owned());
        }
        for item in prefix.split_whitespace() {
            let Some((key, value)) = item.split_once('=') else {
                continue;
            };
            if present(value)
                && matches!(
                    key,
                    "JobId"
                        | "ArrayJobId"
                        | "ArrayTaskId"
                        | "JobName"
                        | "UserId"
                        | "Account"
                        | "QOS"
                        | "JobState"
                        | "Reason"
                        | "Dependency"
                        | "ExitCode"
                        | "Restarts"
                        | "Partition"
                        | "NodeList"
                        | "BatchHost"
                        | "NumNodes"
                        | "NumCPUs"
                        | "TimeLimit"
                        | "RunTime"
                        | "SubmitTime"
                        | "StartTime"
                        | "EndTime"
                        | "ReqTRES"
                        | "AllocTRES"
                        | "SLUID"
                )
            {
                fields.insert(key.to_owned(), value.to_owned());
            }
        }
    }
    let Some(raw) = fields.get("JobId") else {
        return Ok(None);
    };
    if let Some(parent) = fields.get("ArrayJobId") {
        let Some((base, task)) = id.split_once('_') else {
            return Err("use an explicit array task ID to locate its logs".into());
        };
        if parent != base
            || fields.get("ArrayTaskId").and_then(|t| t.split('%').next()) != Some(task)
        {
            return Err("Slurm has not assigned an individual record to this array task".into());
        }
    } else if raw != id {
        return Err("scontrol returned another job".into());
    }
    Ok(Some(Info {
        source: "scontrol",
        interactive: false,
        fields,
    }))
}

impl Info {
    pub(super) fn get(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(String::as_str)
    }

    // Older sacct versions retain literal sbatch filename patterns. Resolve
    // them without running a shell and without substituting a parent job ID
    // for the distinct allocation number of a task (%j).
    fn expand(&self, id: &str, pattern: &str) -> Result<String, String> {
        if let Some(literal) = pattern.strip_prefix('\\') {
            return Ok(literal.to_owned());
        }
        let (base, task) = id.split_once('_').unwrap_or((id, "4294967294"));
        let mut chars = pattern.chars().peekable();
        let mut result = String::with_capacity(pattern.len());
        while let Some(c) = chars.next() {
            if c != '%' {
                result.push(c);
                continue;
            }
            let mut width = 0;
            while let Some(digit) = chars.peek().and_then(|c| c.to_digit(10)) {
                width = (width * 10 + digit as usize).min(10);
                chars.next();
            }
            let symbol = chars.next().ok_or("unfinished log filename pattern")?;
            let value = match symbol {
                '%' => Some("%"),
                'A' => Some(base),
                'a' => Some(task),
                'b' => task.get(task.len().saturating_sub(1)..),
                'j' | 'J' => self.get("JobId"),
                'x' => self.get("JobName"),
                'u' => self.get("UserId").and_then(|uid| uid.split('(').next()),
                'n' | 't' => Some("0"),
                'N' => self
                    .get("BatchHost")
                    .and_then(|host| host.split('.').next()),
                'r' => self.get("Restarts"),
                's' => Some("batch"),
                'S' => self.get("SLUID"),
                _ => None,
            }
            .ok_or_else(|| format!("cannot resolve %{symbol} in the log filename"))?;
            if matches!(symbol, 'A' | 'a' | 'b' | 'j' | 'J' | 'n' | 't' | 'r') {
                result.extend(std::iter::repeat_n('0', width.saturating_sub(value.len())));
            }
            result.push_str(value);
        }
        Ok(result)
    }

    fn path(&self, id: &str, stream: &str) -> Result<(String, bool), String> {
        let pattern = match stream {
            "stdout" => self.get("StdOut"),
            "stderr" => self.get("StdErr").or_else(|| self.get("StdOut")),
            _ => return Err("stream must be stdout or stderr".into()),
        };
        let path = if let Some(value) = pattern {
            self.expand(id, value)?
        } else if self.interactive {
            return Err("Interactive allocation has no recorded sbatch log file".into());
        } else {
            format!("slurm-{id}.out")
        };
        if path.starts_with('/') {
            return Ok((path, pattern.is_none()));
        }
        let cwd = self
            .get("WorkDir")
            .ok_or("Slurm did not record an absolute log path or working directory")?;
        Ok((
            format!("{}/{path}", cwd.trim_end_matches('/')),
            pattern.is_none(),
        ))
    }

    fn missing_log(&self, path: &str, stream: &str, guessed: bool) -> Result<Value, String> {
        match self.get("JobState") {
            Some("PENDING" | "CONFIGURING" | "RUNNING") => Ok(json!({
                "waiting":true, "path":path, "cursor":"", "text":"", "eof":true, "reset":false
            })),
            _ if guessed => Err(format!(
                "{stream} log not found at the default path {path:?}. Check the job's #SBATCH output and error directives."
            )),
            _ => Err(format!("{stream} log not found at {path:?}")),
        }
    }

    pub(super) fn details(&self, id: &str) -> Value {
        let mut result = json!({"source": self.source, "fields": self.fields});
        for stream in ["stdout", "stderr"] {
            match self.path(id, stream) {
                Ok((path, guessed)) => {
                    result[stream] = path.into();
                    if guessed {
                        result["warning"] = DEFAULT_WARNING.into();
                    }
                }
                Err(error) => result[format!("{stream}_error")] = error.into(),
            }
        }
        result
    }
}

const DEFAULT_WARNING: &str =
    "Slurm did not record the log path. Using the default sbatch filename.";

impl Queries {
    pub(super) async fn accounting_info(
        &self,
        ids: &[String],
    ) -> Result<HashMap<String, Info>, String> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        for id in ids {
            validate_job_id(id)?;
        }
        let fields = ACCOUNTING
            .iter()
            .map(|(key, _)| *key)
            .collect::<Vec<_>>()
            .join(",");
        for logs in [LogFields::Paths, LogFields::SubmitLine, LogFields::None] {
            let mut args = Vec::from(
                [
                    "sacct",
                    "-X",
                    "-P",
                    "--array",
                    "--noheader",
                    "--delimiter=\x1f",
                ]
                .map(String::from),
            );
            let suffix = match logs {
                LogFields::Paths => ",StdOut,StdErr",
                LogFields::SubmitLine => ",SubmitLine",
                LogFields::None => "",
            };
            args.extend([
                format!("--format={fields}{suffix}"),
                "--jobs".into(),
                ids.join(","),
            ]);
            let output = self
                .login
                .run(&Plan::query(&args)?, None, TIMEOUT, MAX_OUTPUT)
                .await?;
            if output.exit_code != 0 {
                let error = output.stderr.to_ascii_lowercase();
                let unsupported = match logs {
                    LogFields::Paths => error.contains("stdout") || error.contains("stderr"),
                    LogFields::SubmitLine => error.contains("submitline"),
                    LogFields::None => false,
                };
                if unsupported && error.contains("invalid field") {
                    continue;
                }
            }
            check_result("sacct", &output)?;
            if output.stdout_truncated {
                return Err("sacct job metadata truncated. Narrow the selection.".into());
            }
            let mut records = accounting(&output.stdout, logs)?;
            let missing: Vec<_> = records
                .iter()
                .filter(|(_, info)| {
                    !info.interactive
                        && (info.get("StdOut").is_none() || info.get("StdErr").is_none())
                })
                .map(|(id, _)| id.as_str())
                .collect();
            if !missing.is_empty() {
                let plan = Plan::query(&[
                    "sacct".into(),
                    "--batch-script".into(),
                    "--jobs".into(),
                    missing.join(","),
                ])?;
                // Script retention is optional. Do not lose valid accounting
                // data when the cluster doesn't provide archived scripts.
                let scripts = self.login.run(&plan, None, TIMEOUT, MAX_OUTPUT).await?;
                if scripts.exit_code == 0 && !scripts.stdout_truncated {
                    script_paths(&scripts.stdout, &mut records);
                }
            }
            return Ok(records);
        }
        unreachable!("the base format always returns a result")
    }

    pub(super) async fn control_info(&self, id: &str) -> Result<Option<Info>, String> {
        validate_job_id(id)?;
        let plan = Plan::query(&["scontrol", "show", "job", id].map(String::from))?;
        let output = self.login.run(&plan, None, TIMEOUT, MAX_OUTPUT).await?;
        if output.exit_code != 0
            && output
                .stderr
                .to_ascii_lowercase()
                .contains("invalid job id")
        {
            return Ok(None);
        }
        check_result("scontrol", &output)?;
        if output.stdout_truncated {
            return Err("scontrol job details truncated".into());
        }
        control(&output.stdout, id)
    }

    pub async fn logs(&self, input: Logs, max_file_bytes: Option<u64>) -> Result<Value, String> {
        let id = input.id.as_str();
        let stream = input.stream.as_deref().unwrap_or("stdout");
        if !matches!(stream, "stdout" | "stderr") {
            return Err("stream must be stdout or stderr".into());
        }
        let info = match self.control_info(id).await? {
            Some(info) => info,
            None => {
                let mut history = self
                    .accounting_info(std::slice::from_ref(&input.id))
                    .await?;
                if !history.contains_key(id)
                    && history
                        .keys()
                        .any(|key| key.split_once('_').is_some_and(|(base, _)| base == id))
                {
                    return Err("use an explicit array task ID to locate its logs".into());
                }
                history
                    .remove(id)
                    .ok_or_else(|| format!("no log path found for {id} in scontrol or sacct"))?
            }
        };
        let (path, guessed) = info.path(id, stream)?;
        let read = Read::Log {
            id,
            stream,
            cursor: input.cursor.as_deref(),
            diagnostic: false,
        };
        let mut result = self
            .read_path(read, &path, 0, input.limit, max_file_bytes)
            .await
            .map_err(|e| format!("cannot read {stream} log {path:?}: {e}"))?;
        if result["missing"] == true {
            result = info.missing_log(&path, stream, guessed)?;
        }
        result["stream"] = stream.into();
        result["id"] = id.into();
        if info.get("StdErr").is_none() || info.get("StdErr") == info.get("StdOut") {
            result["combined"] = true.into();
        }
        if guessed {
            result["warning"] = DEFAULT_WARNING.into();
        }
        Ok(result)
    }

    pub(super) async fn diagnose(
        &self,
        id: &str,
        details: &mut Value,
        max_file_bytes: Option<u64>,
    ) {
        let mut logs = Vec::new();
        for stream in ["stderr", "stdout"] {
            let Some(path) = details[stream].as_str() else {
                continue;
            };
            if stream == "stdout" && details["stderr"] == path {
                continue;
            }
            let read = Read::Log {
                id,
                stream,
                cursor: None,
                diagnostic: true,
            };
            let mut excerpt = match self.read_path(read, path, 0, None, max_file_bytes).await {
                Ok(value) => value,
                Err(error) => json!({"path":path, "error":error}),
            };
            excerpt["stream"] = stream.into();
            logs.push(excerpt);
        }
        details["diagnosis"] = if logs.iter().all(|log| !log["text"].is_string()) {
            "No readable log found. The failure cause is unknown."
        } else if logs.iter().any(|log| log["matched"] == true) {
            "Possible error text from the last 32 KiB. The failure cause is unconfirmed."
        } else {
            "No error marker found in the last 32 KiB. The failure cause is unknown."
        }
        .into();
        details["logs"] = Value::Array(logs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_active_jobs_can_wait_for_the_first_log() {
        for state in [
            "PENDING",
            "CONFIGURING",
            "RUNNING",
            "COMPLETED",
            "FAILED",
            "UNKNOWN",
        ] {
            let info = control(&format!("JobId=19 JobState={state}"), "19")
                .unwrap()
                .unwrap();
            let result = info.missing_log("/sample/out", "stdout", true);
            if matches!(state, "PENDING" | "CONFIGURING" | "RUNNING") {
                let chunk = result.unwrap();
                assert_eq!(chunk["waiting"], true);
                assert_eq!(chunk["cursor"], "");
            } else {
                assert!(result.unwrap_err().contains("/sample/out"));
            }
        }
    }

    #[test]
    fn array_paths_distinguish_the_allocation_from_the_parent_and_expand_once() {
        let info = control("JobId=904 ArrayJobId=900 ArrayTaskId=5 JobName=experiment %j\n   UserId=lab(501) GroupId=fiction(501)\n   WorkDir=/scratch/a b\n   StdOut=logs/%u-%x-%A-%03a-%j-%%.log\n   StdErr=/tmp/fiction=a b.err\n", "900_5").unwrap().unwrap();
        assert_eq!(
            info.path("900_5", "stdout").unwrap().0,
            "/scratch/a b/logs/lab-experiment %j-900-005-904-%.log"
        );
        assert_eq!(
            info.path("900_5", "stderr").unwrap().0,
            "/tmp/fiction=a b.err"
        );
        assert!(control("JobId=904 ArrayJobId=900 ArrayTaskId=5", "900").is_err());
        assert!(control("JobId=904 ArrayJobId=900 ArrayTaskId=5", "900_4").is_err());
    }

    #[test]
    fn accounting_retains_custom_names_and_defaults_stderr_to_stdout() {
        let text = [
            "45_0",
            "46",
            "test",
            "foo|bar",
            "/mock/root",
            "alpha",
            "start",
            "end",
            "lab",
            "blue",
            "fiction",
            "%x-%j-%a.txt",
            "",
        ]
        .join("\x1f");
        let history = accounting(&text, LogFields::Paths).unwrap();
        assert_eq!(
            history["45_0"].path("45_0", "stderr").unwrap(),
            ("/mock/root/foo|bar-46-0.txt".into(), false)
        );
        let legacy = accounting(text.split("\x1f%x").next().unwrap(), LogFields::None).unwrap();
        assert_eq!(
            legacy["45_0"].path("45_0", "stdout").unwrap(),
            ("/mock/root/slurm-45_0.out".into(), true)
        );
    }

    #[test]
    fn legacy_accounting_recovers_sbatch_paths_without_exposing_arguments() {
        let row = [
            "42", "42", "user", "train", "/work", "node", "start", "end", "lab", "qos", "gpu",
        ]
        .join("\x1f");
        for (line, out, err) in [
            (
                "sbatch --parsable -J train -p gpu -t 00:25:00 -o logs/%j_%x.log --export=TOKEN=secret run.slurm -e secret",
                "logs/42_train.log",
                "logs/42_train.log",
            ),
            (
                "/bin/sbatch --output='my logs/%j' -eerr-%j run.sh",
                "my logs/42",
                "err-42",
            ),
            (
                "sbatch -oignored -oout --error error.log run.sh",
                "out",
                "error.log",
            ),
            ("sbatch --error=err run.sh", "slurm-42.out", "err"),
            ("sbatch run.sh -o secret", "slurm-42.out", "slurm-42.out"),
            (
                "sbatch --wrap 'echo -e secret'",
                "slurm-42.out",
                "slurm-42.out",
            ),
        ] {
            let history = accounting(&format!("{row}\x1f{line}"), LogFields::SubmitLine).unwrap();
            let details = history["42"].details("42");
            assert_eq!(details["stdout"], format!("/work/{out}"));
            assert_eq!(details["stderr"], format!("/work/{err}"));
            assert_eq!(details["warning"].is_string(), out == "slurm-42.out");
            assert!(!details.to_string().contains("secret"));
        }
    }

    #[test]
    fn archived_directives_fill_only_missing_paths_before_the_first_command() {
        let record = |id: &str, line: &str| {
            [
                id, id, "user", "train", "/work", "node", "start", "end", "lab", "qos", "gpu", line,
            ]
            .join("\x1f")
        };
        let text = [
            record("42", "sbatch -o cli-%j"),
            record("43_2", "sbatch"),
            record("44", "srun- bash"),
        ]
        .join("\n");
        let mut history = accounting(&text, LogFields::SubmitLine).unwrap();
        script_paths(
            "Batch Script for 42
--------
#!/bin/bash
#SBATCH -o ignored -e 'errors/%j err'
echo secret
#SBATCH -e secret
Batch Script for 43_2
--------
# comment

  #SBATCH --output=quality/%A_%a.log
run
Batch Script for 44
--------
NONE\n",
            &mut history,
        );
        let first = history["42"].details("42");
        assert_eq!(first["stdout"], "/work/cli-42");
        assert_eq!(first["stderr"], "/work/errors/42 err");
        assert!(!first.to_string().contains("secret"));
        let array = history["43_2"].details("43_2");
        assert_eq!(array["stdout"], "/work/quality/43_2.log");
        assert_eq!(array["stderr"], array["stdout"]);
        assert!(history["44"].path("44", "stdout").is_err());
    }
}
