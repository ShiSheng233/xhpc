//! Operations shared by the CLI, dashboard and MCP. Remote arguments are passed
//! through plans, including every path and option originating in a request.
mod files;
mod groups;
mod jobs;
mod logs;
mod resources;

pub use resources::resource_plans;

use std::{path::Path, sync::Arc, time::Duration};

use crate::{Login, Native, Output, Plan, api, submission_id};
use serde_json::{Value, json};
use xhpc_slurm::jobs::validate_job_id;

const TIMEOUT: Option<Duration> = Some(Duration::from_secs(60));
const MAX_OUTPUT: usize = 4 * 1024 * 1024;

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
        check_result(program, &output)?;
        if output.stdout_truncated {
            return Err(format!(
                "{program} response exceeded the output limit. Narrow the selection."
            ));
        }
        Ok(output.stdout)
    }

    pub async fn sbatch(&self, mut input: api::Sbatch) -> Result<Value, String> {
        if let Some(group) = input.group.as_deref() {
            groups::validate(group)?;
        }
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
        let id = submission_id(&output).map_err(|e| with_stderr(e, &output))?;
        let mut warning = output.stderr.trim_end().to_owned();
        if output.stderr_truncated {
            warning.push_str("\n[sbatch stderr truncated]");
        }
        // Slurm has already accepted the job. Report its ID even if saving the
        // optional local label fails, so the caller has no reason to resubmit.
        let mut group = input.group;
        if let Some(label) = group.as_ref()
            && let Err(e) = self.groups.assign(vec![id.clone()], label.clone()).await
        {
            warning.push_str(&format!(
                "\nJob accepted, but the local group was not saved: {e}"
            ));
            group = None;
        }
        Ok(json!({ "id": id, "warning": warning.trim(), "group": group, "stdout": output.stdout }))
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
}
