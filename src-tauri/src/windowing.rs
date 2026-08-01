use serde::Serialize;

use crate::state::AppState;

pub const FALLBACK_SURFACE_HEX: &str = "#292929";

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
}
