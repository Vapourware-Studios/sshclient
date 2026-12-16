//! App-level commands that need no backend crate: the renderer's `ping`
//! health check and the build details the About panel shows.

use serde::Serialize;
use tauri::{AppHandle, Runtime};

use crate::env;

#[derive(Debug, Serialize)]
pub struct PingReply {
    reply: String,
}

#[tauri::command]
pub fn ping(message: String) -> PingReply {
    PingReply {
        reply: format!("pong! main process received: \"{message}\""),
    }
}

/// Same fields as Electron's `app:info` where they still mean something;
/// `tauri` replaces `electron`/`node`/`chrome`.
#[derive(Debug, Serialize)]
pub struct AppInfo {
    version: String,
    platform: &'static str,
    arch: &'static str,
    tauri: &'static str,
    packaged: bool,
}

#[tauri::command]
pub fn app_info<R: Runtime>(app: AppHandle<R>) -> AppInfo {
    let host = env::current();
    AppInfo {
        version: app.package_info().version.to_string(),
        platform: host.platform,
        arch: host.arch,
        tauri: tauri::VERSION,
        packaged: !tauri::is_dev(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_echoes_the_message() {
        assert_eq!(
            ping("hi".into()).reply,
            "pong! main process received: \"hi\""
        );
    }
}
