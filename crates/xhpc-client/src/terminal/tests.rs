use super::*;
use screen::publish;

fn read(session: &Session, cursor: u64) -> ShellRead {
    ShellRead {
        id: session.id.clone(),
        cursor: Some(cursor),
        limit: None,
        wait_ms: None,
    }
}

fn write(session: &Session, text: &str) -> ShellWrite {
    ShellWrite {
        id: session.id.clone(),
        text: Some(text.to_owned()),
        ctrl_c: false,
        cols: None,
        rows: None,
    }
}

#[tokio::test]
async fn allocation_failure_never_queues_input_and_keeps_the_scheduler_error() {
    let (session, updates, mut input) = Session::new(Screen::new(None, true, "fiction"));
    publish(&updates, b"srun: job 413 que");
    publish(&updates, b"ued and waiting for resources\r\n");
    // Neither an echoed startup command nor a login-shell frame is sufficient.
    publish(
        &updates,
        b"\\036fiction:413\\037\x1efiction:\x1f\x1eother:413\x1f",
    );
    let pending = session.read(read(&session, 0)).await.unwrap();
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["job_id"], "413");
    assert!(session.write(write(&session, "queued text")).await.is_err());
    publish(&updates, b"srun: error: partition unavailable\r\n");
    updates.send_modify(|s| s.finish(End::Exit(2)));
    let page = session
        .read(read(&session, pending["cursor"].as_u64().unwrap()))
        .await
        .unwrap();
    assert_eq!(page["status"], "failed");
    assert_eq!(page["exit_code"], 2);
    assert_eq!(page["text"], "srun: error: partition unavailable\r\n");
    assert!(session.write(write(&session, "late text")).await.is_err());
    assert!(input.try_recv().is_err());
}

#[tokio::test]
async fn silent_readiness_wakes_readers_and_disconnect_rejects_input() {
    let (session, updates, mut input) = Session::new(Screen::new(None, true, "example"));
    let poll = || {
        session.read(ShellRead {
            wait_ms: Some(30_000),
            ..read(&session, 0)
        })
    };
    let readers = async {
        tokio::join!(biased; poll(), poll(), async {
            publish(&updates, b"\x1eexample:1");
            publish(&updates, b"25\x1f");
        })
    };
    let (first, second, ()) = tokio::time::timeout(Duration::from_secs(2), readers)
        .await
        .unwrap();
    for result in [first, second] {
        let page = result.unwrap();
        assert_eq!(page["status"], "ready");
        assert_eq!(page["job_id"], "125");
        assert_eq!(page["cursor"], 0);
        assert_eq!(page["text"], "");
    }
    let interrupt = ShellWrite {
        ctrl_c: true,
        ..write(&session, "")
    };
    let (response, ()) = tokio::join!(session.write(interrupt), async {
        let next = input.recv().await.unwrap();
        assert_eq!(next.data, b"\x03");
        next.done.send(()).unwrap();
    });
    assert_eq!(response.unwrap()["status"], "ready");
    updates.send_modify(|s| s.finish(End::Disconnected("lost channel".into())));
    let final_page = session.read(read(&session, 0)).await.unwrap();
    assert_eq!(final_page["status"], "disconnected");
    assert_eq!(final_page["job_id"], "125");
    assert!(final_page["exit_code"].is_null());
    assert!(session.write(write(&session, "old input")).await.is_err());
    assert!(input.try_recv().is_err());
}

#[test]
fn arbitrary_packet_boundaries_preserve_utf8_and_hide_the_entire_marker() {
    let wire = "前\x1eprivate:714\x1f后".as_bytes();
    for split in 0..=wire.len() {
        let (session, updates, _) = Session::new(Screen::new(None, true, "private"));
        publish(&updates, &wire[..split]);
        let first = session
            .state
            .borrow()
            .page(&session.id, 0, MAX_PAGE)
            .unwrap();
        let shown = first["text"].as_str().unwrap();
        assert!("前后".starts_with(shown));
        publish(&updates, &wire[split..]);
        let rest = session
            .state
            .borrow()
            .page(&session.id, shown.len() as u64, MAX_PAGE)
            .unwrap();
        assert_eq!(rest["text"], &"前后"[shown.len()..]);
        assert_eq!(rest["cursor"], "前后".len());
        assert_eq!(rest["status"], "ready");
        assert_eq!(rest["job_id"], "714");
    }
}

#[tokio::test]
async fn pages_use_utf8_byte_offsets_and_flush_an_incomplete_last_character() {
    let (session, updates, _) = Session::new(Screen::new(None, false, "local"));
    publish(&updates, b"\x1elocal:\x1fa\xe6\x98");
    let page = session.read(read(&session, 0)).await.unwrap();
    assert_eq!(page["text"], "a");
    assert_eq!(page["cursor"], 1);
    assert!(page["job_id"].is_null());
    publish(&updates, b"\x9fx\xc3");
    updates.send_modify(|s| s.finish(End::Exit(7)));
    let page = session
        .read(ShellRead {
            limit: Some(3),
            ..read(&session, 1)
        })
        .await
        .unwrap();
    assert_eq!(page["status"], "exited");
    assert_eq!(page["exit_code"], 7);
    assert_eq!(page["text"], "星");
    assert_eq!(page["cursor"], 4);
    assert_eq!(page["truncated"], true);
    let page = session.read(read(&session, 4)).await.unwrap();
    assert_eq!(page["text"], "x\u{fffd}");
    assert_eq!(page["truncated"], false);
    for bad in [2, u64::MAX] {
        let reset = session.read(read(&session, bad)).await.unwrap();
        assert_eq!(reset["reset"], true);
        assert_eq!(reset["text"], "a星x\u{fffd}");
    }
}

#[tokio::test]
async fn stale_cursor_recovers_at_a_character_boundary_and_drains_to_the_tail() {
    let (session, updates, _) = Session::new(Screen::new(None, false, "local"));
    publish(&updates, b"\x1elocal:\x1f");
    let payload = "界".repeat(400_000);
    for part in payload.as_bytes().chunks(8192) {
        publish(&updates, part);
    }
    let mut cursor = 0;
    loop {
        let page = session.read(read(&session, cursor)).await.unwrap();
        assert_eq!(page["reset"], cursor == 0);
        let text = page["text"].as_str().unwrap();
        let next = page["cursor"].as_u64().unwrap();
        assert!(next > cursor);
        if cursor != 0 {
            assert_eq!(next - cursor, text.len() as u64);
        }
        assert_eq!(text, &payload[next as usize - text.len()..next as usize]);
        cursor = next;
        if page["truncated"] == false {
            break;
        }
    }
    assert_eq!(cursor, payload.len() as u64);
}

#[cfg(unix)]
#[tokio::test]
async fn local_pty_reports_resize_and_final_output_without_any_network() {
    let home = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .unwrap()
        .unwrap();
    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("SHELL", "/bin/sh")
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", home.path())
        .env("HISTFILE", home.path().join("history"))
        .env("SLURM_JOB_ID", "892")
        .env_remove("BASH_ENV")
        .env_remove("ENV")
        .env_remove("HPC_PASSWORD");
    let profiles = r#"[[ $- == *i* ]] && shopt -q login_shell || exit 91
[[ ! -o posix ]] || exit 92
PROMPT_COMMAND=:
GREETING=received
stty -echo"#;
    let body = interactive_bash("exec", "sample", true, profiles);
    let (session, updates, input) = Session::new(Screen::new(None, true, "sample"));
    let stop = session.stop.clone();
    let worker = tokio::spawn(async move {
        let end = openssh::run(
            command,
            body,
            Size::new(72, 19).unwrap(),
            &updates,
            input,
            stop,
        )
        .await;
        updates.send_modify(|s| s.finish(end));
    });
    let interaction = async {
        let mut state = session.state.clone();
        state
            .wait_for(|s| s.ready() || !s.active())
            .await
            .map_err(|e| e.to_string())?;
        session
            .write(ShellWrite {
                cols: Some(103),
                rows: Some(27),
                ..write(
                    &session,
                    "printf '%s %s\\n' \"$GREETING\" orchid; stty size; exit 7\n",
                )
            })
            .await?;
        session.join().await
    };
    let result = tokio::time::timeout(Duration::from_secs(5), interaction).await;
    session.stop.cancel();
    worker.await.unwrap();
    result.unwrap().unwrap();
    let page = session.read(read(&session, 0)).await.unwrap();
    assert_eq!(page["status"], "exited");
    assert_eq!(page["job_id"], "892");
    assert_eq!(page["exit_code"], 7);
    let text = page["text"].as_str().unwrap();
    assert!(text.contains("received orchid"));
    assert!(text.contains("27 103"));
    tokio::task::spawn_blocking(move || home.close())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn query_only_user_cannot_create_login_or_allocated_terminals() {
    use xhpc_config::{Config, Endpoint, Tray};

    let config = Config {
        tray: Tray {
            name: "Orchid".into(),
        },
        login: xhpc_config::Login {
            endpoint: Endpoint {
                host: "login.orchid.invalid".into(),
                port: 22,
            },
            idle_timeout: "10s".into(),
            native: true,
        },
        transfer: Endpoint {
            host: "files.orchid.invalid".into(),
            port: 22,
        },
        proxy: None,
        auth: Default::default(),
        permissions: xhpc_config::Permissions {
            shell: false,
            ..Default::default()
        },
        shell: Default::default(),
    };
    let terminals = Terminals::new(Arc::new(Login::new(Arc::new(config)).unwrap()));
    for resources in [None, Some(Default::default())] {
        let denied = terminals
            .open(ShellOpen {
                resources,
                ..ShellOpen::default()
            })
            .await
            .unwrap_err();
        assert!(denied.contains("permission denied"));
    }
    assert_eq!(terminals.list(), serde_json::json!([]));
}
