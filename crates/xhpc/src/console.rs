//! Interactive shell session against the service: opens a remote PTY, streams
//! output by cursor with bounded long polls and forwards local keystrokes,
//! paste, control keys and resizes.
use std::io::{self, IsTerminal, Write};

use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event, EventStream, KeyCode, KeyEvent,
    KeyEventKind, KeyModifiers,
};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use futures_util::StreamExt;
use xhpc_client::api::{ById, Request, ShellOpen, ShellRead, ShellWrite};

use crate::ipc::Client;

const POLL_MS: u64 = 150;

/// Restores the terminal no matter how the session ends.
struct Cleanup;

impl Cleanup {
    fn enter() -> Result<Self, String> {
        enable_raw_mode().map_err(|e| format!("enable raw mode: {e}"))?;
        let mut out = io::stdout();
        let _ = crossterm::execute!(out, EnableBracketedPaste);
        Ok(Self)
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = crossterm::execute!(out, DisableBracketedPaste);
        let _ = disable_raw_mode();
    }
}

fn get_u64(reply: &serde_json::Value, key: &str) -> Option<u64> {
    reply.get(key).and_then(serde_json::Value::as_u64)
}

fn get_str<'a>(reply: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    reply.get(key).and_then(serde_json::Value::as_str)
}

/// Bytes a key press sends to a PTY, or `None` for keys with no escape.
fn key_bytes(key: &KeyEvent) -> Option<Vec<u8>> {
    let text: &[u8] = match key.code {
        KeyCode::Char(c) => {
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                let lower = c.to_ascii_lowercase();
                if lower.is_ascii_lowercase() {
                    return Some(vec![lower as u8 & 0x1f]);
                }
                return match lower {
                    '[' | '3' => Some(vec![0x1b]),
                    '\\' | '4' => Some(vec![0x1c]),
                    ']' | '5' => Some(vec![0x1d]),
                    '^' | '6' => Some(vec![0x1e]),
                    '_' | '7' | '/' => Some(vec![0x1f]),
                    '2' | '@' | ' ' => Some(vec![0x00]),
                    '8' | '?' => Some(vec![0x7f]),
                    _ => None,
                };
            }
            let mut buf = [0u8; 4];
            return Some(c.encode_utf8(&mut buf).as_bytes().to_vec());
        }
        KeyCode::Enter => b"\r",
        KeyCode::Backspace => b"\x7f",
        KeyCode::Tab => b"\t",
        KeyCode::BackTab => b"\x1b[Z",
        KeyCode::Esc => b"\x1b",
        KeyCode::Up => b"\x1b[A",
        KeyCode::Down => b"\x1b[B",
        KeyCode::Right => b"\x1b[C",
        KeyCode::Left => b"\x1b[D",
        KeyCode::Home => b"\x1b[H",
        KeyCode::End => b"\x1b[F",
        KeyCode::Insert => b"\x1b[2~",
        KeyCode::Delete => b"\x1b[3~",
        KeyCode::PageUp => b"\x1b[5~",
        KeyCode::PageDown => b"\x1b[6~",
        _ => return None,
    };
    Some(text.to_vec())
}

fn is_ctrl_c(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
}

/// Run an interactive shell session; returns the remote exit code.
pub async fn shell(client: &Client, mut input: ShellOpen) -> Result<i32, String> {
    if !io::stdin().is_terminal() {
        return Err("shell requires a terminal on stdin".into());
    }
    if !io::stdout().is_terminal() {
        return Err("shell requires a terminal on stdout".into());
    }
    if let Ok((cols, rows)) = crossterm::terminal::size() {
        if input.cols.is_none() {
            input.cols = Some(cols);
        }
        if input.rows.is_none() {
            input.rows = Some(rows);
        }
    }

    let _cleanup = Cleanup::enter()?;
    let reply = client
        .call(Request::ShellOpen(input))
        .await
        .map_err(|e| format!("open shell: {e}"))?;
    let id = get_str(&reply, "id")
        .ok_or_else(|| "open shell: reply missing session id".to_string())?
        .to_string();

    let result = run_session(client, &id).await;

    // The channel is closed on every exit path, best effort.
    let _ = client.call(Request::ShellClose(ById { id })).await;
    result
}

async fn write_input(client: &Client, id: &str, text: String) -> Result<(), String> {
    client
        .call(Request::ShellWrite(ShellWrite {
            id: id.into(),
            text: Some(text),
            ctrl_c: false,
            cols: None,
            rows: None,
        }))
        .await
        .map(|_| ())
        .map_err(|e| format!("write shell: {e}"))
}

async fn run_session(client: &Client, id: &str) -> Result<i32, String> {
    let mut events = EventStream::new();
    let mut cursor: u64 = 0;
    let mut ready = false;
    let mut out = io::stdout();

    loop {
        let read = Request::ShellRead(ShellRead {
            id: id.into(),
            cursor: Some(cursor),
            limit: None,
            wait_ms: Some(POLL_MS),
        });
        // A dropped read poll is harmless: the server never advances the
        // cursor itself, so a cancelled reply just gets requested again.
        tokio::select! {
            event = events.next() => {
                let Some(event) = event else {
                    return Err("local terminal input ended".into());
                };
                let event = event.map_err(|e| format!("read terminal input: {e}"))?;
                match event {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        if !ready {
                            if is_ctrl_c(&key) {
                                // Cancelling a pending allocation closes the
                                // session; nothing may fall back to the login node.
                                return Ok(130);
                            }
                            // Input before the compute-node shell is ready is
                            // discarded rather than replayed later.
                            continue;
                        }
                        if is_ctrl_c(&key) {
                            client
                                .call(Request::ShellWrite(ShellWrite {
                                    id: id.into(),
                                    text: None,
                                    ctrl_c: true,
                                    cols: None,
                                    rows: None,
                                }))
                                .await
                                .map_err(|e| format!("write shell: {e}"))?;
                            continue;
                        }
                        if let Some(bytes) = key_bytes(&key) {
                            write_input(client, id, String::from_utf8_lossy(&bytes).into_owned()).await?;
                        }
                    }
                    Event::Paste(text) => {
                        if ready && !text.is_empty() {
                            write_input(client, id, text).await?;
                        }
                    }
                    Event::Resize(cols, rows) => {
                        // Resizes are only meaningful once the PTY is ready.
                        if ready {
                            client
                                .call(Request::ShellWrite(ShellWrite {
                                    id: id.into(),
                                    text: None,
                                    ctrl_c: false,
                                    cols: Some(cols),
                                    rows: Some(rows),
                                }))
                                .await
                                .map_err(|e| format!("resize shell: {e}"))?;
                        }
                    }
                    _ => {}
                }
            }
            reply = client.call(read) => {
                let reply = reply.map_err(|e| format!("read shell: {e}"))?;
                let truncated =
                    reply.get("truncated").and_then(serde_json::Value::as_bool) == Some(true);
                if reply.get("reset").and_then(serde_json::Value::as_bool) == Some(true) {
                    // Stale or invalid cursor: adopt the server's cursor and
                    // keep going, marking the discontinuity for the user.
                    let _ = out.write_all(b"\r\n[output lost]\r\n");
                }
                if let Some(text) = get_str(&reply, "text").filter(|s| !s.is_empty()) {
                        out.write_all(text.as_bytes())
                            .and_then(|()| out.flush())
                            .map_err(|e| format!("write terminal: {e}"))?;
                }
                if let Some(next) = get_u64(&reply, "cursor") {
                    cursor = next;
                }
                if let Some(error) = get_str(&reply, "error").filter(|s| !s.is_empty()) {
                        let _ = out.write_all(format!("\r\n[error] {error}\r\n").as_bytes());
                }
                match get_str(&reply, "status").unwrap_or("") {
                    "pending" => {}
                    "ready" => ready = true,
                    "exited" => {
                        if truncated {
                            // More buffered pages remain; drain them before
                            // finishing so no output is dropped.
                            continue;
                        }
                        let code = get_u64(&reply, "exit_code").unwrap_or(0);
                        return Ok(i32::try_from(code).unwrap_or(0));
                    }
                    "failed" => {
                        return Err("remote shell failed".into());
                    }
                    "disconnected" => {
                        return Err("shell disconnected; the session was not recovered".into());
                    }
                    other => return Err(format!("read shell: unknown status {other:?}")),
                }
            }
        }
    }
}
