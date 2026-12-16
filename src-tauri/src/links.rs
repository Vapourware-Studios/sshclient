//! `sshclient://` links: sign-in coming back from the browser, and share
//! invites.
//!
//! Bundled builds register the scheme when they are installed: the macOS
//! Info.plist (`CFBundleURLTypes`), the Windows NSIS/MSI installers
//! (registry) and the deb/rpm desktop entry (`MimeType`) all come from the
//! deep-link plugin config in tauri.conf.json. Registering again at runtime
//! is only needed where no installer ran: an AppImage, or a dev build on
//! Linux or Windows (macOS cannot register at runtime at all).

use tauri::{AppHandle, Runtime};
use tauri_plugin_deep_link::DeepLinkExt;

use crate::cloud_cmds;

/// Whether this launch has to register the scheme itself.
pub fn needs_runtime_registration(os: &str, dev: bool, appimage: Option<&str>) -> bool {
    match os {
        "linux" => dev || appimage.is_some_and(|path| !path.is_empty()),
        "windows" => dev,
        _ => false,
    }
}

/// Registers where needed, routes links that arrive while running, and the
/// link this launch was started with.
pub fn listen<R: Runtime>(app: &AppHandle<R>) {
    let appimage = std::env::var("APPIMAGE").ok();
    if needs_runtime_registration(std::env::consts::OS, tauri::is_dev(), appimage.as_deref()) {
        register(app);
    }
    let handle = app.clone();
    app.deep_link().on_open_url(move |event| {
        for url in event.urls() {
            cloud_cmds::route_deep_link(&handle, url.as_str());
        }
    });
    if let Ok(Some(urls)) = app.deep_link().get_current() {
        for url in urls {
            cloud_cmds::route_deep_link(app, url.as_str());
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn register<R: Runtime>(app: &AppHandle<R>) {
    if let Err(err) = app.deep_link().register_all() {
        eprintln!("[links] could not register sshclient:// links: {err}");
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn register<R: Runtime>(_app: &AppHandle<R>) {}

#[cfg(test)]
mod tests {
    use super::needs_runtime_registration as needs;

    #[test]
    fn installed_builds_rely_on_their_installer() {
        assert!(!needs("macos", false, None));
        assert!(!needs("windows", false, None));
        assert!(!needs("linux", false, None));
        assert!(!needs("linux", false, Some("")));
    }

    #[test]
    fn appimages_and_dev_builds_register_themselves() {
        assert!(needs("linux", false, Some("/tmp/demo/sshclient.AppImage")));
        assert!(needs("linux", true, None));
        assert!(needs("windows", true, None));
        assert!(!needs("macos", true, None));
    }
}
