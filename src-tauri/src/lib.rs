pub mod analytics;
pub mod api;
pub mod auth;
pub mod db;
pub mod downloader;
pub mod ecosystem;
pub mod error;
pub mod library;
pub mod notes_obsidian;
pub mod ocr;
pub mod pip;
pub mod player_bridge;
pub mod search_ai;
pub mod sidecars;
pub mod smtc;
pub mod state;
pub mod subtitles;
pub mod windowing;

use std::path::PathBuf;

use tauri::{Manager, RunEvent};
use tracing_subscriber::EnvFilter;

use crate::state::AppState;

pub fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("lectra=info,lectra_lib=info,warn"));

    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    init_tracing();
    windowing::set_process_app_user_model_id();

    let app = match tauri::Builder::default()
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let data_dir = app.path().app_data_dir().unwrap_or_else(|_| {
                dirs::data_local_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("Lectra")
            });
            let state = AppState::new(data_dir)?;
            if let Some(main_window) = app.get_webview_window("main") {
                let status = windowing::apply_window_backdrop(&main_window);
                state.set_backdrop_status(status);
            } else {
                tracing::warn!("main window not found during setup; keeping fallback backdrop");
            }
            tracing::info!(
                data_dir = %state.data_dir.display(),
                "Lectra application state initialized"
            );
            app.manage(state);
            downloader::worker::spawn_download_worker(app.handle());
            downloader::scheduler::spawn_night_and_metered_scheduler(app.handle());
            ecosystem::server::spawn_local_server(app.handle());
            ecosystem::clipboard::spawn_clipboard_watcher(app.handle());
            smtc::init_smtc(app.handle());
            smtc::register_global_media_shortcuts(app.handle());
            windowing::init_system_tray(app.handle())?;
            let startup_prefs = windowing::StartupPrefs::load(app.handle());
            windowing::register_deferred_tray_hide(
                app.handle(),
                startup_prefs.start_minimized_to_tray,
            );
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            windowing::get_window_backdrop_status,
            auth::open_login_webview,
            auth::list_accounts,
            auth::remove_account,
            api::sync_account_library,
            player_bridge::mount_course_lecture,
            player_bridge::resize_child_player,
            player_bridge::set_child_player_visibility,
            player_bridge::player_control,
            player_bridge::record_playback_tick,
            smtc::set_shortcut_lock,
            pip::toggle_pip_mode,
            downloader::enqueue_download,
            downloader::control_download_item,
            downloader::configure_downloader,
            downloader::subscribe_download_telemetry,
            downloader::list_download_queue,
            downloader::get_downloader_settings,
            downloader::storage::audit_missing_offline_files,
            downloader::storage::relocate_archive_directory,
            downloader::vault::toggle_course_vault_encryption,
            downloader::transcode::transcode_lecture_hevc,
            subtitles::get_dual_subtitles,
            subtitles::shift_subtitle_waveform_sync,
            notes_obsidian::save_anchored_note,
            notes_obsidian::realign_lecture_notes,
            notes_obsidian::list_lecture_notes,
            notes_obsidian::obsidian::configure_obsidian_vault,
            notes_obsidian::obsidian::get_obsidian_status,
            notes_obsidian::anki::export_flashcards_anki,
            ocr::capture_frame_code_ocr,
            library::query_courses,
            library::get_course_curriculum,
            library::resolve_handoff_lecture,
            library::toggle_section_pruned,
            library::reset_course_progress,
            library::update_roadmap_order,
            search_ai::search_library,
            search_ai::whisper::run_offline_whisper,
            analytics::get_study_heatmap,
            analytics::export_portfolio_markdown,
            analytics::record_pomodoro_completed,
            ecosystem::server::generate_local_pairing_token,
            ecosystem::wasm::list_wasm_plugins,
            ecosystem::wasm::run_wasm_plugin_export,
            ecosystem::discord::set_discord_presence_enabled
        ])
        .build(tauri::generate_context!())
    {
        Ok(app) => app,
        Err(err) => {
            tracing::error!(error = %err, "failed to build Lectra");
            std::process::exit(1);
        }
    };

    app.run(|app_handle, event| {
        if matches!(event, RunEvent::ExitRequested { .. } | RunEvent::Exit) {
            if let Some(state) = app_handle.try_state::<AppState>() {
                if !state.tokens.is_cancelled() {
                    tracing::info!("Lectra shutting down; cancelling all background tasks");
                    state.shutdown_all();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_tracing_is_idempotent() {
        init_tracing();
        init_tracing();
    }
}
