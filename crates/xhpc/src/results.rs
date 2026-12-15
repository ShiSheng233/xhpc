use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use xhpc_client::api::{Direction, Request, Transfer};

use crate::ipc::Client;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pull {
    pub group: String,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub verify: bool,
    #[serde(default)]
    pub rsync: bool,
}

fn components(path: &str) -> Result<Vec<&str>, String> {
    if !(path.starts_with('/') || path.starts_with("~/")) || path.contains('\\') {
        return Err("expected an absolute or ~/ results path".into());
    }
    let mut parts = vec![if path.starts_with('/') { "/" } else { "~" }];
    for part in path.split('/').skip(1) {
        if matches!(part, "" | ".") {
            continue;
        }
        // A drive-relative component (C:name) would replace the Windows prefix on push.
        if part.chars().any(char::is_control)
            || Path::new(part).file_name() != Some(std::ffi::OsStr::new(part))
        {
            return Err("invalid results path component".into());
        }
        parts.push(part);
    }
    Ok(parts)
}

// Validate the whole batch before starting any transfer. A recorded path is
// remote data, never an absolute destination on the user's machine.
fn destinations(
    local: &Path,
    root: &str,
    outputs: Vec<String>,
) -> Result<Vec<(String, String)>, String> {
    if outputs.is_empty() {
        return Err("no output directories recorded for this group".into());
    }
    let base = components(root)?;
    let mut targets = BTreeMap::new();
    for output in outputs {
        let parts = components(&output)?;
        let suffix = parts
            .strip_prefix(base.as_slice())
            .ok_or_else(|| format!("output outside [results].remote: {output}"))?;
        let mut path = local.to_owned();
        for part in suffix {
            path.push(part);
        }
        let target = path
            .into_os_string()
            .into_string()
            .map_err(|_| "local path must be UTF-8")?;
        let key = PathBuf::from(target.to_lowercase());
        if targets.insert(key, (output, target)).is_some() {
            return Err("ambiguous local results destinations".into());
        }
    }
    let mut previous: Option<&Path> = None;
    for path in targets.keys() {
        if previous.is_some_and(|parent| path.starts_with(parent)) {
            return Err(
                "nested output directories would overlap, pull the parent explicitly".into(),
            );
        }
        previous = Some(path);
    }
    Ok(targets.into_values().collect())
}

pub async fn pull(client: &Client, input: Pull) -> Result<Vec<Value>, String> {
    let results = client
        .project
        .results
        .as_ref()
        .ok_or("results pull requires --project with a [results] section")?;
    let data = client
        .call(Request::ExperimentOutputs { group: input.group })
        .await?;
    let outputs = serde_json::from_value(data).map_err(|e| e.to_string())?;
    let targets = destinations(&results.local, &results.remote, outputs)?;
    let mut jobs = Vec::with_capacity(targets.len());
    for (remote, local) in targets {
        let request = Transfer {
            direction: Direction::Pull,
            remote: remote.clone(),
            local,
            single_file: false,
            max_file_bytes: None,
            include: Vec::new(),
            exclude: Vec::new(),
            dry_run: input.dry_run,
            verify: input.verify,
            rsync: input.rsync,
        };
        // Keep earlier transfer IDs visible even if another request fails.
        jobs.push(match client.call(Request::Transfer(request)).await {
            Ok(job) => job,
            Err(error) => json!({"remote":remote, "error":error}),
        });
    }
    Ok(jobs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_paths_preserve_subdirectories_and_reject_escape_or_collisions() {
        let base = std::env::temp_dir().join("reports");
        let map = |paths: &[&str]| {
            destinations(
                &base,
                "~/out/",
                paths.iter().map(|s| s.to_string()).collect(),
            )
        };
        let mapped = map(&["~/out/b/run", "~/out/a/run"]).unwrap();
        assert_eq!(Path::new(&mapped[0].1), base.join("a/run"));
        assert_eq!(Path::new(&mapped[1].1), base.join("b/run"));
        for paths in [
            &[][..],
            &["~/outside/a"],
            &["/out/a"],
            &["~/out/../x"],
            &["~/out/a\\b"],
            #[cfg(windows)]
            &["~/out/C:other"],
            &["~/out/A", "~/out/a"],
            &["~/out/a", "~/out/a/b"],
        ] {
            assert!(map(paths).is_err(), "{paths:?}");
        }
    }
}
