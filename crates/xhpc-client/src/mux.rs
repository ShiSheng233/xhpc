use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use xhpc_config::Config;

fn control_path(home: &Path, config: &Config, create: bool) -> Result<Option<PathBuf>, String> {
    let dir = home.join(".xhpc");
    if create {
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => (),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
            Err(e) => return Err(format!("cannot create private SSH directory: {e}")),
        }
    }
    let metadata = match dir.symlink_metadata() {
        Ok(m) => m,
        Err(e) if !create && e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot inspect SSH directory: {e}")),
    };
    if !metadata.is_dir()
        || metadata.mode() & 0o777 != 0o700
        || metadata.uid() != rustix::process::geteuid().as_raw()
    {
        return Err(format!(
            "{} must be a private directory owned by you with mode 0700",
            dir.display()
        ));
    }
    // %C covers the resolved host, port and user. Separate xhpc authentication
    // sources and lifetimes as well, without hashing any credential values.
    let mut hash = DefaultHasher::new();
    // Each daemon owns its master. Stopping one trusted profile must not tear
    // down another daemon's channels, even for identical endpoints.
    std::process::id().hash(&mut hash);
    config.auth.identity_file.hash(&mut hash);
    config.auth.env_file.hash(&mut hash);
    config.auth.known_hosts.hash(&mut hash);
    config.auth.keyring.hash(&mut hash);
    config.proxy.hash(&mut hash);
    config.login.idle_timeout.hash(&mut hash);
    let socket = dir.join(format!("{:016x}-%C", hash.finish()));
    // Darwin sun_path is 104 bytes. Reserve 40 hex digits for %C and the
    // temporary suffix OpenSSH adds while publishing a new master socket.
    if dir
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, b'%' | b'$'))
        || socket.as_os_str().len() - 2 + 40 + 17 >= 104
    {
        return Err("home path cannot safely contain an OpenSSH control socket".into());
    }
    Ok(Some(socket))
}

pub(crate) fn configure(
    command: &mut Command,
    config: &Config,
    control: bool,
) -> Result<bool, String> {
    let home = dirs::home_dir().ok_or("no home directory for SSH control socket")?;
    configure_at(command, config, control, &home)
}

fn configure_at(
    command: &mut Command,
    config: &Config,
    control: bool,
    home: &Path,
) -> Result<bool, String> {
    let Some(socket) = control_path(home, config, !control)? else {
        return Ok(false);
    };
    command.arg("-S").arg(socket);
    if !control {
        command
            .args(["-o", "ControlMaster=auto", "-o"])
            .arg(format!("ControlPersist={}", config.login.idle_seconds()?));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openssh_resolves_distinct_connections_without_logging_in() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let resolve = |user: &str, host: &str, port: u16| {
            let mut config = Config::default();
            config.login.endpoint.host = host.into();
            config.login.endpoint.port = port;
            config.login.idle_timeout = "7m".into();
            config.auth.username = Some(user.into());
            let mut command = crate::ssh::base(&config, user).unwrap();
            configure_at(&mut command, &config, false, temp.path()).unwrap();
            // -G asks the system client to expand its configuration and exit.
            let output = command.args(["-G", "-T", host]).output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let text = String::from_utf8(output.stdout).unwrap();
            assert!(text.lines().any(|line| line == "controlmaster auto"));
            assert!(text.lines().any(|line| line == "controlpersist 420"));
            assert!(text.lines().any(|line| matches!(
                line,
                "stricthostkeychecking true" | "stricthostkeychecking yes"
            )));
            text.lines()
                .find_map(|line| line.strip_prefix("controlpath "))
                .unwrap()
                .to_owned()
        };
        let first = resolve("demo", "blue.example.invalid", 2222);
        assert_eq!(first, resolve("demo", "blue.example.invalid", 2222));
        assert_ne!(first, resolve("demo", "blue.example.invalid", 3333));
        assert_ne!(first, resolve("demo", "red.example.invalid", 2222));
        assert_ne!(first, resolve("other", "blue.example.invalid", 2222));
    }
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn check_is_passive_and_master_paths_are_private_and_scoped() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let home = temp.path();
        let mut config = Config::default();
        config.login.endpoint.host = "login.example.invalid".into();
        assert_eq!(control_path(home, &config, false).unwrap(), None);
        let original = control_path(home, &config, true).unwrap().unwrap();
        assert_eq!(
            Some(&original),
            control_path(home, &config, false).unwrap().as_ref()
        );
        config.auth.identity_file = Some(home.join("test-key"));
        assert_ne!(Some(original), control_path(home, &config, true).unwrap());
        let dir = home.join(".xhpc");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(control_path(home, &config, true).is_err());
        fs::remove_dir(&dir).unwrap();
        symlink(home, &dir).unwrap();
        assert!(control_path(home, &config, true).is_err());
    }
}
