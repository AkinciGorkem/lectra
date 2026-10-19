pub mod metered;
pub mod range;
pub mod rate_limit;
pub mod scheduler;
pub mod storage;
pub mod transcode;
pub mod vault;
pub mod worker;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use chrono::{DateTime, Local};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Notify};
use tokio_util::sync::CancellationToken;

use crate::db::Database;
use crate::downloader::rate_limit::TokenBucket;
use crate::error::{AppError, AppResult};
use crate::state::{AppState, DownloaderSettings, Subsystem};

const TELEMETRY_CHANNEL_CAPACITY: usize = 64;
const DEFAULT_TARGET_RESOLUTION: u32 = 1080;
const MIN_CONCURRENT_DOWNLOADS: usize = 1;
const MAX_CONCURRENT_DOWNLOADS: usize = 6;
const PRIORITY_BOOST_STEP: i64 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRequestDto {
    pub course_id: i64,
    pub account_id: String,
    pub lecture_ids: Option<Vec<i64>>,
    pub section_range: Option<String>,
    pub target_resolution: Option<u32>,
    pub include_subtitles: Option<bool>,
    pub include_attachments: Option<bool>,
    pub compress_hevc: Option<bool>,
    pub schedule_night: Option<bool>,
    pub priority: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueStatus {
    Pending,
    ScheduledNight,
    Active,
    Paused,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueTransition {
    SetStatus {
        next: QueueStatus,
        clear_error: bool,
        notify_worker: bool,
    },
    BoostPriority,
    Remove,
    NoOp,
}

impl QueueStatus {
    #[must_use]
    pub const fn as_db_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::ScheduledNight => "scheduled_night",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    #[must_use]
    pub fn from_db_str(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(Self::Pending),
            "scheduled_night" => Some(Self::ScheduledNight),
            "active" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    #[must_use]
    pub const fn can_transition(self, target: Self) -> bool {
        match self {
            Self::Pending => matches!(
                target,
                Self::Active | Self::ScheduledNight | Self::Paused | Self::Failed
            ),
            Self::ScheduledNight => matches!(target, Self::Pending | Self::Paused),
            Self::Active => matches!(
                target,
                Self::Pending | Self::Paused | Self::Completed | Self::Failed
            ),
            Self::Paused | Self::Failed | Self::Completed => matches!(target, Self::Pending),
        }
    }

    #[must_use]
    pub const fn apply_action(self, action: QueueAction) -> QueueTransition {
        match action {
            QueueAction::Pause => match self {
                Self::Pending | Self::ScheduledNight | Self::Active => QueueTransition::SetStatus {
                    next: Self::Paused,
                    clear_error: false,
                    notify_worker: false,
                },
                Self::Paused | Self::Completed | Self::Failed => QueueTransition::NoOp,
            },
            QueueAction::Resume => match self {
                Self::Paused | Self::ScheduledNight | Self::Failed => QueueTransition::SetStatus {
                    next: Self::Pending,
                    clear_error: false,
                    notify_worker: true,
                },
                Self::Pending | Self::Active | Self::Completed => QueueTransition::NoOp,
            },
            QueueAction::Retry => QueueTransition::SetStatus {
                next: Self::Pending,
                clear_error: true,
                notify_worker: true,
            },
            QueueAction::Prioritize => QueueTransition::BoostPriority,
            QueueAction::Cancel => QueueTransition::Remove,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueAction {
    Pause,
    Resume,
    Cancel,
    Retry,
    Prioritize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloaderSettingsDto {
    pub max_bandwidth_kbps: u64,
    pub night_window_enabled: bool,
    pub night_start_hour: u8,
    pub night_end_hour: u8,
    pub pause_on_metered: bool,
    pub archive_dir: String,
    pub max_concurrent: usize,
}

impl From<&DownloaderSettings> for DownloaderSettingsDto {
    fn from(settings: &DownloaderSettings) -> Self {
        Self {
            max_bandwidth_kbps: settings.max_bandwidth_kbps,
            night_window_enabled: settings.night_window_enabled,
            night_start_hour: settings.night_start_hour,
            night_end_hour: settings.night_end_hour,
            pause_on_metered: settings.pause_on_metered,
            archive_dir: settings.archive_dir.to_string_lossy().into_owned(),
            max_concurrent: settings.max_concurrent,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItemTelemetryDto {
    pub queue_id: i64,
    pub lecture_id: i64,
    pub course_id: i64,
    pub lecture_title: String,
    pub status: QueueStatus,
    pub bytes_downloaded: u64,
    pub target_resolution: i64,
    pub retry_count: i64,
    pub last_error: Option<String>,
    pub speed_kbps: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueTelemetryDto {
    pub items: Vec<QueueItemTelemetryDto>,
    pub active_count: usize,
    pub pending_count: usize,
    pub paused_for_metered: bool,
    pub night_window_open: bool,
    pub total_speed_kbps: u64,
}

pub struct DownloaderRuntime {
    telemetry_tx: broadcast::Sender<QueueTelemetryDto>,
    notify: Arc<Notify>,
    scheduler_notify: Arc<Notify>,
    active_speeds_kbps: Arc<RwLock<HashMap<i64, u64>>>,
    paused_for_metered: Arc<AtomicBool>,
    item_tokens: Arc<Mutex<HashMap<i64, CancellationToken>>>,
    rate_limiter: Arc<TokenBucket>,
}

impl fmt::Debug for DownloaderRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let active_items = self
            .active_speeds_kbps
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("DownloaderRuntime")
            .field("active_items", &active_items)
            .field("paused_for_metered", &self.is_paused_for_metered())
            .field("max_bandwidth_kbps", &self.rate_limiter.limit_kbps())
            .finish_non_exhaustive()
    }
}

impl Default for DownloaderRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl DownloaderRuntime {
    #[must_use]
    pub fn new() -> Self {
        let (telemetry_tx, _) = broadcast::channel(TELEMETRY_CHANNEL_CAPACITY);
        Self {
            telemetry_tx,
            notify: Arc::new(Notify::new()),
            scheduler_notify: Arc::new(Notify::new()),
            active_speeds_kbps: Arc::new(RwLock::new(HashMap::new())),
            paused_for_metered: Arc::new(AtomicBool::new(false)),
            item_tokens: Arc::new(Mutex::new(HashMap::new())),
            rate_limiter: Arc::new(TokenBucket::new(0)),
        }
    }

    pub fn notify_worker(&self) {
        self.notify.notify_one();
    }

    #[must_use]
    pub fn notify_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.notify)
    }

    pub fn notify_scheduler(&self) {
        self.scheduler_notify.notify_one();
    }

    #[must_use]
    pub fn scheduler_notify_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.scheduler_notify)
    }

    #[must_use]
    pub fn rate_limiter(&self) -> Arc<TokenBucket> {
        Arc::clone(&self.rate_limiter)
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<QueueTelemetryDto> {
        self.telemetry_tx.subscribe()
    }

    #[must_use]
    pub fn is_paused_for_metered(&self) -> bool {
        self.paused_for_metered.load(Ordering::SeqCst)
    }

    pub fn set_paused_for_metered(&self, paused: bool) {
        self.paused_for_metered.store(paused, Ordering::SeqCst);
        if !paused {
            self.notify_worker();
        }
    }

    pub fn set_active_speed(&self, lecture_id: i64, speed_kbps: u64) {
        let mut guard = self
            .active_speeds_kbps
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        guard.insert(lecture_id, speed_kbps);
    }

    pub fn clear_active_speed(&self, lecture_id: i64) {
        let mut guard = self
            .active_speeds_kbps
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        guard.remove(&lecture_id);
    }

    pub fn register_item_token(
        &self,
        lecture_id: i64,
        parent: &CancellationToken,
    ) -> CancellationToken {
        let child = parent.child_token();
        let mut guard = self
            .item_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(previous) = guard.insert(lecture_id, child.clone()) {
            previous.cancel();
        }
        child
    }

    pub fn cancel_item(&self, lecture_id: i64) {
        let token = {
            let mut guard = self
                .item_tokens
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.remove(&lecture_id)
        };
        if let Some(token) = token {
            token.cancel();
        }
    }

    pub fn clear_item_token(&self, lecture_id: i64) {
        let mut guard = self
            .item_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.remove(&lecture_id);
    }

    pub fn cancel_all_active_items(&self) -> usize {
        let tokens: Vec<CancellationToken> = {
            let mut guard = self
                .item_tokens
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.drain().map(|(_, token)| token).collect()
        };
        let count = tokens.len();
        for token in tokens {
            token.cancel();
        }
        self.active_speeds_kbps
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        count
    }

    /// Builds a telemetry snapshot of the download queue at the current local time.
    ///
    /// # Errors
    ///
    /// Returns `AppError::Database` if querying `download_queue` fails.
    pub fn snapshot(
        &self,
        db: &Database,
        settings: &DownloaderSettings,
    ) -> AppResult<QueueTelemetryDto> {
        self.snapshot_at(db, settings, Local::now())
    }

    /// Builds a telemetry snapshot of the download queue evaluated at `now`.
    ///
    /// # Errors
    ///
    /// Returns `AppError::Database` if querying `download_queue` fails or contains an unknown status.
    pub fn snapshot_at(
        &self,
        db: &Database,
        settings: &DownloaderSettings,
        now: DateTime<Local>,
    ) -> AppResult<QueueTelemetryDto> {
        let speeds = self
            .active_speeds_kbps
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();

        let items = db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT
                    dq.id,
                    dq.lecture_id,
                    l.course_id,
                    l.title,
                    dq.status,
                    dq.bytes_downloaded,
                    dq.target_resolution,
                    dq.retry_count,
                    dq.last_error
                 FROM download_queue dq
                 INNER JOIN lectures l ON l.id = dq.lecture_id
                 ORDER BY
                    CASE dq.status
                        WHEN 'active' THEN 0
                        WHEN 'pending' THEN 1
                        WHEN 'scheduled_night' THEN 2
                        WHEN 'paused' THEN 3
                        WHEN 'failed' THEN 4
                        WHEN 'completed' THEN 5
                        ELSE 6
                    END ASC,
                    dq.priority DESC,
                    dq.id ASC",
            )?;

            let rows = stmt.query_map([], |row| {
                let lecture_id: i64 = row.get(1)?;
                let status_raw: String = row.get(4)?;
                let status = QueueStatus::from_db_str(&status_raw).ok_or_else(|| {
                    rusqlite::Error::FromSqlConversionFailure(
                        4,
                        rusqlite::types::Type::Text,
                        format!("unknown download_queue status '{status_raw}'").into(),
                    )
                })?;
                let bytes_raw: i64 = row.get(5)?;
                let speed_kbps = if status == QueueStatus::Active {
                    speeds.get(&lecture_id).copied().unwrap_or(0)
                } else {
                    0
                };

                Ok(QueueItemTelemetryDto {
                    queue_id: row.get(0)?,
                    lecture_id,
                    course_id: row.get(2)?,
                    lecture_title: row.get(3)?,
                    status,
                    bytes_downloaded: u64::try_from(bytes_raw.max(0)).unwrap_or(0),
                    target_resolution: row.get(6)?,
                    retry_count: row.get(7)?,
                    last_error: row.get(8)?,
                    speed_kbps,
                })
            })?;

            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;

        let mut active_count = 0usize;
        let mut pending_count = 0usize;
        let mut total_speed_kbps = 0u64;

        for item in &items {
            match item.status {
                QueueStatus::Active => {
                    active_count += 1;
                    total_speed_kbps = total_speed_kbps.saturating_add(item.speed_kbps);
                }
                QueueStatus::Pending => pending_count += 1,
                QueueStatus::ScheduledNight
                | QueueStatus::Paused
                | QueueStatus::Completed
                | QueueStatus::Failed => {}
            }
        }

        Ok(QueueTelemetryDto {
            items,
            active_count,
            pending_count,
            paused_for_metered: self.is_paused_for_metered(),
            night_window_open: settings.is_download_window_open(now),
            total_speed_kbps,
        })
    }

    pub fn broadcast_telemetry(&self, db: &Database, settings: &DownloaderSettings) {
        if self.telemetry_tx.receiver_count() == 0 {
            return;
        }
        match self.snapshot(db, settings) {
            Ok(snapshot) => {
                let _ = self.telemetry_tx.send(snapshot);
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to build download telemetry snapshot");
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TargetLecture {
    id: i64,
    is_drm_protected: bool,
    course_is_drm_flagged: bool,
}

fn read_settings(state: &AppState) -> DownloaderSettings {
    state
        .downloader_settings
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn collect_target_lectures(
    tx: &rusqlite::Transaction<'_>,
    course_id: i64,
    account_id: &str,
    explicit_ids: Option<&[i64]>,
    parsed_sections: Option<&[u32]>,
) -> AppResult<Vec<TargetLecture>> {
    let mut seen = HashSet::new();
    let mut targets = Vec::new();

    if let Some(ids) = explicit_ids {
        let mut stmt = tx.prepare(
            "SELECT l.id, l.is_drm_protected, c.is_drm_flagged
             FROM lectures l
             INNER JOIN courses c
                 ON c.id = l.course_id AND c.account_id = l.account_id
             WHERE l.id = ?1 AND l.course_id = ?2 AND l.account_id = ?3",
        )?;

        for &lecture_id in ids {
            if !seen.insert(lecture_id) {
                continue;
            }
            let row = stmt
                .query_row(params![lecture_id, course_id, account_id], |r| {
                    Ok(TargetLecture {
                        id: r.get(0)?,
                        is_drm_protected: r.get::<_, i64>(1)? != 0,
                        course_is_drm_flagged: r.get::<_, i64>(2)? != 0,
                    })
                })
                .optional()?;

            let target = row.ok_or_else(|| {
                AppError::NotFound(format!(
                    "lecture {lecture_id} not found in course {course_id}"
                ))
            })?;
            targets.push(target);
        }
    }

    if let Some(section_indices) = parsed_sections {
        let wanted: HashSet<u32> = section_indices.iter().copied().collect();
        let mut stmt = tx.prepare(
            "SELECT l.id, s.object_index, l.is_drm_protected, c.is_drm_flagged
             FROM lectures l
             INNER JOIN sections s ON s.id = l.section_id
             INNER JOIN courses c
                 ON c.id = l.course_id AND c.account_id = l.account_id
             WHERE s.course_id = ?1
               AND s.account_id = ?2
               AND s.is_pruned = 0
             ORDER BY s.object_index ASC, l.object_index ASC, l.id ASC",
        )?;

        let rows = stmt.query_map(params![course_id, account_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)? != 0,
                r.get::<_, i64>(3)? != 0,
            ))
        })?;

        for entry in rows {
            let (id, section_index, is_drm_protected, course_is_drm_flagged) = entry?;
            let matches_range = u32::try_from(section_index).is_ok_and(|idx| wanted.contains(&idx));
            if matches_range && seen.insert(id) {
                targets.push(TargetLecture {
                    id,
                    is_drm_protected,
                    course_is_drm_flagged,
                });
            }
        }
    }

    Ok(targets)
}

struct QueueInsertOptions {
    target_resolution: u32,
    include_subtitles: bool,
    include_attachments: bool,
    compress_hevc: bool,
    priority: i32,
    initial_status: QueueStatus,
}

fn upsert_queue_targets(
    tx: &rusqlite::Transaction<'_>,
    targets: &[TargetLecture],
    opts: &QueueInsertOptions,
) -> AppResult<Vec<i64>> {
    for target in targets {
        if target.is_drm_protected || target.course_is_drm_flagged {
            return Err(AppError::DrmProtectedLiveOnly {
                lecture_id: target.id,
            });
        }
    }

    let mut enqueued = Vec::with_capacity(targets.len());
    for target in targets {
        tx.execute(
            "INSERT INTO download_queue (
                lecture_id,
                target_resolution,
                include_subtitles,
                include_attachments,
                compress_hevc,
                priority,
                bytes_downloaded,
                status,
                retry_count,
                last_error
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, 0, NULL)
             ON CONFLICT(lecture_id) DO UPDATE SET
                target_resolution = excluded.target_resolution,
                include_subtitles = excluded.include_subtitles,
                include_attachments = excluded.include_attachments,
                compress_hevc = excluded.compress_hevc,
                priority = excluded.priority,
                status = CASE
                    WHEN download_queue.status = ?8 THEN ?8
                    ELSE excluded.status
                END,
                last_error = NULL",
            params![
                target.id,
                i64::from(opts.target_resolution),
                i64::from(opts.include_subtitles),
                i64::from(opts.include_attachments),
                i64::from(opts.compress_hevc),
                i64::from(opts.priority),
                opts.initial_status.as_db_str(),
                QueueStatus::Active.as_db_str(),
            ],
        )?;

        tx.execute(
            "UPDATE lectures
             SET offline_status = 'queued'
             WHERE id = ?1 AND offline_status != 'downloading'",
            params![target.id],
        )?;

        enqueued.push(target.id);
    }

    Ok(enqueued)
}

/// Validates and atomically enqueues lectures into `download_queue` evaluated at `now`.
///
/// # Errors
///
/// Returns `AppError::InvalidInput` for invalid request fields or section ranges,
/// `AppError::NotFound` if requested lectures do not exist, `AppError::DrmProtectedLiveOnly`
/// if any target lecture or course is DRM-flagged, or `AppError::Database` on SQL failure.
pub fn enqueue_download_with_clock(
    state: &AppState,
    request: &DownloadRequestDto,
    now: DateTime<Local>,
) -> AppResult<Vec<i64>> {
    if request.course_id <= 0 {
        return Err(AppError::InvalidInput(format!(
            "course_id must be positive, got {}",
            request.course_id
        )));
    }
    let account_id = request.account_id.trim();
    if account_id.is_empty() {
        return Err(AppError::InvalidInput(
            "account_id must not be empty".to_string(),
        ));
    }

    let target_resolution = request
        .target_resolution
        .unwrap_or(DEFAULT_TARGET_RESOLUTION);
    if target_resolution == 0 {
        return Err(AppError::InvalidInput(
            "target_resolution must be positive".to_string(),
        ));
    }

    let explicit_ids = request.lecture_ids.as_deref().filter(|ids| !ids.is_empty());
    let parsed_sections = match request.section_range.as_deref() {
        Some(raw) => Some(range::parse_section_ranges(raw)?),
        None => None,
    };

    if explicit_ids.is_none() && parsed_sections.is_none() {
        return Err(AppError::InvalidInput(
            "either lecture_ids or section_range must be provided".to_string(),
        ));
    }

    let settings = read_settings(state);
    let should_schedule_night = request.schedule_night.unwrap_or(false)
        || (settings.night_window_enabled && !settings.is_download_window_open(now));
    let initial_status = if should_schedule_night {
        QueueStatus::ScheduledNight
    } else {
        QueueStatus::Pending
    };

    let insert_opts = QueueInsertOptions {
        target_resolution,
        include_subtitles: request.include_subtitles.unwrap_or(true),
        include_attachments: request.include_attachments.unwrap_or(true),
        compress_hevc: request.compress_hevc.unwrap_or(false),
        priority: request.priority.unwrap_or(0),
        initial_status,
    };

    let enqueued_ids = state.db.with_tx(|tx| {
        let targets = collect_target_lectures(
            tx,
            request.course_id,
            account_id,
            explicit_ids,
            parsed_sections.as_deref(),
        )?;

        if targets.is_empty() {
            return Err(AppError::NotFound(format!(
                "no matching lectures found for course {}",
                request.course_id
            )));
        }

        upsert_queue_targets(tx, &targets, &insert_opts)
    })?;

    if initial_status == QueueStatus::Pending {
        state.downloader.notify_worker();
    }
    state.downloader.broadcast_telemetry(&state.db, &settings);

    Ok(enqueued_ids)
}

fn apply_queue_transition_tx(
    tx: &rusqlite::Transaction<'_>,
    lecture_id: i64,
    current: QueueStatus,
    transition: QueueTransition,
) -> AppResult<(bool, bool)> {
    match transition {
        QueueTransition::SetStatus {
            next,
            clear_error,
            notify_worker,
        } => {
            let sql = if clear_error {
                "UPDATE download_queue SET status = ?1, last_error = NULL WHERE lecture_id = ?2"
            } else {
                "UPDATE download_queue SET status = ?1 WHERE lecture_id = ?2"
            };
            tx.execute(sql, params![next.as_db_str(), lecture_id])?;

            let lecture_sql = match next {
                QueueStatus::Paused => Some(
                    "UPDATE lectures SET offline_status = 'queued' \
                     WHERE id = ?1 AND offline_status = 'downloading'",
                ),
                QueueStatus::Pending if clear_error => {
                    Some("UPDATE lectures SET offline_status = 'queued' WHERE id = ?1")
                }
                QueueStatus::Pending => Some(
                    "UPDATE lectures SET offline_status = 'queued' \
                     WHERE id = ?1 AND offline_status NOT IN ('complete', 'downloading')",
                ),
                QueueStatus::ScheduledNight
                | QueueStatus::Active
                | QueueStatus::Completed
                | QueueStatus::Failed => None,
            };
            if let Some(stmt) = lecture_sql {
                tx.execute(stmt, params![lecture_id])?;
            }

            Ok((
                current == QueueStatus::Active && next != QueueStatus::Active,
                notify_worker,
            ))
        }
        QueueTransition::BoostPriority => {
            tx.execute(
                "UPDATE download_queue SET priority = priority + ?2 WHERE lecture_id = ?1",
                params![lecture_id, PRIORITY_BOOST_STEP],
            )?;
            Ok((false, true))
        }
        QueueTransition::Remove => {
            tx.execute(
                "DELETE FROM download_queue WHERE lecture_id = ?1",
                params![lecture_id],
            )?;
            tx.execute(
                "UPDATE lectures SET offline_status = 'none' \
                 WHERE id = ?1 AND offline_status != 'complete'",
                params![lecture_id],
            )?;
            Ok((true, false))
        }
        QueueTransition::NoOp => Ok((false, false)),
    }
}

/// Applies a typed `QueueAction` transition to an existing queue item in `state`.
///
/// # Errors
///
/// Returns `AppError::NotFound` if the lecture is not in `download_queue`, `AppError::Download`
/// if the stored status is unrecognized, or `AppError::Database` on SQL failure.
pub fn control_download_item_in_state(
    state: &AppState,
    lecture_id: i64,
    action: QueueAction,
) -> AppResult<()> {
    let settings = read_settings(state);

    let (should_cancel_runtime, should_notify) = state.db.with_tx(|tx| {
        let current_raw: Option<String> = tx
            .query_row(
                "SELECT status FROM download_queue WHERE lecture_id = ?1",
                params![lecture_id],
                |row| row.get(0),
            )
            .optional()?;

        let Some(raw) = current_raw else {
            return Err(AppError::NotFound(format!(
                "download queue item for lecture {lecture_id} not found"
            )));
        };

        let current = QueueStatus::from_db_str(&raw).ok_or_else(|| {
            AppError::Download(format!(
                "unknown download queue status '{raw}' for lecture {lecture_id}"
            ))
        })?;

        apply_queue_transition_tx(tx, lecture_id, current, current.apply_action(action))
    })?;

    if should_cancel_runtime {
        state.downloader.cancel_item(lecture_id);
        state.downloader.clear_active_speed(lecture_id);
    }
    if should_notify {
        state.downloader.notify_worker();
    }
    state.downloader.broadcast_telemetry(&state.db, &settings);

    Ok(())
}

/// Validates and updates downloader settings, rate limit, and archive directory in `state`.
///
/// # Errors
///
/// Returns `AppError::InvalidInput` for out-of-range hours or concurrency, or `AppError::Io`
/// if creating `archive_dir` fails.
pub fn configure_downloader_in_state(
    state: &AppState,
    dto: &DownloaderSettingsDto,
) -> AppResult<DownloaderSettingsDto> {
    if dto.night_start_hour >= 24 {
        return Err(AppError::InvalidInput(format!(
            "night_start_hour must be in 0..24, got {}",
            dto.night_start_hour
        )));
    }
    if dto.night_end_hour >= 24 {
        return Err(AppError::InvalidInput(format!(
            "night_end_hour must be in 0..24, got {}",
            dto.night_end_hour
        )));
    }
    if !(MIN_CONCURRENT_DOWNLOADS..=MAX_CONCURRENT_DOWNLOADS).contains(&dto.max_concurrent) {
        return Err(AppError::InvalidInput(format!(
            "max_concurrent must be between {MIN_CONCURRENT_DOWNLOADS} and {MAX_CONCURRENT_DOWNLOADS}, got {}",
            dto.max_concurrent
        )));
    }

    let trimmed_dir = dto.archive_dir.trim();
    let archive_dir = if trimmed_dir.is_empty() {
        read_settings(state).archive_dir
    } else {
        let path = PathBuf::from(trimmed_dir);
        std::fs::create_dir_all(&path)?;
        path
    };

    let updated = DownloaderSettings {
        max_bandwidth_kbps: dto.max_bandwidth_kbps,
        night_window_enabled: dto.night_window_enabled,
        night_start_hour: dto.night_start_hour,
        night_end_hour: dto.night_end_hour,
        pause_on_metered: dto.pause_on_metered,
        archive_dir,
        max_concurrent: dto.max_concurrent,
    };

    {
        let mut guard = state
            .downloader_settings
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = updated.clone();
    }

    state
        .downloader
        .rate_limiter()
        .set_limit_kbps(updated.max_bandwidth_kbps);
    state.downloader.notify_scheduler();
    state.downloader.notify_worker();
    state.downloader.broadcast_telemetry(&state.db, &updated);

    Ok(DownloaderSettingsDto::from(&updated))
}

/// Enqueues one or more lectures for offline download.
///
/// # Errors
///
/// Propagates validation, lookup, DRM, and database errors from `enqueue_download_with_clock`.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn enqueue_download(
    state: tauri::State<'_, AppState>,
    request: DownloadRequestDto,
) -> AppResult<Vec<i64>> {
    enqueue_download_with_clock(state.inner(), &request, Local::now())
}

/// Applies a queue control action to a lecture in the download queue.
///
/// # Errors
///
/// Propagates lookup and database errors from `control_download_item_in_state`.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn control_download_item(
    state: tauri::State<'_, AppState>,
    lecture_id: i64,
    action: QueueAction,
) -> AppResult<()> {
    control_download_item_in_state(state.inner(), lecture_id, action)
}

/// Persists updated downloader settings in memory and updates live limiters/schedulers.
///
/// # Errors
///
/// Propagates validation and filesystem errors from `configure_downloader_in_state`.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn configure_downloader(
    state: tauri::State<'_, AppState>,
    settings: DownloaderSettingsDto,
) -> AppResult<DownloaderSettingsDto> {
    configure_downloader_in_state(state.inner(), &settings)
}

/// Subscribes a frontend IPC channel to live `QueueTelemetryDto` updates.
///
/// # Errors
///
/// Returns `AppError::Database` if generating the initial queue snapshot fails.
#[tauri::command]
pub async fn subscribe_download_telemetry(
    state: tauri::State<'_, AppState>,
    on_telemetry: tauri::ipc::Channel<QueueTelemetryDto>,
) -> AppResult<()> {
    let settings = read_settings(state.inner());
    let mut rx = state.downloader.subscribe();
    let initial = state.downloader.snapshot(&state.db, &settings)?;
    if on_telemetry.send(initial).is_err() {
        return Ok(());
    }

    let cancel = state.tokens.subsystem_child(Subsystem::Downloads);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                recv = rx.recv() => match recv {
                    Ok(snapshot) => {
                        if on_telemetry.send(snapshot).is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });

    Ok(())
}

/// Returns the current download queue telemetry snapshot.
///
/// # Errors
///
/// Returns `AppError::Database` if querying the download queue fails.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn list_download_queue(state: tauri::State<'_, AppState>) -> AppResult<QueueTelemetryDto> {
    let settings = read_settings(state.inner());
    state.downloader.snapshot(&state.db, &settings)
}

/// Returns the active downloader configuration.
///
/// # Errors
///
/// Infallible in normal operation; returns `AppResult` for uniform Tauri command error handling.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn get_downloader_settings(
    state: tauri::State<'_, AppState>,
) -> AppResult<DownloaderSettingsDto> {
    let settings = read_settings(state.inner());
    Ok(DownloaderSettingsDto::from(&settings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use uuid::Uuid;

    fn temp_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("lectra-dl-{label}-{}", Uuid::new_v4()))
    }

    fn seed_course_with_lectures(state: &AppState, course_is_drm: bool) {
        state
            .db
            .with_tx(|tx| {
                tx.execute(
                    "INSERT INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                     VALUES ('acc-1', 'Personal', 'personal', 'www', 'key-1')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO courses (id, account_id, title, is_drm_flagged)
                     VALUES (100, 'acc-1', 'Rust Course', ?1)",
                    params![i64::from(course_is_drm)],
                )?;
                tx.execute(
                    "INSERT INTO sections (id, course_id, account_id, object_index, title, is_pruned)
                     VALUES (10, 100, 'acc-1', 1, 'Intro', 0),
                            (20, 100, 'acc-1', 2, 'Pruned Section', 1),
                            (30, 100, 'acc-1', 3, 'Core', 0)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, is_drm_protected, stream_url_cache)
                     VALUES (1001, 10, 100, 'acc-1', 1, 'Welcome', 'Video', 0, 'https://cdn.example.com/1001.mp4'),
                            (1002, 20, 100, 'acc-1', 2, 'Skipped', 'Video', 0, 'https://cdn.example.com/1002.mp4'),
                            (1003, 30, 100, 'acc-1', 3, 'Ownership', 'Video', 0, 'https://cdn.example.com/1003.mp4'),
                            (1004, 30, 100, 'acc-1', 4, 'DRM Clip', 'Video', 1, NULL)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn base_request() -> DownloadRequestDto {
        DownloadRequestDto {
            course_id: 100,
            account_id: "acc-1".to_string(),
            lecture_ids: None,
            section_range: None,
            target_resolution: Some(720),
            include_subtitles: Some(true),
            include_attachments: Some(true),
            compress_hevc: Some(false),
            schedule_night: Some(false),
            priority: Some(5),
        }
    }

    #[test]
    fn enqueue_rejects_drm_lecture_and_drm_course_atomically() {
        let state = AppState::new_in_memory(temp_dir("drm-lecture")).unwrap();
        seed_course_with_lectures(&state, false);

        let mut req = base_request();
        req.lecture_ids = Some(vec![1001, 1004]);
        let now = Local.with_ymd_and_hms(2026, 6, 1, 14, 0, 0).unwrap();

        let err = enqueue_download_with_clock(&state, &req, now).unwrap_err();
        assert!(matches!(
            err,
            AppError::DrmProtectedLiveOnly { lecture_id: 1004 }
        ));

        let snapshot = state
            .downloader
            .snapshot_at(&state.db, &read_settings(&state), now)
            .unwrap();
        assert_eq!(snapshot.items.len(), 0);

        let drm_course_state = AppState::new_in_memory(temp_dir("drm-course")).unwrap();
        seed_course_with_lectures(&drm_course_state, true);
        let mut course_req = base_request();
        course_req.lecture_ids = Some(vec![1001]);

        let err = enqueue_download_with_clock(&drm_course_state, &course_req, now).unwrap_err();
        assert!(matches!(
            err,
            AppError::DrmProtectedLiveOnly { lecture_id: 1001 }
        ));
    }

    #[test]
    fn enqueue_by_section_range_excludes_pruned_sections_and_respects_night_window() {
        let state = AppState::new_in_memory(temp_dir("range")).unwrap();
        seed_course_with_lectures(&state, false);
        state
            .db
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE lectures SET is_drm_protected = 0 WHERE id = 1004",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let mut req = base_request();
        req.section_range = Some("1-3".to_string());
        req.schedule_night = Some(true);
        let now = Local.with_ymd_and_hms(2026, 6, 1, 14, 0, 0).unwrap();

        let ids = enqueue_download_with_clock(&state, &req, now).unwrap();
        assert_eq!(ids, vec![1001, 1003, 1004]);

        let snapshot = state
            .downloader
            .snapshot_at(&state.db, &read_settings(&state), now)
            .unwrap();
        assert_eq!(snapshot.items.len(), 3);
        assert!(snapshot
            .items
            .iter()
            .all(|item| item.status == QueueStatus::ScheduledNight));
    }

    #[test]
    fn control_actions_and_settings_validation_work_as_expected() {
        let dir = temp_dir("control");
        let state = AppState::new_in_memory(dir.clone()).unwrap();
        seed_course_with_lectures(&state, false);

        let mut req = base_request();
        req.lecture_ids = Some(vec![1001]);
        let now = Local.with_ymd_and_hms(2026, 6, 1, 14, 0, 0).unwrap();
        enqueue_download_with_clock(&state, &req, now).unwrap();

        control_download_item_in_state(&state, 1001, QueueAction::Pause).unwrap();
        control_download_item_in_state(&state, 1001, QueueAction::Prioritize).unwrap();
        control_download_item_in_state(&state, 1001, QueueAction::Resume).unwrap();
        control_download_item_in_state(&state, 1001, QueueAction::Cancel).unwrap();

        let snapshot = state
            .downloader
            .snapshot_at(&state.db, &read_settings(&state), now)
            .unwrap();
        assert_eq!(snapshot.items.len(), 0);

        let invalid = DownloaderSettingsDto {
            max_bandwidth_kbps: 0,
            night_window_enabled: true,
            night_start_hour: 24,
            night_end_hour: 6,
            pause_on_metered: true,
            archive_dir: String::new(),
            max_concurrent: 2,
        };
        assert!(matches!(
            configure_downloader_in_state(&state, &invalid),
            Err(AppError::InvalidInput(_))
        ));

        let custom_archive = dir.join("custom-archives");
        let valid = DownloaderSettingsDto {
            max_bandwidth_kbps: 5000,
            night_window_enabled: true,
            night_start_hour: 1,
            night_end_hour: 6,
            pause_on_metered: true,
            archive_dir: custom_archive.to_string_lossy().into_owned(),
            max_concurrent: 3,
        };
        let saved = configure_downloader_in_state(&state, &valid).unwrap();
        assert_eq!(saved.max_concurrent, 3);
        assert!(custom_archive.is_dir());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queue_status_roundtrips_db_strings_and_enforces_state_transitions() {
        let all_statuses = [
            QueueStatus::Pending,
            QueueStatus::ScheduledNight,
            QueueStatus::Active,
            QueueStatus::Paused,
            QueueStatus::Completed,
            QueueStatus::Failed,
        ];
        let all_actions = [
            QueueAction::Pause,
            QueueAction::Resume,
            QueueAction::Cancel,
            QueueAction::Retry,
            QueueAction::Prioritize,
        ];

        for status in all_statuses {
            let db_str = status.as_db_str();
            assert_eq!(QueueStatus::from_db_str(db_str), Some(status));
            let json = serde_json::to_string(&status).unwrap();
            assert_eq!(json, format!("\"{db_str}\""));

            for action in all_actions {
                if let QueueTransition::SetStatus { next, .. } = status.apply_action(action) {
                    if next != status {
                        assert!(
                            status.can_transition(next),
                            "apply_action({status:?}, {action:?}) produced disallowed transition to {next:?}"
                        );
                    }
                }
            }
        }

        assert_eq!(QueueStatus::from_db_str("unknown"), None);
        assert!(QueueStatus::Pending.can_transition(QueueStatus::Active));
        assert!(!QueueStatus::Pending.can_transition(QueueStatus::Completed));
        assert!(!QueueStatus::Completed.can_transition(QueueStatus::Paused));
        assert_eq!(
            QueueStatus::Completed.apply_action(QueueAction::Pause),
            QueueTransition::NoOp
        );
        assert_eq!(
            QueueStatus::Failed.apply_action(QueueAction::Retry),
            QueueTransition::SetStatus {
                next: QueueStatus::Pending,
                clear_error: true,
                notify_worker: true,
            }
        );
    }

    #[test]
    fn control_download_item_respects_completed_pause_noop_and_failed_retry() {
        let state = AppState::new_in_memory(temp_dir("transitions")).unwrap();
        seed_course_with_lectures(&state, false);
        let now = Local.with_ymd_and_hms(2026, 6, 1, 14, 0, 0).unwrap();

        let mut req = base_request();
        req.lecture_ids = Some(vec![1001, 1003]);
        enqueue_download_with_clock(&state, &req, now).unwrap();

        state
            .db
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE download_queue SET status = 'completed' WHERE lecture_id = 1001",
                    [],
                )?;
                conn.execute(
                    "UPDATE download_queue SET status = 'failed', last_error = 'timeout' WHERE lecture_id = 1003",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        control_download_item_in_state(&state, 1001, QueueAction::Pause).unwrap();
        control_download_item_in_state(&state, 1003, QueueAction::Retry).unwrap();

        let snapshot = state
            .downloader
            .snapshot_at(&state.db, &read_settings(&state), now)
            .unwrap();
        let completed = snapshot
            .items
            .iter()
            .find(|i| i.lecture_id == 1001)
            .unwrap();
        let retried = snapshot
            .items
            .iter()
            .find(|i| i.lecture_id == 1003)
            .unwrap();

        assert_eq!(completed.status, QueueStatus::Completed);
        assert_eq!(retried.status, QueueStatus::Pending);
        assert_eq!(retried.last_error, None);
    }
}
