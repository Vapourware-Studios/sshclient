//! `local:*`: a shell on this machine in a pseudo-terminal. The Rust side
//! of src/main/localTerm.js and shell.js.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, State};

use crate::ssh_events::session_payload;

/// Where a terminal's events go: the window in the app, a list in tests.
pub type Sink = Arc<dyn Fn(&str, Value) + Send + Sync>;
use crate::state::{AppState, error_reply};
use crate::term_buffer::TermBuffer;

const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;
const READ_CHUNK: usize = 16 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalConfig {
    shell: Option<String>,
    cwd: Option<PathBuf>,
    cols: Option<u16>,
    rows: Option<u16>,
}

struct LocalSession {
    shell: String,
    writer: Mutex<Box<dyn Write + Send>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    buffer: Mutex<TermBuffer>,
    disconnecting: AtomicBool,
}

#[derive(Default, Clone)]
pub struct LocalTerms {
    sessions: Arc<Mutex<HashMap<String, Arc<LocalSession>>>>,
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// The user's login shell, or the first usable fallback.
pub fn default_shell() -> Result<String, String> {
    if cfg!(windows) {
        return Ok(std::env::var("COMSPEC").unwrap_or_else(|_| "powershell.exe".into()));
    }
    let fallback = if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else {
        "/bin/bash"
    };
    let candidates = [
        std::env::var("SHELL").ok(),
        Some(fallback.into()),
        Some("/bin/sh".into()),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|candidate| !candidate.is_empty() && is_executable(Path::new(candidate)))
        .ok_or_else(|| {
            "No usable login shell found. Choose a shell in the connection settings.".into()
        })
}

impl LocalTerms {
    fn get(&self, id: &str) -> Option<Arc<LocalSession>> {
        lock(&self.sessions).get(id).cloned()
    }

    pub fn connect(&self, sink: Sink, config: LocalConfig) -> Result<String, String> {
        let shell = match config.shell.filter(|s| !s.trim().is_empty()) {
            Some(shell) => shell,
            None => default_shell()?,
        };
        let cwd = config
            .cwd
            .filter(|dir| !dir.as_os_str().is_empty())
            .or_else(std::env::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));
        let size = PtySize {
            rows: config.rows.filter(|r| *r > 0).unwrap_or(DEFAULT_ROWS),
            cols: config.cols.filter(|c| *c > 0).unwrap_or(DEFAULT_COLS),
            pixel_width: 0,
            pixel_height: 0,
        };

        let pair = native_pty_system()
            .openpty(size)
            .map_err(|e| e.to_string())?;
        let mut command = CommandBuilder::new(&shell);
        if !cfg!(windows) {
            command.arg("-l");
        }
        command.cwd(cwd);
        command.env("TERM", "xterm-256color");
        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(|e| e.to_string())?;
        drop(pair.slave);

        let reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        let id = uuid::Uuid::new_v4().to_string();
        let session = Arc::new(LocalSession {
            shell,
            writer: Mutex::new(writer),
            master: Mutex::new(pair.master),
            killer: Mutex::new(child.clone_killer()),
            buffer: Mutex::new(TermBuffer::default()),
            disconnecting: AtomicBool::new(false),
        });
        lock(&self.sessions).insert(id.clone(), session.clone());

        let sessions = self.sessions.clone();
        let session_id = id.clone();
        std::thread::spawn(move || {
            pump_output(&sink, &session_id, &session, reader);
            let exit_code = child.wait().map(|status| status.exit_code()).unwrap_or(1);
            lock(&sessions).remove(&session_id);
            if exit_code != 0 && !session.disconnecting.load(Ordering::Relaxed) {
                let message = format!("Shell exited with code {exit_code}");
                sink(
                    "local:error",
                    session_payload(&session_id, json!({ "message": message })),
                );
            }
            sink(
                "local:closed",
                session_payload(
                    &session_id,
                    json!({ "reason": "closed", "exitCode": exit_code }),
                ),
            );
        });
        Ok(id)
    }

    pub fn write(&self, id: &str, data: &str) {
        if let Some(session) = self.get(id) {
            let mut writer = lock(&session.writer);
            if let Err(err) = writer
                .write_all(data.as_bytes())
                .and_then(|()| writer.flush())
            {
                eprintln!("[local] write failed: {err}");
            }
        }
    }

    pub fn resize(&self, id: &str, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 {
            return;
        }
        if let Some(session) = self.get(id) {
            let size = PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            };
            if let Err(err) = lock(&session.master).resize(size) {
                eprintln!("[local] resize failed: {err}");
            }
        }
    }

    pub fn attach(&self, id: &str) -> Value {
        match self.get(id) {
            Some(session) => {
                let (backlog, last_seq) = lock(&session.buffer).attach();
                json!({ "backlog": backlog, "lastSeq": last_seq, "shell": session.shell })
            }
            None => json!({ "backlog": "", "lastSeq": 0, "shell": null }),
        }
    }

    pub fn disconnect(&self, id: &str) {
        let Some(session) = lock(&self.sessions).remove(id) else {
            return;
        };
        session.disconnecting.store(true, Ordering::Relaxed);
        if let Err(err) = lock(&session.killer).kill() {
            eprintln!("[local] kill failed: {err}");
        }
    }
}

fn pump_output(sink: &Sink, id: &str, session: &LocalSession, mut reader: Box<dyn Read + Send>) {
    let mut chunk = vec![0u8; READ_CHUNK];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => {
                let streamed = lock(&session.buffer).push(&chunk[..read]);
                if let Some((text, seq)) = streamed {
                    sink(
                        "local:data",
                        session_payload(id, json!({ "data": text, "seq": seq })),
                    );
                }
            }
        }
    }
}

#[tauri::command]
pub fn local_connect(
    app: AppHandle,
    state: State<'_, AppState>,
    config: Option<LocalConfig>,
) -> Value {
    let sink = crate::cloud_cmds::share_sink(app, state.share.clone());
    match state.local.connect(sink, config.unwrap_or_default()) {
        Ok(session_id) => json!({ "sessionId": session_id }),
        Err(err) => error_reply(err),
    }
}

#[tauri::command]
pub fn local_write(state: State<'_, AppState>, session_id: String, data: String) {
    state.local.write(&session_id, &data);
}

#[tauri::command]
pub fn local_resize(state: State<'_, AppState>, session_id: String, cols: u16, rows: u16) {
    state
        .share
        .publish_size(&session_id, u32::from(cols), u32::from(rows));
    state.local.resize(&session_id, cols, rows);
}

#[tauri::command]
pub fn local_disconnect(state: State<'_, AppState>, session_id: String) {
    state.local.disconnect(&session_id);
}

#[tauri::command]
pub fn local_attach(state: State<'_, AppState>, session_id: String) -> Value {
    state.local.attach(&session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn default_shell_is_executable() {
        let shell = default_shell().unwrap();
        assert!(is_executable(Path::new(&shell)), "{shell}");
    }

    #[test]
    fn missing_sessions_attach_empty() {
        let terms = LocalTerms::default();
        assert_eq!(
            terms.attach("nope"),
            json!({ "backlog": "", "lastSeq": 0, "shell": null })
        );
        terms.write("nope", "x");
        terms.resize("nope", 80, 24);
        terms.disconnect("nope");
    }
    #[cfg(unix)]
    #[test]
    fn a_real_shell_echoes_and_reports_its_exit_code() {
        use std::sync::mpsc;
        use std::time::Duration;

        let (tx, rx) = mpsc::channel::<(String, Value)>();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |event, payload| {
            let _ = lock(&tx).send((event.to_owned(), payload));
        });
        let terms = LocalTerms::default();
        let id = terms
            .connect(
                sink,
                LocalConfig {
                    shell: Some("/bin/sh".into()),
                    ..LocalConfig::default()
                },
            )
            .unwrap();
        let attached = terms.attach(&id);
        assert_eq!(attached["shell"], json!("/bin/sh"));
        terms.write(&id, "echo marker-$((40+2)); exit 3\n");

        let mut output = String::new();
        let mut events = Vec::new();
        while let Ok((event, payload)) = rx.recv_timeout(Duration::from_secs(10)) {
            if event == "local:data" {
                output.push_str(payload["data"].as_str().unwrap());
            }
            let closed = event == "local:closed";
            events.push((event, payload));
            if closed {
                break;
            }
        }
        assert!(output.contains("marker-42"), "{output:?}");
        let (last, payload) = events.last().unwrap();
        assert_eq!(last, "local:closed");
        assert_eq!(payload["exitCode"], json!(3));
        assert!(
            events
                .iter()
                .any(|(e, p)| e == "local:error"
                    && p["message"] == json!("Shell exited with code 3"))
        );
        assert_eq!(terms.attach(&id)["shell"], Value::Null);
    }

    #[cfg(unix)]
    #[test]
    fn disconnecting_is_not_an_error() {
        use std::sync::mpsc;
        use std::time::Duration;

        let (tx, rx) = mpsc::channel::<String>();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |event, _| {
            let _ = lock(&tx).send(event.to_owned());
        });
        let terms = LocalTerms::default();
        let id = terms
            .connect(
                sink,
                LocalConfig {
                    shell: Some("/bin/sh".into()),
                    ..LocalConfig::default()
                },
            )
            .unwrap();
        terms.disconnect(&id);
        let mut events = Vec::new();
        while let Ok(event) = rx.recv_timeout(Duration::from_secs(10)) {
            let closed = event == "local:closed";
            events.push(event);
            if closed {
                break;
            }
        }
        assert_eq!(events.last().map(String::as_str), Some("local:closed"));
        assert!(!events.iter().any(|e| e == "local:error"), "{events:?}");
    }
}
