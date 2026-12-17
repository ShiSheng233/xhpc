//! Operations shared by the CLI, dashboard and MCP. Remote arguments are passed
//! through plans, including every path and option originating in a request.
mod experiment;
mod files;
mod groups;
mod jobs;
mod logs;
mod resources;
mod usage;
mod why;

pub use files::{DirectoryOptions, FileSort};
pub(crate) use resources::ResourceCache;
pub use resources::resource_plans;

use std::{path::Path, sync::Arc, time::Duration};

use self::experiment::Experiment;
use crate::{Login, Native, Output, Plan, api, submission_id};
use serde_json::{Value, json};
use xhpc_slurm::jobs::validate_job_id;

const TIMEOUT: Option<Duration> = Some(Duration::from_secs(60));
const MAX_OUTPUT: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub enum QuerySource {
    Client,
    Dashboard {
        log_limit: u64,
        directory: Option<DirectoryOptions>,
    },
}

impl QuerySource {
    pub fn log_limit(&self) -> Option<u64> {
        match self {
            Self::Client => None,
            Self::Dashboard { log_limit, .. } => Some(*log_limit),
        }
    }
}

pub struct Queries {
    login: Arc<Login>,
    groups: groups::Groups,
}

impl Queries {
    pub fn new(login: Arc<Login>, state_dir: &Path) -> Result<Self, String> {
        Ok(Self {
            groups: groups::Groups::new(state_dir),
            login,
        })
    }

    async fn query(&self, program: &str, plan: Plan) -> Result<String, String> {
        let output = self.login.run(&plan, None, TIMEOUT, MAX_OUTPUT).await?;
        check_query(program, &output)?;
        Ok(output.stdout)
    }

    pub async fn sbatch(&self, mut input: api::Sbatch) -> Result<Value, String> {
        let experiment = Experiment::prepare(&mut input)?;
        let plan = submission_plan(&mut input)?;
        let output = self
            .login
            .run(
                &plan,
                input.stdin.as_deref().map(str::as_bytes),
                TIMEOUT,
                MAX_OUTPUT,
            )
            .await?;
        finish_submission(&self.groups, output, experiment).await
    }

    pub async fn experiment_outputs(&self, group: &str) -> Result<Vec<String>, String> {
        self.groups.outputs(group).await
    }

    pub async fn scancel(&self, input: api::Scancel) -> Result<Value, String> {
        if input.ids.is_empty() {
            return Err("scancel requires explicit job or array task IDs".into());
        }
        for id in &input.ids {
            validate_job_id(id)?;
        }
        let plan = Plan::native(Native::Scancel, input.ids.clone(), None)?;
        let output = self.login.run(&plan, None, TIMEOUT, MAX_OUTPUT).await?;
        check_result("scancel", &output)?;
        Ok(
            json!({ "ids": input.ids, "stdout": output.stdout, "stderr": output.stderr,
            "stdout_truncated": output.stdout_truncated, "stderr_truncated": output.stderr_truncated,
            "exit_code": output.exit_code }),
        )
    }
}

async fn finish_submission(
    groups: &groups::Groups,
    output: Output,
    experiment: Option<(String, Experiment)>,
) -> Result<Value, String> {
    let id = submission_id(&output).map_err(|e| with_stderr(e, &output))?;
    let mut warning = output.stderr.trim_end().to_owned();
    if output.stderr_truncated {
        warning.push_str("\n[sbatch stderr truncated]");
    }
    // Slurm has accepted the job. A local write failure must never invite a retry.
    let mut group = None;
    if let Some((label, data)) = experiment {
        match groups.record(id.clone(), label.clone(), data).await {
            Ok(()) => group = Some(label),
            Err(e) => warning.push_str(&format!(
                "\nJob accepted, but the local group and experiment were not saved: {e}"
            )),
        }
    }
    Ok(json!({ "id": id, "warning": warning.trim(), "group": group, "stdout": output.stdout }))
}

fn submission_plan(input: &mut api::Sbatch) -> Result<Plan, String> {
    if input.script.is_some() && input.stdin.is_some() {
        return Err("supply a remote script or a stdin script, not both".into());
    }
    if let Some(script) = input.script.take() {
        if script.is_empty() || script == "-" {
            return Err("expected a remote script path".into());
        }
        if script.starts_with('-') {
            input.args.push(format!("./{script}"));
        } else {
            input.args.push(script);
        }
    }
    if input
        .stdin
        .as_deref()
        .is_some_and(|s| s.trim().is_empty() || s.contains('\0'))
    {
        return Err("expected a non-empty stdin script without NUL bytes".into());
    }
    if input.args.is_empty() && input.stdin.is_none() {
        return Err("provide a remote script or pipe one to sbatch".into());
    }
    Plan::native(
        Native::Sbatch,
        std::mem::take(&mut input.args),
        input.cwd.as_deref(),
    )
}

fn with_stderr(message: String, output: &Output) -> String {
    match output.stderr.trim() {
        "" => message,
        stderr => format!("{message}: {stderr}"),
    }
}

fn check_query(program: &str, output: &Output) -> Result<(), String> {
    check_result(program, output)?;
    if output.stdout_truncated {
        return Err(format!(
            "{program} response exceeded the output limit. Narrow the selection."
        ));
    }
    Ok(())
}

fn check_result(program: &str, output: &Output) -> Result<(), String> {
    if output.timed_out {
        return Err(format!("{program} timed out"));
    }
    if output.exit_code != 0 {
        return Err(with_stderr(
            format!("{program} failed (exit {})", output.exit_code),
            output,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_path_and_group_are_never_interpreted_as_commands_or_options() {
        let mut request = api::Sbatch {
            args: vec!["--array=4-7".into()],
            group: Some("lab".into()),
            script: Some("--help '$(id)'".into()),
            ..Default::default()
        };
        let plan = submission_plan(&mut request).unwrap();
        assert_eq!(
            plan.preview(),
            "exec sbatch --parsable --array=4-7 './--help '\\''$(id)'\\'''"
        );
    }

    #[test]
    fn stdin_stays_out_of_argv_and_ambiguous_sources_are_rejected() {
        let mut request = api::Sbatch {
            stdin: Some("#!/bin/sh\necho fictional\n".into()),
            ..Default::default()
        };
        assert_eq!(
            submission_plan(&mut request).unwrap().preview(),
            "exec sbatch --parsable"
        );
        request.script = Some("task.sh".into());
        assert!(submission_plan(&mut request).is_err());
        assert!(submission_plan(&mut api::Sbatch::default()).is_err());
    }

    #[tokio::test]
    async fn local_metadata_never_changes_sbatch_or_loses_a_confirmed_id() {
        let dir = tempfile::tempdir().unwrap();
        let groups = groups::Groups::new(dir.path());
        let mut input = api::Sbatch {
            group: Some("run".into()),
            revision: Some("rev $(false)".into()),
            output_dir: Some("~/runs/$(false)".into()),
            args: vec!["--array=4-7".into(), "run.sh".into()],
            ..Default::default()
        };
        let experiment = Experiment::prepare(&mut input).unwrap();
        assert_eq!(
            submission_plan(&mut input).unwrap().preview(),
            "exec sbatch --parsable --array=4-7 run.sh"
        );
        let reply = |timed_out| Output {
            stdout: "101;demo\n".into(),
            stderr: "scheduler notice".into(),
            exit_code: 0,
            elapsed_ms: 5,
            stdout_truncated: false,
            stderr_truncated: false,
            timed_out,
        };
        assert!(
            finish_submission(&groups, reply(true), experiment)
                .await
                .is_err()
        );
        assert!(groups.load().await.unwrap().is_empty());
        std::fs::write(dir.path().join("groups.json"), "invalid").unwrap();
        input.group = Some("run".into());
        let experiment = Experiment::prepare(&mut input).unwrap();
        let receipt = finish_submission(&groups, reply(false), experiment)
            .await
            .unwrap();
        assert_eq!(receipt["id"], "101");
        assert!(receipt["group"].is_null());
        let warning = receipt["warning"].as_str().unwrap();
        assert!(warning.contains("scheduler notice"));
        assert!(warning.contains("Job accepted"));
    }
}
