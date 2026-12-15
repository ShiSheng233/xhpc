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
