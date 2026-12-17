use super::*;
use crate::api::Direction;
use russh_sftp::{
    protocol::{
        Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, Status as Reply,
        StatusCode,
    },
    server,
};
use tempfile::tempdir;

fn config() -> Arc<Config> {
    let mut config = Config::default();
    config.transfer.host = "files.fiction.invalid".into();
    config.login.endpoint.host = "login.fiction.invalid".into();
    config.permissions.transfer = true;
    Arc::new(config)
}

fn request(local: &Path) -> Transfer {
    Transfer {
        direction: Direction::Pull,
        local: local.to_str().unwrap().into(),
        remote: "~/note.txt".into(),
        single_file: false,
        max_file_bytes: None,
        include: Vec::new(),
        exclude: Vec::new(),
        dry_run: false,
        rsync: false,
        verify: true,
    }
}

fn record(input: Transfer) -> Record {
    Record {
        id: format!("tx_{}", Uuid::new_v4().simple()),
        input,
        progress: Progress::queued(),
        checkpoint: Checkpoint::default(),
    }
}

#[test]
fn paths_use_remote_home_and_cannot_escape() {
    assert_eq!(
        policy::remote_path("~/jobs/a b", "/lab/fiction").unwrap(),
        "/lab/fiction/jobs/a b"
    );
    assert_eq!(
        policy::remote_path("/srv/jobs", "/lab/fiction").unwrap(),
        "/srv/jobs"
    );
    for path in ["~other/d", "..", "~/x/../d", "x\\..\\d", "a\0b"] {
        assert!(policy::remote_path(path, "/lab/fiction").is_err());
    }
    for entry in ["..", "../escape", "/absolute", "a\\b"] {
        assert!(policy::name(entry).is_err());
    }
}

#[test]
fn filters_cannot_enable_credentials_or_expand_project_scope() {
    let temp = tempdir().unwrap();
    let mut input = request(temp.path());
    input.direction = Direction::Sync;
    input.remote = "~/FYP/main".into();
    input.include = vec!["**".into()];
    input.exclude = vec!["**/vendor".into()];
    let filters = policy::Filters::new(&input).unwrap();
    let accepted =
        |name: &str| filters.allowed(name, name, &format!("/work/FYP/main/{name}"), false, true);
    assert!(accepted("src/model.rs"));
    assert!(accepted("scripts/run.sh"));
    for name in [
        ".bark.conf",
        "src/.env",
        "src/.ENV.local",
        "src/outputs/log",
        "scripts/cache/a",
        "src/.ssh/k",
        "README",
        "src/vendor",
    ] {
        assert!(!accepted(name), "{name}");
    }
    assert!(!filters.allowed("x", "private/.env", "/work/shared/x", false, true));
    input.include = vec![".bark.conf".into()];
    assert!(policy::Filters::new(&input).unwrap().allowed(
        ".bark.conf",
        ".bark.conf",
        "/work/FYP/main/.bark.conf",
        false,
        true
    ));
    input.remote = "~/FYP/main/binaries".into();
    assert!(policy::Filters::new(&input).is_err());
    input.direction = Direction::Pull;
    input.include = vec!["*.csv".into(), "*.json".into()];
    let filters = policy::Filters::new(&input).unwrap();
    assert!(filters.include("trial/run.csv", false));
    assert!(!filters.include("trial/state.bin", false));
    for name in [".env", ".ssh/key", ".xhpc/state", ".bark.conf"] {
        assert!(!filters.allowed(name, name, &format!("/work/{name}"), false, false));
    }
}

#[test]
fn private_config_paths_remain_protected_inside_a_parent_transfer() {
    let temp = tempdir().unwrap();
    let mut config = config();
    let auth = &mut Arc::make_mut(&mut config).auth;
    auth.env_file = Some(temp.path().join("login-secret"));
    auth.identity_file = Some(temp.path().join("access-key"));
    auth.known_hosts = Some(temp.path().join("host-pins"));
    let protected = policy::Protected::new(
        &config,
        &temp.path().join("state"),
        Some(&temp.path().join("service.toml")),
    );
    for file in [
        "state/tool",
        "login-secret",
        "access-key",
        "host-pins",
        "ACCESS-KEY",
        "service.toml",
    ] {
        assert!(protected.contains(temp.path().join(file).to_str().unwrap()));
    }
    assert!(!protected.contains(temp.path().join("states").to_str().unwrap()));
}

#[tokio::test]
async fn restart_interrupts_active_records_and_never_reconnects_for_history() {
    let temp = tempdir().unwrap();
    let dir = temp.path().join("state");
    let manager = Transfers::new(config(), &dir, None).unwrap();
    let mut previous = record(request(&temp.path().join("out")));
    previous.progress.status = Status::Running;
    previous.progress.bytes = 12;
    previous.progress.speed = 20;
    let id = previous.id.clone();
    Job::new(manager.0.dir.clone(), previous)
        .save()
        .await
        .unwrap();
    drop(manager);
    let mut passive = config();
    Arc::make_mut(&mut passive).permissions.transfer = false;
    let restored = Transfers::new(passive, &dir, None).unwrap();
    let state = restored
        .manage(Request {
            action: TransferAction::Get,
            id: Some(id),
        })
        .await
        .unwrap();
    assert_eq!(state["status"], "interrupted");
    assert_eq!(state["bytes"], 12);
    assert_eq!(state["speed"], 0);
    assert_eq!((restored.active(), restored.connected()), (0, 0));
    assert_eq!(
        restored
            .manage(Request {
                action: TransferAction::List,
                id: None
            })
            .await
            .unwrap()[0],
        state
    );
    assert!(
        restored
            .manage(Request {
                action: TransferAction::Resume,
                id: state["id"].as_str().map(String::from)
            })
            .await
            .is_err()
    );
    restored.shutdown().await;
    assert!(
        restored
            .start(request(&temp.path().join("second")))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn cancellation_and_shutdown_are_terminal_before_returning() {
    for shutdown in [false, true] {
        let temp = tempdir().unwrap();
        let dir = temp.path().join("state");
        let manager = Transfers::new(config(), &dir, None).unwrap();
        let job = Job::new(
            manager.0.dir.clone(),
            record(request(&temp.path().join("out"))),
        );
        manager
            .0
            .registry
            .lock()
            .unwrap()
            .jobs
            .insert(job.id.clone(), job.clone());
        let filters = policy::Filters::new(&job.input).unwrap();
        let cancel = async {
            if shutdown {
                manager.shutdown().await;
            } else {
                manager
                    .manage(Request {
                        action: TransferAction::Cancel,
                        id: Some(job.id.clone()),
                    })
                    .await
                    .unwrap();
            }
        };
        let worker = async {
            // Hold the worker until cancellation, so it cannot open a socket.
            job.cancel.cancelled().await;
            manager
                .0
                .worker(job.clone(), filters, oneshot::channel().0)
                .await;
        };
        tokio::join!(cancel, worker);
        assert_eq!(manager.active(), 0);
        let restored = Transfers::new(config(), &dir, None).unwrap();
        assert_eq!(
            restored.list()[0]["status"],
            if shutdown { "interrupted" } else { "cancelled" }
        );
    }
}

#[test]
fn reservations_allow_independent_destinations_but_exclude_concurrent_writers() {
    let temp = tempdir().unwrap();
    let manager = Transfers::new(config(), &temp.path().join("state"), None).unwrap();
    let first = Job::new(
        manager.0.dir.clone(),
        record(request(&temp.path().join("out"))),
    );
    let second = Job::new(
        manager.0.dir.clone(),
        record(request(&temp.path().join("more"))),
    );
    manager
        .0
        .registry
        .lock()
        .unwrap()
        .jobs
        .insert(first.id.clone(), first.clone());
    let remote = Location::Remote("/lab/report".into());
    let out = Location::Local(temp.path().join("out"));
    manager
        .0
        .reserve(&first, remote.clone(), out.clone())
        .unwrap();
    assert!(
        manager
            .0
            .reserve(&second, remote.clone(), out.join("file"))
            .is_err()
    );
    manager
        .0
        .reserve(&second, remote, Location::Local(temp.path().join("more")))
        .unwrap();
}

#[test]
fn rsync_progress_only_counts_byte_reports() {
    assert_eq!(
        rsync::progress_bytes(b"  20,100  21% 1.2MB/s 0:00:12"),
        Some(20100)
    );
    assert_eq!(
        rsync::progress_bytes(b"  4194304B 100% 10MB/s"),
        Some(4194304)
    );
    assert_eq!(rsync::progress_bytes(b"  1024 report.csv"), None);
}

// A read-only SFTP endpoint serving one isolated file over an in-process stream.
struct Fixture(PathBuf);
impl server::Handler for Fixture {
    type Error = StatusCode;
    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }
    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, StatusCode> {
        assert_eq!(path, ".");
        Ok(Name {
            id,
            files: vec![File::dummy("/lab")],
        })
    }
    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
        let path = match path.as_str() {
            "/lab" => self.0.clone(),
            "/lab/note.txt" => self.0.join("note.txt"),
            _ => return Err(StatusCode::NoSuchFile),
        };
        let metadata = tokio::fs::symlink_metadata(path)
            .await
            .map_err(|_| StatusCode::NoSuchFile)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&metadata),
        })
    }
    async fn fstat(&mut self, id: u32, _: SftpHandle) -> Result<Attrs, StatusCode> {
        self.lstat(id, "/lab/note.txt".into()).await
    }
    async fn open(
        &mut self,
        id: u32,
        path: String,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        if path != "/lab/note.txt" || flags.bits() != OpenFlags::READ.bits() {
            return Err(StatusCode::PermissionDenied);
        }
        Ok(Handle {
            id,
            handle: path.into(),
        })
    }
    async fn read(
        &mut self,
        id: u32,
        _: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, StatusCode> {
        let content = tokio::fs::read(self.0.join("note.txt"))
            .await
            .map_err(|_| StatusCode::Failure)?;
        let offset = offset as usize;
        if offset >= content.len() {
            return Err(StatusCode::Eof);
        }
        Ok(Data {
            id,
            data: content[offset..content.len().min(offset + len as usize)].to_vec(),
        })
    }
    async fn close(&mut self, id: u32, _: SftpHandle) -> Result<Reply, StatusCode> {
        Ok(Reply {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }
}

#[test]
fn staging_files_cannot_be_previewed_edited_or_transferred() {
    for name in [
        ".xhpc-tx_edit_37.part",
        ".xhpc-tx_92.rsync/notes.txt",
        ".xhpc-0123456789abcdef0123456789abcdef.part",
    ] {
        let path = format!("~/src/{name}");
        assert!(!preview_allowed(&path));
        assert!(!edit_allowed(&path));
        let mut input = request(&std::env::temp_dir().join("out"));
        let filters = policy::Filters::new(&input).unwrap();
        assert!(!filters.allowed(name, &input.local, &path, false, false));
        input.remote = path;
        assert!(policy::Filters::new(&input).is_err());
    }
}

#[test]
fn editable_paths_must_pass_preview_and_upload_restrictions() {
    assert!(edit_allowed("~/FYP/main/scripts/作业 1.sh"));
    assert!(edit_allowed("/scratch/project/a.py"));
    for path in [
        "relative",
        "~/../etc/hosts",
        "~/./file",
        "~/notes/",
        "~/x\\name",
        "~/x\nname",
        "~/.env",
        "~/.ssh/config",
        "~/id_rsa",
        "~/FYP/main/.bark.conf",
        "~/FYP/main/outputs/out.txt",
        "~/FYP/main/src/.cache/cache.txt",
    ] {
        assert!(!edit_allowed(path), "{path:?}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn edit_opens_full_file_and_detects_same_size_changes_and_binary_tails() {
    use crate::api::Edit;
    let root = tempdir().unwrap();
    let file = root.path().join("note.txt");
    let manager = Transfers::new(config(), &root.path().join("state"), None).unwrap();
    let (client, server) = tokio::io::duplex(8192);
    server::run(server, Fixture(root.path().into())).await;
    let session = SftpSession::new(client).await.unwrap();
    let open = || async {
        let id = Uuid::new_v4();
        manager
            .0
            .registry
            .lock()
            .unwrap()
            .edits
            .insert(id, edit::Active::default());
        let result = manager
            .0
            .edit_file(
                id,
                &session,
                Edit::Open {
                    path: "~/note.txt".into(),
                },
            )
            .await;
        manager.0.registry.lock().unwrap().edits.remove(&id);
        result
    };
    let mut text = "a".repeat(65536);
    text.push_str("原文\r\n");
    fs::write(&file, &text).unwrap();
    let doc = open().await.unwrap();
    assert_eq!(doc["path"], "/lab/note.txt");
    assert_eq!(doc["text"], text);
    fs::write(&file, text.replace("原文", "更新")).unwrap();
    assert_ne!(doc["version"], open().await.unwrap()["version"]);
    text.push('\0');
    fs::write(&file, &text).unwrap();
    assert!(open().await.unwrap_err().contains("UTF-8"));
    fs::write(&file, [0xff]).unwrap();
    assert!(open().await.unwrap_err().contains("UTF-8"));
    fs::File::create(&file)
        .unwrap()
        .set_len(EDIT_LIMIT + 1)
        .unwrap();
    assert_eq!(open().await.unwrap_err(), EDIT_TOO_LARGE);
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink("other", &file).unwrap();
    assert!(open().await.unwrap_err().contains("regular file"));
}

#[tokio::test]
async fn single_file_download_accepts_sources_over_32_mib() {
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let manager = Transfers::new(config(), &root.join("state"), None).unwrap();
    let (client, server) = tokio::io::duplex(8192);
    server::run(server, Fixture(root.clone())).await;
    let session = SftpSession::new(client).await.unwrap();
    let size = 32 * 1024 * 1024 + 1;
    fs::File::create(root.join("note.txt"))
        .unwrap()
        .set_len(size)
        .unwrap();
    let output = root.join("chosen");
    let mut input = request(&output);
    input.single_file = true;
    input.dry_run = true;
    let job = Job::new(manager.0.dir.clone(), record(input));
    manager
        .0
        .prepare(&job, &session, policy::Filters::new(&job.input).unwrap())
        .await
        .unwrap();
    assert_eq!(job.view()["total"], size);
    assert_eq!(job.view()["preview"][0], output.to_str().unwrap());
    session.close().await.unwrap();
}

#[tokio::test]
async fn single_file_download_never_expands_a_directory_or_redirects_the_target() {
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let manager = Transfers::new(config(), &root.join("state"), None).unwrap();
    let (client, server) = tokio::io::duplex(8192);
    server::run(server, Fixture(root.clone())).await;
    let session = SftpSession::new(client).await.unwrap();
    let output = root.join("chosen");
    let source = root.join("note.txt");
    let mut input = request(&output);
    input.single_file = true;
    input.max_file_bytes = Some(6);
    let job = Job::new(manager.0.dir.clone(), record(input));
    let prepare = || {
        manager
            .0
            .prepare(&job, &session, policy::Filters::new(&job.input).unwrap())
    };
    fs::create_dir(&source).unwrap();
    assert!(
        prepare()
            .await
            .err()
            .unwrap()
            .contains("single source file")
    );
    assert!(!output.exists());
    fs::remove_dir(&source).unwrap();
    fs::write(&source, b"sample").unwrap();
    fs::create_dir(&output).unwrap();
    assert!(prepare().await.err().unwrap().contains("local filename"));
    assert!(!output.join("note.txt").exists());
    fs::remove_dir(&output).unwrap();
    fs::write(&output, b"before").unwrap();
    fs::write(&source, b"changed").unwrap();
    assert!(prepare().await.err().unwrap().contains("6-byte limit"));
    assert_eq!(fs::read(&output).unwrap(), b"before");
    fs::write(&source, b"sample").unwrap();
    prepare().await.unwrap();
    assert_eq!(fs::read(&output).unwrap(), b"sample");
    session.close().await.unwrap();
}

#[tokio::test]
async fn preview_and_verified_resume_preserve_unrelated_files_and_reject_mismatches() {
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let manager = Transfers::new(config(), &root.join("state"), None).unwrap();
    fs::write(root.join("note.txt"), b"fictional contents").unwrap();
    let (client, server) = tokio::io::duplex(8192);
    server::run(server, Fixture(root.clone())).await;
    let session = SftpSession::new(client).await.unwrap();
    let results = root.join("results");
    let output = results.join("report.txt");
    #[cfg(unix)]
    {
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        let linked = Job::new(
            manager.0.dir.clone(),
            record(request(&alias.join("report.txt"))),
        );
        let filters = policy::Filters::new(&linked.input).unwrap();
        assert!(manager.0.prepare(&linked, &session, filters).await.is_err());
        assert!(!root.join("report.txt").exists());
    }
    let mut state = record(request(&output));
    state.input.dry_run = true;
    let preview = Job::new(manager.0.dir.clone(), state);
    manager
        .0
        .prepare(
            &preview,
            &session,
            policy::Filters::new(&preview.input).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(preview.view()["preview"][0], output.to_str().unwrap());
    assert!(!results.exists());

    fs::create_dir(&results).unwrap();
    fs::write(results.join("keep"), b"keep").unwrap();
    let mut resumed = record(request(&output));
    resumed.checkpoint.manifest = preview.checkpoint.lock().unwrap().manifest.clone();
    resumed.checkpoint.writing = Some((String::new(), None));
    let job = Job::new(manager.0.dir.clone(), resumed);
    let part = results.join(format!(".xhpc-{}.part", job.id));
    fs::write(&part, b"incorrect").unwrap();
    let filters = || policy::Filters::new(&job.input).unwrap();
    assert!(
        manager
            .0
            .prepare(&job, &session, filters())
            .await
            .err()
            .unwrap()
            .contains("partial bytes")
    );
    assert!(!output.exists());
    assert_eq!(fs::read(&part).unwrap(), b"incorrect");
    fs::write(&part, b"fictional").unwrap();
    manager.0.prepare(&job, &session, filters()).await.unwrap();
    assert_eq!(fs::read(&output).unwrap(), b"fictional contents");
    assert_eq!(fs::read(results.join("keep")).unwrap(), b"keep");
    assert!(!part.exists());
    assert_eq!(job.view()["bytes"], 18);
    fs::write(root.join("note.txt"), b"changed").unwrap();
    assert!(
        manager
            .0
            .prepare(&job, &session, filters())
            .await
            .err()
            .unwrap()
            .contains("source or DTN changed")
    );
    assert_eq!(fs::read(&output).unwrap(), b"fictional contents");
    session.close().await.unwrap();
}

#[tokio::test]
async fn queued_writes_block_edit_aliases_until_cancelled_and_cannot_resume_during_save() {
    let temp = tempdir().unwrap();
    let manager = Transfers::new(config(), &temp.path().join("state"), None).unwrap();
    let _busy = manager.0.slots.acquire_many(4).await.unwrap();
    let mut upload = request(&temp.path().join("src"));
    upload.direction = Direction::Sync;
    let edit = Uuid::new_v4();
    let reserve = |path: &str| {
        let mut registry = manager.0.registry.lock().unwrap();
        registry.edits.insert(edit, edit::Active::default());
        registry.reserve_edit(edit, &Location::Remote(path.into()), "/lab".into())
    };
    for remote in ["~/src/", "./src//note.txt", "/lab/src"] {
        upload.remote = remote.into();
        let queued = manager.start(upload.clone()).await.unwrap();
        let id = queued["id"].as_str().map(str::to_owned);
        assert!(reserve("/lab/src/note.txt").is_err());
        reserve("/lab/src2/note.txt").unwrap();
        manager
            .manage(Request {
                action: TransferAction::Cancel,
                id: id.clone(),
            })
            .await
            .unwrap();
        reserve("/lab/src/note.txt").unwrap();
        assert!(manager.start(upload.clone()).await.is_err());
        assert!(
            manager
                .manage(Request {
                    action: TransferAction::Resume,
                    id
                })
                .await
                .is_err()
        );
        manager.0.registry.lock().unwrap().edits.remove(&edit);
    }
    upload.dry_run = true;
    manager.start(upload).await.unwrap();
    reserve("/lab/src/note.txt").unwrap();
    manager.0.registry.lock().unwrap().edits.remove(&edit);
    manager.shutdown().await;
}

#[tokio::test]
async fn queued_transfer_can_be_cancelled_without_opening_a_connection() {
    let temp = tempdir().unwrap();
    let manager = Transfers::new(config(), &temp.path().join("state"), None).unwrap();
    let _busy = manager.0.slots.acquire_many(4).await.unwrap();
    let job = manager
        .start(request(&temp.path().join("file")))
        .await
        .unwrap();
    assert_eq!(job["status"], "queued");
    let cancel = Request {
        action: TransferAction::Cancel,
        id: Some(job["id"].as_str().unwrap().into()),
    };
    let result = tokio::time::timeout(Duration::from_secs(1), manager.manage(cancel))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["status"], "cancelled");
    assert_eq!(manager.active(), 0);
}

#[tokio::test]
async fn rsync_prepares_missing_parents_only_for_real_transfers() {
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("note.txt"), b"report").unwrap();
    let manager = Transfers::new(config(), &root.join("state"), None).unwrap();
    let (client, server) = tokio::io::duplex(8192);
    server::run(server, Fixture(root.clone())).await;
    let session = SftpSession::new(client).await.unwrap();
    let output = root.join("new/results/report.txt");
    for dry_run in [true, false] {
        let mut input = request(&output);
        input.rsync = true;
        input.dry_run = dry_run;
        let job = Job::new(manager.0.dir.clone(), record(input));
        let filters = policy::Filters::new(&job.input).unwrap();
        let plan = manager.0.prepare(&job, &session, filters).await.unwrap();
        if dry_run {
            assert_eq!(job.view()["preview"][0], output.to_str().unwrap());
            assert!(!root.join("new").exists());
            assert!(plan.is_none());
        } else {
            assert!(output.parent().unwrap().is_dir());
            assert!(!output.exists());
            assert_eq!(plan.unwrap().target, Location::Local(output.clone()));
        }
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn sync_inherits_repository_rules_and_prunes_before_sftp_and_rsync_planning() {
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    let src = repo.join("src");
    for dir in [".git", "src/a", "src/b", "src/generated", "src/nested/.git"] {
        fs::create_dir_all(repo.join(dir)).unwrap();
    }
    fs::write(repo.join(".gitignore"), "# local data\n/src/generated/\n!src/generated/keep.csv\n*.csv\n!public.csv\n!.env\n!.git/\n").unwrap();
    fs::write(
        src.join("a/.gitignore"),
        "!keep.csv\n!excluded.csv\n/public.csv\n",
    )
    .unwrap();
    for name in [
        "a/keep.csv",
        "a/excluded.csv",
        "a/public.csv",
        "b/keep.csv",
        "b/public.csv",
        "generated/keep.csv",
        "nested/.git/public.csv",
        ".env",
        "file.txt",
    ] {
        fs::write(src.join(name), "sample").unwrap();
    }
    let manager = Transfers::new(config(), &root.join("state"), None).unwrap();
    let (client, server) = tokio::io::duplex(8192);
    server::run(server, Fixture(root.clone())).await;
    let session = SftpSession::new(client).await.unwrap();
    let mut input = request(&src);
    input.direction = Direction::Sync;
    input.remote = "~/work".into();
    input.include = vec!["*.csv".into(), ".env".into()];
    input.exclude = vec!["a/excluded.csv".into()];
    input.dry_run = true;
    for rsync in [false, true] {
        input.rsync = rsync;
        let job = Job::new(manager.0.dir.clone(), record(input.clone()));
        let filters = || policy::Filters::new(&job.input).unwrap();
        let plan = manager.0.prepare(&job, &session, filters()).await.unwrap();
        assert_eq!(
            job.view()["preview"],
            serde_json::json!(["/lab/work/a/keep.csv", "/lab/work/b/public.csv"])
        );
        if rsync {
            let items: Vec<_> = plan
                .unwrap()
                .files
                .into_iter()
                .map(|item| item.relative)
                .collect();
            assert_eq!(items, ["a/keep.csv", "b/public.csv"]);
        }
    }
    input.rsync = false;
    input.local = src.join("b/keep.csv").to_str().unwrap().into();
    for direction in [Direction::Sync, Direction::Push] {
        input.direction = direction;
        let job = Job::new(manager.0.dir.clone(), record(input.clone()));
        let result = manager
            .0
            .prepare(&job, &session, policy::Filters::new(&job.input).unwrap())
            .await;
        if direction == Direction::Sync {
            assert!(result.err().unwrap().contains("gitignored"));
        } else {
            result.unwrap();
            assert_eq!(job.view()["files"], 1);
        }
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn sync_without_git_fails_on_unreadable_rules_and_rechecks_ignored_files_on_resume() {
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let src = root.join("project");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("data.csv"), "private").unwrap();
    fs::write(src.join(".gitignore"), [0xff]).unwrap();
    let manager = Transfers::new(config(), &root.join("state"), None).unwrap();
    let (client, server) = tokio::io::duplex(8192);
    server::run(server, Fixture(root.clone())).await;
    let session = SftpSession::new(client).await.unwrap();
    let mut input = request(&src);
    input.direction = Direction::Sync;
    input.include = vec!["*.csv".into()];
    input.dry_run = true;
    let job = Job::new(manager.0.dir.clone(), record(input));
    let prepare = || {
        manager
            .0
            .prepare(&job, &session, policy::Filters::new(&job.input).unwrap())
    };
    assert!(prepare().await.err().unwrap().contains(".gitignore"));
    fs::write(src.join(".gitignore"), "*.csv\n").unwrap();
    prepare().await.unwrap();
    assert_eq!(job.view()["files"], 0);
    fs::write(src.join(".gitignore"), "!data.csv\n").unwrap();
    assert!(
        prepare()
            .await
            .err()
            .unwrap()
            .contains("source or DTN changed")
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn sftp_and_rsync_plan_only_selected_safe_files() {
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let project = root.join("FYP");
    let source = project.join("src");
    fs::create_dir_all(source.join("outputs")).unwrap();
    for file in [
        source.join("ok.csv"),
        source.join(".env"),
        source.join("credentials.csv"),
        source.join("outputs").join("run.csv"),
        source.join("weights.bin"),
        project.join("misc.csv"),
    ] {
        fs::write(file, b"sample").unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(source.join(".env"), source.join("alias.csv")).unwrap();
    let mut config = config();
    Arc::make_mut(&mut config).auth.env_file = Some(source.join("credentials.csv"));
    let manager = Transfers::new(config, &root.join("state"), None).unwrap();
    let (client, server) = tokio::io::duplex(8192);
    server::run(server, Fixture(root.clone())).await;
    let session = SftpSession::new(client).await.unwrap();
    for rsync in [false, true] {
        let mut input = request(&project);
        input.remote = "~/FYP".into();
        input.direction = Direction::Push;
        input.include = vec!["*.csv".into()];
        input.dry_run = true;
        input.rsync = rsync;
        let job = Job::new(manager.0.dir.clone(), record(input));
        let filters = policy::Filters::new(&job.input).unwrap();
        let plan = manager.0.prepare(&job, &session, filters).await.unwrap();
        assert_eq!(
            job.view()["preview"],
            serde_json::json!(["/lab/FYP/src/ok.csv"])
        );
        if rsync {
            let plan = plan.unwrap();
            assert_eq!(
                plan.files
                    .into_iter()
                    .map(|item| item.relative)
                    .collect::<Vec<_>>(),
                ["src/ok.csv"]
            );
        }
    }
    session.close().await.unwrap();
}
