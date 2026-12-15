use super::{Result, Transfer, message};
use crate::api::Direction;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use std::path::{Component, Path, PathBuf};
use xhpc_config::Config;

pub(super) struct Protected(Vec<PathBuf>);

pub(super) fn folded(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    PathBuf::from(text.to_lowercase())
}

impl Protected {
    pub(super) fn new(config: &Config, state_dir: &Path, config_path: Option<&Path>) -> Self {
        let mut paths = Vec::new();
        if let Some(dir) = dirs::config_dir() {
            paths.push(folded(&dir.join("xhpc")));
        }
        let auth = &config.auth;
        for path in [
            Some(state_dir),
            config_path,
            auth.env_file.as_deref(),
            auth.identity_file.as_deref(),
            auth.known_hosts.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            paths.push(folded(path));
            if let Ok(real) = path.canonicalize()
                && real != path
            {
                paths.push(folded(&real));
            }
        }
        Self(paths)
    }

    pub(super) fn contains(&self, path: &str) -> bool {
        let path = folded(Path::new(path));
        self.0.iter().any(|guard| path.starts_with(guard))
    }
}

pub(super) struct Filters {
    include: GlobSet,
    exclude: GlobSet,
    bark: bool,
}

fn patterns(values: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for value in values {
        let pattern = value.trim_end_matches('/');
        if pattern.is_empty() {
            return Err("empty transfer pattern".into());
        }
        builder.add(
            GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .map_err(message)?,
        );
        if !pattern.contains('/') {
            builder.add(
                GlobBuilder::new(&format!("**/{pattern}"))
                    .literal_separator(true)
                    .build()
                    .map_err(message)?,
            );
        }
    }
    builder.build().map_err(message)
}

// Directory entries from either endpoint must be a single portable component,
// even on a host whose path separator differs from the sender's.
pub(super) fn name(value: &str) -> Result<()> {
    if matches!(value, "" | "." | "..") || value.contains(['/', '\\', '\0', '\u{fffd}']) {
        return Err("unsafe transfer path component".into());
    }
    #[cfg(windows)]
    {
        let stem = value
            .split('.')
            .next()
            .unwrap()
            .trim_end()
            .to_ascii_uppercase();
        if value.ends_with(['.', ' '])
            || value.contains([':', '<', '>', '"', '|', '?', '*'])
            || matches!(
                stem.as_str(),
                "AUX" | "CON" | "NUL" | "PRN" | "CONIN$" | "CONOUT$"
            )
            || (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem[3..].chars().count() == 1
                && stem[3..].contains([
                    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³',
                ])
        {
            return Err("unsafe Windows path component".into());
        }
    }
    Ok(())
}

pub(super) fn remote_path(value: &str, home: &str) -> Result<String> {
    if value.is_empty()
        || !home.starts_with('/')
        || value.starts_with('~') && value != "~" && !value.starts_with("~/")
    {
        return Err("expected a remote path, ~ or ~/path".into());
    }
    let mut resolved = String::new();
    let suffix = if value == "~" {
        ""
    } else {
        value.strip_prefix("~/").unwrap_or(value)
    };
    let root = if value.starts_with('/') { "" } else { home };
    for part in root.split('/').chain(suffix.split('/')) {
        if matches!(part, "" | ".") {
            continue;
        }
        name(part)?;
        resolved.push('/');
        resolved.push_str(part);
    }
    if resolved.is_empty() {
        resolved.push('/');
    }
    Ok(resolved)
}

fn secret(part: &str) -> bool {
    let lower = part.to_ascii_lowercase();
    matches!(lower.as_str(), ".env" | ".ssh" | ".xhpc" | "known_hosts")
        || lower.starts_with(".env.")
        || lower.starts_with(".xhpc-tx_")
        // Older editors staged files before the shared transfer prefix existed.
        || lower.strip_prefix(".xhpc-").and_then(|s| s.strip_suffix(".part"))
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn blocked(part: &str) -> bool {
    let lower = part.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "output"
            | "outputs"
            | "cache"
            | "caches"
            | ".cache"
            | "__pycache__"
            | ".pytest_cache"
            | ".mypy_cache"
            | ".ruff_cache"
            | ".venv"
            | "venv"
            | ".git"
            | ".ssh"
            | "checkpoints"
            | ".ipynb_checkpoints"
            | "wandb"
            | "runs"
            | "logs"
            | "node_modules"
    ) || lower.ends_with(".pyc")
        || lower.ends_with(".pyo")
        || credential(&lower)
}

fn credential(lower: &str) -> bool {
    matches!(
        lower,
        ".aws"
            | ".config"
            | ".netrc"
            | ".git-credentials"
            | "credentials"
            | "credentials.json"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
            | ".credentials"
            | "secrets"
            | "secrets.json"
    ) || lower.ends_with(".pem")
        || lower.ends_with(".key")
}

pub fn preview_allowed(path: &str) -> bool {
    !parts(path)
        .any(|part| secret(part) || credential(&part.to_ascii_lowercase()) || part == ".bark.conf")
}

pub fn edit_allowed(path: &str) -> bool {
    (path.starts_with('/') || path.starts_with("~/"))
        && !path.ends_with('/')
        && !path.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        && path
            .split('/')
            .filter(|p| !p.is_empty())
            .all(|p| name(p).is_ok())
        && preview_allowed(path)
        && within_fyp(path, false, false)
        && (fyp_suffix(path).is_none() || !parts(path).any(blocked))
}

fn parts(path: &str) -> impl Iterator<Item = &str> {
    path.split(['/', '\\'])
        .filter(|part| !matches!(*part, "" | "."))
}

fn fyp_suffix(path: &str) -> Option<impl Iterator<Item = &str>> {
    let mut suffix = parts(path);
    suffix.find(|part| part.eq_ignore_ascii_case("fyp"))?;
    let mut suffix = suffix.peekable();
    if suffix
        .peek()
        .is_some_and(|part| part.eq_ignore_ascii_case("main"))
    {
        suffix.next();
    }
    Some(suffix)
}

fn within_fyp(path: &str, directory: bool, bark: bool) -> bool {
    let Some(mut suffix) = fyp_suffix(path) else {
        return true;
    };
    match suffix.next() {
        None => directory,
        Some("src" | "scripts") => directory || suffix.next().is_some(),
        Some(".bark.conf") => !directory && bark && suffix.next().is_none(),
        _ => false,
    }
}

impl Filters {
    pub(super) fn new(input: &Transfer) -> Result<Self> {
        let local = Path::new(&input.local);
        if !local.is_absolute() {
            return Err("local transfer path must be absolute".into());
        }
        for component in local.components() {
            match component {
                Component::ParentDir => {
                    return Err("parent traversal in local transfer path".into());
                }
                Component::Normal(part) => name(part.to_str().ok_or("expected a UTF-8 filename")?)?,
                #[cfg(windows)]
                Component::Prefix(prefix)
                    if !matches!(
                        prefix.kind(),
                        std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
                    ) =>
                {
                    return Err("local drive path required".into());
                }
                _ => {}
            }
        }
        remote_path(&input.remote, "/")?;
        if parts(&input.local).chain(parts(&input.remote)).any(secret) {
            return Err(".env, SSH credentials and private state cannot be transferred".into());
        }
        if input.direction == Direction::Sync
            && parts(&input.local).any(|part| part.eq_ignore_ascii_case(".git"))
        {
            return Err("sync excludes Git metadata".into());
        }
        if input.direction != Direction::Pull {
            for path in [&input.local, &input.remote] {
                if (!within_fyp(path, true, false) && !within_fyp(path, false, true))
                    || fyp_suffix(path).is_some_and(|mut suffix| suffix.any(blocked))
                {
                    return Err(
                        "FYP uploads are restricted to src/, scripts/ and explicit .bark.conf"
                            .into(),
                    );
                }
            }
        }
        Ok(Self {
            include: patterns(&input.include)?,
            exclude: patterns(&input.exclude)?,
            bark: input.include.iter().any(|pattern| pattern == ".bark.conf"),
        })
    }

    pub(super) fn allowed(
        &self,
        relative: &str,
        local: &str,
        remote: &str,
        directory: bool,
        upload: bool,
    ) -> bool {
        if !relative.is_empty() && self.exclude.is_match(relative) {
            return false;
        }
        let bark = !directory && (relative.is_empty() || self.bark && relative == ".bark.conf");
        if parts(local)
            .chain(parts(remote))
            .any(|part| secret(part) || !bark && part.eq_ignore_ascii_case(".bark.conf"))
        {
            return false;
        }
        if !upload || fyp_suffix(local).is_none() && fyp_suffix(remote).is_none() {
            return true;
        }
        if !within_fyp(local, directory, bark) || !within_fyp(remote, directory, bark) {
            return false;
        }
        !parts(local).chain(parts(remote)).any(blocked)
    }

    pub(super) fn include(&self, relative: &str, directory: bool) -> bool {
        (relative.is_empty() || !self.exclude.is_match(relative))
            && (self.include.is_empty() || !directory && self.include.is_match(relative))
    }
}
