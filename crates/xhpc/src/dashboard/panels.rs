use serde::Deserialize;
use serde_json::Value;
use xhpc_client::api::{
    ById, FileAction, Files, Jobs, Logs, Request, ResourceQuery, TransferAction, Transfers,
};
use xhpc_client::queries::{DirectoryOptions, FileSort, QuerySource};

use crate::service::Service;

// Never deserialize a service Request from the browser. Even the views without
// parameters use struct variants so serde rejects additional fields.
#[derive(Deserialize)]
#[serde(tag = "view", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum View {
    Overview {},
    Cluster {},
    Queue {
        group: Option<String>,
    },
    History {
        group: Option<String>,
    },
    Job {
        id: String,
    },
    Usage {
        id: String,
    },
    Why {
        id: String,
    },
    Logs {
        id: String,
        stream: String,
        cursor: Option<String>,
    },
    Resources {
        kind: String,
        #[serde(default)]
        refresh: bool,
    },
    Files {
        path: String,
        offset: u64,
        #[serde(default)]
        sort: FileSort,
        #[serde(default)]
        descending: bool,
        hidden: Option<bool>,
        search: Option<String>,
    },
    Preview {
        path: String,
        offset: u64,
    },
    Transfers {},
}

fn edit_blocked(data: &Value, permissions: &xhpc_config::Permissions) -> Option<&'static str> {
    use xhpc_client::transfer::{EDIT_LIMIT, edit_allowed};
    if data["binary"] == true {
        Some("binary")
    } else if data["size"].as_u64().is_none_or(|n| n > EDIT_LIMIT) {
        Some("size")
    } else if !data["path"].as_str().is_some_and(edit_allowed) {
        Some("path")
    } else if !permissions.transfer {
        Some("transfer")
    } else if !permissions.can_edit() {
        Some("edit")
    } else {
        None
    }
}

impl View {
    pub(super) async fn load(self, service: &Service) -> Result<Value, String> {
        let history = matches!(self, Self::History { .. });
        let mut directory = None;
        let request = match self {
            Self::Overview {} => {
                let mut status = service.call(Request::Status).await?;
                if let Some(tunnels) = status["tunnels"].as_array_mut() {
                    for tunnel in tunnels {
                        if let Some(fields) = tunnel.as_object_mut() {
                            fields.retain(|name, _| {
                                matches!(
                                    name.as_str(),
                                    "job_id" | "local_address" | "node" | "port"
                                )
                            });
                        }
                    }
                }
                return Ok(status);
            }
            Self::Cluster {} => {
                let config = service.config();
                return Ok(serde_json::json!({
                    "campus": config.campus(),
                    "login_host": config.login.endpoint.host,
                    "transfer_host": config.transfer.host,
                }));
            }
            Self::Queue { group } | Self::History { group } => Request::Jobs(Jobs {
                group,
                history,
                ..Default::default()
            }),
            Self::Job { id } => Request::Jobs(Jobs {
                ids: vec![id],
                details: true,
                ..Default::default()
            }),
            Self::Usage { id } => Request::Usage(ById { id }),
            Self::Why { id } => Request::Why(ById { id }),
            Self::Logs { id, stream, cursor } => {
                if !matches!(stream.as_str(), "stdout" | "stderr") {
                    return Err("Unknown log stream".into());
                }
                Request::Logs(Logs {
                    id,
                    stream: Some(stream),
                    cursor,
                    limit: Some(64 * 1024),
                })
            }
            Self::Resources { kind, refresh } => {
                if !matches!(
                    kind.as_str(),
                    "summary" | "partitions" | "nodes" | "qos" | "accounts" | "quota"
                ) {
                    return Err("Unknown resource category".into());
                }
                Request::Resources(ResourceQuery {
                    kind: Some(kind),
                    refresh,
                    ..Default::default()
                })
            }
            Self::Files {
                path,
                offset,
                sort,
                descending,
                hidden,
                search,
            } => {
                directory = Some(DirectoryOptions {
                    sort,
                    descending,
                    hidden: hidden.unwrap_or(true),
                    search,
                });
                Request::Files(Files {
                    action: FileAction::List,
                    path,
                    offset: Some(offset),
                    limit: Some(100),
                })
            }
            Self::Preview { path, offset } => {
                if !super::valid_directory(&path) || !xhpc_client::transfer::preview_allowed(&path)
                {
                    return Err("Cannot preview a protected or invalid path".into());
                }
                Request::Files(Files {
                    action: FileAction::Read,
                    path,
                    offset: Some(offset),
                    limit: Some(64 * 1024),
                })
            }
            Self::Transfers {} => Request::Transfers(Transfers {
                action: TransferAction::List,
                id: None,
            }),
        };
        let preview = matches!(
            &request,
            Request::Files(Files {
                action: FileAction::Read,
                ..
            })
        );
        #[cfg(native_tray)]
        let files = directory.is_some();
        let mut data = service
            .call_from(
                request,
                QuerySource::Dashboard {
                    log_limit: super::WEB_LOG_LIMIT,
                    directory,
                },
            )
            .await?;
        if preview {
            data["edit_blocked"] = edit_blocked(&data, &service.config().permissions).into();
        }
        #[cfg(native_tray)]
        if files {
            data["transfer_host"] = serde_json::json!(service.transfer_host());
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preview_explains_read_only_files_and_allows_text_at_the_edit_limit() {
        let mut permissions = xhpc_config::Permissions::default();
        let mut file = json!({"path":"/lab/example.py", "size":xhpc_client::transfer::EDIT_LIMIT});
        assert_eq!(edit_blocked(&file, &permissions), Some("transfer"));
        permissions.transfer = true;
        assert_eq!(edit_blocked(&file, &permissions), Some("edit"));
        permissions.edit = true;
        assert_eq!(edit_blocked(&file, &permissions), None);
        file["size"] = (xhpc_client::transfer::EDIT_LIMIT + 1).into();
        assert_eq!(edit_blocked(&file, &permissions), Some("size"));
        file["size"] = 0.into();
        file["path"] = "/lab/FYP/main/outputs/file".into();
        assert_eq!(edit_blocked(&file, &permissions), Some("path"));
        file["binary"] = true.into();
        assert_eq!(edit_blocked(&file, &permissions), Some("binary"));
    }

    #[test]
    fn browser_queries_cannot_assign_a_batch_or_resume_a_transfer() {
        for request in [
            json!({"view":"history", "group":"sample", "assign":true}),
            json!({"view":"queue", "ids":["19"], "assign":true}),
            json!({"view":"transfers", "action":"resume"}),
            json!({"view":"files", "path":"~", "offset":0, "action":"read"}),
            json!({"view":"files", "path":"~", "offset":0, "sort":"mode"}),
            json!({"view":"preview", "path":"~/sample", "offset":0, "sort":"name"}),
            json!({"view":"preview", "path":"~/sample", "offset":0, "max_file_bytes":99999999}),
            json!({"view":"upload", "local":"/sample"}),
            json!({"view":"overview", "command":"exec"}),
        ] {
            assert!(serde_json::from_value::<View>(request).is_err());
        }
    }
}
