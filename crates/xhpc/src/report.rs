use serde_json::Value;

fn field(value: &Value) -> &str {
    value.as_str().unwrap_or("—")
}

fn metric(value: &Value, unit: &str) -> String {
    match value.as_f64() {
        Some(number) => format!(
            "{}{unit}",
            format!("{number:.3}")
                .trim_end_matches('0')
                .trim_end_matches('.')
        ),
        None => "—".into(),
    }
}

pub fn usage(data: &Value) {
    println!("Job {}  {}", field(&data["id"]), field(&data["state"]));
    for (label, key, unit) in [
        ("Queue time", "queue_seconds", " s"),
        ("Elapsed", "elapsed_seconds", " s"),
        ("Time limit", "time_limit_seconds", " s"),
        ("Time limit used", "time_limit_percent", "%"),
        ("Allocated CPUs", "allocated_cpus", ""),
        ("Total CPU", "total_cpu_seconds", " s"),
        ("CPU efficiency", "cpu_efficiency_percent", "%"),
        ("Allocated GPUs", "allocated_gpus", ""),
        ("GPU-hours", "gpu_hours", ""),
    ] {
        println!("{label:<22} {}", metric(&data[key], unit));
    }
    let rss = data["peak_task_rss_bytes"]
        .as_f64()
        .map(|bytes| bytes / 1048576.0);
    println!(
        "{:<22} {}",
        "Peak RSS per task",
        metric(&rss.into(), " MiB")
    );
    for step in data["gpu_tres"].as_array().into_iter().flatten() {
        println!(
            "{}  TRESUsageInMax  gpumem={}  gpuutil={}",
            field(&step["id"]),
            field(&step["gpumem"]),
            field(&step["gpuutil"])
        );
    }
    if data["finished"] == false {
        println!("Accounting is provisional until the job finishes.");
    }
}

pub fn why(data: &Value) {
    println!(
        "Job {}  {}  {}",
        field(&data["id"]),
        field(&data["state"]),
        field(&data["reason"])
    );
    println!(
        "{}\n{}",
        field(&data["explanation"]),
        field(&data["advice"])
    );
    for (label, key) in [
        ("Partition", "partition"),
        ("QoS", "qos"),
        ("Estimated start", "estimated_start"),
        ("Dependency", "dependency"),
        ("GPU request", "gpu_request"),
    ] {
        if let Some(value) = data[key].as_str() {
            println!("{label:<22} {value}");
        }
    }
    if let Some(count) = data["running_same_qos"].as_u64() {
        println!("Running in this QoS    {count} (your jobs)");
    }
    for entry in data["upstream"].as_array().into_iter().flatten() {
        println!(
            "Upstream               {}  {}",
            field(&entry["id"]),
            field(&entry["state"])
        );
    }
    for p in data["matching_partitions"].as_array().into_iter().flatten() {
        println!(
            "{}  {}  idle nodes {} / {}",
            field(&p["name"]),
            field(&p["availability"]),
            metric(&p["nodes"]["idle"], ""),
            metric(&p["nodes"]["total"], "")
        );
    }
    for model in data["gpu_partitions"].as_array().into_iter().flatten() {
        println!(
            "Configured GPUs        {}  {}",
            field(&model["partition"]),
            field(&model["gres"])
        );
    }
    for warning in data["warnings"].as_array().into_iter().flatten() {
        eprintln!("xhpc: {}", field(warning));
    }
}
