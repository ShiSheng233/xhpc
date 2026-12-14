//! Slurm resource requests for interactive `srun` allocations.

use super::ShellProfile;

/// Per-request resource overrides. `None` means "fall back to the preset".
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    /// `-p`: partition name.
    pub partition: Option<String>,
    /// `-q`: QoS name. Independent of the partition even when names match.
    pub qos: Option<String>,
    /// `-w`: node list, e.g. `fakenode7` or `fakenode[1-2]`.
    pub nodelist: Option<String>,
    /// `--gres`: generic resources, e.g. `gpu:1`. When set it fully replaces
    /// the preset's GPU request; there is no GPU arithmetic.
    pub gres: Option<String>,
    /// `--mem`: memory per node, e.g. `8G`.
    pub mem: Option<String>,
    /// `-t`: wall clock limit. Accepts unit suffixes (`15m`, `2h`, `1d`) and
    /// native Slurm shapes (`00:30:00`, `30`, `1-02:00:00`, `2-04`).
    pub time: Option<String>,
    /// `-A`: account charged for the allocation.
    pub account: Option<String>,
    /// `-c`: CPUs per task.
    pub cpus: Option<u32>,
}

fn validate_value(field: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if value.trim() != value || value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("{field} contains whitespace or control characters"));
    }
    if value.starts_with('-') {
        return Err(format!(
            "{field} must not start with '-' (option injection)"
        ));
    }
    Ok(())
}

/// Unit-suffixed durations (`15m`, `2h`, `1d`) are not accepted by every Slurm
/// version. Render HH:MM:SS, allowing more than 24 hours.
fn normalize_time(raw: &str) -> Result<String, String> {
    validate_value("time", raw)?;
    if let Some(digits) = raw.strip_suffix(['m', 'h', 'd', 's']) {
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            let units: u64 = digits
                .parse()
                .map_err(|_| format!("time value out of range: {raw}"))?;
            let seconds = units
                .checked_mul(match raw.as_bytes()[raw.len() - 1] {
                    b'm' => 60,
                    b'h' => 3600,
                    b'd' => 86400,
                    _ => 1,
                })
                .ok_or_else(|| format!("time value out of range: {raw}"))?;
            if seconds == 0 {
                return Err(format!("time limit must be positive: {raw}"));
            }
            return Ok(format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                (seconds / 60) % 60,
                seconds % 60
            ));
        }
        return Err(format!("invalid time limit: {raw}"));
    }
    // Native Slurm shapes: minutes, minutes:seconds, hours:minutes:seconds,
    // optionally with a leading days count (`days-hours[:minutes[:seconds]]`).
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let clock = match raw.split_once('-') {
        Some((days, clock)) if digits(days) => clock,
        _ => raw,
    };
    if clock.split(':').count() > 3
        || !clock.split(':').all(digits)
        || !raw.bytes().any(|b| matches!(b, b'1'..=b'9'))
    {
        return Err(format!("invalid time limit: {raw}"));
    }
    Ok(raw.to_string())
}

/// Slurm also accepts names without an explicit count.
fn validate_gres(raw: &str) -> Result<(), String> {
    validate_value("gres", raw)?;
    for spec in raw.split(',') {
        if spec.split(':').any(str::is_empty) || spec.split(':').count() > 3 {
            return Err(format!("invalid gres spec: {raw}"));
        }
        if spec
            .rsplit_once(':')
            .is_some_and(|(_, count)| count.bytes().all(|b| b == b'0'))
        {
            return Err(format!("gres count must be positive: {raw}"));
        }
    }
    Ok(())
}

/// Expand only the allocation options. The caller appends the PTY or command.
pub fn srun_args(
    profile: Option<&ShellProfile>,
    overrides: &Resources,
) -> Result<Vec<String>, String> {
    let mut argv = vec![
        "srun".into(),
        "-N".into(),
        "1".into(),
        "-n".into(),
        "1".into(),
    ];
    for (flag, value) in [
        (
            "-p",
            overrides
                .partition
                .as_ref()
                .or_else(|| profile.map(|p| &p.partition)),
        ),
        (
            "-q",
            overrides.qos.as_ref().or_else(|| profile.map(|p| &p.qos)),
        ),
        ("-w", overrides.nodelist.as_ref()),
    ] {
        if let Some(value) = value {
            validate_value(flag, value)?;
            argv.extend([flag.into(), value.clone()]);
        }
    }
    if let Some(gres) = &overrides.gres {
        validate_gres(gres)?;
        argv.push(format!("--gres={gres}"));
    } else if let Some(n) = profile.and_then(|p| p.gpus).filter(|n| *n != 0) {
        argv.push(format!("--gres=gpu:{n}"));
    }
    if let Some(cpus) = overrides.cpus.or_else(|| profile.map(|p| p.cpus)) {
        if cpus == 0 {
            return Err("cpus must be positive".into());
        }
        argv.extend(["-c".into(), cpus.to_string()]);
    }
    if let Some(mem) = &overrides.mem {
        validate_value("mem", mem)?;
        argv.push(format!("--mem={mem}"));
    }
    if let Some(account) = &overrides.account {
        validate_value("account", account)?;
        argv.extend(["-A".into(), account.clone()]);
    }
    if let Some(time) = overrides.time.as_ref().or_else(|| profile.map(|p| &p.time)) {
        argv.extend(["-t".into(), normalize_time(time)?]);
    }
    Ok(argv)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic profile values; tests never embed real cluster labels.
    fn synth_gpu_profile() -> ShellProfile {
        ShellProfile {
            partition: "gpuexp".into(),
            qos: "gpuexpq".into(),
            cpus: 4,
            gpus: Some(1),
            time: "00:30:00".into(),
        }
    }

    fn synth_cpu_profile() -> ShellProfile {
        ShellProfile {
            partition: "cpuexp".into(),
            qos: "cpuexpq".into(),
            cpus: 4,
            gpus: None,
            time: "00:30:00".into(),
        }
    }

    fn no_overrides() -> Resources {
        Resources::default()
    }

    #[test]
    fn gpu_preset_expands_in_documented_order() {
        let argv = srun_args(Some(&synth_gpu_profile()), &no_overrides()).unwrap();
        assert_eq!(
            argv,
            [
                "srun",
                "-N",
                "1",
                "-n",
                "1",
                "-p",
                "gpuexp",
                "-q",
                "gpuexpq",
                "--gres=gpu:1",
                "-c",
                "4",
                "-t",
                "00:30:00"
            ]
        );
        assert!(!argv.iter().any(|a| a == "--pty"));
    }

    #[test]
    fn cpu_preset_has_no_gres() {
        let argv = srun_args(Some(&synth_cpu_profile()), &no_overrides()).unwrap();
        assert!(!argv.iter().any(|a| a.starts_with("--gres")));
    }

    #[test]
    fn explicit_overrides_beat_preset() {
        let overrides = Resources {
            partition: Some("bigmem".into()),
            time: Some("15m".into()),
            ..Resources::default()
        };
        let argv = srun_args(Some(&synth_gpu_profile()), &overrides).unwrap();
        let pos_p = argv.iter().position(|a| a == "bigmem").unwrap();
        assert_eq!(argv[pos_p - 1], "-p");
        assert!(argv.contains(&"00:15:00".to_string()));
        assert!(!argv.contains(&"00:30:00".to_string()));
    }

    #[test]
    fn explicit_gres_replaces_preset_gpu() {
        let overrides = Resources {
            gres: Some("gpu:2".into()),
            ..Resources::default()
        };
        let argv = srun_args(Some(&synth_gpu_profile()), &overrides).unwrap();
        assert!(argv.contains(&"--gres=gpu:2".to_string()));
        assert!(!argv.contains(&"--gres=gpu:1".to_string()));
    }

    #[test]
    fn full_node_constraint_example() {
        let overrides = Resources {
            partition: Some("bigmem".into()),
            qos: Some("fastqos".into()),
            nodelist: Some("fakenode7".into()),
            gres: Some("gpu:1".into()),
            cpus: Some(4),
            time: Some("00:15:00".into()),
            ..Resources::default()
        };
        let argv = srun_args(None, &overrides).unwrap();
        assert_eq!(
            argv,
            [
                "srun",
                "-N",
                "1",
                "-n",
                "1",
                "-p",
                "bigmem",
                "-q",
                "fastqos",
                "-w",
                "fakenode7",
                "--gres=gpu:1",
                "-c",
                "4",
                "-t",
                "00:15:00"
            ]
        );
    }

    #[test]
    fn mem_and_account_render() {
        let overrides = Resources {
            mem: Some("8G".into()),
            account: Some("synthacct".into()),
            ..Resources::default()
        };
        let argv = srun_args(None, &overrides).unwrap();
        assert!(argv.contains(&"--mem=8G".to_string()));
        let pos = argv.iter().position(|a| a == "synthacct").unwrap();
        assert_eq!(argv[pos - 1], "-A");
    }

    #[test]
    fn unit_suffix_times_normalize() {
        for (raw, want) in [
            ("15m", "00:15:00"),
            ("90m", "01:30:00"),
            ("2h", "02:00:00"),
            ("1d", "24:00:00"),
            ("45s", "00:00:45"),
        ] {
            assert_eq!(normalize_time(raw).unwrap(), want, "input {raw}");
        }
    }

    #[test]
    fn native_time_shapes_pass_through() {
        for raw in ["30", "00:30:00", "10:30", "1-02:00:00", "2-04", "1-00:00"] {
            assert_eq!(normalize_time(raw).unwrap(), raw, "input {raw}");
        }
    }

    #[test]
    fn invalid_time_rejected() {
        for raw in [
            "",
            "abc",
            "15x",
            "1:2:3:4:5",
            "0m",
            "00:00:00",
            "-t",
            "1-2-3",
            "1::2",
            "1:2-3",
        ] {
            assert!(normalize_time(raw).is_err(), "input {raw:?}");
        }
    }

    #[test]
    fn zero_cpus_rejected() {
        let overrides = Resources {
            cpus: Some(0),
            ..Resources::default()
        };
        assert!(srun_args(None, &overrides).is_err());
    }

    #[test]
    fn zero_gpu_gres_rejected() {
        for gres in ["gpu:0", "gpu:demo:0", "gpu:00", "gpu:"] {
            let overrides = Resources {
                gres: Some(gres.into()),
                ..Resources::default()
            };
            assert!(srun_args(None, &overrides).is_err(), "gres {gres}");
        }
    }

    #[test]
    fn typeless_gres_allowed() {
        let overrides = Resources {
            gres: Some("shard".into()),
            ..Resources::default()
        };
        assert!(srun_args(None, &overrides).is_ok());
    }

    #[test]
    fn option_injection_rejected() {
        for (field, value) in [
            ("partition", "--partition=evil"),
            ("qos", "-q"),
            ("nodelist", "--nodelist"),
            ("mem", "--mem=0"),
            ("time", "--time"),
            ("account", "-A"),
        ] {
            let mut overrides = Resources::default();
            match field {
                "partition" => overrides.partition = Some(value.into()),
                "qos" => overrides.qos = Some(value.into()),
                "nodelist" => overrides.nodelist = Some(value.into()),
                "mem" => overrides.mem = Some(value.into()),
                "time" => overrides.time = Some(value.into()),
                _ => overrides.account = Some(value.into()),
            }
            assert!(srun_args(None, &overrides).is_err(), "{field}={value}");
        }
    }

    #[test]
    fn empty_and_whitespace_rejected() {
        for value in ["", " cpu exp", "fakenode 7", "a\tb"] {
            let overrides = Resources {
                partition: Some(value.into()),
                ..Resources::default()
            };
            assert!(srun_args(None, &overrides).is_err(), "value {value:?}");
        }
    }

    #[test]
    fn preset_zero_gpus_means_no_gres() {
        let mut p = synth_gpu_profile();
        p.gpus = Some(0);
        let argv = srun_args(Some(&p), &no_overrides()).unwrap();
        assert!(!argv.iter().any(|a| a.starts_with("--gres")));
    }

    #[test]
    fn no_profile_no_overrides_is_minimal() {
        let argv = srun_args(None, &no_overrides()).unwrap();
        assert_eq!(argv, ["srun", "-N", "1", "-n", "1"]);
    }
}
