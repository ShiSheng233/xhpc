use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{MAX_OUTPUT, Queries, QuerySource, TIMEOUT, check_query};
use crate::{
    Plan,
    api::{FileAction, Files},
};

const READER: &str = include_str!("read.py");
const DEFAULT_READ: usize = 64 * 1024;
const MAX_READ: usize = 1024 * 1024;

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileSort {
    #[default]
    Name,
    Size,
    Mtime,
}

#[derive(Clone, Serialize)]
pub struct DirectoryOptions {
    pub sort: FileSort,
    pub descending: bool,
    pub hidden: bool,
    pub search: Option<String>,
}

pub(super) enum Read<'a> {
    List(Option<&'a DirectoryOptions>),
    Stat,
    File,
    Preview,
    Log {
        id: &'a str,
        stream: &'a str,
        cursor: Option<&'a str>,
        diagnostic: bool,
    },
}

impl Read<'_> {
    fn argv(
        &self,
        path: &str,
        offset: u64,
        limit: Option<usize>,
        max_file_bytes: Option<u64>,
    ) -> Result<Vec<String>, String> {
        if path.is_empty() || path.contains('\0') {
            return Err("expected a non-empty remote path without NUL bytes".into());
        }
        let (action, default, max) = match self {
            Read::List(_) => ("list", 200, 1000),
            Read::Stat => ("stat", 1, 1),
            Read::File => ("read", DEFAULT_READ, MAX_READ),
            Read::Preview => ("preview", DEFAULT_READ, MAX_READ),
            Read::Log {
                diagnostic: true, ..
            } => ("diagnostic", 2048, 2048),
            Read::Log { .. } => ("log", DEFAULT_READ, MAX_READ),
        };
        let limit = limit.unwrap_or(default);
        if !(1..=max).contains(&limit) {
            return Err(format!("{action} limit must be between 1 and {max}"));
        }
        if offset > i64::MAX as u64 - limit as u64 {
            return Err("offset exceeds the remote file range".into());
        }
        // Keep the script out of OpenSSH's size-limited multiplexing request.
        let mut args = Vec::from(["python3", "-I", "-S", "-", action, path].map(String::from));
        args.extend([
            offset.to_string(),
            limit.to_string(),
            max_file_bytes
                .map(|size| size.to_string())
                .unwrap_or_default(),
        ]);
        if let Read::List(Some(options)) = self {
            args.push(serde_json::to_string(options).map_err(|e| e.to_string())?);
        }
        if let Read::Log {
            id, stream, cursor, ..
        } = self
        {
            let cursor = cursor.unwrap_or_default();
            if cursor.len() > 128 || !cursor.bytes().all(|b| b.is_ascii_hexdigit() || b == b'.') {
                return Err("invalid log cursor".into());
            }
            args.extend([format!("{id}:{stream}"), cursor.to_owned()]);
        }
        Ok(args)
    }
}

fn decode(response: &str, is_file: bool) -> Result<Value, String> {
    let mut result: Value =
        serde_json::from_str(response).map_err(|e| format!("invalid file response: {e}"))?;
    // The wire representation is bounded even for binary data or many control
    // characters. Preserve the original bytes of a non-UTF-8 file for callers.
    if let Some(data) = result.as_object_mut().and_then(|obj| obj.remove("data")) {
        let bytes = STANDARD
            .decode(data.as_str().ok_or("missing file data")?)
            .map_err(|e| e.to_string())?;
        result["text"] = match String::from_utf8(bytes) {
            Ok(text) => text.into(),
            Err(e) => {
                if is_file {
                    result["base64"] = data;
                }
                String::from_utf8_lossy(e.as_bytes()).into_owned().into()
            }
        };
    }
    Ok(result)
}

impl Queries {
    pub(super) async fn read_path(
        &self,
        read: Read<'_>,
        path: &str,
        offset: u64,
        limit: Option<usize>,
        max_file_bytes: Option<u64>,
    ) -> Result<Value, String> {
        let plan = Plan::query(&read.argv(path, offset, limit, max_file_bytes)?)?;
        let output = self
            .login
            .run(&plan, Some(READER.as_bytes()), TIMEOUT, MAX_OUTPUT)
            .await?;
        check_query("remote file read", &output)?;
        decode(&output.stdout, matches!(read, Read::File))
    }

    pub async fn files(&self, input: Files, source: QuerySource) -> Result<Value, String> {
        let read = match input.action {
            FileAction::List => Read::List(match &source {
                QuerySource::Client => None,
                QuerySource::Dashboard { directory, .. } => directory.as_ref(),
            }),
            FileAction::Stat => Read::Stat,
            FileAction::Read if matches!(source, QuerySource::Dashboard { .. }) => Read::Preview,
            FileAction::Read => Read::File,
        };
        self.read_path(
            read,
            &input.path,
            input.offset.unwrap_or_default(),
            input.limit,
            None,
        )
        .await
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs,
        io::Write,
        path::Path,
        process::{Command, Stdio},
    };

    fn local(
        read: Read<'_>,
        path: &Path,
        offset: u64,
        limit: Option<usize>,
    ) -> Result<Value, String> {
        local_limited(read, path, offset, limit, None)
    }

    fn local_limited(
        read: Read<'_>,
        path: &Path,
        offset: u64,
        limit: Option<usize>,
        max_file_bytes: Option<u64>,
    ) -> Result<Value, String> {
        let args = read.argv(path.to_str().unwrap(), offset, limit, max_file_bytes)?;
        let mut child = Command::new(&args[0])
            .args(&args[1..])
            .current_dir(path.parent().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(READER.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        if !output.status.success() {
            return Err(String::from_utf8(output.stderr).unwrap());
        }
        decode(
            std::str::from_utf8(&output.stdout).unwrap(),
            matches!(read, Read::File),
        )
    }

    fn log(cursor: Option<&str>) -> Read<'_> {
        Read::Log {
            id: "75_4",
            stream: "stdout",
            cursor,
            diagnostic: false,
        }
    }

    #[test]
    fn large_files_allow_safe_preview_pages_but_keep_web_log_limits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("large.txt");
        let max = 32 * 1024 * 1024;
        let mut file = fs::File::create(&path).unwrap();
        file.write_all("a字b".as_bytes()).unwrap();
        file.set_len(max).unwrap();
        assert_eq!(
            local_limited(log(None), &path, 0, Some(1), Some(max)).unwrap()["text"],
            "a"
        );
        file.set_len(max + 1).unwrap();
        let page = |offset| local(Read::Preview, &path, offset, Some(2)).unwrap();
        assert_eq!(page(0)["text"], "a字");
        assert_eq!(page(2)["text"], "");
        assert_eq!(page(4)["binary"], true);
        let link = path.with_file_name("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(
            local(Read::Preview, &link, 0, None)
                .unwrap_err()
                .contains("symbolic link")
        );
        for read in [
            log(None),
            Read::Log {
                id: "75",
                stream: "stderr",
                cursor: None,
                diagnostic: true,
            },
        ] {
            let value = local_limited(read, &path, 0, Some(1), Some(max)).unwrap();
            assert_eq!(value["too_large"], true);
            assert!(value.get("text").is_none());
        }
        assert_eq!(local(Read::File, &path, 0, Some(1)).unwrap()["text"], "a");
    }

    #[test]
    fn missing_log_can_appear_without_masking_other_read_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pending.log");
        let waiting = local(log(None), &path, 0, None).unwrap();
        assert_eq!(waiting["missing"], true);
        assert!(local(Read::File, &path, 0, None).is_err());
        assert!(local(log(None), dir.path(), 0, None).is_err());
        fs::write(&path, "started").unwrap();
        let chunk = local(log(Some("")), &path, 0, None).unwrap();
        assert_eq!(chunk["text"], "started");
        fs::remove_file(&path).unwrap();
        assert!(local(log(chunk["cursor"].as_str()), &path, 0, None).is_err());
    }

    #[test]
    fn reads_are_bounded_and_paths_remain_literal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("-test '$(id)' data");
        fs::write(&path, b"abc\xffde").unwrap();
        assert_eq!(local(Read::Stat, &path, 0, None).unwrap()["size"], 6);
        let page = local(Read::List(None), dir.path(), 0, Some(1)).unwrap();
        assert_eq!(page["entries"][0]["name"], "-test '$(id)' data");
        let chunk = local(Read::File, &path, 2, Some(2)).unwrap();
        assert_eq!(chunk["base64"], STANDARD.encode(b"c\xff"));
        assert_eq!(chunk["next_offset"], 4);
        assert_eq!(chunk["eof"], false);
        assert!(
            local(Read::File, dir.path(), 0, None)
                .unwrap_err()
                .contains("regular file")
        );
    }

    #[test]
    fn dashboard_orders_the_entire_directory_before_paging() {
        use std::time::{Duration, UNIX_EPOCH};

        let dir = tempfile::tempdir().unwrap();
        for (name, size, modified) in [("z", 4, 2), ("a", 8, 3), ("b", 8, 1)] {
            let file = fs::File::create(dir.path().join(name)).unwrap();
            file.set_len(size).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(modified))
                .unwrap();
        }
        fs::create_dir(dir.path().join("folder")).unwrap();
        let page = |sort, descending, offset| {
            let options = DirectoryOptions {
                sort,
                descending,
                hidden: true,
                search: None,
            };
            local(Read::List(Some(&options)), dir.path(), offset, Some(2)).unwrap()
        };
        for (sort, descending, order) in [
            (FileSort::Name, false, ["a", "b", "z"]),
            (FileSort::Name, true, ["z", "b", "a"]),
            (FileSort::Size, false, ["z", "a", "b"]),
            (FileSort::Size, true, ["b", "a", "z"]),
            (FileSort::Mtime, false, ["b", "z", "a"]),
            (FileSort::Mtime, true, ["a", "z", "b"]),
        ] {
            let first = page(sort, descending, 0);
            assert_eq!(first["entries"][0]["name"], "folder");
            assert_eq!(first["entries"][1]["name"], order[0]);
            assert_eq!(first["eof"], false);
            let last = page(sort, descending, first["next_offset"].as_u64().unwrap());
            assert_eq!(last["entries"][0]["name"], order[1]);
            assert_eq!(last["entries"][1]["name"], order[2]);
            assert_eq!(last["eof"], true);
        }
    }

    #[test]
    fn directory_filters_apply_before_offsets_and_eof() {
        let dir = tempfile::tempdir().unwrap();
        for name in [".sample", "a-SAMPLE", "other", "z-sample"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        let page = |hidden| {
            let options = DirectoryOptions {
                sort: FileSort::Name,
                descending: false,
                hidden,
                search: Some("Sample".into()),
            };
            local(Read::List(Some(&options)), dir.path(), 1, Some(1)).unwrap()
        };
        let visible = page(false);
        assert_eq!(visible["entries"][0]["name"], "z-sample");
        assert_eq!(visible["eof"], true);
        let all = page(true);
        assert_eq!(all["entries"][0]["name"], "a-SAMPLE");
        assert_eq!(all["eof"], false);
    }

    #[test]
    fn cursor_handles_split_unicode_append_replacement_and_truncate_then_regrow() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.log");
        fs::write(&path, "a字b").unwrap();
        let first = local(log(None), &path, 0, Some(2)).unwrap();
        assert_eq!(first["text"], "a");
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"c")
            .unwrap();
        let second = local(log(first["cursor"].as_str()), &path, 0, None).unwrap();
        assert_eq!(second["text"], "字bc");
        assert_eq!(second["reset"], false);
        fs::write(&path, "different and longer").unwrap();
        let third = local(log(second["cursor"].as_str()), &path, 0, None).unwrap();
        assert_eq!(third["reset"], true);
        assert_eq!(third["text"], "different and longer");
        fs::rename(&path, dir.path().join("old")).unwrap();
        fs::write(&path, "different and longer").unwrap();
        let fourth = local(log(third["cursor"].as_str()), &path, 0, None).unwrap();
        assert_eq!(fourth["reset"], true);
        fs::write(&path, "new").unwrap();
        let last = local(log(fourth["cursor"].as_str()), &path, 0, None).unwrap();
        assert_eq!(last["text"], "new");
        assert_eq!(last["reset"], true);
    }

    #[test]
    fn diagnostic_cursor_resumes_after_the_excerpt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample");
        let text = format!("before\nValueError: fictional\n{}", "more\n".repeat(900));
        fs::write(&path, &text).unwrap();
        let snippet = local(
            Read::Log {
                id: "75_4",
                stream: "stdout",
                cursor: None,
                diagnostic: true,
            },
            &path,
            0,
            None,
        )
        .unwrap();
        assert!(
            snippet["text"]
                .as_str()
                .unwrap()
                .contains("ValueError: fictional")
        );
        let rest = local(log(snippet["cursor"].as_str()), &path, 0, None).unwrap();
        assert_eq!(
            format!(
                "{}{}",
                snippet["text"].as_str().unwrap(),
                rest["text"].as_str().unwrap()
            ),
            text
        );
    }
}
