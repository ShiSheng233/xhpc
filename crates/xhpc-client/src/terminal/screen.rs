use std::collections::VecDeque;

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::End;

const HISTORY: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pending,
    Ready,
    Exited,
    Failed,
    Disconnected,
}

pub(super) struct Screen {
    profile: Option<String>,
    allocated: bool,
    status: Status,
    job_id: Option<String>,
    exit_code: Option<u32>,
    error: Option<String>,
    marker: String,
    queue_line: Vec<u8>,
    partial: Vec<u8>,
    // Cursor positions count bytes of decoded UTF-8, excluding the marker.
    history: VecDeque<u8>,
    cursor: u64,
}

pub(super) fn publish(updates: &watch::Sender<Screen>, bytes: &[u8]) {
    updates.send_if_modified(|state| state.output(bytes));
}

impl Screen {
    pub(super) fn new(profile: Option<String>, allocated: bool, nonce: &str) -> Self {
        Self {
            profile,
            allocated,
            status: Status::Pending,
            job_id: None,
            exit_code: None,
            error: None,
            marker: format!("\x1e{nonce}:"),
            queue_line: Vec::new(),
            partial: Vec::new(),
            history: VecDeque::new(),
            cursor: 0,
        }
    }

    pub(super) fn ready(&self) -> bool {
        self.status == Status::Ready
    }

    pub(super) fn active(&self) -> bool {
        matches!(self.status, Status::Pending | Status::Ready)
    }

    pub(super) fn caught_up(&self, cursor: u64) -> bool {
        self.active() && self.cursor == cursor
    }

    pub(super) fn metadata(&self, id: &str) -> Value {
        json!({
            "id": id, "status": self.status, "profile": self.profile,
            "allocated": self.allocated, "job_id": self.job_id,
            "exit_code": self.exit_code, "error": self.error,
        })
    }

    pub(super) fn page(&self, id: &str, cursor: u64, limit: usize) -> Result<Value, String> {
        let oldest = self.cursor - self.history.len() as u64;
        let valid =
            (oldest..=self.cursor).contains(&cursor) && self.boundary((cursor - oldest) as usize);
        let start = if valid { (cursor - oldest) as usize } else { 0 };
        let mut end = (start + limit).min(self.history.len());
        while !self.boundary(end) {
            end -= 1;
        }
        if end == start && start < self.history.len() {
            return Err("terminal read limit is smaller than the next UTF-8 character".into());
        }
        let text = String::from_utf8(self.history.range(start..end).copied().collect())
            .expect("terminal history contains complete UTF-8 characters");
        let mut response = self.metadata(id);
        response["cursor"] = (oldest + end as u64).into();
        response["text"] = Value::String(text);
        response["reset"] = (!valid).into();
        response["truncated"] = (end < self.history.len()).into();
        Ok(response)
    }

    fn boundary(&self, index: usize) -> bool {
        self.history
            .get(index)
            .is_none_or(|byte| byte & 0xc0 != 0x80)
    }

    fn append(&mut self, bytes: &[u8]) {
        self.cursor += bytes.len() as u64;
        let bytes = &bytes[bytes.len().saturating_sub(HISTORY)..];
        let discard = (self.history.len() + bytes.len()).saturating_sub(HISTORY);
        self.history.drain(..discard);
        self.history.extend(bytes);
        while !self.boundary(0) {
            self.history.pop_front();
        }
    }

    // Keep the job number even if the connection dies in the queue. A queue
    // message is never evidence that an interactive shell has started.
    fn track_queue(&mut self, bytes: &[u8]) {
        for part in bytes.split_inclusive(|b| matches!(b, b'\r' | b'\n')) {
            let count = part.len().min(96 - self.queue_line.len());
            self.queue_line.extend_from_slice(&part[..count]);
            if let Some((id, message)) = self
                .queue_line
                .strip_prefix(b"srun: job ")
                .and_then(|line| std::str::from_utf8(line).ok())
                .and_then(|line| line.split_once(' '))
                && valid_job(id.as_bytes())
                && (message.starts_with("queued ") || message.starts_with("has been allocated "))
            {
                self.job_id = Some(id.to_owned());
                return;
            }
            if matches!(part.last(), Some(b'\r' | b'\n')) {
                self.queue_line.clear();
            }
        }
    }

    fn output(&mut self, mut bytes: &[u8]) -> bool {
        let before = (self.cursor, self.status, self.job_id.is_some());
        if self.status == Status::Pending && self.allocated && self.job_id.is_none() {
            self.track_queue(bytes);
        }
        let mut partial = std::mem::take(&mut self.partial);
        // Resolve just the previous packet's suffix, without copying the new
        // packet when it happens to start in the middle of a character.
        while !partial.is_empty()
            && let Some((&first, rest)) = bytes.split_first()
        {
            partial.push(first);
            bytes = rest;
            let used = self.consume(&partial);
            partial.drain(..used);
        }
        if !bytes.is_empty() {
            let used = self.consume(bytes);
            partial.extend_from_slice(&bytes[used..]);
        }
        self.partial = partial;
        before != (self.cursor, self.status, self.job_id.is_some())
    }

    // A partial control frame or UTF-8 sequence stays invisible until it can
    // be resolved. A malformed frame is ordinary terminal output.
    fn consume(&mut self, bytes: &[u8]) -> usize {
        let mut text = bytes;
        if self.status == Status::Pending {
            for (i, &byte) in bytes.iter().enumerate() {
                if byte != 0x1e {
                    continue;
                }
                let candidate = &bytes[i..];
                if self.marker.as_bytes().starts_with(candidate) {
                    text = &bytes[..i];
                    break;
                }
                let Some(rest) = candidate.strip_prefix(self.marker.as_bytes()) else {
                    continue;
                };
                let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
                if digits > 20 {
                    continue;
                }
                if rest.len() == digits {
                    text = &bytes[..i];
                    break;
                }
                let id = &rest[..digits];
                if rest[digits] != 0x1f
                    || (if self.allocated {
                        !valid_job(id)
                    } else {
                        !id.is_empty()
                    })
                {
                    continue;
                }
                self.append(String::from_utf8_lossy(&bytes[..i]).as_bytes());
                self.job_id = self
                    .allocated
                    .then(|| String::from_utf8_lossy(id).into_owned());
                self.status = Status::Ready;
                text = &rest[digits + 1..];
                break;
            }
        }
        let end = if self.ready() {
            bytes.len()
        } else {
            text.len()
        };
        while let Err(error) = std::str::from_utf8(text) {
            self.append(&text[..error.valid_up_to()]);
            text = &text[error.valid_up_to()..];
            let Some(invalid) = error.error_len() else {
                return end - text.len();
            };
            self.append("\u{fffd}".as_bytes());
            text = &text[invalid..];
        }
        self.append(text);
        end
    }

    pub(super) fn finish(&mut self, end: End) {
        let partial = std::mem::take(&mut self.partial);
        self.append(String::from_utf8_lossy(&partial).as_bytes());
        self.status = match end {
            End::Exit(code) => {
                self.exit_code = Some(code);
                if self.ready() {
                    Status::Exited
                } else {
                    self.error = Some(format!(
                        "shell exited before confirming readiness (exit {code})"
                    ));
                    Status::Failed
                }
            }
            End::Closed => Status::Exited,
            End::Failed(error) => {
                self.error = Some(error);
                Status::Failed
            }
            End::Disconnected(error) => {
                self.error = Some(error);
                Status::Disconnected
            }
        };
    }
}

fn valid_job(id: &[u8]) -> bool {
    !id.is_empty() && id.len() <= 20 && id[0] != b'0' && id.iter().all(u8::is_ascii_digit)
}
