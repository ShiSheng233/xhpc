use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xhpc_slurm::{ShellProfile, debug_profiles};

mod project;
pub use project::Project;

pub const TRAY_NAME: &str = "XJTLU HPC";

const SIP_LOGIN: &str = "login.hpc.xjtlu.edu.cn";
const SIP_DTN: &str = "dtn.hpc.xjtlu.edu.cn";
const XEC_LOGIN: &str = "xeclogin.hpc.xjtlu.edu.cn";
const XEC_DTN: &str = "xecdtn.hpc.xjtlu.edu.cn";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Config {
    pub tray: Tray,
    pub login: Login,
    pub transfer: Endpoint,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<Proxy>,
    pub auth: Auth,
    pub permissions: Permissions,
    pub shell: BTreeMap<String, ShellProfile>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Tray {
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Hash, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProxyType {
    Socks5,
    Http,
}

#[derive(Clone, Debug, Deserialize, Serialize, Hash)]
#[serde(deny_unknown_fields)]
pub struct Proxy {
    #[serde(rename = "type")]
    pub kind: ProxyType,
    pub host: String,
    pub port: u16,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Login {
    #[serde(flatten)]
    pub endpoint: Endpoint,
    pub idle_timeout: String,
    #[serde(default)]
    pub native: bool,
}

impl Login {
    /// OpenSSH treats zero as unlimited persistence, which would defeat idle expiry.
    pub fn idle_seconds(&self) -> Result<u32, String> {
        let raw = &self.idle_timeout;
        let (value, multiplier) = match raw.as_bytes().last() {
            Some(b's') => (&raw[..raw.len() - 1], 1),
            Some(b'm') => (&raw[..raw.len() - 1], 60),
            Some(b'h') => (&raw[..raw.len() - 1], 3600),
            _ => (raw.as_str(), 1),
        };
        value
            .parse::<u32>()
            .ok()
            .and_then(|n| n.checked_mul(multiplier))
            .filter(|&n| n > 0 && n <= i32::MAX as u32)
            .ok_or_else(|| {
                "login.idle_timeout must be a positive duration such as 30s, 15m or 1h".into()
            })
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    pub username: Option<String>,
    pub env_file: Option<PathBuf>,
    pub identity_file: Option<PathBuf>,
    pub known_hosts: Option<PathBuf>,
    #[serde(default)]
    pub keyring: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    pub query: bool,
    pub transfer: bool,
    pub edit: bool,
    pub submit: bool,
    pub control: bool,
    pub shell: bool,
    pub tunnel: bool,
}

impl Default for Permissions {
    fn default() -> Self {
        Self {
            query: true,
            transfer: false,
            edit: false,
            submit: false,
            control: false,
            shell: false,
            tunnel: false,
        }
    }
}

impl Permissions {
    pub fn can_edit(&self) -> bool {
        self.query && self.transfer && self.edit
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tray: Tray {
                name: TRAY_NAME.into(),
            },
            login: Login {
                endpoint: Endpoint {
                    host: SIP_LOGIN.into(),
                    port: 22,
                },
                idle_timeout: "15m".into(),
                native: cfg!(windows),
            },
            transfer: Endpoint {
                host: SIP_DTN.into(),
                port: 22,
            },
            proxy: None,
            auth: Auth::default(),
            permissions: Permissions::default(),
            shell: debug_profiles(),
        }
    }
}

impl Config {
    /// Load trusted configuration.
    ///
    /// With an explicit path the file must exist and parse; without one the
    /// user-level `config_dir()/xhpc/config.toml` is used when present and
    /// built-in defaults otherwise. The current directory is never consulted.
    pub fn load(path: Option<&Path>) -> Result<Self, String> {
        match path {
            Some(path) => {
                let content = std::fs::read_to_string(path)
                    .map_err(|e| format!("cannot read config file {}: {e}", path.display()))?;
                Self::parse(&content)
            }
            None => {
                let Some(dir) = dirs::config_dir() else {
                    return Ok(Self::default());
                };
                let path = dir.join("xhpc").join("config.toml");
                match std::fs::read_to_string(&path) {
                    Ok(content) => Self::parse(&content),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
                    Err(e) => Err(format!("cannot read config file {}: {e}", path.display())),
                }
            }
        }
    }

    /// Parse and merge a TOML overlay onto the built-in defaults, then validate.
    fn parse(content: &str) -> Result<Self, String> {
        let overlay: Overlay =
            toml::from_str(content).map_err(|e| sanitize_toml_error(content, &e))?;
        overlay.merge(Config::default())?.validate()
    }
}

/// Never embed file content in errors: the config may hold secrets.
fn sanitize_toml_error(content: &str, error: &toml::de::Error) -> String {
    if let Some(span) = error.span() {
        let prefix = &content[..span.start.min(content.len())];
        let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        let column = prefix.len() - prefix.rfind('\n').map_or(0, |i| i + 1) + 1;
        format!("invalid TOML configuration at line {line}, column {column}")
    } else {
        "invalid TOML configuration".into()
    }
}

// Partial mirror of Config: every field is optional so a trusted file only
// overrides what it names. Strict throughout, including nested tables.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Overlay {
    tray: TrayOverlay,
    login: LoginOverlay,
    transfer: EndpointOverlay,
    proxy: Option<Proxy>,
    auth: Auth,
    permissions: Permissions,
    shell: BTreeMap<String, ShellProfilePatch>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrayOverlay {
    name: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointOverlay {
    host: Option<String>,
    port: Option<u16>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginOverlay {
    host: Option<String>,
    port: Option<u16>,
    idle_timeout: Option<String>,
    native: Option<bool>,
}

/// A shell table entry: a partial patch when it names an existing preset, a
/// full profile when it introduces a new one.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShellProfilePatch {
    partition: Option<String>,
    qos: Option<String>,
    cpus: Option<u32>,
    gpus: Option<u32>,
    time: Option<String>,
}

impl Overlay {
    fn merge(self, mut config: Config) -> Result<Config, String> {
        config.login.endpoint.host = self.login.host.unwrap_or(config.login.endpoint.host);
        config.login.endpoint.port = self.login.port.unwrap_or(config.login.endpoint.port);
        config.login.idle_timeout = self.login.idle_timeout.unwrap_or(config.login.idle_timeout);
        config.login.native = self.login.native.unwrap_or(config.login.native);
        config.tray.name = self.tray.name.unwrap_or(config.tray.name);
        if let Some(host) = self.transfer.host {
            config.transfer.host = host;
        } else if config.login.endpoint.host.eq_ignore_ascii_case(XEC_LOGIN) {
            config.transfer.host = XEC_DTN.into();
        }
        config.transfer.port = self.transfer.port.unwrap_or(config.transfer.port);
        config.proxy = self.proxy;
        config.auth = self.auth;
        config.permissions = self.permissions;
        for (name, patch) in self.shell {
            match config.shell.get_mut(&name) {
                Some(profile) => patch.apply(profile),
                None => {
                    let profile = patch.into_full(&name)?;
                    config.shell.insert(name, profile);
                }
            }
        }
        Ok(config)
    }
}

impl ShellProfilePatch {
    fn apply(self, profile: &mut ShellProfile) {
        if let Some(partition) = self.partition {
            profile.partition = partition;
        }
        if let Some(qos) = self.qos {
            profile.qos = qos;
        }
        if let Some(cpus) = self.cpus {
            profile.cpus = cpus;
        }
        if let Some(gpus) = self.gpus {
            profile.gpus = Some(gpus);
        }
        if let Some(time) = self.time {
            profile.time = time;
        }
    }

    fn into_full(self, name: &str) -> Result<ShellProfile, String> {
        let missing = |field: &str| {
            format!("custom shell profile \"{name}\" is missing required field \"{field}\"")
        };
        Ok(ShellProfile {
            partition: self.partition.ok_or_else(|| missing("partition"))?,
            qos: self.qos.ok_or_else(|| missing("qos"))?,
            cpus: self.cpus.ok_or_else(|| missing("cpus"))?,
            gpus: self.gpus,
            time: self.time.ok_or_else(|| missing("time"))?,
        })
    }
}

impl Config {
    /// Only an official login and its matching DTN identify a campus.
    pub fn campus(&self) -> &'static str {
        self.validate_campus().unwrap_or("custom")
    }

    // Login-side previews and DTN writes must address the same GPFS namespace.
    fn validate_campus(&self) -> Result<&'static str, &'static str> {
        let login = &self.login.endpoint.host;
        let transfer = &self.transfer.host;
        let mut login_campus = None;
        let mut transfer_campus = None;
        for (name, host, dtn) in [("SIP", SIP_LOGIN, SIP_DTN), ("XEC", XEC_LOGIN, XEC_DTN)] {
            if login.eq_ignore_ascii_case(dtn) {
                return Err("login.host points to a DTN. Use the campus login node instead");
            }
            if transfer.eq_ignore_ascii_case(host) {
                return Err("transfer.host points to a login node. Use the campus DTN instead");
            }
            if login.eq_ignore_ascii_case(host) {
                login_campus = Some(name);
            }
            if transfer.eq_ignore_ascii_case(dtn) {
                transfer_campus = Some(name);
            }
        }
        match (login_campus, transfer_campus) {
            (Some(a), Some(b)) if a != b => {
                Err("login.host and transfer.host must use the same campus (SIP or XEC)")
            }
            (Some(campus), Some(_)) => Ok(campus),
            _ => Ok("custom"),
        }
    }

    fn validate(self) -> Result<Self, String> {
        validate_host(&self.login.endpoint.host).map_err(|e| format!("login host: {e}"))?;
        validate_port(self.login.endpoint.port).map_err(|e| format!("login port: {e}"))?;
        validate_host(&self.transfer.host).map_err(|e| format!("transfer host: {e}"))?;
        validate_port(self.transfer.port).map_err(|e| format!("transfer port: {e}"))?;
        self.validate_campus()?;
        if let Some(proxy) = &self.proxy {
            if proxy.host.parse::<std::net::Ipv6Addr>().is_err() {
                validate_host(&proxy.host).map_err(|e| format!("proxy host: {e}"))?;
            }
            validate_port(proxy.port).map_err(|e| format!("proxy port: {e}"))?;
        }
        if let Some(username) = &self.auth.username {
            validate_username(username)?;
        }
        self.login.idle_seconds()?;
        if cfg!(windows) && !self.login.native {
            return Err("Windows requires the native SSH backend for session sharing".into());
        }
        if self.auth.keyring && (self.auth.env_file.is_some() || self.auth.username.is_none()) {
            return Err(
                "keyring authentication requires auth.username and no auth.env_file".into(),
            );
        }
        if cfg!(target_os = "linux") && self.auth.keyring {
            return Err("Linux authentication requires SSH keys, an agent or auth.env_file".into());
        }
        for (field, path) in [
            ("env_file", &self.auth.env_file),
            ("identity_file", &self.auth.identity_file),
            ("known_hosts", &self.auth.known_hosts),
        ] {
            if path.as_ref().is_some_and(|path| !path.is_absolute()) {
                return Err(format!("auth {field} must be an absolute path"));
            }
        }
        if self.tray.name.trim().is_empty() {
            return Err("tray name must not be empty".into());
        }
        Ok(self)
    }
}

/// Usernames are passed to OpenSSH as plain arguments: reject anything that
/// could be read as an option or expand into user@host syntax we control.
pub fn validate_username(username: &str) -> Result<(), String> {
    if username.is_empty() {
        return Err("username must not be empty".into());
    }
    if username.len() > 64 {
        return Err("username is too long (max 64 characters)".into());
    }
    if username.starts_with('-') {
        return Err("username must not start with '-'".into());
    }
    if !username
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("username may only contain ASCII letters, digits, '.', '_' and '-'".into());
    }
    Ok(())
}

fn validate_host(host: &str) -> Result<(), String> {
    if host.is_empty() {
        return Err("host must not be empty".into());
    }
    if host.len() > 253 {
        return Err("host is too long (max 253 characters)".into());
    }
    if host.starts_with('-') || host.starts_with('.') || host.ends_with('.') || host.ends_with('-')
    {
        return Err("host must not start or end with '-' or '.'".into());
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return Err("host may only contain ASCII letters, digits, '.' and '-'".into());
    }
    if host.contains("..") {
        return Err("host must not contain empty labels".into());
    }
    Ok(())
}

fn validate_port(port: u16) -> Result<(), String> {
    if port == 0 {
        return Err("port must be between 1 and 65535".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_load_when_everything_absent() {
        // An explicit empty file parses to pure defaults.
        let config = Config::parse("").unwrap();
        assert!(config.permissions.query);
        assert!(!config.permissions.submit);
        assert!(!config.permissions.control);
        assert!(!config.permissions.shell);
        assert!(config.auth.username.is_none());
        assert!(config.proxy.is_none());
    }

    #[test]
    fn proxy_requires_a_supported_protocol_and_valid_address() {
        for (name, kind) in [("socks5", ProxyType::Socks5), ("http", ProxyType::Http)] {
            let config =
                Config::parse(&format!("[proxy]\ntype='{name}'\nhost='::1'\nport=1080")).unwrap();
            let output = toml::to_string(config.proxy.as_ref().unwrap()).unwrap();
            let decoded: Proxy = toml::from_str(&output).unwrap();
            assert_eq!(decoded.kind, kind);
        }
        for proxy in [
            "type='socks4'\nhost='localhost'\nport=1080",
            "type='http'\nhost='localhost'\nport=0",
            "type='http'\nhost='user:secret@localhost'\nport=1234",
            "type='http'\nhost='localhost'\nport=1234\npassword='secret'",
            "host='localhost'\nport=1080",
        ] {
            let error = Config::parse(&format!("[proxy]\n{proxy}")).unwrap_err();
            assert!(!error.contains("secret"));
        }
    }

    #[test]
    fn partial_login_override_keeps_sibling_defaults() {
        let config = Config::parse("[login]\nhost = 'login.example.invalid'\n").unwrap();
        assert_eq!(config.login.endpoint.host, "login.example.invalid");
        assert_eq!(config.login.endpoint.port, 22);
        assert_eq!(config.login.idle_timeout, "15m");
        assert_eq!(config.campus(), "custom");
    }

    #[test]
    fn campus_login_selects_its_own_storage_and_respects_custom_routes() {
        for (campus, login, dtn, other) in [
            ("SIP", SIP_LOGIN, SIP_DTN, XEC_DTN),
            ("XEC", XEC_LOGIN, XEC_DTN, SIP_DTN),
        ] {
            let settings = format!(
                "[login]\nhost='{}'\n[transfer]\nport=2222",
                login.to_uppercase()
            );
            let config = Config::parse(&settings).unwrap();
            assert_eq!(config.transfer.host, dtn);
            assert_eq!(config.transfer.port, 2222);
            assert_eq!(config.campus(), campus);
            let explicit =
                Config::parse(&format!("{settings}\nhost='{}'", dtn.to_uppercase())).unwrap();
            assert_eq!(explicit.campus(), campus);
            let mismatch = Config::parse(&format!("{settings}\nhost='{other}'")).unwrap_err();
            assert!(mismatch.contains("same campus"));
            let custom =
                Config::parse(&format!("{settings}\nhost='transfer.example.org'")).unwrap();
            assert_eq!(custom.transfer.host, "transfer.example.org");
            assert_eq!(custom.campus(), "custom");
        }
    }

    #[test]
    fn official_hosts_require_their_own_role_even_with_a_custom_peer() {
        for (login, dtn) in [(SIP_LOGIN, SIP_DTN), (XEC_LOGIN, XEC_DTN)] {
            let invalid_login = format!(
                "[login]\nhost='{}'\n[transfer]\nhost='files.example.org'",
                dtn.to_uppercase()
            );
            let error = Config::parse(&invalid_login).unwrap_err();
            assert!(
                error.contains("login.host") && error.contains("DTN"),
                "{error}"
            );
            let invalid_transfer = format!(
                "[login]\nhost='login.example.org'\n[transfer]\nhost='{}'",
                login.to_uppercase()
            );
            let error = Config::parse(&invalid_transfer).unwrap_err();
            assert!(
                error.contains("transfer.host") && error.contains("login node"),
                "{error}"
            );
        }
    }

    #[test]
    fn shell_preset_patches_merge_by_name() {
        let base = Config::parse(
            "[shell.demo]\npartition = 'blue'\nqos = 'test'\ncpus = 3\ngpus = 1\ntime = '5m'",
        )
        .unwrap();
        let overlay: Overlay = toml::from_str("[shell.demo]\ncpus = 8\ntime = '00:15:00'").unwrap();
        let config = overlay.merge(base).unwrap();
        let gpu = &config.shell["demo"];
        assert_eq!(gpu.cpus, 8);
        assert_eq!(gpu.time, "00:15:00");
        // Untouched fields of the same preset survive the patch.
        assert_eq!(gpu.partition, "blue");
        assert_eq!(gpu.gpus, Some(1));
    }

    #[test]
    fn full_custom_profile_is_added() {
        let config = Config::parse(
            "[shell.bigmem]\npartition = \"bigmem\"\nqos = \"bigmem\"\ncpus = 16\ntime = \"01:00:00\"\n",
        )
        .unwrap();
        let profile = &config.shell["bigmem"];
        assert_eq!(profile.cpus, 16);
        assert_eq!(profile.gpus, None);
        // Built-ins still present.
        assert_eq!(config.shell.len(), 3);
    }

    #[test]
    fn partial_custom_profile_is_rejected() {
        let err = Config::parse("[shell.bigmem]\npartition = \"bigmem\"\n").unwrap_err();
        assert!(err.contains("bigmem"), "{err}");
        assert!(err.contains("qos"), "{err}");
    }

    #[test]
    fn unknown_preset_field_is_rejected() {
        let err = Config::parse("[shell.demo]\nnodes = 2\n").unwrap_err();
        assert!(err.contains("TOML"), "{err}");
    }

    #[test]
    fn unknown_top_level_field_is_rejected() {
        let err = Config::parse("[daemon]\nport = 1\n").unwrap_err();
        assert!(err.contains("TOML"), "{err}");
    }

    #[test]
    fn permissions_override_per_field() {
        let config = Config::parse("[permissions]\nsubmit = true\n").unwrap();
        assert!(config.permissions.query);
        assert!(config.permissions.submit);
        assert!(!config.permissions.control);
        assert!(!config.permissions.shell);
    }

    #[test]
    fn permissions_can_drop_query() {
        let config = Config::parse("[permissions]\nquery = false\nshell = true\n").unwrap();
        assert!(!config.permissions.query);
        assert!(config.permissions.shell);
    }

    #[test]
    fn relative_auth_paths_are_rejected() {
        let err = Config::parse("[auth]\nenv_file = \".env\"\n").unwrap_err();
        assert!(err.contains("absolute"), "{err}");
        let err = Config::parse("[auth]\nidentity_file = \"keys/id_ed25519\"\n").unwrap_err();
        assert!(err.contains("absolute"), "{err}");
    }

    #[test]
    fn absolute_auth_paths_and_username_accepted() {
        let home = std::env::temp_dir();
        let config = Config::parse(&format!(
            "[auth]\nusername = 'demo.user_01'\nenv_file = '{}'\nidentity_file = '{}'\n",
            home.join("example.env").display(),
            home.join("demo-key").display()
        ))
        .unwrap();
        assert_eq!(config.auth.username.as_deref(), Some("demo.user_01"));
    }

    #[test]
    fn invalid_username_in_config_is_rejected() {
        let err = Config::parse("[auth]\nusername = \"-oProxyCommand=evil\"\n").unwrap_err();
        assert!(err.contains("username"), "{err}");
    }

    #[test]
    fn host_option_injection_is_rejected() {
        let err = Config::parse("[login]\nhost = \"-oProxyCommand=evil\"\n").unwrap_err();
        assert!(err.contains("login host"), "{err}");
        let err = Config::parse("[transfer]\nhost = \"bad host\"\n").unwrap_err();
        assert!(err.contains("transfer host"), "{err}");
    }

    #[test]
    fn port_zero_is_rejected() {
        let err = Config::parse("[login]\nport = 0\n").unwrap_err();
        assert!(err.contains("login port"), "{err}");
    }

    #[test]
    fn parse_errors_do_not_echo_file_content() {
        let secret = "synthetic-secret-marker";
        let err = Config::parse(&format!(
            "[auth]\nusername = \"{secret}\"\nenv_file = oops\n"
        ))
        .unwrap_err();
        assert!(!err.contains(secret), "{err}");
        assert!(err.contains("line"), "{err}");
    }

    #[test]
    fn username_validation_edge_cases() {
        assert!(validate_username("user").is_ok());
        assert!(validate_username("u.ser_name-01").is_ok());
        assert!(validate_username("").is_err());
        assert!(validate_username("-user").is_err());
        assert!(validate_username("user@host").is_err());
        assert!(validate_username("user name").is_err());
        assert!(validate_username("user\0name").is_err());
        assert!(validate_username(&"a".repeat(65)).is_err());
        assert!(validate_username(&"a".repeat(64)).is_ok());
    }

    #[test]
    fn explicit_missing_path_is_an_error() {
        let err =
            Config::load(Some(Path::new("/definitely/not/a/real/xhpc-config.toml"))).unwrap_err();
        assert!(err.contains("cannot read"), "{err}");
    }

    #[test]
    fn persistence_has_a_finite_positive_duration() {
        for invalid in ["0", "0m", "yes", "-2", "9999999999h", "5m extra"] {
            assert!(Config::parse(&format!("[login]\nidle_timeout = '{invalid}'")).is_err());
        }
        let config = Config::parse("[login]\nidle_timeout = '7m'").unwrap();
        assert_eq!(config.login.idle_seconds().unwrap(), 420);
    }
}
