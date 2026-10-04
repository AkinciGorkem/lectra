use std::time::Duration;

use chrono::{Local, Timelike};
use rusqlite::params;
use tauri::Manager;
use tokio_util::sync::CancellationToken;

use crate::db::Database;
use crate::downloader::metered::{self, NetworkCostKind};
use crate::downloader::{read_settings, DownloaderRuntime};
use crate::error::AppResult;
use crate::state::{AppState, DownloaderSettings, Subsystem};

pub const SCHEDULER_POLL_INTERVAL: Duration = Duration::from_secs(15);
pub const METERED_PAUSE_ERROR: &str = "Paused on metered network";

pub fn is_hour_in_window(hour: u8, start_hour: u8, end_hour: u8) -> bool {
    if hour >= 24 {
        return false;
    }
    if start_hour == end_hour {
        return true;
    }
    if start_hour < end_hour {
        hour >= start_hour && hour < end_hour
    } else {
        hour >= start_hour || hour < end_hour
    }
}

pub fn reconcile_night_queue(
    db: &Database,
    settings: &DownloaderSettings,
    current_hour: u8,
) -> AppResult<usize> {
    if !settings.night_window_enabled {
        return Ok(0);
    }

    let (from_status, to_status) = if is_hour_in_window(
        current_hour,
        settings.night_start_hour,
        settings.night_end_hour,
    ) {
        ("scheduled_night", "pending")
    } else {
        ("pending", "scheduled_night")
    };

    db.with_conn(|conn| {
        Ok(conn.execute(
            "UPDATE download_queue SET status = ?1 WHERE status = ?2",
            params![to_status, from_status],
        )?)
    })
}

pub fn apply_metered_guard(
    db: &Database,
    runtime: &DownloaderRuntime,
    settings: &DownloaderSettings,
    cost: NetworkCostKind,
) -> AppResult<bool> {
    let should_pause = settings.pause_on_metered && cost.is_metered();
    let was_paused = runtime.is_paused_for_metered();

    if should_pause {
        runtime.set_paused_for_metered(true);

        // Update queue rows before cancelling item tokens so worker cancellation sees 'paused'
        // and preserves the metered pause reason.
        let paused_rows = db.with_tx(|tx| {
            let rows = tx.execute(
                "UPDATE download_queue
                 SET status = 'paused', last_error = ?1
                 WHERE status = 'active'",
                params![METERED_PAUSE_ERROR],
            )?;
            if rows > 0 {
                tx.execute(
                    "UPDATE lectures
                     SET offline_status = 'queued'
                     WHERE id IN (
                         SELECT lecture_id
                         FROM download_queue
                         WHERE status = 'paused' AND last_error = ?1
                     ) AND offline_status = 'downloading'",
                    params![METERED_PAUSE_ERROR],
                )?;
            }
            Ok(rows)
        })?;

        let cancelled_tokens = runtime.cancel_all_active_items();
        if !was_paused || paused_rows > 0 || cancelled_tokens > 0 {
            runtime.broadcast_telemetry(db, settings);
            return Ok(true);
        }
        return Ok(false);
    }

    if was_paused {
        db.with_tx(|tx| {
            let resumed = tx.execute(
                "UPDATE download_queue
                 SET status = 'pending', last_error = NULL
                 WHERE status = 'paused' AND last_error = ?1",
                params![METERED_PAUSE_ERROR],
            )?;
            if resumed > 0 {
                tx.execute(
                    "UPDATE lectures
                     SET offline_status = 'queued'
                     WHERE id IN (
                         SELECT lecture_id FROM download_queue WHERE status = 'pending'
                     ) AND offline_status NOT IN ('complete', 'downloading')",
                    [],
                )?;
            }
            Ok(())
        })?;

        runtime.set_paused_for_metered(false);
        runtime.broadcast_telemetry(db, settings);
        return Ok(true);
    }

    Ok(false)
}

pub fn spawn_night_and_metered_scheduler(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        tracing::warn!("AppState unavailable during setup; download scheduler not started");
        return;
    };

    let state = state.inner().clone();
    let cancel = state.tokens.subsystem_child(Subsystem::Scheduler);

    tauri::async_runtime::spawn(async move {
        run_scheduler_loop(state, cancel).await;
    });
}

async fn run_scheduler_loop(state: AppState, cancel: CancellationToken) {
    let wake = state.downloader.scheduler_notify_handle();

    loop {
        if cancel.is_cancelled() {
            break;
        }

        let settings = read_settings(&state);
        let cost = tokio::task::spawn_blocking(metered::detect_network_cost)
            .await
            .unwrap_or(NetworkCostKind::Unknown);

        if let Err(err) = apply_metered_guard(&state.db, &state.downloader, &settings, cost) {
            tracing::warn!(error = %err, "metered network guard check failed");
        }

        let current_hour = Local::now().hour() as u8;
        match reconcile_night_queue(&state.db, &settings, current_hour) {
            Ok(changed) if changed > 0 => {
                if is_hour_in_window(
                    current_hour,
                    settings.night_start_hour,
                    settings.night_end_hour,
                ) {
                    state.downloader.notify_worker();
                }
                state.downloader.broadcast_telemetry(&state.db, &settings);
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(error = %err, "night download window reconciliation failed");
            }
        }

        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = wake.notified() => {}
            _ = tokio::time::sleep(SCHEDULER_POLL_INTERVAL) => {}
        }
    }

    tracing::info!("download night/metered scheduler stopped cleanly");
}
