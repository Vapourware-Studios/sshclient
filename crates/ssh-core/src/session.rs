//! The session registry and the public entry points. Port of `connect`,
//! `write`, `resize`, `attach` and `disconnect` in `src/main/ssh.js`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use russh::client::{Handle, Msg};
use russh::{ChannelWriteHalf, Disconnect};
use russh_sftp::client::SftpSession;
use serde::Serialize;
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use uuid::Uuid;

use crate::client::{ClientHandler, Link};
use crate::config::{ConnectConfig, Resolved, resolve};
use crate::error::Result;
use crate::events::{KnownHosts, LogLevel, SessionEvents, Stage};
use crate::flags::{AgentSocket, default_agent_socket};
use crate::output::{Bounded, Frame, LineLogger, MAX_HISTORY_CHARS, MAX_RECORDING_CHARS};
use crate::ready_timer::ReadyTimer;

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) struct ShellState {
    pub history: Bounded<String>,
    pub recording: Bounded<Frame>,
    pub seq: u64,
    pub attached: bool,
    pub logger: LineLogger,
    pub exited: bool,
    pub exit_code: Option<u32>,
    pub intentional: bool,
    pub started: Instant,
    pub started_at_ms: u64,
}

impl ShellState {
    fn new() -> Self {
        let started_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or_default();
        Self {
            history: Bounded::new(MAX_HISTORY_CHARS),
            recording: Bounded::new(MAX_RECORDING_CHARS),
            seq: 0,
            attached: false,
            logger: LineLogger::default(),
            exited: false,
            exit_code: None,
            intentional: false,
            started: Instant::now(),
            started_at_ms,
        }
    }
}

pub(crate) struct Session {
    pub id: String,
    pub link: Arc<Link>,
    pub handle: Arc<Handle<ClientHandler>>,
    pub host: String,
    pub username: String,
    pub shell: Option<ChannelWriteHalf<Msg>>,
    pub state: Mutex<ShellState>,
    pub sftp: tokio::sync::Mutex<Option<Arc<SftpSession>>>,
    pub forwards: Mutex<HashMap<String, AbortHandle>>,
    /// Fired by an intentional disconnect.
    pub stop: Notify,
}

impl Session {
    pub fn new(
        link: Arc<Link>,
        handle: Arc<Handle<ClientHandler>>,
        r: &Resolved,
        shell: Option<ChannelWriteHalf<Msg>>,
        sftp: Option<Arc<SftpSession>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            id: link.session_id.clone(),
            link,
            handle,
            host: r.host.clone(),
            username: r.username.clone(),
            shell,
            state: Mutex::new(ShellState::new()),
            sftp: tokio::sync::Mutex::new(sftp),
            forwards: Mutex::new(HashMap::new()),
            stop: Notify::new(),
        })
    }

    pub fn abort_forwards(&self) {
        for (_, task) in lock(&self.forwards).drain() {
            task.abort();
        }
    }
}

pub(crate) type AgentLookup = Arc<dyn Fn() -> Option<AgentSocket> + Send + Sync>;

pub(crate) struct Inner {
    pub events: Arc<dyn SessionEvents>,
    pub known_hosts: Arc<dyn KnownHosts>,
    pub agent_lookup: AgentLookup,
    pub sessions: Mutex<HashMap<String, Arc<Session>>>,
    pub pending: Mutex<HashMap<String, AbortHandle>>,
}

impl Inner {
    pub fn session(&self, id: &str) -> Option<Arc<Session>> {
        lock(&self.sessions).get(id).cloned()
    }
    pub fn log(&self, id: &str, line: &str, level: LogLevel) {
        self.events.log(id, line, level);
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Attach {
    pub backlog: String,
    pub last_seq: u64,
}

/// Owns every live SSH/SFTP session. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct SshManager {
    pub(crate) inner: Arc<Inner>,
}

impl SshManager {
    pub fn new(events: Arc<dyn SessionEvents>, known_hosts: Arc<dyn KnownHosts>) -> Self {
        Self::with_agent_lookup(events, known_hosts, Arc::new(default_agent_socket))
    }

    /// Like [`SshManager::new`], with a custom way to find the local agent.
    pub fn with_agent_lookup(
        events: Arc<dyn SessionEvents>,
        known_hosts: Arc<dyn KnownHosts>,
        agent_lookup: Arc<dyn Fn() -> Option<AgentSocket> + Send + Sync>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                events,
                known_hosts,
                agent_lookup,
                sessions: Mutex::new(HashMap::new()),
                pending: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Validates the request and starts connecting in the background. Returns
    /// the session id at once; progress arrives through [`SessionEvents`].
    /// Must be called from inside a Tokio runtime.
    pub fn connect(&self, config: &ConnectConfig) -> Result<String> {
        let lookup = self.inner.agent_lookup.clone();
        let resolved = resolve(config, move || lookup())?;
        let id = Uuid::new_v4().to_string();
        self.inner.events.progress(&id, Stage::Connecting);
        self.inner.log(
            &id,
            &format!(
                "Connecting to {}:{} as {}",
                resolved.host, resolved.port, resolved.username
            ),
            LogLevel::Info,
        );
        let inner = self.inner.clone();
        let task_id = id.clone();
        // Hold the lock across spawn so the task cannot finish and clear its
        // pending entry before the entry exists.
        let mut pending = lock(&self.inner.pending);
        let task = tokio::spawn(crate::lifecycle::run(inner, task_id, resolved));
        pending.insert(id.clone(), task.abort_handle());
        Ok(id)
    }

    /// Keystrokes to the shell. Unknown sessions are ignored, as before.
    pub async fn write(&self, id: &str, data: &[u8]) {
        let Some(session) = self.inner.session(id) else {
            return;
        };
        if let Some(shell) = &session.shell {
            let _ = shell.data(data).await;
        }
    }

    pub async fn resize(&self, id: &str, cols: u32, rows: u32) {
        let Some(session) = self.inner.session(id) else {
            return;
        };
        if let Some(shell) = &session.shell {
            let _ = shell.window_change(cols, rows, 0, 0).await;
        }
    }

    /// Marks the terminal as shown and returns the scrollback so far.
    pub fn attach(&self, id: &str) -> Attach {
        let Some(session) = self.inner.session(id) else {
            return Attach {
                backlog: String::new(),
                last_seq: 0,
            };
        };
        let mut state = lock(&session.state);
        state.attached = true;
        Attach {
            backlog: state.history.iter().map(String::as_str).collect(),
            last_seq: state.seq,
        }
    }

    pub async fn disconnect(&self, id: &str) {
        let session = lock(&self.inner.sessions).remove(id);
        if let Some(session) = session {
            lock(&session.state).intentional = true;
            session.stop.notify_one();
            let _ = session
                .handle
                .disconnect(Disconnect::ByApplication, "", "en")
                .await;
            return;
        }
        if let Some(task) = lock(&self.inner.pending).remove(id) {
            task.abort();
        }
    }

    pub fn session_count(&self) -> usize {
        lock(&self.inner.sessions).len()
    }
}

/// Builds a link (the state shared with the russh handler) for a new session.
pub(crate) fn new_link(inner: &Inner, id: &str, r: &Resolved) -> Arc<Link> {
    Link::new(
        id.to_string(),
        r.host.clone(),
        r.port,
        inner.known_hosts.clone(),
        inner.events.clone(),
        ReadyTimer::new(r.ready_timeout),
        r.agent().cloned(),
    )
}
