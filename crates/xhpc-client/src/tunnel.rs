//! Each listener owns its login connection. Losing the allocation or the SSH
//! connection tears down both the listener and all of its direct-tcpip streams.
use crate::{Plan, api::Tunnel, native::Connection};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use xhpc_config::Config;
use xhpc_slurm::jobs::validate_job_id;

#[derive(Default)]
pub struct Tunnels {
    entries: Mutex<BTreeMap<String, Entry>>,
    shutdown: CancellationToken,
}

struct Entry {
    info: Value,
    cancel: CancellationToken,
    worker: JoinHandle<()>,
}

impl Entry {
    async fn stop(self) {
        self.cancel.cancel();
        let _ = self.worker.await;
    }
}

impl Tunnels {
    pub fn list(&self) -> Value {
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|_, entry| !entry.worker.is_finished());
        Value::Array(entries.values().map(|e| e.info.clone()).collect())
    }

    pub fn active(&self) -> usize {
        self.entries
            .lock()
            .unwrap()
            .values()
            .filter(|e| !e.worker.is_finished())
            .count()
    }

    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        let entries = std::mem::take(&mut *self.entries.lock().unwrap());
        for entry in entries.into_values() {
            entry.stop().await;
        }
    }

    pub async fn manage(&self, config: &Config, input: Tunnel) -> Result<Value, String> {
        if !config.permissions.tunnel {
            return Err("tunnel permission is disabled".into());
        }
        match input {
            Tunnel::List => Ok(self.list()),
            Tunnel::Close { id } => {
                let entry = self
                    .entries
                    .lock()
                    .unwrap()
                    .remove(&id)
                    .ok_or("unknown tunnel ID")?;
                entry.stop().await;
                Ok(json!({"id":id,"closed":true}))
            }
            Tunnel::Open {
                job_id,
                port,
                local_port,
                node,
            } => {
                validate_job_id(&job_id)?;
                if !config.permissions.query || port == 0 {
                    return Err(
                        "opening a tunnel requires query permission and a nonzero remote port"
                            .into(),
                    );
                }
                let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, local_port.unwrap_or(port)))
                    .await
                    .map_err(|e| format!("cannot bind local tunnel port: {e}"))?;
                let conn = Connection::connect(config, &config.login.endpoint).await?;
                self.start(conn, listener, job_id, node, port).await
            }
        }
    }

    pub(crate) async fn start(
        &self,
        conn: Connection,
        listener: TcpListener,
        job_id: String,
        node: Option<String>,
        port: u16,
    ) -> Result<Value, String> {
        let allocation = allocation(&conn, &job_id).await?;
        let target = if allocation.nodes.contains([',', '[']) {
            let names = query(&conn, &["scontrol", "show", "hostnames", &allocation.nodes]).await?;
            select_node(&names, node.as_deref())?
        } else {
            select_node(&allocation.nodes, node.as_deref())?
        };
        let local = listener.local_addr().map_err(|e| e.to_string())?;
        // Confirm that sshd permits forwarding and the remote service is listening
        // before publishing a background listener to the CLI or MCP caller.
        let probe = conn.direct(&target, port, local.port()).await?;
        probe.close().await.map_err(|e| e.to_string())?;
        let id = format!("tun_{}", Uuid::new_v4().simple());
        let info = json!({"id": id, "job_id":job_id, "node":target, "port":port, "local_address":local.to_string(), "local_port":local.port()});
        let mut entries = self.entries.lock().unwrap();
        if self.shutdown.is_cancelled() {
            return Err("daemon shutting down".into());
        }
        entries.retain(|_, entry| !entry.worker.is_finished());
        let cancel = self.shutdown.child_token();
        let stop = cancel.clone();
        let worker = tokio::spawn(async move {
            let conn = Arc::new(conn);
            tokio::select! {
                _ = stop.cancelled() => {},
                _ = forward(&conn, listener, &job_id, allocation, target, port) => {},
            }
            conn.close().await;
        });
        entries.insert(
            id,
            Entry {
                info: info.clone(),
                cancel,
                worker,
            },
        );
        Ok(info)
    }
}

async fn query(conn: &Connection, args: &[&str]) -> Result<String, String> {
    let plan = Plan::query(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())?;
    let output = timeout(
        Duration::from_secs(10),
        conn.run(plan.preview(), None, 1024 * 1024),
    )
    .await
    .map_err(|_| "Slurm allocation check timed out")??;
    if output.exit_code != 0 || output.stdout_truncated {
        return Err(format!(
            "cannot verify Slurm allocation via {}: {}",
            args[0],
            output.stderr.trim()
        ));
    }
    Ok(output.stdout)
}

#[derive(PartialEq, Debug)]
struct Allocation {
    nodes: String,
    start: String,
}

async fn allocation(conn: &Connection, id: &str) -> Result<Allocation, String> {
    let rows = query(
        conn,
        &[
            "squeue",
            "--me",
            "--array",
            "--noheader",
            "--format=%i|%T|%N|%S",
        ],
    )
    .await?;
    running_job(&rows, id)
}

fn running_job(rows: &str, id: &str) -> Result<Allocation, String> {
    let mut matches = rows.lines().filter_map(|line| {
        let mut fields = line.trim().split('|');
        if fields.next()? != id || fields.next()? != "RUNNING" {
            return None;
        }
        let nodes = fields.next()?;
        let start = fields.next()?;
        if fields.next().is_some()
            || nodes.is_empty()
            || start.is_empty()
            || start == "N/A"
            || nodes.starts_with('-')
            || !nodes
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._[],".contains(&b))
        {
            return None;
        }
        Some(Allocation {
            nodes: nodes.into(),
            start: start.into(),
        })
    });
    let job = matches
        .next()
        .ok_or("expected one of your RUNNING jobs or an explicit running array task ID")?;
    if matches.next().is_some() {
        return Err("ambiguous allocation".into());
    }
    Ok(job)
}

fn select_node(names: &str, requested: Option<&str>) -> Result<String, String> {
    let mut nodes = names.lines().map(str::trim);
    let host = match requested {
        Some(name) => nodes
            .find(|n| *n == name)
            .ok_or("requested node is outside this job's allocation")?,
        None => {
            let first = nodes.next().ok_or("no node assigned")?;
            if nodes.next().is_some() {
                return Err("multi-node job: select an allocated host with --node".into());
            }
            first
        }
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
    {
        return Err("invalid Slurm node name".into());
    }
    Ok(host.to_owned())
}

async fn forward(
    conn: &Arc<Connection>,
    listener: TcpListener,
    job_id: &str,
    expected: Allocation,
    node: String,
    port: u16,
) {
    let mut streams = JoinSet::new();
    let check = sleep(Duration::from_secs(15));
    tokio::pin!(check);
    loop {
        tokio::select! {
            biased;
            _ = &mut check => {
                if allocation(conn,job_id).await.as_ref() != Ok(&expected) { return; }
                check.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(15));
            }
            Some(result) = streams.join_next(), if !streams.is_empty() => {
                if !matches!(result, Ok(Ok(()))) { return; }
            }
            accepted = listener.accept(), if streams.len() < 64 => {
                let Ok((mut socket, peer)) = accepted else { return };
                let conn = conn.clone();
                let node = node.clone();
                streams.spawn(async move {
                    let channel = conn.direct(&node,port,peer.port()).await?;
                    let mut remote = channel.into_stream();
                    // An individual browser connection may be reset at any time.
                    let _ = tokio::io::copy_bidirectional(&mut socket, &mut remote).await;
                    Ok::<_, String>(())
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_exact_running_task_and_pins_allocation_start() {
        let rows = "15_1|RUNNING|gpu[1-2]|10:00\n15_2|PENDING|gpu3|11:00";
        for id in ["15", "15_2", "15_3"] {
            assert!(running_job(rows, id).is_err());
        }
        let job = running_job(rows, "15_1").unwrap();
        assert_ne!(
            job,
            running_job(&rows.replace("10:00", "11:00"), "15_1").unwrap()
        );
        assert!(running_job("15|RUNNING|bad;host|10:00", "15").is_err());
        assert!(select_node("gpu1\ngpu2", None).is_err());
        assert!(select_node("gpu1\ngpu2", Some("gpu3")).is_err());
        assert_eq!(select_node("gpu1\ngpu2", Some("gpu2")).unwrap(), "gpu2");
    }
}
