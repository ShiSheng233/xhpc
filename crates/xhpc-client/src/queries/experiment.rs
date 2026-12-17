use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{api::Sbatch, groups};

#[derive(Deserialize, Serialize)]
pub(super) struct Experiment {
    submitted_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    script: Option<String>,
    resources: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) dependency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) output_dir: Option<String>,
}

impl Experiment {
    // Capture the request before submission_plan consumes the native arguments.
    // Only the local metadata fields are taken out of the request.
    pub(super) fn prepare(input: &mut Sbatch) -> Result<Option<(String, Self)>, String> {
        let Some(group) = input.group.take() else {
            if input.revision.is_some() || input.output_dir.is_some() {
                return Err("revision and output_dir require a group".into());
            }
            return Ok(None);
        };
        groups::validate(&group)?;
        let mut experiment = Self {
            submitted_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            cwd: input.cwd.clone(),
            script: input.script.clone(),
            resources: BTreeMap::new(),
            dependency: None,
            revision: input.revision.take(),
            output_dir: input.output_dir.take(),
        };
        experiment.validate()?;
        experiment.read_options(&input.args);
        Ok(Some((group, experiment)))
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        if let Some(revision) = &self.revision
            && (revision.trim().is_empty() || revision.chars().any(char::is_control))
        {
            return Err("expected a non-blank revision without control characters".into());
        }
        if let Some(path) = &self.output_dir {
            let relative = path.strip_prefix('/').or_else(|| path.strip_prefix("~/"));
            if path.contains('\\')
                || path.chars().any(char::is_control)
                || relative.is_none_or(|rest| {
                    rest.split('/').any(|part| part == "..")
                        || rest.split('/').all(|part| matches!(part, "" | "."))
                })
            {
                return Err(
                    "output_dir must be a directory below / or ~/ without .., backslashes or control characters".into(),
                );
            }
        }
        Ok(())
    }

    // Only consume options of known arity. Guessing where an unknown option's
    // value ends could turn a private value or a script argument into a path.
    fn read_options(&mut self, args: &[String]) {
        let mut args = args.iter().map(String::as_str);
        let mut wrapped = false;
        while let Some(arg) = args.next() {
            if arg == "--" || !arg.starts_with('-') {
                let script = if arg == "--" { args.next() } else { Some(arg) };
                if !wrapped
                    && self.script.is_none()
                    && let Some(path) = script
                    && !matches!(path, "" | "-" | ":")
                {
                    self.script = Some(path.into());
                }
                break;
            }
            let Some((option, value)) = sbatch_option(arg, &mut args) else {
                break;
            };
            wrapped |= option == "wrap";
            let Some(value) = value else { continue };
            if matches!(option, "output" | "error") {
                continue;
            }
            if value.is_empty()
                || value.starts_with('-')
                || value.contains('=')
                || value.chars().any(char::is_control)
            {
                break;
            }
            if option == "dependency" {
                self.dependency = Some(value.into());
            } else {
                self.resources.insert(option.into(), value.into());
            }
        }
    }
}

// Share option boundaries with sacct SubmitLine parsing. Consume private
// arguments without returning their values. Stop at unknown arity.
pub(super) fn sbatch_option<'a>(
    arg: &'a str,
    args: &mut impl Iterator<Item = &'a str>,
) -> Option<(&'a str, Option<&'a str>)> {
    let (option, attached) = if let Some(long) = arg.strip_prefix("--") {
        long.split_once('=')
            .map_or((long, None), |(k, v)| (k, Some(v)))
    } else {
        let short = arg.strip_prefix('-')?;
        let key = match short.get(..1)? {
            "a" => "array",
            "A" => "account",
            "c" => "cpus-per-task",
            "C" => "constraint",
            "d" => "dependency",
            "G" => "gpus",
            "n" => "ntasks",
            "N" => "nodes",
            "p" => "partition",
            "q" => "qos",
            "t" => "time",
            "w" => "nodelist",
            "D" => "chdir",
            "e" => "error",
            "i" => "input",
            "J" => "job-name",
            "o" => "output",
            "x" => "exclude",
            _ => return None,
        };
        (key, (short.len() > 1).then_some(&short[1..]))
    };
    let value = match option {
        "exclusive" | "hold" | "parsable" | "requeue" | "no-requeue" | "wait" => None,
        "wrap" | "export" | "export-file" | "job-name" | "chdir" | "input" | "exclude"
        | "comment" | "mail-user" | "mail-type" => {
            attached.or_else(|| args.next())?;
            None
        }
        "output" | "error" | "dependency" | "array" | "account" | "cpus-per-task"
        | "cpus-per-gpu" | "constraint" | "gpus" | "gpus-per-node" | "gpus-per-task" | "gres"
        | "mem" | "mem-per-cpu" | "mem-per-gpu" | "nodes" | "ntasks" | "ntasks-per-node"
        | "nodelist" | "partition" | "qos" | "time" => Some(attached.or_else(|| args.next())?),
        _ if attached.is_some() => None,
        _ => return None,
    };
    Some((option, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_only_submission_options_and_the_script_path() {
        let mut request = Sbatch {
            group: Some("train".into()),
            args: [
                "--export",
                "TOKEN=secret",
                "-Jsecret",
                "--comment=secret",
                "-p",
                "gpu",
                "-c4",
                "--mem=16G",
                "--dependency",
                "afterok:17_4",
                "train script.sh",
                "--mem=secret",
                "--dependency=secret",
                "secret",
            ]
            .map(String::from)
            .into(),
            ..Default::default()
        };
        let (_, metadata) = Experiment::prepare(&mut request).unwrap().unwrap();
        assert_eq!(metadata.script.as_deref(), Some("train script.sh"));
        assert_eq!(metadata.dependency.as_deref(), Some("afterok:17_4"));
        assert_eq!(
            serde_json::json!(metadata.resources),
            serde_json::json!({
                "partition":"gpu", "cpus-per-task":"4", "mem":"16G"
            })
        );
        assert!(!serde_json::to_string(&metadata).unwrap().contains("secret"));
    }

    #[test]
    fn never_guesses_a_script_from_opaque_values_or_stdin() {
        for args in [
            vec!["--wrap", "secret"],
            vec!["--wrap=secret"],
            vec!["--plugin", "secret"],
            vec![],
        ] {
            let mut request = Sbatch {
                group: Some("train".into()),
                stdin: Some("secret".into()),
                args: args.into_iter().map(String::from).collect(),
                ..Default::default()
            };
            let (_, metadata) = Experiment::prepare(&mut request).unwrap().unwrap();
            assert!(metadata.script.is_none());
            assert!(!serde_json::to_string(&metadata).unwrap().contains("secret"));
        }
    }

    #[test]
    fn records_dependencies_after_a_private_wrap_body() {
        let mut request = Sbatch {
            group: Some("train".into()),
            args: ["--wrap", "echo secret", "-daftercorr:73"]
                .map(String::from)
                .into(),
            ..Default::default()
        };
        let (_, metadata) = Experiment::prepare(&mut request).unwrap().unwrap();
        assert_eq!(metadata.dependency.as_deref(), Some("aftercorr:73"));
        assert!(metadata.script.is_none());
        assert!(!serde_json::to_string(&metadata).unwrap().contains("secret"));
    }

    #[test]
    fn rejects_unscoped_or_unsafe_experiment_fields() {
        for path in [
            "results", "~", "/", "~/./", "/../a", "~/a/../b", "/a\\b", "/a\nb",
        ] {
            let mut input = Sbatch {
                group: Some("lab".into()),
                output_dir: Some(path.into()),
                ..Default::default()
            };
            assert!(Experiment::prepare(&mut input).is_err(), "{path:?}");
        }
        let mut input = Sbatch {
            revision: Some("v1".into()),
            ..Default::default()
        };
        assert!(Experiment::prepare(&mut input).is_err());
        input.group = Some("lab".into());
        input.revision = Some("a\nb".into());
        assert!(Experiment::prepare(&mut input).is_err());
    }
}
