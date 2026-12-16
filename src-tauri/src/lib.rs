//! Tauri shell for sshclient. Opens the vault, builds the SSH manager and
//! the main window, and registers the commands the `window.api` bridge
//! (`src/renderer/lib/tauri-bridge.mjs`) calls.

mod cloud_cmds;
mod commands;
mod data_dir;
mod dialogs;
mod drop_paths;
mod electron_import;
mod env;
mod feedback;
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
mod termius_cmds;
mod updater;
mod vault_cmds;
mod window;

use std::path::PathBuf;
use std::sync::atomic::AtomicU8;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ssh_core::SshManager;
use tauri::{App, AppHandle, Manager, RunEvent, Runtime};
use tauri_plugin_deep_link::DeepLinkExt;

use crate::electron_import::Plan;
use crate::feedback::{FeedbackPrompt, FeedbackState};
use crate::prompts::Prompts;
use crate::ssh_events::{AppEvents, VaultKnownHosts};
use crate::state::AppState;

/// Startup feedback prompts wait for the window to settle first.
const STARTUP_PROMPT_DELAY: Duration = Duration::from_secs(5);

pub fn run() {
    let app = tauri::Builder::default()
        // First, so a second launch hands its link here and exits. With
        // the deep-link feature the link arrives through on_open_url.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            focus_main(app);
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(window::WindowState::default())
        .manage(updater::UpdaterState::default())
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
            cloud_cmds::account_status,
            cloud_cmds::account_sign_in,
            cloud_cmds::account_complete_crypto,
            cloud_cmds::account_sign_out,
            cloud_cmds::account_sync_now,
            cloud_cmds::account_set_urls,
            cloud_cmds::share_start,
            cloud_cmds::share_stop,
            cloud_cmds::share_list,
            cloud_cmds::share_grant,
            cloud_cmds::share_revoke,
            cloud_cmds::share_kick,
            cloud_cmds::share_check_invite,
            cloud_cmds::share_accept_invite,
            cloud_cmds::share_decline_invite,
            cloud_cmds::share_leave,
            cloud_cmds::share_attach,
            cloud_cmds::share_request_control,
            cloud_cmds::share_release_control,
            cloud_cmds::share_input,
            feedback::feedback_submit,
            feedback::feedback_opt_out,
            termius_cmds::termius_preview,
            updater::update_check,
            updater::update_install,
            updater::update_open_release_page,
        ])
        .on_window_event(on_window_event)
        .setup(|app| {
            let plan = init_state(app)?;
            window::create_main(app.handle())?;
            listen_for_links(app.handle());
            schedule_startup_prompt(app.handle());
            if let Plan::Ask(source) = plan {
                offer_electron_import(app.handle(), source);
            }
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

fn init_state(app: &mut App) -> Result<Plan, Box<dyn std::error::Error>> {
    let dir = data_dir::resolve(app.handle())?;
    let config_dir = app.path().config_dir().ok();
    let plan = electron_import::plan(&dir, config_dir.as_deref());
    if let Plan::Import(source) = &plan
        && let Err(err) = electron_import::import_now(source, &dir)
    {
        eprintln!("[import] the previous version's data was not imported: {err}");
    }
    let vault = Arc::new(Mutex::new(vault::Vault::open(&dir)?));
    let transport = cloud_cmds::http_transport()?;
    let (sync, share) = cloud_cmds::build(app.handle(), vault.clone(), transport.clone());
    let feedback = Arc::new(FeedbackPrompt::load(&dir));
    record_panics(feedback.clone());
    app.manage(FeedbackState {
        prompt: feedback.clone(),
        transport,
    });
    let prompts = Arc::new(Prompts::default());
    let local_network = Arc::new(AtomicU8::new(0));
    local_network::start_probe(local_network.clone());

    let events = Arc::new(AppEvents {
        app: app.handle().clone(),
        vault: vault.clone(),
        prompts: prompts.clone(),
        local_network,
        share: share.clone(),
        feedback: feedback.clone(),
    });
    let ssh = SshManager::new(events, Arc::new(VaultKnownHosts(vault.clone())));
    app.manage(AppState {
        vault,
        ssh,
        prompts,
        local: local_term::LocalTerms::default(),
        serial: serial::SerialSessions::default(),
        sync,
        share,
        feedback,
        data_dir: dir,
    });
    Ok(match plan {
        Plan::Ask(source) => Plan::Ask(source),
        _ => Plan::Nothing,
    })
}

/// A crash marker for the next launch to ask about: there is no time to
/// show anything from inside a panic.
fn record_panics(feedback: Arc<FeedbackPrompt>) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        feedback.record_crash();
        previous(info);
    }));
}

fn schedule_startup_prompt<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(STARTUP_PROMPT_DELAY).await;
        let Some(state) = app.try_state::<AppState>() else {
            return;
        };
        let version = app.package_info().version.to_string();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        feedback::prompt(&app, state.feedback.check_startup(&version, now));
    });
}

/// `sshclient://` links: sign-in coming back from the browser, and share
/// invites. Also the link this launch was started with.
fn listen_for_links<R: Runtime>(app: &AppHandle<R>) {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    if let Err(err) = app.deep_link().register_all() {
        eprintln!("[links] could not register sshclient:// links: {err}");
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

fn focus_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(main) = app.get_webview_window(window::MAIN_LABEL) {
        let _ = main.unminimize();
        let _ = main.show();
        let _ = main.set_focus();
    }
}

/// This build already has a vault and the Electron build's was found: ask
/// once whether to bring it over.
fn offer_electron_import<R: Runtime>(app: &AppHandle<R>, source: PathBuf) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    let handle = app.clone();
    app.dialog()
        .message(
            "Your hosts, keys, snippets and settings from the previous version of \
             SSH Client can be brought into this one.\n\n\
             This replaces the vault in this version; the current one is kept as a \
             backup file. The previous version's data is not changed.",
        )
        .title("Import from the previous version?")
        .kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Import".into(),
            "Don't Import".into(),
        ))
        .show(move |accepted| {
            let Some(state) = handle.try_state::<AppState>() else {
                return;
            };
            if !accepted {
                electron_import::decline(&state.data_dir, &source);
                return;
            }
            let app = handle.clone();
            tauri::async_runtime::spawn_blocking(move || import_into_running(&app, &source));
        });
}

/// Swaps the vault file under the running app: the old connection is
/// closed first, the imported file opened in its place, and the window
/// reloaded so the renderer starts over from the unlock screen.
fn import_into_running<R: Runtime>(app: &AppHandle<R>, source: &std::path::Path) {
    let state = app.state::<AppState>();
    let staging = match electron_import::stage(source, &state.data_dir) {
        Ok(staging) => staging,
        Err(err) => return show_import_error(app, &err),
    };
    state.sync.on_vault_locked();
    state.share.on_vault_locked();
    let outcome = swap_vault(&state, &staging, source);
    // The vault is locked now whatever happened: the page starts over.
    if let Some(main) = app.get_webview_window(window::MAIN_LABEL) {
        let settings = outcome
            .is_ok()
            .then(|| electron_import::settings_script(&state.data_dir))
            .flatten()
            .unwrap_or_default();
        let _ = main.eval(format!("{settings} location.reload();"));
    }
    if let Err(err) = outcome {
        show_import_error(app, &err);
    }
}

/// Closes the open vault, commits the import and reopens whatever vault is
/// then in place (the imported one, or the old one if the commit rolled back).
fn swap_vault(
    state: &AppState,
    staging: &std::path::Path,
    source: &std::path::Path,
) -> Result<(), String> {
    let mut vault = state::lock_vault(&state.vault);
    let placeholder = match vault::Vault::open_in_memory() {
        Ok(placeholder) => placeholder,
        Err(err) => {
            vault.lock();
            return Err(err.to_string());
        }
    };
    *vault = placeholder;
    let committed = electron_import::commit(staging, &state.data_dir, source);
    let reopened = vault::Vault::open(&state.data_dir).map_err(|e| e.to_string());
    match reopened {
        Ok(reopened) => *vault = reopened,
        Err(err) => return committed.and(Err(err)),
    }
    committed
}

fn show_import_error<R: Runtime>(app: &AppHandle<R>, err: &str) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    app.dialog()
        .message(format!("The import did not complete: {err}"))
        .kind(MessageDialogKind::Error)
        .show(|_| {});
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
            release_on_exit(app);
            updater::install_pending_on_exit(app);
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

/// What quitting must do first: settle prompts, end shares, lock the vault.
pub(crate) fn release_on_exit<R: Runtime>(app: &AppHandle<R>) {
    if let Some(state) = app.try_state::<AppState>() {
        state.prompts.settle_all();
        state.share.shutdown("quit");
        state::lock_vault(&state.vault).lock();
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
