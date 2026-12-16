//! Where dropped files live on disk. Electron handed the renderer a path
//! for each dropped `File`; a webview does not. The window keeps the
//! webview's own drag and drop (the SFTP panes drag entries between
//! themselves). On macOS the paths are read from the system drag
//! pasteboard, which holds the file URLs of the drag in progress. On Linux
//! WebKitGTK fetches the drag's data (including `text/uri-list`) from GTK
//! before it tells the page a drag entered, so a `drag-data-received`
//! handler on the webview widget sees the URIs first; it only listens and
//! leaves the drop to WebKit. Windows has no equivalent: WebView2 hands a
//! file's path to the host only after the drop, through
//! `chrome.webview.postMessageWithAdditionalObjects`, which does not fit the
//! synchronous `pathForFile` the renderer calls, so it returns none there.

use url::Url;

/// Local paths for `file://` URLs; anything else is skipped.
pub fn paths_from_urls<'a>(urls: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    urls.into_iter()
        .filter_map(|raw| Url::parse(raw).ok())
        .filter(|url| url.scheme() == "file")
        .filter_map(|url| url.to_file_path().ok())
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

#[cfg(target_os = "macos")]
fn drag_pasteboard_urls() -> Vec<String> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardNameDrag, NSPasteboardTypeFileURL};

    // SAFETY: both are AppKit's constant pasteboard names, valid for the
    // life of the process.
    let (name, file_url) = unsafe { (NSPasteboardNameDrag, NSPasteboardTypeFileURL) };
    let pasteboard = NSPasteboard::pasteboardWithName(name);
    let Some(items) = pasteboard.pasteboardItems() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| item.stringForType(file_url))
        .map(|url| url.to_string())
        .collect()
}

/// The URIs of the last drag GTK delivered to the webview.
#[cfg(target_os = "linux")]
static LINUX_DRAG: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(target_os = "linux")]
fn drag_pasteboard_urls() -> Vec<String> {
    LINUX_DRAG
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Records the URIs of every drag that reaches the webview.
#[cfg(target_os = "linux")]
pub fn watch_drags<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    use gtk::prelude::WidgetExt;

    let watched = window.with_webview(|webview| {
        webview
            .inner()
            .connect_drag_data_received(|_, _, _, _, data, _, _| {
                let uris: Vec<String> = data.uris().iter().map(ToString::to_string).collect();
                if !uris.is_empty() {
                    *LINUX_DRAG
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = uris;
                }
            });
    });
    if let Err(err) = watched {
        eprintln!("[drop] dropped file paths are unavailable: {err}");
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn drag_pasteboard_urls() -> Vec<String> {
    Vec::new()
}

/// The paths of the files being dragged over the window right now.
#[tauri::command]
pub async fn drop_paths(app: tauri::AppHandle) -> Result<Vec<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(drag_pasteboard_urls());
    })
    .map_err(|err| err.to_string())?;
    let urls = rx.await.map_err(|err| err.to_string())?;
    Ok(paths_from_urls(urls.iter().map(String::as_str)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn file_urls_become_paths() {
        let paths = paths_from_urls([
            "file:///tmp/demo/with%20space.txt",
            "https://example.com/x",
            "not a url",
            "file:///tmp/demo/caf%C3%A9",
        ]);
        assert_eq!(paths, vec!["/tmp/demo/with space.txt", "/tmp/demo/café"]);
    }
}
