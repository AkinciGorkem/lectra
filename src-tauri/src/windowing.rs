use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Listener, Manager};
use tauri_plugin_store::StoreExt;

use crate::error::{AppError, AppResult};
use crate::state::AppState;

pub const APP_USER_MODEL_ID: &str = "dev.lectra.app";
pub const FALLBACK_SURFACE_HEX: &str = "#292929";
pub const WEBVIEW_READY_EVENT: &str = "lectra://webview-ready";
pub const TRAY_TOGGLE_PIP_EVENT: &str = "lectra://tray-toggle-pip";
pub const TRAY_TOGGLE_DOWNLOADS_EVENT: &str = "lectra://tray-toggle-downloads";
pub const TRAY_HIDE_DELAY_MS: u64 = 100;
pub const SETTINGS_STORE_FILE: &str = "settings.json";
pub const START_MINIMIZED_TO_TRAY_KEY: &str = "start_minimized_to_tray";

const TRAY_ID: &str = "lectra-tray";
const MENU_SHOW_ID: &str = "tray_show";
const MENU_TOGGLE_PIP_ID: &str = "tray_toggle_pip";
const MENU_TOGGLE_DOWNLOADS_ID: &str = "tray_toggle_downloads";
const MENU_QUIT_ID: &str = "tray_quit";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackdropStatus {
    pub mica_applied: bool,
    pub fallback_hex: String,
}

impl BackdropStatus {
    pub fn fallback() -> Self {
        Self {
            mica_applied: false,
            fallback_hex: FALLBACK_SURFACE_HEX.to_string(),
        }
    }
}

impl Default for BackdropStatus {
    fn default() -> Self {
        Self::fallback()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StartupPrefs {
    pub start_minimized_to_tray: bool,
}

impl StartupPrefs {
    pub fn load(app: &tauri::AppHandle) -> Self {
        let start_minimized_to_tray = app
            .store(SETTINGS_STORE_FILE)
            .ok()
            .and_then(|store| store.get(START_MINIMIZED_TO_TRAY_KEY))
            .and_then(|value| value.as_bool())
            .unwrap_or(false);

        Self {
            start_minimized_to_tray,
        }
    }
}

#[derive(Debug, Default)]
pub struct DeferredHideGate {
    armed: AtomicBool,
}

impl DeferredHideGate {
    pub fn new(start_minimized: bool) -> Self {
        Self {
            armed: AtomicBool::new(start_minimized),
        }
    }

    pub fn should_defer_hide(&self) -> bool {
        self.armed.swap(false, Ordering::AcqRel)
    }
}

fn windowing_err(err: tauri::Error) -> AppError {
    AppError::Windowing(err.to_string())
}

fn restore_main_window(app: &tauri::AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        tracing::warn!("main window not found while restoring from system tray");
        return;
    };

    if let Err(err) = window.unminimize() {
        tracing::warn!(error = %err, "failed to unminimize main window");
    }
    if let Err(err) = window.show() {
        tracing::warn!(error = %err, "failed to show main window");
    }
    if let Err(err) = window.set_focus() {
        tracing::warn!(error = %err, "failed to focus main window");
    }
}

pub fn init_system_tray(app: &tauri::AppHandle) -> AppResult<()> {
    let show_item = MenuItem::with_id(app, MENU_SHOW_ID, "Show Lectra", true, None::<&str>)
        .map_err(windowing_err)?;
    let toggle_pip_item = MenuItem::with_id(
        app,
        MENU_TOGGLE_PIP_ID,
        "Toggle Mini PiP",
        true,
        None::<&str>,
    )
    .map_err(windowing_err)?;
    let toggle_downloads_item = MenuItem::with_id(
        app,
        MENU_TOGGLE_DOWNLOADS_ID,
        "Pause / Resume Downloads",
        true,
        None::<&str>,
    )
    .map_err(windowing_err)?;
    let separator = PredefinedMenuItem::separator(app).map_err(windowing_err)?;
    let quit_item = MenuItem::with_id(app, MENU_QUIT_ID, "Quit Lectra", true, None::<&str>)
        .map_err(windowing_err)?;

    let menu = Menu::with_items(
        app,
        &[
            &show_item,
            &toggle_pip_item,
            &toggle_downloads_item,
            &separator,
            &quit_item,
        ],
    )
    .map_err(windowing_err)?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Lectra")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_SHOW_ID => restore_main_window(app),
            MENU_TOGGLE_PIP_ID => {
                if let Err(err) = app.emit_to("main", TRAY_TOGGLE_PIP_EVENT, ()) {
                    tracing::warn!(error = %err, "failed to emit tray toggle PiP event");
                }
            }
            MENU_TOGGLE_DOWNLOADS_ID => {
                if let Err(err) = app.emit_to("main", TRAY_TOGGLE_DOWNLOADS_EVENT, ()) {
                    tracing::warn!(error = %err, "failed to emit tray toggle downloads event");
                }
            }
            MENU_QUIT_ID => {
                if let Some(state) = app.try_state::<AppState>() {
                    state.shutdown_all();
                }
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                restore_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app).map_err(windowing_err)?;
    Ok(())
}

// Creating WebView2 on a hidden HWND fails with HRESULT 0x80070578 (ERROR_INVALID_WINDOW_HANDLE),
// so "main" initializes visible and defers hiding until TRAY_HIDE_DELAY_MS after webview-ready.
pub fn register_deferred_tray_hide(app: &tauri::AppHandle, start_minimized: bool) {
    if !start_minimized {
        return;
    }

    let gate = DeferredHideGate::new(true);
    let app_handle = app.clone();

    app.once_any(WEBVIEW_READY_EVENT, move |_event| {
        if !gate.should_defer_hide() {
            return;
        }

        let Some(token) = app_handle
            .try_state::<AppState>()
            .map(|state| state.tokens.child_token())
        else {
            return;
        };

        tauri::async_runtime::spawn(async move {
            tokio::select! {
                _ = token.cancelled() => {}
                _ = tokio::time::sleep(Duration::from_millis(TRAY_HIDE_DELAY_MS)) => {
                    if let Some(window) = app_handle.get_webview_window("main") {
                        if let Err(err) = window.hide() {
                            tracing::warn!(
                                error = %err,
                                "failed to defer-hide main window to system tray"
                            );
                        } else {
                            tracing::info!("main window hidden to system tray after webview ready");
                        }
                    }
                }
            }
        });
    });
}

pub fn set_process_app_user_model_id() {
    #[cfg(target_os = "windows")]
    {
        use windows::core::HSTRING;
        use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

        let aumid = HSTRING::from(APP_USER_MODEL_ID);
        // SAFETY: `HSTRING` guarantees a valid null-terminated UTF-16 buffer for the duration of
        // the Win32 call and is neither mutated nor retained by the OS after return.
        match unsafe { SetCurrentProcessExplicitAppUserModelID(&aumid) } {
            Ok(()) => {
                tracing::debug!(
                    aumid = APP_USER_MODEL_ID,
                    "registered explicit Windows AppUserModelID"
                );
            }
            Err(err) => {
                tracing::warn!(
                    aumid = APP_USER_MODEL_ID,
                    error = %err,
                    "failed to register explicit Windows AppUserModelID"
                );
            }
        }
    }
}

pub fn apply_window_backdrop(window: &tauri::WebviewWindow) -> BackdropStatus {
    #[cfg(target_os = "windows")]
    {
        match window_vibrancy::apply_mica(window, Some(true)) {
            Ok(()) => {
                tracing::info!(
                    window = %window.label(),
                    "applied Windows 11 dark Mica backdrop"
                );
                BackdropStatus {
                    mica_applied: true,
                    fallback_hex: FALLBACK_SURFACE_HEX.to_string(),
                }
            }
            Err(err) => {
                tracing::warn!(
                    window = %window.label(),
                    error = %err,
                    fallback_hex = FALLBACK_SURFACE_HEX,
                    "Mica backdrop unavailable; falling back to solid dark surface"
                );
                BackdropStatus::fallback()
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        tracing::info!(
            window = %window.label(),
            fallback_hex = FALLBACK_SURFACE_HEX,
            "Mica backdrop is Windows-only; using solid dark fallback surface"
        );
        BackdropStatus::fallback()
    }
}

#[tauri::command]
pub fn get_window_backdrop_status(state: tauri::State<'_, AppState>) -> BackdropStatus {
    state.backdrop_status()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_status_uses_solid_dark_hex_without_mica() {
        let status = BackdropStatus::fallback();
        assert!(!status.mica_applied);
        assert_eq!(status.fallback_hex, "#292929");
        assert_eq!(BackdropStatus::default(), status);

        let serialized = serde_json::to_value(&status).unwrap();
        assert_eq!(serialized["mica_applied"], false);
        assert_eq!(serialized["fallback_hex"], "#292929");
    }

    #[test]
    fn should_defer_hide_fires_at_most_once_on_startup() {
        let armed = DeferredHideGate::new(true);
        assert!(armed.should_defer_hide());
        assert!(!armed.should_defer_hide());
        assert!(!armed.should_defer_hide());

        let disarmed = DeferredHideGate::new(false);
        assert!(!disarmed.should_defer_hide());
        assert!(!DeferredHideGate::default().should_defer_hide());
    }

    #[test]
    fn startup_prefs_default_to_visible_window() {
        assert!(!StartupPrefs::default().start_minimized_to_tray);
    }

    #[test]
    fn app_user_model_id_matches_bundle_identifier() {
        assert_eq!(APP_USER_MODEL_ID, "dev.lectra.app");
        set_process_app_user_model_id();
    }
}
