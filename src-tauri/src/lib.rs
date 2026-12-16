//! Tauri shell for sshclient. Builds the main window, registers the commands
//! the `window.api` bridge (`src/renderer/lib/tauri-api.js`) calls, and keeps
//! the macOS app alive after its window closes, as the Electron build did.

mod commands;
mod env;
mod nav_guard;
mod window;

use tauri::{AppHandle, RunEvent, Runtime};

pub fn run() {
    let app = tauri::Builder::default()
        .manage(window::WindowState::default())
        .invoke_handler(tauri::generate_handler![
            commands::ping,
            commands::app_info,
            window::window_is_full_screen,
            window::window_is_maximized,
            window::window_minimize,
            window::window_maximize_toggle,
            window::window_close,
        ])
        .on_window_event(window::on_window_event)
        .setup(|app| {
            window::create_main(app.handle())?;
            Ok(())
        })
        .build(tauri::generate_context!());

    match app {
        Ok(app) => app.run(on_run_event),
        Err(err) => {
            eprintln!("sshclient could not start: {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(target_os = "macos")]
fn on_run_event<R: Runtime>(app: &AppHandle<R>, event: RunEvent) {
    match event {
        // Closing the last window quits on Windows and Linux; on macOS the
        // app stays in the Dock until it is quit for real.
        RunEvent::ExitRequested {
            code: None, api, ..
        } => api.prevent_exit(),
        RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => reopen_main(app),
        _ => {}
    }
}

#[cfg(not(target_os = "macos"))]
fn on_run_event<R: Runtime>(_app: &AppHandle<R>, _event: RunEvent) {}

#[cfg(target_os = "macos")]
fn reopen_main<R: Runtime>(app: &AppHandle<R>) {
    use tauri::Manager;

    if let Some(existing) = app.get_webview_window(window::MAIN_LABEL) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return;
    }
    if let Err(err) = window::create_main(app) {
        eprintln!("[window] could not reopen the main window: {err}");
    }
}
