//! Tauri shell for sshclient. Opens the vault, builds the SSH manager and
//! the main window, and registers the commands the `window.api` bridge
//! (`src/renderer/lib/tauri-bridge.mjs`) calls.

mod commands;
mod data_dir;
mod dialogs;
mod drop_paths;
mod env;
mod fs_cmds;
mod keys_cmds;
mod local_network;
mod local_term;
mod nav_guard;
mod prompts;
mod serial;
mod sftp_cmds;
mod ssh_cmds;
mod ssh_events;
mod state;
mod term_buffer;
mod vault_cmds;
mod window;

use std::sync::atomic::AtomicU8;
use std::sync::{Arc, Mutex};

use ssh_core::SshManager;
use tauri::{App, AppHandle, Manager, RunEvent, Runtime};

use crate::prompts::Prompts;
use crate::ssh_events::{AppEvents, VaultKnownHosts};
use crate::state::AppState;

pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(window::WindowState::default())
        .invoke_handler(tauri::generate_handler![
            commands::ping,
            commands::app_info,
            window::window_is_full_screen,
            window::window_is_maximized,
            window::window_minimize,
            window::window_maximize_toggle,
            window::window_close,
            vault_cmds::vault_status,
            vault_cmds::vault_setup,
            vault_cmds::vault_unlock,
            vault_cmds::vault_lock,
            vault_cmds::vault_change_password,
            vault_cmds::hosts_list,
            vault_cmds::hosts_save,
            vault_cmds::hosts_duplicate,
            vault_cmds::hosts_delete,
            vault_cmds::known_hosts_list,
            vault_cmds::known_hosts_delete,
            vault_cmds::snippets_list,
            vault_cmds::snippets_save,
            vault_cmds::snippets_delete,
            vault_cmds::history_list,
            vault_cmds::history_delete,
            keys_cmds::keys_list,
            keys_cmds::keys_generate,
            keys_cmds::keys_import,
            keys_cmds::keys_delete,
            keys_cmds::keys_set_color,
            keys_cmds::keys_reveal,
            ssh_cmds::ssh_connect,
            ssh_cmds::ssh_host_key_response,
            ssh_cmds::ssh_password_response,
            ssh_cmds::ssh_write,
            ssh_cmds::ssh_resize,
            ssh_cmds::ssh_disconnect,
            ssh_cmds::ssh_attach,
            ssh_cmds::ssh_forward_start,
            ssh_cmds::ssh_forward_stop,
            sftp_cmds::sftp_home,
            sftp_cmds::sftp_list,
            sftp_cmds::sftp_download,
            sftp_cmds::sftp_upload,
            sftp_cmds::sftp_upload_paths,
            sftp_cmds::sftp_download_to,
            sftp_cmds::sftp_transfer_remote,
            sftp_cmds::sftp_mkdir,
            sftp_cmds::sftp_rename,
            sftp_cmds::sftp_delete,
            fs_cmds::fs_home,
            fs_cmds::fs_list,
            fs_cmds::fs_mkdir,
            fs_cmds::fs_rename,
            fs_cmds::fs_delete,
            dialogs::dialog_select_private_key,
            dialogs::dialog_select_folder,
            dialogs::theme_open_css_file,
            dialogs::theme_save_css_template,
            local_term::local_connect,
            local_term::local_write,
            local_term::local_resize,
            local_term::local_disconnect,
            local_term::local_attach,
            serial::serial_list,
            serial::serial_connect,
            serial::serial_write,
            serial::serial_disconnect,
            serial::serial_attach,
            drop_paths::drop_paths,
        ])
        .on_window_event(on_window_event)
        .setup(|app| {
            init_state(app)?;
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

fn init_state(app: &mut App) -> Result<(), Box<dyn std::error::Error>> {
    let dir = data_dir::resolve(app.handle())?;
    let vault = Arc::new(Mutex::new(vault::Vault::open(&dir)?));
    let prompts = Arc::new(Prompts::default());
    let local_network = Arc::new(AtomicU8::new(0));
    local_network::start_probe(local_network.clone());

    let events = Arc::new(AppEvents {
        app: app.handle().clone(),
        vault: vault.clone(),
        prompts: prompts.clone(),
        local_network,
    });
    let ssh = SshManager::new(events, Arc::new(VaultKnownHosts(vault.clone())));
    app.manage(AppState {
        vault,
        ssh,
        prompts,
        local: local_term::LocalTerms::default(),
        serial: serial::SerialSessions::default(),
    });
    Ok(())
}

fn on_window_event<R: Runtime>(window: &tauri::Window<R>, event: &tauri::WindowEvent) {
    window::on_window_event(window, event);
    // Nothing will answer a prompt for a window that is gone.
    if matches!(event, tauri::WindowEvent::Destroyed)
        && let Some(state) = window.try_state::<AppState>()
    {
        state.prompts.settle_all();
    }
}

fn on_run_event<R: Runtime>(app: &AppHandle<R>, event: RunEvent) {
    match event {
        RunEvent::Exit => {
            if let Some(state) = app.try_state::<AppState>() {
                state.prompts.settle_all();
                state::lock_vault(&state.vault).lock();
            }
        }
        // Closing the last window quits on Windows and Linux; on macOS the
        // app stays in the Dock until it is quit for real.
        #[cfg(target_os = "macos")]
        RunEvent::ExitRequested {
            code: None, api, ..
        } => api.prevent_exit(),
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => reopen_main(app),
        _ => {}
    }
}

#[cfg(target_os = "macos")]
fn reopen_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(existing) = app.get_webview_window(window::MAIN_LABEL) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return;
    }
    if let Err(err) = window::create_main(app) {
        eprintln!("[window] could not reopen the main window: {err}");
    }
}
