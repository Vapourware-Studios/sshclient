//! `sftp:*`: browsing and transfers. A transfer starts in the background
//! and reports through `sftp:transfer` events, throttled to ten a second.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use ssh_core::SshManager;
use ssh_core::paths::{assert_safe_sftp_name, join_remote_path, resolve_local_child};
use tauri::{AppHandle, Manager, State, WebviewWindow};

use crate::dialogs;
use crate::ssh_events::emit;
use crate::state::{AppState, empty_reply, error_reply, reply};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone)]
struct TransferMeta {
    session_id: String,
    kind: &'static str,
    name: String,
    dest_session_id: Option<String>,
}

struct Reporter {
    app: AppHandle,
    meta: TransferMeta,
    transfer_id: String,
    last_sent: Mutex<Option<Instant>>,
}

impl Reporter {
    fn send(&self, extra: Value) {
        let mut payload = Map::new();
        payload.insert("sessionId".into(), json!(self.meta.session_id));
        payload.insert("transferId".into(), json!(self.transfer_id));
        payload.insert("kind".into(), json!(self.meta.kind));
        payload.insert("name".into(), json!(self.meta.name));
        if let Some(dest) = &self.meta.dest_session_id {
            payload.insert("destSessionId".into(), json!(dest));
        }
        if let Value::Object(extra) = extra {
            payload.extend(extra);
        }
        emit(&self.app, "sftp:transfer", Value::Object(payload));
    }

    fn step(&self, transferred: u64, total: u64) {
        {
            let mut last = self.last_sent.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if last.is_some_and(|at| now - at < PROGRESS_INTERVAL) && transferred < total {
                return;
            }
            *last = Some(now);
        }
        self.send(json!({ "transferred": transferred, "total": total }));
    }
}

/// Starts `work` in the background and returns its transfer id at once.
fn start_transfer<F, Fut>(app: &AppHandle, meta: TransferMeta, work: F) -> String
where
    F: FnOnce(std::sync::Arc<Reporter>) -> Fut + Send + 'static,
    Fut: Future<Output = ssh_core::Result<()>> + Send + 'static,
{
    let transfer_id = uuid::Uuid::new_v4().to_string();
    let reporter = std::sync::Arc::new(Reporter {
        app: app.clone(),
        meta,
        transfer_id: transfer_id.clone(),
        last_sent: Mutex::new(None),
    });
    reporter.send(json!({ "transferred": 0, "total": 0 }));
    tauri::async_runtime::spawn(async move {
        match work(reporter.clone()).await {
            Ok(()) => {
                reporter.send(json!({ "done": true }));
                if let Some(state) = reporter.app.try_state::<crate::state::AppState>() {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
                        .unwrap_or(0);
                    crate::feedback::prompt(
                        &reporter.app,
                        state.feedback.record_sftp_transfer(now),
                    );
                }
            }
            Err(err) => reporter.send(json!({ "error": err.to_string() })),
        }
    });
    transfer_id
}

fn base_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn upload_one(
    app: &AppHandle,
    ssh: &SshManager,
    session_id: &str,
    remote_dir: &str,
    local: PathBuf,
) -> Result<(), String> {
    let name = base_name(&local);
    let remote = join_remote_path(remote_dir, &name).map_err(|e| e.to_string())?;
    let is_dir = std::fs::metadata(&local).is_ok_and(|m| m.is_dir());
    let ssh = ssh.clone();
    let session = session_id.to_owned();
    let meta = TransferMeta {
        session_id: session_id.to_owned(),
        kind: "upload",
        name,
        dest_session_id: None,
    };
    start_transfer(app, meta, move |reporter| async move {
        let progress = move |done, total| reporter.step(done, total);
        if is_dir {
            ssh.sftp_upload_dir(&session, &local, &remote, progress)
                .await
        } else {
            ssh.sftp_upload(&session, &local, &remote, progress).await
        }
    });
    Ok(())
}

#[tauri::command]
pub async fn sftp_home(state: State<'_, AppState>, session_id: String) -> Result<Value, String> {
    Ok(reply("path", state.ssh.sftp_home(&session_id).await))
}

#[tauri::command]
pub async fn sftp_list(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
) -> Result<Value, String> {
    Ok(reply(
        "entries",
        state.ssh.sftp_list(&session_id, &path).await,
    ))
}

#[tauri::command]
pub async fn sftp_download(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    remote_path: String,
    name: String,
) -> Result<Value, String> {
    let Some(local) = dialogs::save_file(&window, name.clone(), None).await? else {
        return Ok(json!({ "canceled": true }));
    };
    let ssh = state.ssh.clone();
    let session = session_id.clone();
    let meta = TransferMeta {
        session_id,
        kind: "download",
        name,
        dest_session_id: None,
    };
    let transfer_id = start_transfer(&app, meta, move |reporter| async move {
        ssh.sftp_download(&session, &remote_path, &local, move |d, t| {
            reporter.step(d, t)
        })
        .await
    });
    Ok(json!({ "transferId": transfer_id }))
}

#[tauri::command]
pub async fn sftp_upload(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    remote_dir: String,
) -> Result<Value, String> {
    let files = dialogs::pick_files(&window).await?;
    if files.is_empty() {
        return Ok(json!({ "canceled": true }));
    }
    let started = files.len();
    for local in files {
        upload_one(&app, &state.ssh, &session_id, &remote_dir, local)?;
    }
    Ok(json!({ "started": started }))
}

#[tauri::command]
pub async fn sftp_upload_paths(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    remote_dir: String,
    local_paths: Vec<PathBuf>,
) -> Result<Value, String> {
    let started = local_paths.len();
    for local in local_paths {
        upload_one(&app, &state.ssh, &session_id, &remote_dir, local)?;
    }
    Ok(json!({ "started": started }))
}

#[tauri::command]
pub async fn sftp_download_to(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    remote_path: String,
    local_dir: PathBuf,
    name: String,
) -> Result<Value, String> {
    assert_safe_sftp_name(&name).map_err(|e| e.to_string())?;
    let local = resolve_local_child(&local_dir, &name).map_err(|e| e.to_string())?;
    let is_dir = state
        .ssh
        .sftp_is_dir(&session_id, &remote_path)
        .await
        .unwrap_or(false);
    let ssh = state.ssh.clone();
    let session = session_id.clone();
    let meta = TransferMeta {
        session_id,
        kind: "download",
        name,
        dest_session_id: None,
    };
    let transfer_id = start_transfer(&app, meta, move |reporter| async move {
        let progress = move |d, t| reporter.step(d, t);
        if is_dir {
            ssh.sftp_download_dir(&session, &remote_path, &local, progress)
                .await
        } else {
            ssh.sftp_download(&session, &remote_path, &local, progress)
                .await
        }
    });
    Ok(json!({ "transferId": transfer_id }))
}

#[tauri::command]
pub async fn sftp_transfer_remote(
    app: AppHandle,
    state: State<'_, AppState>,
    source_session_id: String,
    source_path: String,
    dest_session_id: String,
    dest_dir: String,
    name: String,
) -> Result<Value, String> {
    assert_safe_sftp_name(&name).map_err(|e| e.to_string())?;
    let dest_path = join_remote_path(&dest_dir, &name).map_err(|e| e.to_string())?;
    let is_dir = state
        .ssh
        .sftp_is_dir(&source_session_id, &source_path)
        .await
        .unwrap_or(false);
    let ssh = state.ssh.clone();
    let (source, dest) = (source_session_id.clone(), dest_session_id.clone());
    let meta = TransferMeta {
        session_id: source_session_id,
        kind: "remote-transfer",
        name,
        dest_session_id: Some(dest_session_id),
    };
    let transfer_id = start_transfer(&app, meta, move |reporter| async move {
        let progress = move |d, t| reporter.step(d, t);
        if is_dir {
            ssh.sftp_transfer_remote_dir(&source, &source_path, &dest, &dest_path, progress)
                .await
        } else {
            ssh.sftp_transfer_remote(&source, &source_path, &dest, &dest_path, progress)
                .await
        }
    });
    Ok(json!({ "transferId": transfer_id }))
}

#[tauri::command]
pub async fn sftp_mkdir(
    state: State<'_, AppState>,
    session_id: String,
    dir_path: String,
    name: String,
) -> Result<Value, String> {
    let result = async {
        assert_safe_sftp_name(&name)?;
        state
            .ssh
            .sftp_mkdir(&session_id, &join_remote_path(&dir_path, &name)?)
            .await
    };
    Ok(empty_reply(result.await))
}

#[tauri::command]
pub async fn sftp_rename(
    state: State<'_, AppState>,
    session_id: String,
    dir_path: String,
    old_name: String,
    new_name: String,
) -> Result<Value, String> {
    let result = async {
        assert_safe_sftp_name(&old_name)?;
        assert_safe_sftp_name(&new_name)?;
        let from = join_remote_path(&dir_path, &old_name)?;
        let to = join_remote_path(&dir_path, &new_name)?;
        state.ssh.sftp_rename(&session_id, &from, &to).await
    };
    Ok(empty_reply(result.await))
}

#[tauri::command]
pub async fn sftp_delete(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
    is_dir: Option<bool>,
) -> Result<Value, String> {
    let result = state
        .ssh
        .sftp_delete(&session_id, &path, is_dir.unwrap_or(false))
        .await;
    Ok(match result {
        Ok(()) => json!({}),
        Err(err) => error_reply(err),
    })
}
