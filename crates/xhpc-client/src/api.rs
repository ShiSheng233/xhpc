//! Typed requests shared by local IPC, the CLI and MCP. Hostnames, authentication
//! and permissions always come from the service's own trusted configuration.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use xhpc_slurm::resources::Resources;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
pub struct Exec {
    pub command: Vec<String>,
    pub profile: Option<String>,
    pub resources: Option<Resources>,
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: Vec<String>,
    pub stdin: Option<String>,
    pub timeout: Option<u64>,
    pub max_output: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
pub struct ShellOpen {
    pub profile: Option<String>,
    pub resources: Option<Resources>,
    pub cwd: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShellRead {
    pub id: String,
    pub cursor: Option<u64>,
    pub limit: Option<usize>,
    pub wait_ms: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShellWrite {
    pub id: String,
    pub text: Option<String>,
    #[serde(default)]
    pub ctrl_c: bool,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ById {
    pub id: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Push,
    Pull,
    Sync,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Transfer {
    pub direction: Direction,
    pub local: String,
    pub remote: String,
    /// Require a regular source file and an exact local filename for pulls.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub single_file: bool,
    /// Reject larger sources before copying, including when resuming a transfer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_file_bytes: Option<u64>,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub verify: bool,
    #[serde(default)]
    pub rsync: bool,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransferAction {
    List,
    Get,
    Cancel,
    Resume,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Transfers {
    pub action: TransferAction,
    pub id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Edit {
    Open {
        path: String,
    },
    Save {
        path: String,
        version: String,
        text: String,
    },
}

impl Edit {
    pub fn path(&self) -> &str {
        match self {
            Self::Open { path } | Self::Save { path, .. } => path,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileAction {
    List,
    Stat,
    Read,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Files {
    pub action: FileAction,
    pub path: String,
    pub offset: Option<u64>,
    pub limit: Option<usize>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Jobs {
    #[serde(default)]
    pub ids: Vec<String>,
    #[serde(default)]
    pub history: bool,
    #[serde(default)]
    pub details: bool,
    pub group: Option<String>,
    #[serde(default)]
    pub assign: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Logs {
    pub id: String,
    pub stream: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResourceQuery {
    pub qos: Option<String>,
    pub kind: Option<String>,
    pub name: Option<String>,
    /// Fetch fresh Slurm configuration and account data for this request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refresh: bool,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sbatch {
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub script: Option<String>,
    pub stdin: Option<String>,
    pub group: Option<String>,
    /// Optional code revision to record locally with a grouped submission.
    pub revision: Option<String>,
    /// Existing workflow's expected output directory, absolute or under ~/.
    pub output_dir: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scancel {
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(extend("type" = "object"))]
pub enum Tunnel {
    Open {
        job_id: String,
        #[schemars(range(min = 1, max = 65535))]
        port: u16,
        /// Defaults to the remote port. Use zero for an available local port.
        #[schemars(range(max = 65535))]
        local_port: Option<u16>,
        /// An assigned node name for a multi-node job.
        node: Option<String>,
    },
    List,
    Close {
        id: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", content = "params", rename_all = "snake_case")]
pub enum Request {
    Status,
    Connect,
    Disconnect,
    Stop {
        force: bool,
    },
    Dashboard,
    Exec(Exec),
    ShellOpen(ShellOpen),
    ShellRead(ShellRead),
    ShellWrite(ShellWrite),
    ShellClose(ById),
    ProbeDtn,
    Transfer(Transfer),
    Transfers(Transfers),
    Files(Files),
    Edit(Edit),
    Jobs(Jobs),
    Usage(ById),
    Why(ById),
    Tunnel(Tunnel),
    ExperimentOutputs {
        group: String,
    },
    Logs(Logs),
    Resources(ResourceQuery),
    Sbatch(Sbatch),
    Scancel(Scancel),
    Native {
        tool: crate::Native,
        args: Vec<String>,
    },
}
