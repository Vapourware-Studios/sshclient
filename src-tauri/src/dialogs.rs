//! Native open/save dialogs, sheeted to the window, plus the commands that
//! are nothing but a dialog: picking a key file or a folder, and loading or
//! saving a theme stylesheet.

use std::path::PathBuf;

use serde_json::{Value, json};
use tauri::{AppHandle, Manager, Runtime, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder, MessageDialogBuilder};

use crate::state::error_reply;

const MAX_CUSTOM_CSS_BYTES: u64 = 512 * 1024;
const CSS_FILTER: (&str, &[&str]) = ("CSS", &["css"]);
const THEME_TEMPLATE_NAME: &str = "sshclient-theme.css";

/// A message box sheeted to the main window, as Electron's were: on macOS
/// that is an NSAlert with the app icon. Without a parent the dialog
/// plugin falls back to a system CFUserNotification alert, drawn with a
/// generic "!" speech bubble instead of the app icon. A hidden or minimized
/// window cannot hold a sheet, so then the dialog stands alone.
pub fn message<R: Runtime>(app: &AppHandle<R>, text: impl Into<String>) -> MessageDialogBuilder<R> {
    let builder = app.dialog().message(text);
    let shown =
        |w: &WebviewWindow<R>| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(true);
    match app.get_webview_window(crate::window::MAIN_LABEL) {
        Some(main) if shown(&main) => builder.parent(&main),
        _ => builder,
    }
}

/// Runs a blocking dialog off the async runtime and the main thread.
async fn run<T: Send + 'static>(
    window: &WebviewWindow,
    show: impl FnOnce(FileDialogBuilder<tauri::Wry>) -> T + Send + 'static,
) -> Result<T, String> {
    let builder = window.dialog().file().set_parent(window);
    tauri::async_runtime::spawn_blocking(move || show(builder))
        .await
        .map_err(|err| format!("dialog failed: {err}"))
}

fn into_path(path: tauri_plugin_dialog::FilePath) -> Option<PathBuf> {
    path.into_path().ok()
}

pub async fn pick_file(
    window: &WebviewWindow,
    filter: Option<(&'static str, &'static [&'static str])>,
) -> Result<Option<PathBuf>, String> {
    run(window, move |builder| {
        let builder = match filter {
            Some((name, extensions)) => builder.add_filter(name, extensions),
            None => builder,
        };
        builder.blocking_pick_file().and_then(into_path)
    })
    .await
}

pub async fn pick_files(window: &WebviewWindow) -> Result<Vec<PathBuf>, String> {
    run(window, |builder| {
        builder
            .blocking_pick_files()
            .unwrap_or_default()
            .into_iter()
            .filter_map(into_path)
            .collect()
    })
    .await
}

pub async fn pick_folder(window: &WebviewWindow) -> Result<Option<PathBuf>, String> {
    run(window, |builder| {
        builder.blocking_pick_folder().and_then(into_path)
    })
    .await
}

pub async fn save_file(
    window: &WebviewWindow,
    default_name: String,
    filter: Option<(&'static str, &'static [&'static str])>,
) -> Result<Option<PathBuf>, String> {
    run(window, move |builder| {
        let builder = builder.set_file_name(default_name);
        let builder = match filter {
            Some((name, extensions)) => builder.add_filter(name, extensions),
            None => builder,
        };
        builder.blocking_save_file().and_then(into_path)
    })
    .await
}

fn path_reply(path: Option<PathBuf>) -> Value {
    match path {
        Some(path) => json!({ "path": path }),
        None => json!({ "canceled": true }),
    }
}

#[tauri::command]
pub async fn dialog_select_private_key(window: WebviewWindow) -> Result<Value, String> {
    Ok(path_reply(pick_file(&window, None).await?))
}

#[tauri::command]
pub async fn dialog_select_folder(window: WebviewWindow) -> Result<Value, String> {
    Ok(path_reply(pick_folder(&window).await?))
}

#[tauri::command]
pub async fn theme_open_css_file(window: WebviewWindow) -> Result<Value, String> {
    let Some(path) = pick_file(&window, Some(CSS_FILTER)).await? else {
        return Ok(json!({ "canceled": true }));
    };
    Ok(match read_css(&path).await {
        Ok(css) => json!({
            "css": css,
            "name": path.file_name().map(|n| n.to_string_lossy().into_owned()),
        }),
        Err(err) => error_reply(err),
    })
}

async fn read_css(path: &std::path::Path) -> Result<String, String> {
    let size = tokio::fs::metadata(path)
        .await
        .map_err(|e| e.to_string())?
        .len();
    if size > MAX_CUSTOM_CSS_BYTES {
        return Err("CSS file too large (max 512 KB)".into());
    }
    tokio::fs::read_to_string(path)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn theme_save_css_template(
    window: WebviewWindow,
    contents: String,
) -> Result<Value, String> {
    let Some(path) = save_file(&window, THEME_TEMPLATE_NAME.into(), Some(CSS_FILTER)).await? else {
        return Ok(json!({ "canceled": true }));
    };
    Ok(match tokio::fs::write(&path, contents).await {
        Ok(()) => json!({ "saved": true }),
        Err(err) => error_reply(err),
    })
}
