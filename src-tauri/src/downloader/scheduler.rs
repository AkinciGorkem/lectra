use std::time::Duration;

use chrono::{Local, Timelike};
use rusqlite::params;
use tauri::Manager;
use tokio_util::sync::CancellationToken;

use crate::db::Database;
use crate::downloader::metered::{self, NetworkCostKind};
use crate::downloader::{read_settings, DownloaderRuntime, QueueStatus};
use crate::error::AppResult;
use crate::state::{AppState, DownloaderSettings, Subsystem};

pub const SCHEDULER_POLL_INTERVAL: Duration = Duration::from_secs(15);
pub const METERED_PAUSE_ERROR: &str = "Paused on metered network";

#[must_use]
pub const fn is_hour_in_window(hour: u8, start_hour: u8, end_hour: u8) -> bool {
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

/// Promotes `scheduled_night` items to `pending` inside the night window, or demotes `pending`
/// items to `scheduled_night` outside the window when `night_window_enabled` is true.
///
/// # Errors
///
/// Returns an `AppError::Database` if updating the queue rows fails.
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
        (QueueStatus::ScheduledNight, QueueStatus::Pending)
    } else {
        (QueueStatus::Pending, QueueStatus::ScheduledNight)
    };
    debug_assert!(from_status.can_transition(to_status));

    db.with_conn(|conn| {
        Ok(conn.execute(
            "UPDATE download_queue SET status = ?1 WHERE status = ?2",
            params![to_status.as_db_str(), from_status.as_db_str()],
        )?)
    })
}

/// Pauses active downloads when `pause_on_metered` is enabled on a metered connection, and
/// resumes metered-paused downloads when returning to an unrestricted connection.
///
/// # Errors
///
/// Returns an `AppError::Database` if updating queue or lecture rows fails.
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
                 SET status = ?1, last_error = ?2
                 WHERE status = ?3",
                params![
                    QueueStatus::Paused.as_db_str(),
                    METERED_PAUSE_ERROR,
                    QueueStatus::Active.as_db_str(),
                ],
            )?;
            if rows > 0 {
                tx.execute(
                    "UPDATE lectures
                     SET offline_status = 'queued'
                     WHERE id IN (
                         SELECT lecture_id
                         FROM download_queue
                         WHERE status = ?1 AND last_error = ?2
                     ) AND offline_status = 'downloading'",
                    params![QueueStatus::Paused.as_db_str(), METERED_PAUSE_ERROR],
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
                 SET status = ?1, last_error = NULL
                 WHERE status = ?2 AND last_error = ?3",
                params![
                    QueueStatus::Pending.as_db_str(),
                    QueueStatus::Paused.as_db_str(),
                    METERED_PAUSE_ERROR,
                ],
            )?;
            if resumed > 0 {
                tx.execute(
                    "UPDATE lectures
                     SET offline_status = 'queued'
                     WHERE id IN (
                         SELECT lecture_id FROM download_queue WHERE status = ?1
                     ) AND offline_status NOT IN ('complete', 'downloading')",
                    params![QueueStatus::Pending.as_db_str()],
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

        let current_hour = u8::try_from(Local::now().hour()).unwrap_or(0);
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
            () = cancel.cancelled() => break,
            () = wake.notified() => {}
            () = tokio::time::sleep(SCHEDULER_POLL_INTERVAL) => {}
        }
    }

    tracing::info!("download night/metered scheduler stopped cleanly");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_queue_fixtures(db: &Database) {
        db.with_tx(|tx| {
            tx.execute(
                "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                 VALUES ('acc-1', 'Personal', 'personal', 'www', 'key-1')",
                [],
            )?;
            tx.execute(
                "INSERT INTO courses (id, account_id, title, is_drm_flagged)
                 VALUES (100, 'acc-1', 'Rust Course', 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title, is_pruned)
                 VALUES (10, 100, 'acc-1', 1, 'Intro', 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, is_drm_protected, offline_status)
                 VALUES (1001, 10, 100, 'acc-1', 1, 'L1', 'Video', 0, 'queued'),
                        (1002, 10, 100, 'acc-1', 2, 'L2', 'Video', 0, 'downloading'),
                        (1003, 10, 100, 'acc-1', 3, 'L3', 'Video', 0, 'queued')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn insert_queue_row(db: &Database, lecture_id: i64, status: QueueStatus, err: Option<&str>) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO download_queue (lecture_id, status, last_error)
                 VALUES (?1, ?2, ?3)",
                params![lecture_id, status.as_db_str(), err],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn fetch_status(db: &Database, lecture_id: i64) -> (QueueStatus, Option<String>) {
        db.with_conn(|conn| {
            let (raw, err): (String, Option<String>) = conn.query_row(
                "SELECT status, last_error FROM download_queue WHERE lecture_id = ?1",
                params![lecture_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((QueueStatus::from_db_str(&raw).unwrap(), err))
        })
        .unwrap()
    }

    #[test]
    fn hour_window_handles_daytime_midnight_wrap_equal_bounds_and_invalid_hours() {
        assert!(!is_hour_in_window(0, 1, 6));
        assert!(is_hour_in_window(1, 1, 6));
        assert!(is_hour_in_window(5, 1, 6));
        assert!(!is_hour_in_window(6, 1, 6));

        assert!(!is_hour_in_window(22, 23, 5));
        assert!(is_hour_in_window(23, 23, 5));
        assert!(is_hour_in_window(0, 23, 5));
        assert!(is_hour_in_window(4, 23, 5));
        assert!(!is_hour_in_window(5, 23, 5));

        for hour in 0..24 {
            assert!(is_hour_in_window(hour, 3, 3));
        }
        assert!(!is_hour_in_window(24, 0, 0));
    }

    #[test]
    fn reconcile_night_queue_promotes_inside_window_and_demotes_outside() {
        let db = Database::open_in_memory().unwrap();
        seed_queue_fixtures(&db);
        insert_queue_row(&db, 1001, QueueStatus::ScheduledNight, None);
        insert_queue_row(&db, 1002, QueueStatus::Paused, None);

        let mut settings = DownloaderSettings {
            night_window_enabled: false,
            night_start_hour: 1,
            night_end_hour: 6,
            ..DownloaderSettings::default()
        };

        assert_eq!(reconcile_night_queue(&db, &settings, 2).unwrap(), 0);
        assert_eq!(fetch_status(&db, 1001).0, QueueStatus::ScheduledNight);

        settings.night_window_enabled = true;

        assert_eq!(reconcile_night_queue(&db, &settings, 0).unwrap(), 0);
        assert_eq!(fetch_status(&db, 1001).0, QueueStatus::ScheduledNight);

        assert_eq!(reconcile_night_queue(&db, &settings, 1).unwrap(), 1);
        assert_eq!(fetch_status(&db, 1001).0, QueueStatus::Pending);
        assert_eq!(fetch_status(&db, 1002).0, QueueStatus::Paused);

        assert_eq!(reconcile_night_queue(&db, &settings, 6).unwrap(), 1);
        assert_eq!(fetch_status(&db, 1001).0, QueueStatus::ScheduledNight);
        assert_eq!(fetch_status(&db, 1002).0, QueueStatus::Paused);
    }

    #[test]
    fn metered_guard_pauses_active_on_metered_costs_and_resumes_on_unrestricted() {
        for metered_cost in [
            NetworkCostKind::Fixed,
            NetworkCostKind::Variable,
            NetworkCostKind::Roaming,
        ] {
            let db = Database::open_in_memory().unwrap();
            seed_queue_fixtures(&db);
            insert_queue_row(&db, 1002, QueueStatus::Active, None);
            insert_queue_row(&db, 1003, QueueStatus::Paused, Some("User paused"));

            let runtime = DownloaderRuntime::new();
            let root = CancellationToken::new();
            let active_token = runtime.register_item_token(1002, &root);

            let settings = DownloaderSettings {
                pause_on_metered: true,
                ..DownloaderSettings::default()
            };

            assert!(apply_metered_guard(&db, &runtime, &settings, metered_cost).unwrap());
            assert!(runtime.is_paused_for_metered());
            assert!(active_token.is_cancelled());
            assert_eq!(
                fetch_status(&db, 1002),
                (QueueStatus::Paused, Some(METERED_PAUSE_ERROR.to_string()))
            );
            assert_eq!(
                fetch_status(&db, 1003),
                (QueueStatus::Paused, Some("User paused".to_string()))
            );

            assert!(
                apply_metered_guard(&db, &runtime, &settings, NetworkCostKind::Unrestricted)
                    .unwrap()
            );
            assert!(!runtime.is_paused_for_metered());
            assert_eq!(fetch_status(&db, 1002), (QueueStatus::Pending, None));
            assert_eq!(
                fetch_status(&db, 1003),
                (QueueStatus::Paused, Some("User paused".to_string()))
            );
        }
    }
}
