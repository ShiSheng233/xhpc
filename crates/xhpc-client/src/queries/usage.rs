use serde_json::{Value, json};
use xhpc_slurm::jobs::{Job, validate_job_id};

use super::Queries;
use crate::Plan;

impl Queries {
    pub async fn usage(&self, id: &str) -> Result<Value, String> {
        validate_job_id(id)?;
        // Use the login node's strftime to avoid interpreting cluster-local dates
        // in the client's timezone. Keep steps for MaxRSS and GPU accounting.
        let plan = Plan::query(&[
            "env".into(),
            "SLURM_TIME_FORMAT=%s".into(),
            "sacct".into(),
            "--noheader".into(),
            "--parsable2".into(),
            "--array".into(),
            "--jobs".into(),
            id.into(),
            "--format=JobID,State,AllocCPUS,ElapsedRaw,TotalCPU,MaxRSS,AllocTRES,TRESUsageInMax,TimelimitRaw,Submit,Start".into(),
        ])?;
        usage(id, &self.query("sacct", plan).await?)
    }
}

// TotalCPU includes fractional seconds and can omit hours for short jobs.
fn cpu_seconds(value: &str) -> Option<f64> {
    let (days, clock) = match value.split_once('-') {
        Some((days, clock)) => (days.parse::<u32>().ok()?, clock),
        None => (0, value),
    };
    let mut parts = clock.rsplit(':');
    let seconds = parts.next()?.parse::<f64>().ok()?;
    let minutes = parts.next()?.parse::<u32>().ok()?;
    let hours = match parts.next() {
        Some(hours) => hours.parse::<u32>().ok()?,
        None if days == 0 => 0,
        None => return None,
    };
    if parts.next().is_some() || minutes >= 60 || !(0.0..60.0).contains(&seconds) {
        return None;
    }
    Some((days as f64 * 24.0 + hours as f64) * 3600.0 + minutes as f64 * 60.0 + seconds)
}

fn rss_bytes(value: &str) -> Option<u64> {
    let unit = value.as_bytes().last()?.to_ascii_uppercase();
    if unit.is_ascii_digit() {
        return value.parse().ok();
    }
    let power = b"BKMGTP".iter().position(|&c| c == unit)?;
    let number = &value[..value.len() - 1];
    let bytes = number.parse::<f64>().ok()? * (1_u64 << (10 * power)) as f64;
    (0.0..u64::MAX as f64)
        .contains(&bytes)
        .then(|| bytes.round() as u64)
}

fn tres(value: &str) -> impl Iterator<Item = (&str, &str)> {
    value
        .split(',')
        .filter_map(|item| item.trim().split_once('='))
}

fn allocated_gpus(value: &str) -> Option<u64> {
    // Slurm can report both the total and a breakdown by model.
    if let Some((_, total)) = tres(value).find(|(key, _)| *key == "gres/gpu") {
        return total.parse().ok();
    }
    let mut counts = tres(value)
        .filter(|(key, _)| key.starts_with("gres/gpu:"))
        .map(|(_, count)| count.parse::<u64>().ok());
    let first = counts.next()??;
    counts.try_fold(first, |total, count| total.checked_add(count?))
}

fn usage(id: &str, text: &str) -> Result<Value, String> {
    let mut allocation = None;
    let mut peak = None;
    let mut gpu_tres = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.split('|').map(str::trim);
        let mut fields = [""; 11];
        for field in &mut fields {
            *field = parts
                .next()
                .ok_or_else(|| format!("malformed sacct output at line {}", index + 1))?;
        }
        let [row, _, _, _, _, rss, _, maxima, ..] = fields;
        if row == id {
            if allocation.replace(fields).is_some() {
                return Err(format!("multiple sacct allocations for job {id}"));
            }
        } else if row.split_once('.').is_some_and(|(job, _)| job == id) {
            peak = peak.max(rss_bytes(rss));
        } else {
            continue;
        }

        // Preserve step-local task high-water marks and Slurm units. GPUUtil
        // is neither a time average nor additive across steps.
        let mut gpumem = None;
        let mut gpuutil = None;
        for (key, value) in tres(maxima) {
            if !value.starts_with(|c: char| c.is_ascii_digit()) {
                continue;
            }
            match key {
                "gres/gpumem" => gpumem = Some(value),
                "gres/gpuutil" => gpuutil = Some(value),
                _ => {}
            }
        }
        if gpumem.is_some() || gpuutil.is_some() {
            gpu_tres.push(json!({"id":row, "gpumem":gpumem, "gpuutil":gpuutil}));
        }
    }

    let [
        _,
        state,
        cpus,
        elapsed,
        cpu,
        _,
        allocated,
        _,
        limit,
        submit,
        start,
    ] = allocation
        .ok_or_else(|| format!("no sacct allocation for {id}. For arrays, specify a task ID."))?;
    let state = state.split_whitespace().next().unwrap_or("UNKNOWN");
    let job = Job {
        state: state.trim_end_matches('+').into(),
        ..Job::default()
    };
    let finished = job.is_finished();
    let cpus = cpus.parse::<u32>().ok();
    let elapsed = elapsed.parse::<u64>().ok();
    // Running jobs may only account for completed steps or report a zero placeholder.
    let total_cpu = if finished { cpu_seconds(cpu) } else { None };
    let capacity = elapsed.zip(cpus).map(|(s, n)| s as f64 * n as f64);
    let efficiency = total_cpu
        .zip(capacity.filter(|&v| v > 0.0))
        .map(|(used, available)| 100.0 * used / available);
    let limit = limit
        .parse::<u32>()
        .ok()
        .filter(|&minutes| minutes > 0 && minutes < u32::MAX - 1)
        .map(|minutes| u64::from(minutes) * 60);
    let submit = submit.parse::<u64>().ok().filter(|&s| s > 0);
    let start = start
        .parse::<u64>()
        .ok()
        .filter(|&s| s > 0 && state != "PENDING");
    let gpus = allocated_gpus(allocated);
    let mut report = json!({
        "id":id, "state":job.state, "finished":finished,
        "allocated_cpus":cpus, "elapsed_seconds":elapsed,
        "total_cpu_seconds":total_cpu, "cpu_efficiency_percent":efficiency,
        "time_limit_seconds":limit,
        "time_limit_percent":elapsed.zip(limit).map(|(s, max)| 100.0 * s as f64 / max as f64),
        "submit_epoch":submit, "start_epoch":start,
        "queue_seconds":start.zip(submit).and_then(|(s, queued)| s.checked_sub(queued)),
        "peak_task_rss_bytes":peak, "allocated_gpus":gpus,
        "gpu_hours":elapsed.zip(gpus).map(|(s, n)| s as f64 * n as f64 / 3600.0),
    });
    report["gpu_tres"] = Value::Array(gpu_tres);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocation_times_and_step_peaks_stay_separate() {
        let text = "41_2.batch|COMPLETED|2|90|01:00.001|13028K|cpu=2|gres/gpuutil=95|||\n\
                    41_20.0|COMPLETED|4|60|00:55|4G||gres/gpuutil=99|||\n\
                    41_2|COMPLETED|2|90|01:30.500||gres/gpu:a=2,gres/gpu=2||5|1735000000|1735000026\n\
                    41_2.0|COMPLETED|2|90|00:30.499|1.5G|gres/gpu=2|gres/gpumem=200M,gres/gpuutil=0|||";
        let report = usage("41_2", text).unwrap();
        assert_eq!(report["total_cpu_seconds"], 90.5);
        assert_eq!(report["cpu_efficiency_percent"], 9050.0 / 180.0);
        assert_eq!(report["time_limit_percent"], 30.0);
        assert_eq!(report["queue_seconds"], 26);
        assert_eq!(report["peak_task_rss_bytes"], 1536 * 1024 * 1024);
        assert_eq!(report["allocated_gpus"], 2);
        assert_eq!(report["gpu_hours"], 0.05);
        assert_eq!(
            report["gpu_tres"],
            json!([
                {"id":"41_2.batch", "gpumem":null, "gpuutil":"95"},
                {"id":"41_2.0", "gpumem":"200M", "gpuutil":"0"}
            ])
        );
    }

    #[test]
    fn running_job_uses_allocated_gpu_hours_without_guessing_efficiency() {
        let text = "9|RUNNING|4|1800|00:00:00||gres/gpu:v100=1,gres/gpu:a100=2||UNLIMITED|10|20";
        let report = usage("9", text).unwrap();
        assert_eq!(report["gpu_hours"], 1.5);
        assert!(report["cpu_efficiency_percent"].is_null());
        assert!(report["time_limit_percent"].is_null());
        assert!(report["peak_task_rss_bytes"].is_null());
        assert_eq!(report["gpu_tres"], json!([]));
    }

    #[test]
    fn unknown_or_zero_denominators_do_not_produce_measurements() {
        let text = "8|CANCELLED by 123|0|0|00:00:00||||0|10|Unknown";
        let report = usage("8", text).unwrap();
        assert_eq!(report["state"], "CANCELLED");
        assert!(report["cpu_efficiency_percent"].is_null());
        assert!(report["time_limit_percent"].is_null());
        assert!(report["queue_seconds"].is_null());
        assert!(report["gpu_hours"].is_null());
        assert_eq!(cpu_seconds("1-02:03:04.250"), Some(93784.25));
        assert_eq!(cpu_seconds("Unknown"), None);
    }

    #[test]
    fn requires_an_exact_allocation_record() {
        assert!(usage("7", "").is_err());
        assert!(usage("7", "7_1|RUNNING|4|60|||||20|10|11").is_err());
        assert!(usage("7", "7.batch|RUNNING|4|60||2G|||20|10|11").is_err());
        assert!(usage("7", "7|RUNNING|4").is_err());
    }
}
