//! Each session owns one SSH channel and one login lease. Nothing in a session
//! can acquire a replacement channel, even if the shared login reconnects.
mod native;
#[cfg(unix)]
mod openssh;
mod screen;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{Login, Plan, Pty, api::*, plan::quote};
use screen::Screen;

const TERM: &str = "xterm-256color";
const MAX_PAGE: usize = 256 * 1024;
const RETAIN_FINISHED: usize = 16;

pub struct Terminals {
    login: Arc<Login>,
    sessions: Mutex<Option<Vec<Arc<Session>>>>,
}

struct Session {
    id: String,
    state: watch::Receiver<Screen>,
    input: mpsc::Sender<Input>,
    stop: CancellationToken,
}

#[derive(Clone, Copy)]
struct Size {
    cols: u16,
    rows: u16,
}

impl Size {
    fn new(cols: u16, rows: u16) -> Result<Self, String> {
        if cols == 0 || rows == 0 {
            return Err("terminal dimensions must be positive".into());
        }
        Ok(Self { cols, rows })
    }
}

struct Input {
    data: Vec<u8>,
    resize: Option<Size>,
    done: oneshot::Sender<()>,
}

enum End {
    Exit(u32),
    Closed,
    Failed(String),
    Disconnected(String),
}

impl Terminals {
    pub fn new(login: Arc<Login>) -> Self {
        Self {
            login,
            sessions: Mutex::new(Some(Vec::new())),
        }
    }

    pub async fn open(&self, request: ShellOpen) -> Result<Value, String> {
        let config = self.login.config();
        let plan = Plan::shell(
            config,
            request.cwd.as_deref(),
            request.profile.as_deref(),
            request.resources.as_ref(),
        )?;
        plan.authorize(&config.permissions)?;
        let size = Size::new(request.cols.unwrap_or(80), request.rows.unwrap_or(24))?;
        let allocated = request.profile.is_some() || request.resources.is_some();
        let nonce = Uuid::new_v4().simple().to_string();
        let command = shell_command(&plan, &nonce, allocated)?;
        let screen = Screen::new(request.profile, allocated, &nonce);
        let (session, updates, input) = Session::new(screen);
        let initial = session.state.borrow().page(&session.id, 0, MAX_PAGE)?;

        let mut registry = self.sessions.lock().unwrap();
        let sessions = registry
            .as_mut()
            .ok_or("terminal service is shutting down")?;
        // Keep final pages available for a reader that lost the race with exit.
        let mut finished = sessions
            .iter()
            .filter(|s| !s.state.borrow().active())
            .count();
        if finished > RETAIN_FINISHED {
            sessions.retain(|s| {
                if finished > RETAIN_FINISHED && !s.state.borrow().active() {
                    finished -= 1;
                    return false;
                }
                true
            });
        }
        let stop = session.stop.clone();
        sessions.push(Arc::new(session));
        let login = Arc::clone(&self.login);
        tokio::spawn(async move {
            let end = run(&login, command, size, &updates, input, stop).await;
            updates.send_modify(|state| state.finish(end));
        });
        Ok(initial)
    }

    fn session(&self, id: &str) -> Result<Arc<Session>, String> {
        self.sessions
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|sessions| sessions.iter().find(|s| s.id == id).cloned())
            .ok_or_else(|| "unknown terminal session".into())
    }

    pub async fn read(&self, request: ShellRead) -> Result<Value, String> {
        self.session(&request.id)?.read(request).await
    }

    pub async fn write(&self, request: ShellWrite) -> Result<Value, String> {
        self.session(&request.id)?.write(request).await
    }

    pub async fn close(&self, request: ById) -> Result<Value, String> {
        let session = self.session(&request.id)?;
        session.stop.cancel();
        session.join().await?;
        Ok(session.metadata())
    }

    pub fn list(&self) -> Value {
        let registry = self.sessions.lock().unwrap();
        Value::Array(registry.iter().flatten().map(|s| s.metadata()).collect())
    }

    pub async fn shutdown(&self) {
        let sessions = self.sessions.lock().unwrap().take().unwrap_or_default();
        for session in &sessions {
            session.stop.cancel();
        }
        for session in sessions {
            let _ = session.join().await;
        }
    }
}

impl Session {
    fn new(screen: Screen) -> (Self, watch::Sender<Screen>, mpsc::Receiver<Input>) {
        let (updates, state) = watch::channel(screen);
        let (input, receiver) = mpsc::channel(8);
        let session = Self {
            id: Uuid::new_v4().to_string(),
            state,
            input,
            stop: CancellationToken::new(),
        };
        (session, updates, receiver)
    }

    fn metadata(&self) -> Value {
        self.state.borrow().metadata(&self.id)
    }

    async fn join(&self) -> Result<(), String> {
        self.state
            .clone()
            .wait_for(|state| !state.active())
            .await
            .map(|_| ())
            .map_err(|_| "terminal worker stopped unexpectedly".to_owned())
    }

    async fn read(&self, request: ShellRead) -> Result<Value, String> {
        let cursor = request.cursor.unwrap_or_default();
        let limit = request.limit.unwrap_or(64 * 1024).min(MAX_PAGE);
        if limit == 0 {
            return Err("terminal read limit must be positive".into());
        }
        let wait = request.wait_ms.unwrap_or_default().min(30_000);
        let mut state = self.state.clone();
        // Subscribe before checking the cursor so even a marker with no text
        // wakes every pending reader, without a lost notification.
        let caught_up = state.borrow_and_update().caught_up(cursor);
        if wait != 0
            && caught_up
            && let Ok(Err(_)) =
                tokio::time::timeout(Duration::from_millis(wait), state.changed()).await
        {
            return Err("terminal worker stopped unexpectedly".into());
        }
        state.borrow().page(&self.id, cursor, limit)
    }

    async fn write(&self, request: ShellWrite) -> Result<Value, String> {
        if self.stop.is_cancelled() || !self.state.borrow().ready() {
            return Err("terminal is not ready for input".into());
        }
        let resize = match (request.cols, request.rows) {
            (None, None) => None,
            (Some(cols), Some(rows)) => Some(Size::new(cols, rows)?),
            _ => return Err("resizing requires both cols and rows".into()),
        };
        let mut data = request.text.unwrap_or_default().into_bytes();
        if request.ctrl_c {
            data.push(3);
        }
        if data.is_empty() && resize.is_none() {
            return Err("expected terminal text, Ctrl-C or new dimensions".into());
        }
        if data.len() > MAX_PAGE {
            return Err(format!("terminal input exceeds {MAX_PAGE} bytes"));
        }
        let (done, receipt) = oneshot::channel();
        self.input
            .try_send(Input { data, resize, done })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => "terminal input queue is full",
                mpsc::error::TrySendError::Closed(_) => "terminal has closed",
            })?;
        receipt
            .await
            .map_err(|_| "terminal closed without confirming input")?;
        Ok(self.metadata())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn run(
    login: &Login,
    command: String,
    size: Size,
    updates: &watch::Sender<Screen>,
    input: mpsc::Receiver<Input>,
    stop: CancellationToken,
) -> End {
    let (pty, _lease) = tokio::select! {
        biased;
        _ = stop.cancelled() => return End::Closed,
        result = login.pty() => match result {
            Ok(pair) => pair,
            Err(error) => return End::Failed(error),
        },
    };
    match pty {
        Pty::Native(channel) => native::run(channel, command, size, updates, input, stop).await,
        #[cfg(unix)]
        Pty::OpenSsh(ssh) => openssh::run(ssh, command, size, updates, input, stop).await,
    }
}

fn shell_command(plan: &Plan, nonce: &str, allocated: bool) -> Result<String, String> {
    // Keep the authorized cwd, exec and srun args intact. The startup script
    // travels as a quoted argument *after* --pty, never over terminal input.
    let prefix = plan
        .preview()
        .strip_suffix(" bash -il")
        .ok_or("invalid shell plan")?;
    const PROFILES: &str = r#"if [[ -r /etc/profile ]]; then . /etc/profile; fi
if [[ -r ~/.bash_profile ]]; then . ~/.bash_profile
elif [[ -r ~/.bash_login ]]; then . ~/.bash_login
elif [[ -r ~/.profile ]]; then . ~/.profile; fi"#;
    Ok(interactive_bash(prefix, nonce, allocated, PROFILES))
}

fn interactive_bash(prefix: &str, nonce: &str, allocated: bool, profiles: &str) -> String {
    // Login Bash can close inherited descriptors and ignores --rcfile. Run
    // setup once, in the interactive shell itself, before accepting input.
    // Unset our hook first so profiles can install their own prompt hooks.
    let mut startup = String::from("PROMPT_COMMAND=unset PROMPT_COMMAND\n");
    startup.push_str(profiles);
    startup.push_str(
        r#"
[[ -t 0 && -t 1 ]] || { echo 'SSH did not allocate a terminal' >&2; exit 1; }
"#,
    );
    if allocated {
        startup.push_str(r#"[[ ${SLURM_JOB_ID-} =~ ^[1-9][0-9]*$ ]] || { echo 'Missing Slurm allocation ID' >&2; exit 1; }
"#);
    }
    let job = if allocated { "\"$SLURM_JOB_ID\"" } else { "''" };
    startup.push_str(&format!(
        r#"builtin printf '\036%s:%s\037' '{nonce}' {job}"#
    ));
    format!(
        "{prefix} env {} bash --noprofile --norc -il",
        quote(&startup)
    )
}
