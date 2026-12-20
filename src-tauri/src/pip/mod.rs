use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tokio::time::MissedTickBehavior;

use crate::error::{AppError, AppResult};
use crate::state::{AppState, Subsystem};

pub const PIP_WINDOW_LABEL: &str = "pip";
pub const PIP_HOVER_EVENT: &str = "lectra://pip-hover";
pub const PIP_STATE_EVENT: &str = "lectra://pip-state";
pub const PIP_POLL_INTERVAL_MS: u64 = 50;
pub const PIP_CONTROL_BAR_LOGICAL_HEIGHT: f64 = 36.0;

const PIP_DEFAULT_WIDTH: f64 = 420.0;
const PIP_DEFAULT_HEIGHT: f64 = 272.0;
const PIP_MIN_WIDTH: f64 = 300.0;
const PIP_MIN_HEIGHT: f64 = 196.0;
const PIP_OPACITY_INTERACTIVE: f64 = 1.0;
const PIP_OPACITY_CLICK_THROUGH: f64 = 0.4;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PipHoverPayload {
    pub interactive: bool,
    pub opacity: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipWindowBounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub fn is_cursor_in_top_bar(
    cursor_x: i32,
    cursor_y: i32,
    bounds: PipWindowBounds,
    scale_factor: f64,
) -> bool {
    let effective_scale = if scale_factor.is_finite() {
        scale_factor.max(1.0)
    } else {
        1.0
    };
    let bar_px = (PIP_CONTROL_BAR_LOGICAL_HEIGHT * effective_scale).round() as i32;
    let bar_bottom = bounds.top.saturating_add(bar_px).min(bounds.bottom);

    cursor_x >= bounds.left
        && cursor_x < bounds.right
        && cursor_y >= bounds.top
        && cursor_y < bar_bottom
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PipInteractionTracker {
    last_interactive: Option<bool>,
}

impl PipInteractionTracker {
    pub const fn new() -> Self {
        Self {
            last_interactive: None,
        }
    }

    pub fn update(&mut self, interactive: bool) -> Option<PipHoverPayload> {
        if self.last_interactive == Some(interactive) {
            return None;
        }
        self.last_interactive = Some(interactive);
        Some(PipHoverPayload {
            interactive,
            opacity: if interactive {
                PIP_OPACITY_INTERACTIVE
            } else {
                PIP_OPACITY_CLICK_THROUGH
            },
        })
    }
}

#[cfg(target_os = "windows")]
pub fn poll_cursor_and_window_rect(
    window: &tauri::WebviewWindow,
) -> Option<(i32, i32, PipWindowBounds)> {
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};

    let raw_hwnd = window.hwnd().ok()?;
    if raw_hwnd.0.is_null() {
        return None;
    }
    let hwnd = HWND(raw_hwnd.0);

    let mut cursor = POINT::default();
    // SAFETY: `cursor` is a valid, stack-allocated, properly aligned `POINT` live for the call.
    unsafe { GetCursorPos(&mut cursor) }.ok()?;

    let mut rect = RECT::default();
    // SAFETY: `hwnd` was verified non-null above from a live `WebviewWindow`, and `rect` is a
    // valid, stack-allocated, properly aligned `RECT` live for the call.
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;

    Some((
        cursor.x,
        cursor.y,
        PipWindowBounds {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        },
    ))
}

fn emit_pip_state(app: &tauri::AppHandle, enabled: bool) {
    if let Err(err) = app.emit_to("main", PIP_STATE_EVENT, enabled) {
        tracing::warn!(enabled, error = %err, "failed to emit PiP state event to main window");
    }
}

async fn ensure_pip_window(app: &tauri::AppHandle) -> AppResult<tauri::WebviewWindow> {
    if let Some(existing) = app.get_webview_window(PIP_WINDOW_LABEL) {
        let _ = existing.unminimize();
        existing
            .show()
            .map_err(|err| AppError::Windowing(format!("failed to show PiP window: {err}")))?;
        let _ = existing.set_always_on_top(true);
        let _ = existing.set_focus();
        return Ok(existing);
    }

    let window = WebviewWindowBuilder::new(app, PIP_WINDOW_LABEL, WebviewUrl::App("pip/".into()))
        .title("Lectra Mini PiP")
        .inner_size(PIP_DEFAULT_WIDTH, PIP_DEFAULT_HEIGHT)
        .min_inner_size(PIP_MIN_WIDTH, PIP_MIN_HEIGHT)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(true)
        .build()
        .map_err(|err| AppError::Windowing(format!("failed to build PiP window: {err}")))?;

    let app_for_event = app.clone();
    window.on_window_event(move |event| {
        if matches!(
            event,
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
        ) {
            if let Some(app_state) = app_for_event.try_state::<AppState>() {
                app_state.tokens.cancel_subsystem(Subsystem::Pip);
            }
            emit_pip_state(&app_for_event, false);
        }
    });

    Ok(window)
}

#[tauri::command]
pub async fn toggle_pip_mode(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> AppResult<bool> {
    if !enabled {
        state.tokens.cancel_subsystem(Subsystem::Pip);
        if let Some(pip_win) = app.get_webview_window(PIP_WINDOW_LABEL) {
            if let Err(err) = pip_win.close() {
                tracing::warn!(error = %err, "failed to close PiP window; hiding instead");
                let _ = pip_win.hide();
            }
        }
        emit_pip_state(&app, false);
        return Ok(false);
    }

    let pip_win = ensure_pip_window(&app).await?;

    if let Err(err) = pip_win.set_ignore_cursor_events(true) {
        tracing::warn!(error = %err, "failed to initialize PiP click-through mode");
    }

    let mut tracker = PipInteractionTracker::new();
    if let Some(initial) = tracker.update(false) {
        let _ = app.emit_to(PIP_WINDOW_LABEL, PIP_HOVER_EVENT, initial);
    }
    emit_pip_state(&app, true);

    let token = state.tokens.reset_subsystem(Subsystem::Pip);
    let app_handle = app.clone();

    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(PIP_POLL_INTERVAL_MS));
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = token.cancelled() => {
                    tracing::debug!("PiP cursor hitbox polling loop stopped");
                    break;
                }
                _ = interval.tick() => {
                    let Some(window) = app_handle.get_webview_window(PIP_WINDOW_LABEL) else {
                        break;
                    };

                    #[cfg(target_os = "windows")]
                    if let Some((cursor_x, cursor_y, bounds)) = poll_cursor_and_window_rect(&window) {
                        let scale_factor = window.scale_factor().unwrap_or(1.0);
                        let interactive =
                            is_cursor_in_top_bar(cursor_x, cursor_y, bounds, scale_factor);
                        if let Some(payload) = tracker.update(interactive) {
                            if let Err(err) = window.set_ignore_cursor_events(!payload.interactive) {
                                tracing::warn!(
                                    interactive = payload.interactive,
                                    error = %err,
                                    "failed to update PiP cursor passthrough"
                                );
                            }
                            if let Err(err) =
                                app_handle.emit_to(PIP_WINDOW_LABEL, PIP_HOVER_EVENT, payload)
                            {
                                tracing::warn!(error = %err, "failed to emit PiP hover event");
                            }
                        }
                    }

                    #[cfg(not(target_os = "windows"))]
                    let _ = (&window, &mut tracker);
                }
            }
        }
    });

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_BOUNDS: PipWindowBounds = PipWindowBounds {
        left: 100,
        top: 200,
        right: 520,
        bottom: 472,
    };

    #[test]
    fn cursor_hitbox_matches_top_bar_at_1x_scale() {
        assert!(is_cursor_in_top_bar(100, 200, TEST_BOUNDS, 1.0));
        assert!(is_cursor_in_top_bar(310, 218, TEST_BOUNDS, 1.0));
        assert!(is_cursor_in_top_bar(519, 235, TEST_BOUNDS, 1.0));

        assert!(!is_cursor_in_top_bar(310, 236, TEST_BOUNDS, 1.0));
        assert!(!is_cursor_in_top_bar(310, 380, TEST_BOUNDS, 1.0));

        assert!(!is_cursor_in_top_bar(99, 210, TEST_BOUNDS, 1.0));
        assert!(!is_cursor_in_top_bar(520, 210, TEST_BOUNDS, 1.0));
        assert!(!is_cursor_in_top_bar(310, 199, TEST_BOUNDS, 1.0));
    }

    #[test]
    fn cursor_hitbox_scales_top_bar_height_at_1_5x_dpi() {
        assert!(is_cursor_in_top_bar(100, 200, TEST_BOUNDS, 1.5));
        assert!(is_cursor_in_top_bar(310, 236, TEST_BOUNDS, 1.5));
        assert!(is_cursor_in_top_bar(519, 253, TEST_BOUNDS, 1.5));

        assert!(!is_cursor_in_top_bar(310, 254, TEST_BOUNDS, 1.5));
        assert!(!is_cursor_in_top_bar(310, 420, TEST_BOUNDS, 1.5));

        assert!(!is_cursor_in_top_bar(99, 220, TEST_BOUNDS, 1.5));
        assert!(!is_cursor_in_top_bar(520, 220, TEST_BOUNDS, 1.5));
        assert!(!is_cursor_in_top_bar(310, 199, TEST_BOUNDS, 1.5));
    }

    #[test]
    fn cursor_hitbox_clamps_sub_1x_and_non_finite_scale_factors() {
        assert!(is_cursor_in_top_bar(200, 235, TEST_BOUNDS, 0.5));
        assert!(!is_cursor_in_top_bar(200, 236, TEST_BOUNDS, 0.5));
        assert!(is_cursor_in_top_bar(200, 235, TEST_BOUNDS, f64::NAN));
        assert!(!is_cursor_in_top_bar(200, 236, TEST_BOUNDS, f64::NAN));
    }

    #[test]
    fn interaction_tracker_emits_strictly_on_state_transitions() {
        let mut tracker = PipInteractionTracker::new();

        assert_eq!(
            tracker.update(false),
            Some(PipHoverPayload {
                interactive: false,
                opacity: 0.4,
            })
        );
        assert_eq!(tracker.update(false), None);
        assert_eq!(tracker.update(false), None);

        assert_eq!(
            tracker.update(true),
            Some(PipHoverPayload {
                interactive: true,
                opacity: 1.0,
            })
        );
        assert_eq!(tracker.update(true), None);
        assert_eq!(tracker.update(true), None);

        assert_eq!(
            tracker.update(false),
            Some(PipHoverPayload {
                interactive: false,
                opacity: 0.4,
            })
        );
        assert_eq!(tracker.update(false), None);
    }
}
