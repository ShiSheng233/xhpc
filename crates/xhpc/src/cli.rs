use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;
use xhpc_slurm::resources::Resources;

#[derive(Parser)]
#[command(version, about)]
pub struct Cli {
    /// Trusted user TOML. Never auto-discovered in the working directory.
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// Project campus constraint, working directory and transfer settings.
    #[arg(long, global = true, value_name = "FILE")]
    pub project: Option<PathBuf>,
    /// Preview commands offline. Transfer previews contact only the DTN.
    #[arg(long, global = true)]
    pub dry_run: bool,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Print the effective configuration as TOML without connecting.
    Config,
    /// Start, inspect or stop the local background service.
    Daemon {
        #[command(subcommand)]
        action: Daemon,
    },
    /// Serve MCP tools over standard input and output.
    Mcp,
    #[cfg(feature = "dashboard")]
    /// Open the private local dashboard.
    Dashboard {
        #[arg(long)]
        print_url: bool,
    },
    /// Show local connection, terminal and transfer state without logging in.
    Status,
    /// Authenticate and establish a shared connection without running a command.
    Connect,
    /// Disconnect the login session if no operations are using it.
    Disconnect,
    /// Execute a shell string or a program and arguments. Use -- before the program.
    Exec(Execute),
    /// Open a login PTY, or run a single srun --pty allocation.
    Shell {
        #[arg(value_name = "PROFILE")]
        profile: Option<String>,
        #[command(flatten)]
        allocation: Allocation,
    },
    /// Query account and storage information, optionally by QoS.
    Resources {
        #[arg(short, long)]
        qos: Option<String>,
        #[arg(long, value_parser=["summary","partitions","nodes","qos","accounts","quota","all"])]
        kind: Option<String>,
        #[arg(long)]
        name: Option<String>,
        /// Bypass cached cluster configuration and account reports.
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show the current queue or look up job IDs including accounting history.
    Jobs {
        #[arg(value_name = "JOB_ID")]
        ids: Vec<String>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        history: bool,
        #[arg(long)]
        details: bool,
        #[arg(long)]
        group: Option<String>,
        /// Add the specified job IDs to --group locally.
        #[arg(long, requires = "group")]
        assign: bool,
    },
    /// Show resource usage for one job or array task, including step memory peaks.
    Usage {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Explain the scheduler's pending reason for one job or array task.
    Why {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Forward a local port to a service on your running Slurm job.
    #[command(subcommand_negates_reqs = true, args_conflicts_with_subcommands = true)]
    Tunnel {
        #[command(subcommand)]
        action: Option<TunnelAction>,
        #[arg(required = true)]
        job_id: Option<String>,
        #[arg(long, required = true, value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
        /// Local loopback port. Defaults to --port, 0 chooses a free port.
        #[arg(long)]
        local_port: Option<u16>,
        /// Select one of the job's allocated nodes.
        #[arg(long)]
        node: Option<String>,
    },
    /// Poll Slurm until the requested condition. Interrupting never cancels jobs.
    Wait {
        #[arg(required = true, value_name = "JOB_ID")]
        ids: Vec<String>,
        #[arg(long, value_enum)]
        until: Condition,
        /// Seconds between queries.
        #[arg(long, default_value_t = 15, value_parser = clap::value_parser!(u64).range(2..=86400))]
        interval: u64,
        #[arg(long)]
        json: bool,
    },
    /// Locate a job log, optionally following new output until interrupted.
    Logs {
        id: String,
        #[arg(long,default_value="stdout",value_parser=["stdout","stderr"])]
        stream: String,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(short, long)]
        follow: bool,
        #[arg(long)]
        json: bool,
    },
    /// Read remote directories, metadata or a bounded byte range.
    Files {
        #[arg(value_parser=["list","stat","read"])]
        action: String,
        path: String,
        #[arg(long)]
        offset: Option<u64>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Edit a remote UTF-8 file with $VISUAL or $EDITOR. Use a waiting editor such as `code --wait`.
    Edit { path: String },
    /// Upload LOCAL to REMOTE on the DTN.
    Push(CopyArgs),
    /// Download REMOTE to LOCAL from the DTN.
    Pull(CopyArgs),
    /// Synchronize LOCAL to REMOTE, respecting .gitignore and preserving unrelated files.
    Sync(CopyArgs),
    /// Download experiment outputs using the project's [results] settings.
    Results {
        #[command(subcommand)]
        action: Results,
    },
    /// Show transfer history and progress without logging in.
    Transfers,
    /// Manage one daemon-owned transfer.
    Transfer {
        #[arg(value_parser=["get","wait","cancel","resume"])]
        action: String,
        id: String,
    },
    /// Pass arguments to sinfo.
    Sinfo(NativeArgs),
    /// Pass arguments to squeue.
    Squeue(NativeArgs),
    /// Pass arguments to sacct.
    Sacct(NativeArgs),
    /// Pass arguments to scontrol. Read-only access allows show, ping and version.
    Scontrol(NativeArgs),
    /// Check a remote batch script, resources and project sync without submitting.
    Preflight {
        script: String,
        #[arg(long)]
        cwd: Option<String>,
    },
    /// Submit a remote script or pipe a script on stdin. Returns the job ID.
    Sbatch {
        /// Change to this remote directory before submission.
        #[arg(long)]
        cwd: Option<String>,
        /// Save a local group label with the acknowledged job ID.
        #[arg(long)]
        group: Option<String>,
        /// Record a local code revision. Does not change the remote checkout.
        #[arg(long, requires = "group")]
        revision: Option<String>,
        /// Record the script's output directory for results pull. Does not set Slurm stdout.
        #[arg(long, requires = "group")]
        output_dir: Option<String>,
        #[command(flatten)]
        native: NativeArgs,
    },
    /// Cancel jobs using native scancel arguments.
    Scancel(NativeArgs),
}

#[derive(Subcommand)]
pub enum TunnelAction {
    /// List active loopback listeners.
    List,
    /// Close the listener and all active connections by tunnel ID.
    Close { id: String },
}

#[derive(Subcommand)]
pub enum Results {
    /// Pull a group's recorded output directories below the configured results root.
    Pull {
        #[arg(long)]
        group: String,
        #[arg(long)]
        wait: bool,
        #[arg(long)]
        verify: bool,
        #[arg(long)]
        rsync: bool,
    },
}

#[derive(Subcommand)]
pub enum Daemon {
    Start,
    Status,
    /// Run the daemon in the foreground.
    Run {
        /// Suppress the native tray in desktop builds.
        #[arg(long, hide = !cfg!(native_tray))]
        headless: bool,
        #[cfg(all(native_tray, target_os = "macos"))]
        #[arg(long, hide = true, conflicts_with = "headless")]
        tray_stdio: bool,
    },
    /// Interrupt active transfers and sessions only when --force is supplied.
    Stop {
        #[arg(long)]
        force: bool,
    },
}

#[derive(Args)]
pub struct CopyArgs {
    pub source: Option<String>,
    pub destination: Option<String>,
    #[arg(long)]
    pub include: Vec<String>,
    #[arg(long)]
    pub exclude: Vec<String>,
    #[arg(long)]
    pub wait: bool,
    #[arg(long)]
    pub verify: bool,
    /// Use compatible local and remote rsync instead of built-in SFTP.
    #[arg(long)]
    pub rsync: bool,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Condition {
    AnyFinished,
    AllFinished,
}

#[derive(Args)]
pub struct NativeArgs {
    /// Unmodified native arguments. Put xhpc options before native arguments.
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "ARG"
    )]
    pub args: Vec<String>,
}

#[derive(Args)]
pub struct Execute {
    #[command(flatten)]
    pub allocation: Allocation,
    #[arg(long)]
    pub profile: Option<String>,
    /// Set a remote environment variable. Repeat for multiple variables.
    #[arg(long, value_name = "NAME=VALUE")]
    pub env: Vec<String>,
    /// Forward standard input.
    #[arg(long)]
    pub stdin: bool,
    /// Local SSH deadline in seconds. Does not guarantee remote cancellation.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=31536000))]
    pub timeout: Option<u64>,
    /// Maximum captured bytes per output stream.
    #[arg(long, default_value_t = 4 * 1024 * 1024)]
    pub max_output: usize,
    /// Include exit code, timing and truncation flags in JSON.
    #[arg(long)]
    pub json: bool,
    #[arg(required = true, trailing_var_arg = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

#[derive(Args)]
pub struct Allocation {
    /// Remote directory, including quoted ~/ paths.
    #[arg(long)]
    pub cwd: Option<String>,
    #[arg(short, long)]
    partition: Option<String>,
    #[arg(short, long)]
    qos: Option<String>,
    #[arg(short = 'w', long)]
    nodelist: Option<String>,
    #[arg(short, long)]
    cpus: Option<u32>,
    #[arg(short, long)]
    time: Option<String>,
    #[arg(long)]
    gres: Option<String>,
    #[arg(long)]
    mem: Option<String>,
    #[arg(short, long)]
    account: Option<String>,
}

impl Allocation {
    pub fn split(self) -> (Option<String>, Option<Resources>) {
        let Self {
            cwd,
            partition,
            qos,
            nodelist,
            cpus,
            time,
            gres,
            mem,
            account,
        } = self;
        let requested = cpus.is_some()
            || [&partition, &qos, &nodelist, &time, &gres, &mem, &account]
                .iter()
                .any(|s| s.is_some());
        (
            cwd,
            requested.then_some(Resources {
                partition,
                qos,
                nodelist,
                cpus,
                time,
                gres,
                mem,
                account,
            }),
        )
    }
}
