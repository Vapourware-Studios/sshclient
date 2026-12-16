//! The main window: how it is built, the `window:*` commands the custom
//! title bar calls, and the `window:fullscreen` / `window:maximized` events it
//! listens for. Mirrors `createWindow()` and the `window:*` handlers in
//! `src/main/main.js`.

use std::sync::Mutex;

use serde_json::{Value, json};
use tauri::webview::NewWindowResponse;
use tauri::{
    AppHandle, Emitter, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window,
    WindowEvent,
};

use crate::{env, nav_guard};

pub const MAIN_LABEL: &str = "main";
const TITLE: &str = "SSH Client";
const SIZE: (f64, f64) = (1100.0, 700.0);
const MIN_SIZE: (f64, f64) = (800.0, 500.0);

/// What the renderer was last told about the window, so a resize only emits
/// when fullscreen or maximized actually flipped.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WindowFlags {
    pub full_screen: bool,
    pub maximized: bool,
}

#[derive(Default)]
pub struct WindowState(Mutex<WindowFlags>);

/// The events to send when the window goes from `before` to `after`, in the
/// payload shapes the Electron build sent.
pub fn flag_events(before: WindowFlags, after: WindowFlags) -> Vec<(&'static str, Value)> {
    let mut events = Vec::new();
    if before.full_screen != after.full_screen {
        events.push((
            "window:fullscreen",
            json!({ "fullScreen": after.full_screen }),
        ));
    }
    if before.maximized != after.maximized {
        events.push(("window:maximized", json!({ "maximized": after.maximized })));
    }
    events
}

pub fn create_main<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<WebviewWindow<R>> {
    let dev_url = if tauri::is_dev() {
        app.config().build.dev_url.clone()
    } else {
        None
    };
    let allowed = nav_guard::allowed_origins(dev_url.as_ref());

    let mut builder =
        WebviewWindowBuilder::new(app, MAIN_LABEL, WebviewUrl::App("index.html".into()))
            .title(TITLE)
            .inner_size(SIZE.0, SIZE.1)
            .min_inner_size(MIN_SIZE.0, MIN_SIZE.1)
            .initialization_script(env::init_script(&env::current()))
            .on_navigation(move |url| nav_guard::is_allowed(url, &allowed))
            .on_new_window(|_, _| NewWindowResponse::Deny)
            // Keep the webview's own drag and drop: the SFTP panes drag entries
            // between each other, and Tauri's handler would swallow every drag.
            .disable_drag_drop_handler();
    // Settings brought over from the Electron build, applied once.
    let imported = app
        .try_state::<crate::state::AppState>()
        .and_then(|state| crate::electron_import::settings_script(&state.data_dir));
    if let Some(script) = imported {
        builder = builder.initialization_script(script);
    }

    let window = platform_chrome(builder).build()?;
    #[cfg(target_os = "linux")]
    crate::drop_paths::watch_drags(&window);
    // The inspector is a second web page with its own WebContent process
    // (~100+ MB), so it only opens on request. Debug builds can still open
    // it from the context menu.
    #[cfg(debug_assertions)]
    if std::env::var_os("SSHCLIENT_DEVTOOLS").is_some_and(|v| v == "1") {
        window.open_devtools();
    }
    Ok(window)
}

/// macOS: the Dock shows the PNG artwork as drawn, as Electron's
/// `app.dock.setIcon` did. Left to the bundle's .icns, recent macOS draws
/// the icon inside a dark frame (it is not an Icon Composer icon).
#[cfg(target_os = "macos")]
pub fn set_dock_icon() {
    use objc2::{AllocAnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    // 512 px covers the largest Dock tile at 2x. The decoded image stays in
    // memory: the 1280 px build/icon.png cost ~50 MB, this one ~8 MB.
    const ICON: &[u8] = include_bytes!("../icons/icon.png");
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(ICON);
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        return;
    };
    // SAFETY: on the main thread (checked above), with a valid image.
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
}

/// macOS: inset traffic lights over a see-through window, as Electron's
/// `hiddenInset` + `transparent` gave. Elsewhere: no native frame, the
/// renderer draws its own controls.
#[cfg(target_os = "macos")]
fn platform_chrome<'a, R: Runtime, M: Manager<R>>(
    builder: WebviewWindowBuilder<'a, R, M>,
) -> WebviewWindowBuilder<'a, R, M> {
    use tauri::utils::config::WindowEffectsConfig;
    use tauri::window::{Effect, EffectState};
    use tauri::{LogicalPosition, TitleBarStyle};

    builder
        .title_bar_style(TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(LogicalPosition::new(20.0, 16.0))
        .transparent(true)
        .effects(WindowEffectsConfig {
            effects: vec![Effect::UnderWindowBackground],
            state: Some(EffectState::FollowsWindowActiveState),
            radius: None,
            color: None,
            interactive: false,
        })
}

#[cfg(not(target_os = "macos"))]
fn platform_chrome<'a, R: Runtime, M: Manager<R>>(
    builder: WebviewWindowBuilder<'a, R, M>,
) -> WebviewWindowBuilder<'a, R, M> {
    use tauri::window::Color;

    const BACKGROUND: Color = Color(0x09, 0x09, 0x0b, 0xff);
    builder.decorations(false).background_color(BACKGROUND)
}

fn current_flags<R: Runtime>(window: &Window<R>) -> WindowFlags {
    WindowFlags {
        full_screen: window.is_fullscreen().unwrap_or(false),
        maximized: window.is_maximized().unwrap_or(false),
    }
}

/// Fullscreen and maximize both end in a resize, and Tauri has no dedicated
/// event for either, so every resize re-reads the two flags.
pub fn on_window_event<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
    if !matches!(event, WindowEvent::Resized(_)) {
        return;
    }
    let Some(state) = window.try_state::<WindowState>() else {
        return;
    };
    let after = current_flags(window);
    let before = match state.0.lock() {
        Ok(mut last) => std::mem::replace(&mut *last, after),
        Err(_) => return,
    };
    for (event, payload) in flag_events(before, after) {
        if let Err(err) = window.emit_to(window.label(), event, payload) {
            eprintln!("[window] could not send {event}: {err}");
        }
    }
}

#[tauri::command]
pub fn window_is_full_screen<R: Runtime>(window: WebviewWindow<R>) -> bool {
    window.is_fullscreen().unwrap_or(false)
}

#[tauri::command]
pub fn window_is_maximized<R: Runtime>(window: WebviewWindow<R>) -> bool {
    window.is_maximized().unwrap_or(false)
}

#[tauri::command]
pub fn window_minimize<R: Runtime>(window: WebviewWindow<R>) -> Result<(), String> {
    window.minimize().map_err(|err| err.to_string())
}

#[tauri::command]
pub fn window_maximize_toggle<R: Runtime>(window: WebviewWindow<R>) -> Result<(), String> {
    let result = if window.is_maximized().unwrap_or(false) {
        window.unmaximize()
    } else {
        window.maximize()
    };
    result.map_err(|err| err.to_string())
}

#[tauri::command]
pub fn window_close<R: Runtime>(window: WebviewWindow<R>) -> Result<(), String> {
    window.close().map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORMAL: WindowFlags = WindowFlags {
        full_screen: false,
        maximized: false,
    };

    #[test]
    fn no_change_sends_nothing() {
        assert!(flag_events(NORMAL, NORMAL).is_empty());
    }

    #[test]
    fn entering_full_screen_sends_electron_payload() {
        let after = WindowFlags {
            full_screen: true,
            ..NORMAL
        };
        assert_eq!(
            flag_events(NORMAL, after),
            vec![("window:fullscreen", json!({ "fullScreen": true }))]
        );
    }

    #[test]
    fn unmaximize_sends_false() {
        let before = WindowFlags {
            maximized: true,
            ..NORMAL
        };
        assert_eq!(
            flag_events(before, NORMAL),
            vec![("window:maximized", json!({ "maximized": false }))]
        );
    }

    #[test]
    fn both_flags_flipping_sends_both() {
        let after = WindowFlags {
            full_screen: true,
            maximized: true,
        };
        assert_eq!(flag_events(NORMAL, after).len(), 2);
    }
}
