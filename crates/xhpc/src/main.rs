mod cli;
mod console;
#[cfg(feature = "dashboard")]
mod dashboard;
mod editor;
mod ipc;
mod mcp;
mod preflight;
mod report;
mod results;
mod service;
#[cfg(native_tray)]
#[cfg_attr(target_os = "macos", path = "tray/macos.rs")]
mod tray;

use clap::Parser;
use cli::{Cli, Command, Condition, CopyArgs, Daemon};
use ipc::Client;
use serde::Deserialize;
use serde_json::Value;
use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::time::Duration;
use xhpc_client::{Native, Output, Plan, api::*};
use xhpc_slurm::jobs::Job;

fn print_data(value: &Value) -> Result<i32, String> {
    println!("{value}");
    Ok(0)
}
fn preview(plan: Plan) -> Result<i32, String> {
    println!("{}", plan.preview());
    Ok(0)
}
fn print_output(value: Value, json: bool) -> Result<i32, String> {
    if json {
        return print_data(&value).map(|_| value["exit_code"].as_i64().unwrap_or(1) as i32);
    }
    let out: Output = serde_json::from_value(value).map_err(|e| e.to_string())?;
    io::stdout()
        .write_all(out.stdout.as_bytes())
        .map_err(|e| e.to_string())?;
    io::stderr()
        .write_all(out.stderr.as_bytes())
        .map_err(|e| e.to_string())?;
    if out.stdout_truncated {
        eprintln!("xhpc: stdout truncated");
    }
    if out.stderr_truncated {
        eprintln!("xhpc: stderr truncated");
    }
    Ok(out.exit_code)
}
fn input_text() -> Result<String, String> {
    let mut text = String::new();
    io::stdin()
        .take(16 * 1024 * 1024 + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() > 16 * 1024 * 1024 {
        return Err("stdin exceeds 16 MiB".into());
    }
    Ok(text)
}
async fn observe(
    client: &Client,
    query: Jobs,
    wait: Option<(Condition, u64)>,
    json: bool,
    dry: bool,
) -> Result<i32, String> {
    if dry {
        if query.assign {
            println!("# Assign local group only");
            return Ok(0);
        }
        println!("{}", Plan::queue(&query.ids)?.preview());
        if query.history && query.ids.is_empty() {
            if query.group.is_some() {
                println!("# sacct for locally recorded group IDs");
                return Ok(0);
            }
            return preview(Plan::history()?);
        }
        if !query.ids.is_empty() {
            println!(
                "# If absent from the queue:\n{}",
                Plan::accounting(&query.ids)?.preview()
            );
        }
        return Ok(0);
    }
    loop {
        let rows = client.call(Request::Jobs(query.clone())).await?;
        if query.assign || json && wait.is_none() || query.details {
            return print_data(&rows);
        }
        let jobs = Vec::<Job>::deserialize(&rows).map_err(|e| e.to_string())?;
        if let Some((until, interval)) = wait {
            if jobs.iter().any(Job::is_array_parent) {
                return Err("array membership is incomplete, wait for explicit task IDs".into());
            }
            let done = match until {
                Condition::AnyFinished => jobs.iter().any(Job::is_finished),
                Condition::AllFinished => !jobs.is_empty() && jobs.iter().all(Job::is_finished),
            };
            if !done {
                tokio::time::sleep(Duration::from_secs(interval)).await;
                continue;
            }
        }
        if json {
            return print_data(&rows);
        }
        println!("JOB_ID\tSTATE\tEXIT_CODE\tREASON\tDEPENDENCY\tGROUP");
        for job in &jobs {
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                job.id,
                job.state,
                job.exit_code.as_deref().unwrap_or("-"),
                job.reason.as_deref().unwrap_or("-"),
                job.dependency.as_deref().unwrap_or("-"),
                job.group.as_deref().unwrap_or("-")
            );
        }
        return Ok(0);
    }
}
async fn logs(client: &Client, mut args: Logs, follow: bool, json: bool) -> Result<i32, String> {
    loop {
        let data = client.call(Request::Logs(args.clone())).await?;
        if json {
            println!("{data}");
        } else {
            if data["waiting"] == true && args.cursor.is_none() {
                eprintln!("xhpc: waiting for job {} to create its log", args.id);
            }
            if let Some(warning) = data["warning"].as_str() {
                eprintln!("xhpc: {warning}");
            }
            if data["reset"] == true {
                eprintln!("xhpc: log was truncated or replaced, cursor reset");
            }
            print!("{}", data["text"].as_str().ok_or("missing log text")?);
            io::stdout().flush().map_err(|e| e.to_string())?;
        }
        if !follow {
            return Ok(0);
        }
        args.cursor = Some(data["cursor"].as_str().ok_or("missing log cursor")?.into());
        if data["eof"] != false {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}
async fn transfer_result(client: &Client, id: &str) -> Result<Value, String> {
    loop {
        let data = client
            .call(Request::Transfers(Transfers {
                action: TransferAction::Get,
                id: Some(id.into()),
            }))
            .await?;
        match data["status"].as_str() {
            Some("queued" | "running") => tokio::time::sleep(Duration::from_millis(500)).await,
            _ => return Ok(data),
        }
    }
}

async fn wait_transfer(client: &Client, id: &str) -> Result<i32, String> {
    let data = transfer_result(client, id).await?;
    println!("{data}");
    Ok(i32::from(data["status"] != "completed"))
}

async fn transfer(
    client: &Client,
    args: CopyArgs,
    direction: Direction,
    dry_run: bool,
) -> Result<i32, String> {
    let (local, remote) = if direction == Direction::Pull {
        (args.destination, args.source)
    } else {
        (args.source, args.destination)
    };
    let (default_local, default_remote) = client.project.roots(direction == Direction::Pull);
    let local = local
        .or_else(|| default_local?.to_str().map(str::to_owned))
        .ok_or("missing local path")?;
    let remote = remote
        .or_else(|| default_remote.map(str::to_owned))
        .ok_or("missing remote path")?;
    if local.is_empty() || remote.is_empty() {
        return Err("transfer paths cannot be empty".into());
    }
    let data = client
        .call(Request::Transfer(Transfer {
            local,
            remote,
            direction,
            single_file: false,
            max_file_bytes: None,
            dry_run,
            verify: args.verify,
            rsync: args.rsync,
            include: args.include,
            exclude: args.exclude,
        }))
        .await?;
    let id = data["id"].as_str().ok_or("missing transfer ID")?;
    if args.wait || dry_run {
        wait_transfer(client, id).await
    } else {
        println!("{id}");
        Ok(0)
    }
}

async fn daemon(
    client: Client,
    headless: bool,
    #[cfg(all(native_tray, target_os = "macos"))] tray_stdio: bool,
) -> Result<i32, String> {
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| format!("cannot listen for SIGTERM: {e}"))?;
    let service = client.serve().await?;
    let cancel = service.cancel.clone();
    let signal = cancel.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        tokio::select! {
            _ = terminate.recv() => signal.cancel(),
            Ok(()) = tokio::signal::ctrl_c() => signal.cancel(),
        }
        #[cfg(windows)]
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.cancel();
        }
    });
    #[cfg(native_tray)]
    let result = if !headless {
        #[cfg(windows)]
        let state = service.clone();
        let (picker, requests) = tokio::sync::mpsc::channel(1);
        service
            .picker
            .set(picker)
            .map_err(|_| "file picker already registered")?;
        tray::run(
            #[cfg(target_os = "macos")]
            tray_stdio,
            &client.config.tray.name,
            service.url.get().unwrap().clone(),
            #[cfg(target_os = "macos")]
            service.clone(),
            #[cfg(windows)]
            std::sync::Arc::new(move || state.state()),
            requests,
            cancel.clone(),
        )
        .await
    } else {
        cancel.cancelled().await;
        Ok(())
    };
    #[cfg(not(native_tray))]
    let result: Result<(), String> = {
        let _ = headless;
        cancel.cancelled().await;
        Ok(())
    };
    cancel.cancel();
    service.stopped.cancelled().await;
    result.map(|_| 0)
}

async fn execute(cli: Cli) -> Result<i32, String> {
    let client = Client::new(cli.config, cli.project)?;
    let dry = cli.dry_run;
    let command = cli.command.unwrap_or(Command::Daemon {
        action: Daemon::Start,
    });
    if dry
        && !matches!(
            command,
            Command::Exec(_)
                | Command::Shell { .. }
                | Command::Config
                | Command::Jobs { .. }
                | Command::Wait { .. }
                | Command::Sinfo(_)
                | Command::Squeue(_)
                | Command::Sacct(_)
                | Command::Scontrol(_)
                | Command::Scancel(_)
                | Command::Sbatch { .. }
                | Command::Resources { .. }
                | Command::Push(_)
                | Command::Pull(_)
                | Command::Sync(_)
                | Command::Results { .. }
        )
    {
        return Err("this operation does not have a dry-run mode".into());
    }
    let request = match command {
        Command::Config => {
            print!(
                "{}",
                toml::to_string_pretty(&*client.config).map_err(|e| e.to_string())?
            );
            return Ok(0);
        }
        Command::Daemon {
            action:
                Daemon::Run {
                    headless,
                    #[cfg(all(native_tray, target_os = "macos"))]
                    tray_stdio,
                },
        } => {
            return daemon(
                client,
                headless,
                #[cfg(all(native_tray, target_os = "macos"))]
                tray_stdio,
            )
            .await;
        }
        Command::Daemon {
            action: Daemon::Stop { force },
        } => Request::Stop { force },
        Command::Daemon {
            action: Daemon::Status,
        }
        | Command::Status => return print_data(&client.daemon_status().await?),
        Command::Daemon {
            action: Daemon::Start,
        } => Request::Status,
        Command::Mcp => return mcp::run(client).await,
        #[cfg(feature = "dashboard")]
        Command::Dashboard { print_url } => {
            let data = client.call(Request::Dashboard).await?;
            let url = data["url"].as_str().ok_or("missing dashboard URL")?;
            if print_url {
                println!("{url}");
            } else {
                open::that_detached(url)
                    .map_err(|_| "cannot open the dashboard in your browser")?;
            }
            return Ok(0);
        }
        Command::Connect => Request::Connect,
        Command::Disconnect => Request::Disconnect,
        Command::Exec(args) => {
            let (cwd, resources) = args.allocation.split();
            if dry {
                return preview(Plan::exec(
                    &client.config,
                    cwd.as_deref().or(client.project.cwd.as_deref()),
                    args.profile.as_deref(),
                    resources.as_ref(),
                    &args.env,
                    args.command,
                )?);
            }
            let request = Request::Exec(Exec {
                command: args.command,
                profile: args.profile,
                resources,
                cwd,
                env: args.env,
                timeout: args.timeout,
                max_output: Some(args.max_output),
                stdin: args.stdin.then(input_text).transpose()?,
            });
            return print_output(client.call(request).await?, args.json);
        }
        Command::Shell {
            profile,
            allocation,
        } => {
            let (cwd, resources) = allocation.split();
            if dry {
                return preview(Plan::shell(
                    &client.config,
                    cwd.as_deref().or(client.project.cwd.as_deref()),
                    profile.as_deref(),
                    resources.as_ref(),
                )?);
            }
            return console::shell(
                &client,
                ShellOpen {
                    profile,
                    cwd,
                    resources,
                    ..Default::default()
                },
            )
            .await;
        }
        Command::Resources {
            qos,
            kind,
            name,
            refresh,
            json,
        } => {
            let input = ResourceQuery {
                qos,
                kind,
                name,
                refresh,
            };
            if dry {
                for plan in xhpc_client::queries::resource_plans(&input)? {
                    preview(plan)?;
                }
                return Ok(0);
            }
            let filtered = input.name.is_some();
            let data = client.call(Request::Resources(input)).await?;
            if !json
                && !filtered
                && let Some(text) = data["raw"].as_str()
            {
                print!("{text}");
                return Ok(0);
            }
            return print_data(&data);
        }
        Command::Usage { id, json } => {
            let data = client.call(Request::Usage(ById { id })).await?;
            if json {
                return print_data(&data);
            }
            report::usage(&data);
            return Ok(0);
        }
        Command::Why { id, json } => {
            let data = client.call(Request::Why(ById { id })).await?;
            if json {
                return print_data(&data);
            }
            report::why(&data);
            return Ok(0);
        }
        Command::Tunnel {
            action,
            job_id,
            port,
            local_port,
            node,
        } => Request::Tunnel(match action {
            Some(cli::TunnelAction::List) => Tunnel::List,
            Some(cli::TunnelAction::Close { id }) => Tunnel::Close { id },
            None => Tunnel::Open {
                job_id: job_id.ok_or("missing job ID")?,
                port: port.ok_or("missing --port")?,
                local_port,
                node,
            },
        }),
        Command::Jobs {
            ids,
            json,
            history,
            details,
            group,
            assign,
        } => {
            return observe(
                &client,
                Jobs {
                    ids,
                    history,
                    details,
                    group,
                    assign,
                },
                None,
                json,
                dry,
            )
            .await;
        }
        Command::Wait {
            ids,
            until,
            interval,
            json,
        } => {
            return observe(
                &client,
                Jobs {
                    ids,
                    ..Default::default()
                },
                Some((until, interval)),
                json,
                dry,
            )
            .await;
        }
        Command::Logs {
            id,
            stream,
            cursor,
            limit,
            follow,
            json,
        } => {
            return logs(
                &client,
                Logs {
                    id,
                    stream: Some(stream),
                    cursor,
                    limit,
                },
                follow,
                json,
            )
            .await;
        }
        Command::Files {
            action,
            path,
            offset,
            limit,
        } => Request::Files(Files {
            action: match action.as_str() {
                "list" => FileAction::List,
                "stat" => FileAction::Stat,
                _ => FileAction::Read,
            },
            path,
            offset,
            limit,
        }),
        Command::Edit { path } => return editor::edit(&client, path).await,
        Command::Push(args) => return transfer(&client, args, Direction::Push, dry).await,
        Command::Pull(args) => return transfer(&client, args, Direction::Pull, dry).await,
        Command::Sync(args) => return transfer(&client, args, Direction::Sync, dry).await,
        Command::Results {
            action:
                cli::Results::Pull {
                    group,
                    wait,
                    verify,
                    rsync,
                },
        } => {
            let jobs = results::pull(
                &client,
                results::Pull {
                    group,
                    dry_run: dry,
                    verify,
                    rsync,
                },
            )
            .await?;
            let mut exit = 0;
            for job in jobs {
                if let Some(id) = job["id"].as_str() {
                    if wait || dry {
                        exit |= wait_transfer(&client, id).await?;
                    } else {
                        println!("{id}");
                    }
                } else {
                    eprintln!("{job}");
                    exit = 1;
                }
            }
            return Ok(exit);
        }
        Command::Transfers => Request::Transfers(Transfers {
            action: TransferAction::List,
            id: None,
        }),
        Command::Transfer { action, id } => {
            let action = match action.as_str() {
                "wait" => return wait_transfer(&client, &id).await,
                "cancel" => TransferAction::Cancel,
                "resume" => TransferAction::Resume,
                _ => TransferAction::Get,
            };
            Request::Transfers(Transfers {
                action,
                id: Some(id),
            })
        }
        Command::Preflight { script, cwd } => {
            let report = preflight::check(&client, script, cwd).await?;
            println!("{report}");
            return Ok(i32::from(report["ok"] != true));
        }
        Command::Sbatch {
            cwd,
            group,
            revision,
            output_dir,
            native,
        } => {
            if dry {
                return preview(Plan::native(
                    Native::Sbatch,
                    native.args,
                    cwd.as_deref().or(client.project.cwd.as_deref()),
                )?);
            }
            let stdin = (!io::stdin().is_terminal())
                .then(input_text)
                .transpose()?
                .filter(|text| !text.is_empty());
            if stdin.is_none() && native.args.is_empty() {
                return Err("provide a remote script or pipe a batch script on stdin".into());
            }
            let data = client
                .call(Request::Sbatch(Sbatch {
                    args: native.args,
                    group,
                    revision,
                    output_dir,
                    cwd,
                    script: None,
                    stdin,
                }))
                .await?;
            if let Some(warning) = data["warning"].as_str().filter(|s| !s.is_empty()) {
                eprintln!("{warning}");
            }
            println!(
                "{}",
                data["id"]
                    .as_str()
                    .ok_or("submission_unknown: missing acknowledgement")?
            );
            return Ok(0);
        }
        Command::Sinfo(args) => Request::Native {
            tool: Native::Sinfo,
            args: args.args,
        },
        Command::Squeue(args) => Request::Native {
            tool: Native::Squeue,
            args: args.args,
        },
        Command::Sacct(args) => Request::Native {
            tool: Native::Sacct,
            args: args.args,
        },
        Command::Scontrol(args) => Request::Native {
            tool: Native::Scontrol,
            args: args.args,
        },
        Command::Scancel(args) => Request::Native {
            tool: Native::Scancel,
            args: args.args,
        },
    };
    if let Request::Native { tool, args } = request {
        if dry {
            return preview(Plan::native(tool, args, None)?);
        }
        return print_output(client.call(Request::Native { tool, args }).await?, false);
    }
    print_data(&client.call(request).await?)
}

fn main() -> ExitCode {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--proxy-command")) {
        return match xhpc_client::proxy_command() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("xhpc proxy: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if let Some(ok) = xhpc_client::askpass() {
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let args = Cli::parse();
    let result = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|runtime| runtime.block_on(execute(args)));
    match result {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(err) => {
            eprintln!("xhpc: {err}");
            ExitCode::FAILURE
        }
    }
}
