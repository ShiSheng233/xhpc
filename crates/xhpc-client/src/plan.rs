use xhpc_config::{Config, Permissions};
use xhpc_slurm::{
    jobs,
    resources::{Resources, srun_args},
};

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Native {
    Sinfo,
    Squeue,
    Sacct,
    Scontrol,
    Sbatch,
    Scancel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Access {
    Query,
    Submit,
    Control,
    Shell,
}

/// A preview is safe to build without loading credentials. Only a checked plan can run.
#[derive(Debug)]
pub struct Plan {
    command: String,
    access: Access,
    pub(crate) pty: bool,
}

pub(crate) fn quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

pub(crate) fn remote_path(path: &str) -> String {
    match path {
        "~" => "\"$HOME\"".into(),
        _ => match path.strip_prefix("~/") {
            Some(rest) => format!("\"$HOME\"/{}", quote(rest)),
            None => quote(path),
        },
    }
}

impl Plan {
    fn new(argv: &[String], cwd: Option<&str>, access: Access, pty: bool) -> Result<Self, String> {
        if argv.is_empty() || argv.iter().any(|arg| arg.contains('\0')) {
            return Err("expected a command with no NUL bytes".into());
        }
        let mut command = String::new();
        if let Some(path) = cwd {
            if path.is_empty() || path.contains('\0') || path == "-" {
                return Err("invalid remote working directory".into());
            }
            command.push_str("CDPATH= cd -- ");
            command.push_str(&remote_path(path));
            command.push_str(" && ");
        }
        command.push_str("exec");
        for arg in argv {
            command.push(' ');
            if access == Access::Submit && arg.starts_with("~/") {
                command.push_str(&remote_path(arg));
            } else {
                command.push_str(&quote(arg));
            }
        }
        Ok(Self {
            command,
            access,
            pty,
        })
    }

    pub fn preview(&self) -> &str {
        &self.command
    }

    pub fn authorize(&self, permissions: &Permissions) -> Result<(), String> {
        let (allowed, name) = match self.access {
            Access::Query => (permissions.query, "query"),
            Access::Submit => (permissions.submit, "submit"),
            Access::Control => (permissions.control, "control"),
            Access::Shell => (permissions.shell, "shell"),
        };
        if allowed {
            Ok(())
        } else {
            Err(format!(
                "permission denied: enable permissions.{name} in trusted user configuration"
            ))
        }
    }

    pub(crate) fn submission(&self) -> bool {
        self.access == Access::Submit
    }

    fn allocation(
        config: &Config,
        profile: Option<&str>,
        resources: Option<&Resources>,
    ) -> Result<Vec<String>, String> {
        let preset = profile
            .map(|name| {
                config
                    .shell
                    .get(name)
                    .ok_or_else(|| format!("unknown shell profile: {name}"))
            })
            .transpose()?;
        if preset.is_none() && resources.is_none() {
            return Ok(vec![]);
        }
        srun_args(preset, resources.unwrap_or(&Resources::default()))
    }

    pub fn shell(
        config: &Config,
        cwd: Option<&str>,
        profile: Option<&str>,
        resources: Option<&Resources>,
    ) -> Result<Self, String> {
        let mut argv = Self::allocation(config, profile, resources)?;
        if !argv.is_empty() {
            argv.push("--pty".into());
        }
        argv.extend(["bash".into(), "-il".into()]);
        Self::new(&argv, cwd, Access::Shell, true)
    }

    pub fn exec(
        config: &Config,
        cwd: Option<&str>,
        profile: Option<&str>,
        resources: Option<&Resources>,
        env: &[String],
        command: Vec<String>,
    ) -> Result<Self, String> {
        let mut argv = Self::allocation(config, profile, resources)?;
        if !env.is_empty() {
            argv.push("env".into());
            for entry in env {
                let valid = entry.split_once('=').is_some_and(|(key, _)| {
                    !key.is_empty()
                        && key.bytes().enumerate().all(|(i, b)| {
                            b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
                        })
                });
                if !valid {
                    return Err("expected --env NAME=value".into());
                }
                argv.push(entry.clone());
            }
        }
        if command.first().is_none_or(|s| s.is_empty()) {
            return Err("missing command".into());
        }
        if command.len() == 1 {
            argv.extend(["bash".into(), "-c".into(), "--".into()]);
        } else if command[0].starts_with('-') {
            return Err("program name must not start with '-'".into());
        }
        argv.extend(command);
        Self::new(&argv, cwd, Access::Shell, false)
    }

    pub fn native(tool: Native, args: Vec<String>, cwd: Option<&str>) -> Result<Self, String> {
        let (name, access) = match tool {
            Native::Sinfo => ("sinfo", Access::Query),
            Native::Squeue => ("squeue", Access::Query),
            Native::Sacct => ("sacct", Access::Query),
            Native::Scontrol => {
                let access = match args.first().map(String::as_str) {
                    Some("show" | "ping" | "version") => Access::Query,
                    Some("hold" | "release" | "suspend" | "resume" | "requeue" | "requeuehold") => {
                        Access::Control
                    }
                    _ => Access::Shell,
                };
                ("scontrol", access)
            }
            Native::Sbatch => ("sbatch", Access::Submit),
            Native::Scancel => ("scancel", Access::Control),
        };
        let mut argv = vec![name.into()];
        if matches!(tool, Native::Sbatch) {
            argv.push("--parsable".into());
        }
        argv.extend(args);
        Self::new(&argv, cwd, access, false)
    }

    pub(crate) fn query(argv: &[String]) -> Result<Self, String> {
        Self::new(argv, None, Access::Query, false)
    }

    pub(crate) fn label(&self) -> &'static str {
        match self.access {
            Access::Query => "query",
            Access::Control => "job control",
            Access::Submit => "submission",
            Access::Shell => "command",
        }
    }

    pub fn queue(ids: &[String]) -> Result<Self, String> {
        Self::new(&jobs::queue_args(ids)?, None, Access::Query, false)
    }

    pub fn history() -> Result<Self, String> {
        Self::query(&jobs::history_args())
    }

    pub fn accounting(ids: &[String]) -> Result<Self, String> {
        Self::new(&jobs::accounting_args(ids)?, None, Access::Query, false)
    }

    pub fn resources(qos: Option<&str>) -> Result<Self, String> {
        let mut argv = vec!["slurm-tool".into()];
        if let Some(qos) = qos {
            if qos.is_empty() || qos.starts_with('-') {
                return Err("invalid QoS".into());
            }
            argv.extend(["-q".into(), qos.into()]);
        }
        Self::new(&argv, None, Access::Query, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_uses_remote_home_and_quotes_script_arguments() {
        let plan = Plan::native(
            Native::Sbatch,
            vec![
                "scripts/demo.slurm".into(),
                "a'b $(pwd)".into(),
                String::new(),
            ],
            Some("~/example/"),
        )
        .unwrap();
        assert_eq!(
            plan.preview(),
            "CDPATH= cd -- \"$HOME\"/example/ && exec sbatch --parsable scripts/demo.slurm 'a'\\''b $(pwd)' ''"
        );
    }

    #[test]
    fn permission_checks_cover_scontrol_and_shell_escape_routes() {
        let config = Config::default();
        for cmd in ["update", "hold", "write", "--quiet", "show;id"] {
            let plan = Plan::native(Native::Scontrol, vec![cmd.into()], None).unwrap();
            assert!(plan.authorize(&config.permissions).is_err());
        }
        let show = Plan::native(
            Native::Scontrol,
            vec!["show".into(), "job".into(), "42;id".into()],
            None,
        )
        .unwrap();
        assert!(show.authorize(&config.permissions).is_ok());
        assert_eq!(show.preview(), "exec scontrol show job '42;id'");
        let resources = Resources {
            partition: Some("demo".into()),
            ..Resources::default()
        };
        let shell = Plan::shell(&config, None, None, Some(&resources)).unwrap();
        assert!(shell.authorize(&config.permissions).is_err());
        assert!(shell.preview().starts_with("exec srun "));
        assert!(shell.preview().ends_with("--pty bash -il"));
    }
}
