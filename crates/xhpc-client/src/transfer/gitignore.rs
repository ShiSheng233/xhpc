use super::{Result, files::Kind, message, policy::Protected};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::{io::ErrorKind, path::Path};
use tokio::task::spawn_blocking;

// The planner walks depth first. Keep only the matchers on the current branch.
#[derive(Default)]
pub(super) struct Rules(Vec<Gitignore>);

fn load(dir: &Path) -> Result<Gitignore> {
    let path = dir.join(".gitignore");
    let mut builder = GitignoreBuilder::new(dir);
    if let Some(error) = builder.add(&path) {
        return Err(format!(
            "cannot read sync rules from {}: {error}",
            path.display()
        ));
    }
    builder.build().map_err(message)
}

impl Rules {
    // `sync ./src` must still see `/src/generated/` in the repository root.
    // Outside a repository, only use rules within the selected tree.
    pub(super) async fn parents(
        source: &Path,
        directory: bool,
        protected: &Protected,
    ) -> Result<Self> {
        let start = if directory {
            source
        } else {
            source.parent().ok_or("missing source parent")?
        };
        let mut ancestors = Vec::new();
        for dir in start.ancestors() {
            if dir != source {
                ancestors.push(dir);
            }
            if tokio::fs::try_exists(dir.join(".git"))
                .await
                .map_err(message)?
            {
                break;
            }
            if dir.parent().is_none() {
                ancestors.truncate(usize::from(!directory));
            }
        }
        let mut rules = Self::default();
        for dir in ancestors.into_iter().rev() {
            if rules.ignored(dir, true) {
                return Err("sync source is inside a gitignored directory".into());
            }
            match tokio::fs::symlink_metadata(dir.join(".gitignore")).await {
                Ok(meta) if meta.is_file() => rules.enter(dir, protected).await?,
                Ok(_) => (),
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                Err(error) => return Err(message(error)),
            }
        }
        Ok(rules)
    }

    async fn enter(&mut self, dir: &Path, protected: &Protected) -> Result<()> {
        if protected.contains(dir.join(".gitignore").to_str().unwrap()) {
            return Err("cannot use a protected file as .gitignore".into());
        }
        let dir = dir.to_owned();
        let matcher = spawn_blocking(move || load(&dir))
            .await
            .map_err(message)??;
        if !matcher.is_empty() {
            self.0.push(matcher);
        }
        Ok(())
    }

    pub(super) async fn descend(
        &mut self,
        dir: &Path,
        children: &[(String, Kind)],
        protected: &Protected,
    ) -> Result<()> {
        if let Ok(i) = children.binary_search_by(|(name, _)| name.as_str().cmp(".gitignore"))
            && matches!(children[i].1, Kind::File(_))
        {
            self.enter(dir, protected).await?;
        }
        Ok(())
    }

    pub(super) fn ignored(&mut self, path: &Path, directory: bool) -> bool {
        if path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(".git"))
        {
            return true;
        }
        while self
            .0
            .last()
            .is_some_and(|rules| !path.starts_with(rules.path()))
        {
            self.0.pop();
        }
        for rules in self.0.iter().rev() {
            let matched = rules.matched(path, directory);
            if !matched.is_none() {
                return matched.is_ignore();
            }
        }
        false
    }
}
