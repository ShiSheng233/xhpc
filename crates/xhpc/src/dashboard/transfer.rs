use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use tokio::sync::oneshot;
use xhpc_client::api::{Direction, FileAction, Files, Request, Transfer};

use super::{Dashboard, WEB_FILE_LIMIT, authorized};
use crate::service::TransferPrompt;

// The browser names only the remote side. The tray owns both local paths.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Intent {
    Upload {
        directory: String,
        chinese: bool,
    },
    Download {
        directory: String,
        name: String,
        chinese: bool,
    },
}

fn safe_text(path: &str) -> bool {
    !path.chars().any(|c| {
        c.is_control()
            || matches!(c, '\\' | '\u{fffd}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

pub(super) fn valid_directory(path: &str) -> bool {
    (path.starts_with('/') || path == "~" || path.starts_with("~/"))
        && !path.split('/').any(|part| matches!(part, "." | ".."))
        && safe_text(path)
}

fn valid_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.contains('/')
        && safe_text(name)
        && !(cfg!(windows) && name.contains(':'))
}

pub(super) async fn start(
    State(app): State<Arc<Dashboard>>,
    headers: HeaderMap,
    Json(intent): Json<Intent>,
) -> Response {
    if !authorized(&app, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (Some(host), Some(picker)) = (app.service.transfer_host(), app.service.picker.get()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let (mut directory, save_as, chinese) = match intent {
        Intent::Upload { directory, chinese } => (directory, None, chinese),
        Intent::Download {
            directory,
            name,
            chinese,
        } => (directory, Some(name), chinese),
    };
    if !valid_directory(&directory) || save_as.as_deref().is_some_and(|name| !valid_name(name)) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(_guard) = app.picking.try_lock() else {
        return StatusCode::CONFLICT.into_response();
    };
    let download = save_as.is_some();
    directory.truncate(directory.trim_end_matches('/').len());
    directory.push('/');
    if let Some(name) = &save_as {
        directory.push_str(name);
        let stat = Request::Files(Files {
            action: FileAction::Stat,
            path: directory.clone(),
            offset: None,
            limit: None,
        });
        match app.service.call(stat).await {
            Ok(meta) if meta["type"] != "file" => return StatusCode::BAD_REQUEST.into_response(),
            Ok(meta)
                if meta["size"]
                    .as_u64()
                    .is_none_or(|size| size > WEB_FILE_LIMIT) =>
            {
                return StatusCode::PAYLOAD_TOO_LARGE.into_response();
            }
            Ok(_) => {}
            Err(message) => return (StatusCode::BAD_GATEWAY, message).into_response(),
        }
    }
    let remote = directory;
    let (reply, selection) = oneshot::channel();
    if picker
        .try_send(TransferPrompt {
            remote: format!("{host}:{remote}"),
            save_as,
            chinese,
            reply,
        })
        .is_err()
    {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let file = tokio::select! {
        _ = app.cancel.cancelled() => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        result = selection => match result {
            Ok(Some(path)) => path,
            Ok(None) => return StatusCode::NO_CONTENT.into_response(),
            Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        },
    };
    let regular = match file.symlink_metadata() {
        Ok(meta) => meta.is_file(),
        Err(err) => download && err.kind() == std::io::ErrorKind::NotFound,
    };
    if !file.is_absolute() || !regular {
        return (StatusCode::BAD_REQUEST, "Expected a regular local file").into_response();
    }
    let Ok(local) = file.into_os_string().into_string() else {
        return (StatusCode::BAD_REQUEST, "Expected a UTF-8 filename").into_response();
    };
    let transfer = Transfer {
        direction: if download {
            Direction::Pull
        } else {
            Direction::Push
        },
        single_file: true,
        max_file_bytes: download.then_some(WEB_FILE_LIMIT),
        local,
        remote,
        include: Vec::new(),
        exclude: Vec::new(),
        dry_run: false,
        verify: download,
        rsync: false,
    };
    match app.service.call(Request::Transfer(transfer)).await {
        Ok(job) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({"id":job["id"]})),
        )
            .into_response(),
        Err(message) => (StatusCode::BAD_GATEWAY, message).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_intents_cannot_supply_local_paths_or_disguise_remote_paths() {
        for action in ["upload", "download"] {
            let mut input =
                serde_json::json!({"action":action,"directory":"~/lab", "chinese":true});
            if action == "download" {
                input["name"] = "sample.csv".into();
            }
            assert!(serde_json::from_value::<Intent>(input.clone()).is_ok());
            for field in ["local", "direction", "content", "rsync", "save_as"] {
                let mut invalid = input.clone();
                invalid[field] = "sample".into();
                assert!(serde_json::from_value::<Intent>(invalid).is_err());
            }
        }
        assert!(valid_name("报表 1.csv"));
        for name in ["", ".", "..", "a/b", "a\\b", "a\n.txt", "\u{202e}txt"] {
            assert!(!valid_name(name));
        }
        for path in [
            "",
            "relative",
            "~other",
            "~/../secret",
            "/tmp/\nfoo",
            "~/\u{202e}text",
        ] {
            assert!(!valid_directory(path));
        }
        assert!(valid_directory("~/数据 set"));
        assert!(valid_directory("/scratch/demo"));
    }
}
