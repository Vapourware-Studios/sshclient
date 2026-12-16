//! What happens after `connect()` returns: log in, then become a shell, an
//! SFTP session, or a one-shot key install. Port of the `ready` handler in
//! `src/main/ssh.js`.

use std::sync::Arc;

use russh::client::Handle;
use russh::{Channel, ChannelMsg, ChannelReadHalf, Disconnect};
use russh_sftp::client::SftpSession;

use crate::client::{ClientHandler, Link};
use crate::config::{Mode, Resolved};
use crate::connect::establish;
use crate::error::{Result, SshError};
use crate::events::{CloseInfo, CloseReason, LogLevel, Recording, Stage};
use crate::exec::exec;
use crate::keycopy::install_public_key;
use crate::os_icon::{OS_PROBE_COMMAND, detect_os_icon};
use crate::output::{Bounded, Frame, MAX_RECORDING_CHARS, Utf8Decoder};
use crate::session::{Inner, Session, lock, new_link};

pub(crate) async fn run(inner: Arc<Inner>, id: String, r: Resolved) {
    let link = new_link(&inner, &id, &r);
    let handle = match establish(&link, &r).await {
        Ok(handle) => Arc::new(handle),
        Err(e) => return fail(&inner, &id, &e.to_string()),
    };

    if let Some(host_id) = &r.host_id {
        inner.events.host_connected(host_id);
        if r.detect_icon {
            tokio::spawn(detect_os(inner.clone(), handle.clone(), host_id.clone()));
        }
    }

    match r.mode {
        Mode::Keycopy => keycopy(&inner, &id, &link, handle, &r).await,
        Mode::Sftp => start_sftp(&inner, &id, link, handle, &r).await,
        Mode::Shell => start_shell(&inner, &id, link, handle, &r).await,
    }
}

fn fail(inner: &Inner, id: &str, message: &str) {
    lock(&inner.pending).remove(id);
    inner.log(id, &format!("Connection error: {message}"), LogLevel::Error);
    inner.events.error(id, message);
}

async fn hang_up(handle: &Handle<ClientHandler>) {
    let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
}

async fn detect_os(inner: Arc<Inner>, handle: Arc<Handle<ClientHandler>>, host_id: String) {
    let Ok(out) = exec(&handle, OS_PROBE_COMMAND, None).await else {
        return;
    };
    if let Some(icon) = detect_os_icon(&out.stdout) {
        inner.events.os_detected(&host_id, icon);
    }
}

async fn keycopy(
    inner: &Inner,
    id: &str,
    link: &Link,
    handle: Arc<Handle<ClientHandler>>,
    r: &Resolved,
) {
    inner.events.progress(id, Stage::Keycopy);
    link.log("Authenticated. Installing public key…", LogLevel::Info);
    let result = install_public_key(&handle, r.public_key.as_deref().unwrap_or_default()).await;
    lock(&inner.pending).remove(id);
    hang_up(&handle).await;
    match result {
        Ok(()) => {
            link.log(
                "Public key is set up in ~/.ssh/authorized_keys",
                LogLevel::Info,
            );
            inner.events.ready(id);
        }
        Err(e) => {
            link.log(
                &format!("Could not update authorized_keys: {e}"),
                LogLevel::Error,
            );
            inner.events.error(id, &e.to_string());
        }
    }
}

/// A shell or SFTP session can carry "also install this key" along.
fn install_key_in_background(handle: &Arc<Handle<ClientHandler>>, link: &Arc<Link>, r: &Resolved) {
    let Some(key) = r.public_key.clone() else {
        return;
    };
    let (handle, link) = (handle.clone(), link.clone());
    tokio::spawn(async move {
        match install_public_key(&handle, &key).await {
            Ok(()) => link.log(
                "Public key is set up in ~/.ssh/authorized_keys",
                LogLevel::Info,
            ),
            Err(e) => link.log(
                &format!("Could not update authorized_keys: {e}"),
                LogLevel::Error,
            ),
        }
    });
}

pub(crate) async fn open_sftp(handle: &Handle<ClientHandler>) -> Result<SftpSession> {
    let channel = handle.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    Ok(SftpSession::new(channel.into_stream()).await?)
}

async fn start_sftp(
    inner: &Arc<Inner>,
    id: &str,
    link: Arc<Link>,
    handle: Arc<Handle<ClientHandler>>,
    r: &Resolved,
) {
    install_key_in_background(&handle, &link, r);
    inner.events.progress(id, Stage::Sftp);
    link.log("Authenticated. Opening SFTP channel…", LogLevel::Info);
    let sftp = open_sftp(&handle).await;
    lock(&inner.pending).remove(id);
    let sftp = match sftp {
        Ok(sftp) => Arc::new(sftp),
        Err(e) => {
            hang_up(&handle).await;
            link.log(
                &format!("Failed to open SFTP channel: {e}"),
                LogLevel::Error,
            );
            return inner.events.error(id, &e.to_string());
        }
    };
    let session = Session::new(link.clone(), handle, r, None, Some(sftp));
    lock(&inner.sessions).insert(id.to_string(), session.clone());

    let inner_for_watch = inner.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = session.link.wait_closed() => {}
            () = session.stop.notified() => {}
        }
        lock(&inner_for_watch.sessions).remove(&session.id);
        hang_up(&session.handle).await;
        let info = CloseInfo {
            reason: CloseReason::Closed,
            exit_code: None,
            message: None,
        };
        inner_for_watch.events.closed(&session.id, info);
    });

    link.log("SFTP channel open — session ready", LogLevel::Info);
    inner.events.ready(id);
}

async fn open_shell(
    handle: &Handle<ClientHandler>,
    r: &Resolved,
) -> Result<Channel<russh::client::Msg>> {
    let channel = handle.channel_open_session().await?;
    if r.agent().is_some() {
        channel.agent_forward(false).await?;
    }
    channel
        .request_pty(false, "xterm-256color", r.cols, r.rows, 0, 0, &[])
        .await?;
    channel.request_shell(true).await?;
    Ok(channel)
}

async fn start_shell(
    inner: &Arc<Inner>,
    id: &str,
    link: Arc<Link>,
    handle: Arc<Handle<ClientHandler>>,
    r: &Resolved,
) {
    install_key_in_background(&handle, &link, r);
    inner.events.progress(id, Stage::Shell);
    link.log("Authenticated. Opening terminal channel…", LogLevel::Info);
    let channel = open_shell(&handle, r).await;
    lock(&inner.pending).remove(id);
    let channel = match channel {
        Ok(channel) => channel,
        Err(e) => {
            hang_up(&handle).await;
            link.log(
                &format!("Failed to open terminal channel: {e}"),
                LogLevel::Error,
            );
            return inner.events.error(id, &e.to_string());
        }
    };
    let (reader, writer) = channel.split();
    let session = Session::new(link.clone(), handle, r, Some(writer), None);
    lock(&inner.sessions).insert(id.to_string(), session.clone());
    tokio::spawn(pump_shell(inner.clone(), session, reader));
    link.log("Terminal channel open — session ready", LogLevel::Info);
    inner.events.ready(id);
}

fn emit_output(inner: &Inner, session: &Session, text: &str) {
    let (attached, seq, lines) = {
        let mut state = lock(&session.state);
        let at = state.started.elapsed().as_millis() as u64;
        state.recording.push(Frame {
            at,
            data: text.to_string(),
        });
        state.seq += 1;
        state.history.push(text.to_string());
        let lines = if state.attached {
            Vec::new()
        } else {
            state.logger.push(text)
        };
        (state.attached, state.seq, lines)
    };
    if attached {
        inner.events.data(&session.id, text, seq);
    } else {
        for line in lines {
            inner.log(&session.id, &line, LogLevel::Output);
        }
    }
}

async fn pump_shell(inner: Arc<Inner>, session: Arc<Session>, mut reader: ChannelReadHalf) {
    let mut decoder = Utf8Decoder::default();
    while let Some(msg) = reader.wait().await {
        match msg {
            ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                let text = decoder.decode(&data);
                if !text.is_empty() {
                    emit_output(&inner, &session, &text);
                }
            }
            ChannelMsg::ExitStatus { exit_status } => {
                let mut state = lock(&session.state);
                state.exited = true;
                state.exit_code = Some(exit_status);
            }
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    let tail = decoder.finish();
    if !tail.is_empty() {
        emit_output(&inner, &session, &tail);
    }
    finish_shell(&inner, &session).await;
}

async fn finish_shell(inner: &Inner, session: &Session) {
    session.abort_forwards();
    let (frames, started_at, duration, exited, exit_code, intentional) = {
        let mut state = lock(&session.state);
        let frames = std::mem::replace(&mut state.recording, Bounded::new(MAX_RECORDING_CHARS));
        let duration = state.started.elapsed().as_millis() as u64;
        (
            frames.into_vec(),
            state.started_at_ms,
            duration,
            state.exited,
            state.exit_code,
            state.intentional,
        )
    };
    inner.events.recording(
        &session.id,
        Recording {
            host: session.host.clone(),
            username: session.username.clone(),
            started_at,
            duration,
            frames,
        },
    );
    lock(&inner.sessions).remove(&session.id);

    // Hanging up ourselves makes the transport report "Disconnected";
    // that is not an error, and Electron sent no message for it.
    let transport_error = if intentional {
        None
    } else {
        session.link.state().transport_error.clone()
    };
    if let Some(e) = &transport_error {
        inner.log(
            &session.id,
            &format!("Connection error: {e}"),
            LogLevel::Error,
        );
    }
    // The remote sends exit-status when the shell ends on purpose; a close
    // without it means the transport went away under us.
    let clean = intentional || (exited && transport_error.is_none());
    inner.log(
        &session.id,
        if clean {
            "Session closed"
        } else {
            "Connection lost"
        },
        LogLevel::Info,
    );
    let reason = if clean {
        CloseReason::Closed
    } else {
        CloseReason::Lost
    };
    inner.events.closed(
        &session.id,
        CloseInfo {
            reason,
            exit_code,
            message: transport_error,
        },
    );

    hang_up(&session.handle).await;
    inner.log(&session.id, "Connection closed", LogLevel::Info);
}

/// Shown when a forward or SFTP call names a session that is gone.
pub(crate) fn not_found() -> SshError {
    SshError::SessionNotFound
}
