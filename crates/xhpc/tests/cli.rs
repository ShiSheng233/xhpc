use std::process::{Command, Output};

fn invoke(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_xhpc"))
        .env_clear()
        .env(
            "PATH",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/empty-bin"),
        )
        .args([
            "--config",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/offline.toml"),
        ])
        .args(args)
        .output()
        .unwrap()
}

fn preview(args: &[&str]) -> String {
    let output = invoke(&[&["--dry-run"][..], args].concat());
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn gpu_override_keeps_qos_and_cpu_shell_has_no_gres() {
    let gpu = preview(&[
        "shell",
        "testgpu",
        "-p",
        "orange",
        "-w",
        "orange-node7",
        "--gres=gpu:2",
        "-t",
        "00:07:00",
    ]);
    assert!(gpu.contains("-p orange -q short"));
    assert!(gpu.contains("-w orange-node7"));
    assert!(gpu.contains("--gres=gpu:2"));
    assert!(!gpu.contains("gpu:1"));
    assert!(gpu.ends_with("--pty bash -il\n"));
    let cpu = preview(&[
        "shell", "testcpu", "--cpus", "2", "--mem", "7G", "--time", "13m",
    ]);
    assert!(!cpu.contains("gres"));
    assert!(cpu.contains("-c 2"));
    assert!(cpu.contains("7G"));
}

#[test]
fn exec_keeps_arguments_literal_and_separate_from_srun() {
    let command = preview(&[
        "exec",
        "--profile",
        "testgpu",
        "--env",
        "LABEL=one two",
        "--",
        "printf",
        "%s",
        "$(hostname)",
        "--time",
        "42",
    ]);
    assert!(command.ends_with("env 'LABEL=one two' printf %s '$(hostname)' --time 42\n"));
    assert!(!command.contains("--pty"));
    assert!(
        !invoke(&["--dry-run", "exec", "--profile", "typo", "--", "hostname"])
            .status
            .success()
    );
}

#[test]
fn submit_preserves_native_options_and_project_directory() {
    let command = preview(&[
        "sbatch",
        "--cwd",
        "~/demo/",
        "--group",
        "demo",
        "--revision",
        "v1.2",
        "--output-dir",
        "~/demo/results",
        "--dependency=afterok:101_2",
        "scripts/example.slurm",
        "two words",
    ]);
    assert_eq!(
        command,
        "CDPATH= cd -- \"$HOME\"/demo/ && exec sbatch --parsable --dependency=afterok:101_2 scripts/example.slurm 'two words'\n"
    );
    assert_eq!(preview(&["sbatch"]), "exec sbatch --parsable\n");
    assert_eq!(
        preview(&["squeue", "--json", "-j", "101_2"]),
        "exec squeue --json -j 101_2\n"
    );
}

#[test]
fn restricted_actions_fail_before_starting_ssh() {
    for args in [
        &["exec", "id"][..],
        &["tunnel", "101_2", "--port", "6006"],
        &["tunnel", "list"],
        &["tunnel", "close", "tun_test"],
        &["edit", "~/example.sh"],
        &["sbatch", "example.sh"],
        &["scancel", "101_2"],
        &["scontrol", "update", "JobID=1"],
    ] {
        let output = invoke(args);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("permission denied"));
    }
}

#[test]
fn mismatched_project_blocks_operations_before_ssh_or_submission() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project.toml");
    std::fs::write(&path, "campus = 'sip'").unwrap();
    for args in [
        &["sync"][..],
        &["preflight", "job.sh"],
        &["sbatch", "job.sh"],
        &["results", "pull", "--group", "test"],
        &["mcp"],
    ] {
        let output = invoke(&[&["--project", path.to_str().unwrap()][..], args].concat());
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("project requires campus"));
    }
}

#[tokio::test]
async fn mcp_discovers_object_parameters_for_all_tools() {
    use serde_json::{Value, json};
    use std::{process::Stdio, time::Duration};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    tokio::time::timeout(Duration::from_secs(5), async {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_xhpc"))
            .args(["--config", concat!(env!("CARGO_MANIFEST_DIR"), "/tests/offline.toml"), "mcp"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        for msg in [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        ] {
            input.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
            if msg["id"].is_null() { continue; }
            let line = lines.next_line().await.unwrap().expect("MCP closed before responding");
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["id"], msg["id"]);
            if msg["id"] == 2 {
                let tools = response["result"]["tools"].as_array().unwrap();
                assert!(tools.iter().all(|tool| tool["inputSchema"]["type"] == "object"));
                assert!(tools.iter().any(|tool| tool["name"] == "xhpc_tunnel"));
            }
        }
        drop(input);
        assert!(child.wait().await.unwrap().success());
    }).await.unwrap();
}
