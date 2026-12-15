use std::env;
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
use std::process::Command;
#[cfg(unix)]
use std::{process::Stdio, time::Instant};
#[cfg(unix)]
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use serde::Serialize;
use xhpc_config::{Config, validate_username};

const ASKPASS_FILE: &str = "XHPC_ASKPASS_FILE";
const ASKPASS_KEYRING: &str = "XHPC_ASKPASS_KEYRING";

fn credentials(path: &Path) -> Result<(String, String), String> {
    let file = std::fs::File::open(path).map_err(|_| "cannot open trusted env file")?;
    parse_credentials(file)
}

fn parse_credentials(input: impl Read) -> Result<(String, String), String> {
    let invalid = || "invalid trusted env file: expected HPC_USERNAME and HPC_PASSWORD".to_string();
    let mut username = None;
    let mut password = None;
    for item in dotenvy::from_read_iter(input) {
        let (key, value) = item.map_err(|_| invalid())?;
        let field = match key.as_str() {
            "HPC_USERNAME" => &mut username,
            "HPC_PASSWORD" => &mut password,
            _ => continue,
        };
        if value.is_empty() || value.contains(['\0', '\r', '\n']) || field.replace(value).is_some()
        {
            return Err(invalid());
        }
    }
    let user = username.ok_or_else(invalid)?;
    validate_username(&user)?;
    Ok((user, password.ok_or_else(invalid)?))
}

pub(crate) fn username(config: &Config) -> Result<String, String> {
    let user = if let Some(path) = &config.auth.env_file {
        let (user, _) = credentials(path)?;
        if config.auth.username.as_ref().is_some_and(|u| u != &user) {
            return Err("auth.username does not match HPC_USERNAME".into());
        }
        user
    } else {
        config
            .auth
            .username
            .clone()
            .unwrap_or_else(whoami::username)
    };
    validate_username(&user)?;
    Ok(user)
}

fn stored_password(user: &str) -> Result<String, String> {
    keyring::Entry::new("xhpc", user)
        .and_then(|entry| entry.get_password())
        .map_err(|_| "cannot retrieve xhpc credential from the system keyring".into())
}

pub(crate) fn password(config: &Config) -> Result<Option<String>, String> {
    if config.auth.keyring {
        return stored_password(&username(config)?).map(Some);
    }
    if let Some(path) = &config.auth.env_file {
        let (user, password) = credentials(path)?;
        if config.auth.username.as_ref().is_some_and(|u| u != &user) {
            return Err("HPC_USERNAME changed".into());
        }
        return Ok(Some(password));
    }
    Ok(None)
}

/// OpenSSH invokes this executable with a single prompt. Refuse passphrase and
/// confirmation prompts. The password travels only on the helper's stdout pipe.
pub fn askpass() -> Option<bool> {
    let file = env::var_os(ASKPASS_FILE);
    let user = env::var(ASKPASS_KEYRING).ok();
    if file.is_none() && user.is_none() {
        return None;
    }
    let prompt = env::args_os().nth(1)?;
    if io::stdout().is_terminal()
        || !prompt
            .to_string_lossy()
            .trim_end()
            .ends_with("'s password:")
    {
        return Some(false);
    }
    let auth = match (file, user) {
        (Some(file), None) => credentials(Path::new(&file)),
        (None, Some(user)) => stored_password(&user).map(|password| (user, password)),
        _ => return Some(false),
    };
    Some(auth.is_ok_and(|(user, password)| {
        prompt.to_string_lossy().starts_with(&format!("{user}@"))
            && writeln!(io::stdout().lock(), "{password}").is_ok()
    }))
}

#[cfg(unix)]
pub(crate) fn base(config: &Config, user: &str) -> Result<Command, String> {
    open_ssh(config, &config.login.endpoint, user)
}

fn open_ssh(
    config: &Config,
    endpoint: &xhpc_config::Endpoint,
    user: &str,
) -> Result<Command, String> {
    let mut command = Command::new(if cfg!(target_os = "macos") {
        "/usr/bin/ssh"
    } else {
        "ssh"
    });
    command.args([
        "-o",
        "ServerAliveInterval=30",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "ForwardAgent=no",
        "-o",
        "ClearAllForwardings=yes",
    ]);
    command
        .env_remove("HPC_PASSWORD")
        .env_remove(ASKPASS_FILE)
        .env_remove(ASKPASS_KEYRING)
        .args([
            "-F",
            "none",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "UpdateHostKeys=no",
            "-o",
            "ConnectTimeout=15",
            "-o",
            "ConnectionAttempts=1",
            "-o",
            "NumberOfPasswordPrompts=1",
            "-o",
            "PreferredAuthentications=publickey,password",
            "-p",
            &endpoint.port.to_string(),
        ]);
    if let Some(identity) = &config.auth.identity_file {
        command.args(["-o", "IdentitiesOnly=yes"]);
        command.arg("-i").arg(identity);
    }
    if let Some(path) = &config.auth.known_hosts {
        let path = path.to_str().ok_or("known_hosts path must be UTF-8")?;
        if path.contains(['"', '\n', '\r', '%', '$']) {
            return Err("unsupported characters in known_hosts path".into());
        }
        command
            .arg("-o")
            .arg(format!("UserKnownHostsFile=\"{path}\""))
            .args(["-o", "GlobalKnownHostsFile=none"]);
    }
    command.arg("-l").arg(user);
    if config.auth.env_file.is_some() || config.auth.keyring {
        command
            .env(
                "SSH_ASKPASS",
                env::current_exe().map_err(|e| e.to_string())?,
            )
            .env("SSH_ASKPASS_REQUIRE", "force");
        if let Some(path) = &config.auth.env_file {
            command.env(ASKPASS_FILE, path);
        } else {
            command.env(ASKPASS_KEYRING, user);
        }
    } else {
        command.args(["-o", "BatchMode=yes"]);
    }
    Ok(command)
}

fn rsync_program() -> Result<std::path::PathBuf, String> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let exe = env::current_exe()
            .and_then(|path| path.canonicalize())
            .map_err(|e| e.to_string())?;
        #[cfg(target_os = "macos")]
        let bundled = exe.ends_with("Contents/Helpers/xhpc");
        #[cfg(target_os = "linux")]
        let bundled = exe.ends_with("libexec/xhpc/xhpc");
        if bundled {
            return Ok(exe.with_file_name("rsync"));
        }
    }
    Ok("rsync".into())
}

pub(crate) fn rsync_command(config: &Config) -> Result<Command, String> {
    let mut ssh = open_ssh(config, &config.transfer, &username(config)?)?;
    crate::proxy::configure(&mut ssh, config, &config.transfer)?;
    let mut command = Command::new(rsync_program()?);
    for (key, value) in ssh.get_envs() {
        if let Some(value) = value {
            command.env(key, value);
        } else {
            command.env_remove(key);
        }
    }
    // rsync's -e parser uses doubled quotes for literal quote characters.
    let mut transport = ssh.get_program().to_string_lossy().into_owned();
    for arg in ssh.get_args() {
        transport.push_str(" '");
        transport.push_str(
            &arg.to_str()
                .ok_or("rsync requires UTF-8 paths")?
                .replace('\'', "''"),
        );
        transport.push('\'');
    }
    command.arg("-e").arg(transport);
    Ok(command)
}

#[cfg(unix)]
pub(crate) fn session(config: &Config, user: &str, pty: bool) -> Result<Command, String> {
    let mut command = base(config, user)?;
    if !crate::mux::configure(&mut command, config, true)? {
        return Err("login master unavailable".into());
    }
    // A client losing the socket must not authenticate independently or replay a command.
    command
        .args(["-o", "ProxyCommand=false", "-o", "EscapeChar=none"])
        .arg(if pty { "-tt" } else { "-T" })
        .arg(&config.login.endpoint.host);
    Ok(command)
}

#[derive(Debug, Serialize, serde::Deserialize)]
pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub elapsed_ms: u128,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub timed_out: bool,
}

#[cfg(unix)]
async fn capture(mut stream: impl AsyncRead + Unpin, limit: usize) -> io::Result<(String, bool)> {
    let mut bytes = Vec::new();
    (&mut stream)
        .take(limit as u64)
        .read_to_end(&mut bytes)
        .await?;
    let truncated =
        bytes.len() == limit && tokio::io::copy(&mut stream, &mut tokio::io::sink()).await? > 0;
    Ok((
        String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        truncated,
    ))
}

#[cfg(unix)]
pub(crate) async fn collect(
    command: Command,
    input: Option<&[u8]>,
    limit: usize,
) -> Result<Output, String> {
    let start = Instant::now();
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start ssh: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let stdin = child.stdin.take();
    let feed = async move {
        if let (Some(mut pipe), Some(data)) = (stdin, input)
            && let Err(e) = pipe.write_all(data).await
            && e.kind() != io::ErrorKind::BrokenPipe
        {
            return Err(e);
        }
        Ok(())
    };
    let (status, (stdout, stdout_truncated), (stderr, stderr_truncated), ()) = tokio::try_join!(
        child.wait(),
        capture(stdout, limit),
        capture(stderr, limit),
        feed
    )
    .map_err(|e| e.to_string())?;
    Ok(Output {
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
        exit_code: status.code().unwrap_or(255),
        elapsed_ms: start.elapsed().as_millis(),
        timed_out: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn capture_distinguishes_exact_limit_and_drains_excess() {
        assert_eq!(
            capture(&b"abc"[..], 3).await.unwrap(),
            ("abc".into(), false)
        );
        let mut stream = &b"abcdef"[..];
        assert_eq!(capture(&mut stream, 3).await.unwrap(), ("abc".into(), true));
        assert!(stream.is_empty());
    }

    #[test]
    fn quoted_credentials_are_parsed_and_ambiguous_files_fail_without_echoing_values() {
        let (_, value) =
            parse_credentials(&b"HPC_USERNAME=alice\nHPC_PASSWORD='a # b'\n"[..]).unwrap();
        assert_eq!(value, "a # b");
        for contents in [
            "HPC_PASSWORD='unterminated",
            "HPC_PASSWORD=sensitive\nHPC_PASSWORD=again",
            "HPC_PASSWORD=\"a\\nb\"",
        ] {
            let file = format!("HPC_USERNAME=alice\n{contents}\n");
            let err = parse_credentials(file.as_bytes()).unwrap_err();
            assert_eq!(
                err,
                "invalid trusted env file: expected HPC_USERNAME and HPC_PASSWORD"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pipes_are_drained_independently_and_stdin_is_closed() {
        let mut command = Command::new("sh");
        command.args(["-c", "cat; printf err >&2; exit 17"]);
        let result = collect(command, Some(b"abcdef"), 3).await.unwrap();
        assert_eq!(
            (
                result.exit_code,
                result.stdout.as_str(),
                result.stderr.as_str()
            ),
            (17, "abc", "err")
        );
        assert!(result.stdout_truncated && !result.stderr_truncated && !result.timed_out);
    }
}
