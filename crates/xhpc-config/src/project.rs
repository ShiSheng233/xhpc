//! Untrusted project-level configuration.
//!
//! A project may constrain the expected campus and suggest paths and filters.
//! It can never name credentials, hosts or permissions, and it
//! is loaded only when explicitly requested: an absent `--project` yields
//! inert defaults and no directory is searched implicitly.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Project {
    pub campus: Option<String>,
    /// Remote working directory for commands run in this project.
    pub cwd: Option<String>,
    /// Local sync root. Relative paths resolve against the project file's
    /// directory once loaded.
    pub local: Option<PathBuf>,
    /// Remote sync root. `~` is resolved on the remote side, never locally.
    pub remote: Option<String>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub sync: Option<SyncFilters>,
    pub results: Option<Results>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SyncFilters {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Results {
    pub local: PathBuf,
    pub remote: String,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

impl Project {
    pub fn check_campus(&self, config: &super::Config) -> Result<(), String> {
        let actual = config.campus();
        if let Some(expected) = &self.campus
            && !expected.eq_ignore_ascii_case(actual)
        {
            return Err(format!(
                "project requires campus {expected}, configured login and DTN identify {actual}. Select the matching trusted --config"
            ));
        }
        Ok(())
    }

    pub fn roots(&self, pull: bool) -> (Option<&Path>, Option<&str>) {
        if pull && let Some(results) = &self.results {
            return (Some(&results.local), Some(&results.remote));
        }
        (self.local.as_deref(), self.remote.as_deref())
    }

    pub fn filters(&self, pull: bool) -> (&[String], &[String]) {
        if pull && let Some(results) = &self.results {
            return (&results.include, &results.exclude);
        }
        if !pull && let Some(sync) = &self.sync {
            return (&sync.include, &sync.exclude);
        }
        (&self.include, &self.exclude)
    }

    /// Load an explicit project file. Without a path the result is inert
    /// defaults: arbitrary working-directory content is never trusted.
    pub fn load(path: Option<&Path>) -> Result<Self, String> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read project file {}: {e}", path.display()))?;
        let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
        Self::parse(&content, absolute.parent())
    }

    fn parse(content: &str, base: Option<&Path>) -> Result<Self, String> {
        let mut project: Project =
            toml::from_str(content).map_err(|e| super::sanitize_toml_error(content, &e))?;
        if project.sync.is_some() && (!project.include.is_empty() || !project.exclude.is_empty()) {
            return Err("move top-level include and exclude into [sync]".into());
        }
        for local in [
            project.local.as_mut(),
            project.results.as_mut().map(|r| &mut r.local),
        ]
        .into_iter()
        .flatten()
        {
            if local.as_os_str().is_empty() {
                return Err("project local path must not be empty".into());
            }
            if let Some(base) = base
                && local.is_relative()
            {
                *local = base.join(&*local);
            }
        }
        project.validate()
    }

    fn validate(self) -> Result<Self, String> {
        if self
            .campus
            .as_deref()
            .is_some_and(|c| !c.eq_ignore_ascii_case("sip") && !c.eq_ignore_ascii_case("xec"))
        {
            return Err("project campus must be SIP or XEC".into());
        }
        for (field, value) in [("cwd", &self.cwd), ("remote", &self.remote)] {
            if let Some(value) = value {
                validate_remote_path(field, value)?;
            }
        }
        if let Some(results) = &self.results {
            validate_remote_path("results.remote", &results.remote)?;
        }
        Ok(self)
    }
}

/// Remote paths are interpolated into shell commands: reject empty values and
/// anything carrying control characters (including NUL, newlines and ANSI
/// escapes) without echoing the offending input.
fn validate_remote_path(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("project {field} must not be empty"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!(
            "project {field} must not contain control characters"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn campus_only_constrains_the_trusted_pair() {
        let sip = super::super::Config::parse("").unwrap();
        let xec = super::super::Config::parse("[login]\nhost='xeclogin.hpc.xjtlu.edu.cn'").unwrap();
        let custom = super::super::Config::parse("[transfer]\nhost='files.example.org'").unwrap();
        for (name, expected, wrong) in [("sip", &sip, &xec), ("XEC", &xec, &sip)] {
            let project = Project::parse(&format!("campus='{name}'"), None).unwrap();
            project.check_campus(expected).unwrap();
            assert!(project.check_campus(wrong).is_err());
            assert!(project.check_campus(&custom).is_err());
        }
        Project::default().check_campus(&custom).unwrap();
        assert!(Project::parse("campus='custom'", None).is_err());
    }

    #[test]
    fn absent_path_yields_inert_defaults() {
        let project = Project::load(None).unwrap();
        assert!(project.cwd.is_none());
        assert!(project.local.is_none());
        assert!(project.remote.is_none());
        assert!(project.include.is_empty());
        assert!(project.exclude.is_empty());
    }

    #[test]
    fn full_project_parses() {
        let project = Project::parse(
            "cwd = '~/work/main/'\nlocal = 'src'\nremote = '~/work/main/'\n\
             include = ['*.rs', 'data/']\nexclude = ['target/', '*.log']\n",
            Some(Path::new("/tmp/synthetic-proj")),
        )
        .unwrap();
        assert_eq!(project.cwd.as_deref(), Some("~/work/main/"));
        assert_eq!(project.remote.as_deref(), Some("~/work/main/"));
        assert_eq!(project.include, ["*.rs", "data/"]);
        assert_eq!(project.exclude, ["target/", "*.log"]);
    }

    #[test]
    fn download_defaults_are_independent_and_relative_to_the_project_file() {
        let project = Project::parse(
            "local='.'\nremote='~/work'\n[sync]\ninclude=['src/**']\nexclude=['*.csv']\n\
             [results]\nlocal='reports'\nremote='~/work/out'\ninclude=['*.csv']\nexclude=['scratch']",
            Some(Path::new("/tmp/demo")),
        ).unwrap();
        assert_eq!(
            project.roots(true),
            (Some(Path::new("/tmp/demo/reports")), Some("~/work/out"))
        );
        assert_eq!(project.roots(false).1, Some("~/work"));
        assert_eq!(project.filters(false).0, ["src/**"]);
        assert_eq!(project.filters(true).0, ["*.csv"]);
        assert_eq!(project.filters(true).1, ["scratch"]);
        assert!(Project::parse("include=['a']\n[sync]\ninclude=['b']", None).is_err());
        assert!(Project::parse("[results]\nremote='~/out'\nlocal=''", None).is_err());
        assert!(
            Project::parse("[results]\nremote='~/out'\nlocal='out'\nhost='other'", None).is_err()
        );
    }

    #[test]
    fn relative_local_resolves_against_file_directory() {
        let project =
            Project::parse("local = 'sub/dir'", Some(Path::new("/tmp/synthetic-proj"))).unwrap();
        assert_eq!(
            project.local.as_deref(),
            Some(Path::new("/tmp/synthetic-proj/sub/dir"))
        );
    }

    #[test]
    fn absolute_local_is_kept_as_is() {
        let root = std::env::temp_dir().join("synthetic");
        let project = Project::parse(
            &format!("local = '{}'", root.display()),
            Some(Path::new("unused")),
        )
        .unwrap();
        assert_eq!(project.local.as_deref(), Some(root.as_path()));
    }

    #[test]
    fn unknown_fields_are_rejected_without_echo() {
        let marker = "synthetic-unknown-key-marker";
        let err = Project::parse(&format!("{marker} = 1\n"), None).unwrap_err();
        assert!(err.contains("TOML"), "{err}");
        assert!(!err.contains(marker), "{err}");
    }

    #[test]
    fn parse_errors_never_echo_input_values() {
        let marker = "synthetic-value-marker";
        let err = Project::parse(&format!("cwd = \"{marker}\"\nlocal = oops\n"), None).unwrap_err();
        assert!(!err.contains(marker), "{err}");
        assert!(err.contains("line"), "{err}");
    }

    #[test]
    fn empty_cwd_and_remote_are_rejected() {
        assert!(Project::parse("cwd = ''", None).is_err());
        assert!(Project::parse("remote = '   '", None).is_err());
    }

    #[test]
    fn control_characters_are_rejected() {
        for bad in [
            "cwd = \"a\\nb\"",
            "remote = \"x\\u0000y\"",
            "cwd = \"\\u001b[2j\"",
        ] {
            assert!(Project::parse(bad, None).is_err(), "{bad}");
        }
    }

    #[test]
    fn validation_errors_do_not_echo_values() {
        let marker = "synthetic-control-marker";
        let err = Project::parse(&format!("remote = \"{marker}\\n\""), None).unwrap_err();
        assert!(!err.contains(marker), "{err}");
    }

    #[test]
    fn explicit_missing_file_is_an_error() {
        let err =
            Project::load(Some(Path::new("/definitely/not/a/real/xhpc-project.toml"))).unwrap_err();
        assert!(err.contains("cannot read"), "{err}");
    }

    #[test]
    fn load_resolves_relative_local_from_real_file() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let file = dir.join("project.toml");
        std::fs::write(&file, "cwd = '~/run/'\nlocal = 'code'\n").unwrap();
        let project = Project::load(Some(&file)).unwrap();
        assert_eq!(project.local.as_deref(), Some(dir.join("code").as_path()));
        assert_eq!(project.cwd.as_deref(), Some("~/run/"));
    }
}
