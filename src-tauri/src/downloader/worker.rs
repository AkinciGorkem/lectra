use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{CONTENT_RANGE, RANGE};
use reqwest::StatusCode;
use rusqlite::{params, OptionalExtension};
use serde_json::Value;
use tauri::Manager;
use tokio::fs::OpenOptions;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::api;
use crate::db::Database;
use crate::downloader::rate_limit::TokenBucket;
use crate::downloader::{read_settings, DownloaderRuntime, QueueStatus};
use crate::error::{AppError, AppResult};
use crate::sidecars::{self, SidecarKind};
use crate::state::{AppState, DownloaderSettings, Subsystem};

const WORKER_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(5);
const TELEMETRY_FLUSH_INTERVAL: Duration = Duration::from_millis(500);
const TELEMETRY_FLUSH_BYTES: u64 = 256 * 1024;
const MAX_STDERR_CAPTURE_BYTES: usize = 8 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub(crate) struct ClaimedDownloadJob {
    pub lecture_id: i64,
    pub course_id: i64,
    pub target_resolution: i64,
    pub include_subtitles: bool,
    pub include_attachments: bool,
    pub stream_url_cache: Option<String>,
    pub attachments_json: String,
}

pub fn spawn_download_worker(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        tracing::warn!("AppState unavailable during setup; download worker not started");
        return;
    };

    let state = state.inner().clone();
    let resource_dir = app.path().resource_dir().ok();
    let cancel = state.tokens.subsystem_child(Subsystem::Downloads);

    if let Err(err) = reset_stale_active_jobs(&state.db) {
        tracing::warn!(error = %err, "failed to reset stale active download jobs on startup");
    }

    tauri::async_runtime::spawn(async move {
        run_worker_loop(state, resource_dir, cancel).await;
    });
}

pub(crate) async fn run_worker_loop(
    state: AppState,
    resource_dir: Option<PathBuf>,
    cancel: CancellationToken,
) {
    let notify = state.downloader.notify_handle();
    let mut active_tasks: JoinSet<()> = JoinSet::new();

    loop {
        if cancel.is_cancelled() {
            break;
        }

        let settings = read_settings(&state);
        let max_concurrent = settings.max_concurrent.clamp(1, 6);

        while active_tasks.len() < max_concurrent && !state.downloader.is_paused_for_metered() {
            match claim_next_pending_job(&state.db) {
                Ok(Some(job)) => {
                    let item_cancel = state
                        .downloader
                        .register_item_token(job.lecture_id, &cancel);
                    let job_state = state.clone();
                    let job_settings = settings.clone();
                    let job_resource_dir = resource_dir.clone();
                    let worker_cancel = cancel.clone();

                    state
                        .downloader
                        .broadcast_telemetry(&state.db, &job_settings);

                    active_tasks.spawn(async move {
                        execute_claimed_job(
                            job_state,
                            job_settings,
                            job_resource_dir,
                            job,
                            item_cancel,
                            worker_cancel,
                        )
                        .await;
                    });
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::error!(error = %err, "failed to claim next pending download job");
                    break;
                }
            }
        }

        tokio::select! {
            () = cancel.cancelled() => break,
            Some(_) = active_tasks.join_next(), if !active_tasks.is_empty() => {}
            () = notify.notified() => {}
            () = tokio::time::sleep(WORKER_IDLE_POLL_INTERVAL) => {}
        }
    }

    while active_tasks.join_next().await.is_some() {}
    tracing::info!("download worker stopped cleanly");
}

pub(crate) fn reset_stale_active_jobs(db: &Database) -> AppResult<usize> {
    db.with_tx(|tx| {
        let count = tx.execute(
            "UPDATE download_queue SET status = ?1 WHERE status = ?2",
            params![
                QueueStatus::Pending.as_db_str(),
                QueueStatus::Active.as_db_str(),
            ],
        )?;
        tx.execute(
            "UPDATE lectures SET offline_status = 'queued' WHERE offline_status = 'downloading'",
            [],
        )?;
        Ok(count)
    })
}

pub(crate) fn claim_next_pending_job(db: &Database) -> AppResult<Option<ClaimedDownloadJob>> {
    db.with_tx(|tx| loop {
        let next = tx
            .query_row(
                "SELECT
                    dq.lecture_id,
                    l.course_id,
                    dq.target_resolution,
                    dq.include_subtitles,
                    dq.include_attachments,
                    l.stream_url_cache,
                    l.attachments_json,
                    l.is_drm_protected,
                    c.is_drm_flagged
                 FROM download_queue dq
                 INNER JOIN lectures l ON l.id = dq.lecture_id
                 INNER JOIN courses c
                     ON c.id = l.course_id AND c.account_id = l.account_id
                 WHERE dq.status = ?1
                 ORDER BY dq.priority DESC, dq.id ASC
                 LIMIT 1",
                params![QueueStatus::Pending.as_db_str()],
                |row| {
                    Ok((
                        ClaimedDownloadJob {
                            lecture_id: row.get(0)?,
                            course_id: row.get(1)?,
                            target_resolution: row.get(2)?,
                            include_subtitles: row.get::<_, i64>(3)? != 0,
                            include_attachments: row.get::<_, i64>(4)? != 0,
                            stream_url_cache: row.get(5)?,
                            attachments_json: row.get(6)?,
                        },
                        row.get::<_, i64>(7)? != 0,
                        row.get::<_, i64>(8)? != 0,
                    ))
                },
            )
            .optional()?;

        let Some((job, is_drm_protected, course_is_drm_flagged)) = next else {
            return Ok(None);
        };

        // Defense-in-depth DRM gate in case a course was flagged after enqueueing.
        if is_drm_protected || course_is_drm_flagged {
            let err_msg = AppError::DrmProtectedLiveOnly {
                lecture_id: job.lecture_id,
            }
            .to_string();
            tx.execute(
                "UPDATE download_queue
                 SET status = ?1, last_error = ?2
                 WHERE lecture_id = ?3",
                params![QueueStatus::Failed.as_db_str(), err_msg, job.lecture_id],
            )?;
            tx.execute(
                "UPDATE lectures
                 SET offline_status = 'none'
                 WHERE id = ?1 AND offline_status != 'complete'",
                params![job.lecture_id],
            )?;
            continue;
        }

        tx.execute(
            "UPDATE download_queue SET status = ?1 WHERE lecture_id = ?2",
            params![QueueStatus::Active.as_db_str(), job.lecture_id],
        )?;
        tx.execute(
            "UPDATE lectures SET offline_status = 'downloading' WHERE id = ?1",
            params![job.lecture_id],
        )?;

        return Ok(Some(job));
    })
}

pub(crate) fn lecture_output_path(archive_dir: &Path, course_id: i64, lecture_id: i64) -> PathBuf {
    archive_dir
        .join(format!("course_{course_id}"))
        .join(format!("lecture_{lecture_id}.mp4"))
}

pub(crate) fn part_path_for(output_path: &Path) -> PathBuf {
    let mut os_str = output_path.as_os_str().to_os_string();
    os_str.push(".part");
    PathBuf::from(os_str)
}

pub(crate) fn is_hls_stream_url(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u8") || ext.eq_ignore_ascii_case("m3u"))
}

pub(crate) async fn execute_claimed_job(
    state: AppState,
    settings: DownloaderSettings,
    resource_dir: Option<PathBuf>,
    job: ClaimedDownloadJob,
    item_cancel: CancellationToken,
    worker_cancel: CancellationToken,
) {
    let output_path = lecture_output_path(&settings.archive_dir, job.course_id, job.lecture_id);
    let result = run_job_transfer(
        &state.db,
        &state.downloader,
        &settings,
        resource_dir.as_deref(),
        &job,
        &output_path,
        &item_cancel,
    )
    .await;

    state.downloader.clear_active_speed(job.lecture_id);
    state.downloader.clear_item_token(job.lecture_id);

    match result {
        Ok(bytes_downloaded) => {
            let local_path = output_path.to_string_lossy().into_owned();
            if let Err(err) = state.db.with_tx(|tx| {
                tx.execute(
                    "UPDATE download_queue
                     SET status = ?1, bytes_downloaded = ?2, last_error = NULL
                     WHERE lecture_id = ?3",
                    params![
                        QueueStatus::Completed.as_db_str(),
                        i64::try_from(bytes_downloaded).unwrap_or(i64::MAX),
                        job.lecture_id
                    ],
                )?;
                tx.execute(
                    "UPDATE lectures
                     SET offline_status = 'complete', local_video_path = ?1
                     WHERE id = ?2",
                    params![local_path, job.lecture_id],
                )?;
                Ok(())
            }) {
                tracing::error!(
                    lecture_id = job.lecture_id,
                    error = %err,
                    "failed to persist completed download state"
                );
            }
        }
        Err(AppError::Cancelled) => {
            let was_deleted =
                handle_cancelled_job(&state.db, job.lecture_id, worker_cancel.is_cancelled());
            if was_deleted {
                let part_path = part_path_for(&output_path);
                let _ = tokio::fs::remove_file(&part_path).await;
            }
        }
        Err(err) => {
            let err_msg = err.to_string();
            tracing::warn!(
                lecture_id = job.lecture_id,
                error = %err_msg,
                "download job failed"
            );
            if let Err(db_err) = state.db.with_tx(|tx| {
                tx.execute(
                    "UPDATE download_queue
                     SET status = ?1,
                         retry_count = retry_count + 1,
                         last_error = ?2
                     WHERE lecture_id = ?3 AND status = ?4",
                    params![
                        QueueStatus::Failed.as_db_str(),
                        err_msg,
                        job.lecture_id,
                        QueueStatus::Active.as_db_str(),
                    ],
                )?;
                tx.execute(
                    "UPDATE lectures
                     SET offline_status = 'error'
                     WHERE id = ?1 AND offline_status = 'downloading'",
                    params![job.lecture_id],
                )?;
                Ok(())
            }) {
                tracing::error!(
                    lecture_id = job.lecture_id,
                    error = %db_err,
                    "failed to persist failed download state"
                );
            }
        }
    }

    let current_settings = read_settings(&state);
    state
        .downloader
        .broadcast_telemetry(&state.db, &current_settings);
}

fn handle_cancelled_job(db: &Database, lecture_id: i64, worker_shutting_down: bool) -> bool {
    let result = db.with_tx(|tx| {
        let status_raw: Option<String> = tx
            .query_row(
                "SELECT status FROM download_queue WHERE lecture_id = ?1",
                params![lecture_id],
                |row| row.get(0),
            )
            .optional()?;

        let Some(raw) = status_raw else {
            return Ok(true);
        };

        if QueueStatus::from_db_str(&raw) == Some(QueueStatus::Active) {
            let next_status = if worker_shutting_down {
                QueueStatus::Pending
            } else {
                QueueStatus::Paused
            };
            tx.execute(
                "UPDATE download_queue SET status = ?1 WHERE lecture_id = ?2",
                params![next_status.as_db_str(), lecture_id],
            )?;
            tx.execute(
                "UPDATE lectures
                 SET offline_status = 'queued'
                 WHERE id = ?1 AND offline_status = 'downloading'",
                params![lecture_id],
            )?;
        }

        Ok(false)
    });

    match result {
        Ok(was_deleted) => was_deleted,
        Err(err) => {
            tracing::warn!(
                lecture_id,
                error = %err,
                "failed to reconcile cancelled download queue item"
            );
            false
        }
    }
}

async fn run_job_transfer(
    db: &Database,
    runtime: &DownloaderRuntime,
    settings: &DownloaderSettings,
    resource_dir: Option<&Path>,
    job: &ClaimedDownloadJob,
    output_path: &Path,
    cancel: &CancellationToken,
) -> AppResult<u64> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    let stream_url = job
        .stream_url_cache
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .ok_or_else(|| {
            AppError::Download(format!(
                "lecture {} has no cached non-DRM stream URL",
                job.lecture_id
            ))
        })?;

    if !stream_url.starts_with("http://") && !stream_url.starts_with("https://") {
        return Err(AppError::Download(format!(
            "unsupported stream URL scheme for lecture {}",
            job.lecture_id
        )));
    }

    let rate_limiter = runtime.rate_limiter();
    let bytes_downloaded = if is_hls_stream_url(stream_url) {
        let yt_dlp_path = sidecars::resolve_sidecar_path(SidecarKind::YtDlp, resource_dir)?;
        let ffmpeg_path = sidecars::resolve_sidecar_path(SidecarKind::Ffmpeg, resource_dir).ok();
        download_hls_via_yt_dlp(
            &yt_dlp_path,
            ffmpeg_path.as_deref(),
            stream_url,
            output_path,
            job,
            settings.max_bandwidth_kbps,
            cancel,
        )
        .await?
    } else {
        download_direct_http_resumable(
            Some((job.lecture_id, db, runtime, settings)),
            Some(rate_limiter.as_ref()),
            stream_url,
            output_path,
            cancel,
        )
        .await?
    };

    if job.include_attachments {
        download_attachments(
            &settings.archive_dir,
            job,
            Some(rate_limiter.as_ref()),
            cancel,
        )
        .await?;
    }

    Ok(bytes_downloaded)
}

async fn download_hls_via_yt_dlp(
    yt_dlp_path: &Path,
    ffmpeg_path: Option<&Path>,
    stream_url: &str,
    output_path: &Path,
    job: &ClaimedDownloadJob,
    max_bandwidth_kbps: u64,
    cancel: &CancellationToken,
) -> AppResult<u64> {
    if let Some(parent) = output_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let resolution = job.target_resolution.max(144);
    let format_selector =
        format!("bestvideo[height<={resolution}]+bestaudio/best[height<={resolution}]/best");

    let mut cmd = Command::new(yt_dlp_path);
    cmd.arg("--continue")
        .arg("--no-overwrites")
        .arg("--newline")
        .arg("--format")
        .arg(format_selector)
        .arg("--merge-output-format")
        .arg("mp4");

    if max_bandwidth_kbps > 0 {
        cmd.arg("--limit-rate")
            .arg(format!("{max_bandwidth_kbps}K"));
    }

    if let Some(ffmpeg) = ffmpeg_path {
        cmd.arg("--ffmpeg-location").arg(ffmpeg);
    }

    if job.include_subtitles {
        cmd.arg("--write-subs")
            .arg("--sub-format")
            .arg("vtt/srt/best");
    }

    cmd.arg("-o")
        .arg(output_path)
        .arg(stream_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd
        .spawn()
        .map_err(|err| AppError::Download(format!("failed to spawn yt-dlp: {err}")))?;

    let stderr_handle = child.stderr.take().map(|mut stderr| {
        tokio::spawn(async move {
            let mut captured = Vec::new();
            let mut chunk = [0u8; 1024];
            while let Ok(read) = stderr.read(&mut chunk).await {
                if read == 0 {
                    break;
                }
                if captured.len() < MAX_STDERR_CAPTURE_BYTES {
                    let remaining = MAX_STDERR_CAPTURE_BYTES - captured.len();
                    captured.extend_from_slice(&chunk[..read.min(remaining)]);
                }
            }
            String::from_utf8_lossy(&captured).trim().to_string()
        })
    });

    let exit_status = tokio::select! {
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(AppError::Cancelled);
        }
        status = child.wait() => status?,
    };

    let stderr_text = match stderr_handle {
        Some(handle) => handle.await.unwrap_or_default(),
        None => String::new(),
    };

    if !exit_status.success() {
        let detail = if stderr_text.is_empty() {
            format!("yt-dlp exited with status {exit_status}")
        } else {
            format!("yt-dlp failed ({exit_status}): {stderr_text}")
        };
        return Err(AppError::Download(detail));
    }

    let size = tokio::fs::metadata(output_path)
        .await
        .map_or(0, |meta| meta.len());
    Ok(size)
}

async fn open_part_file(part_path: &Path, append_mode: bool) -> AppResult<tokio::fs::File> {
    let mut opts = OpenOptions::new();
    opts.create(true);
    if append_mode {
        opts.append(true);
    } else {
        opts.write(true).truncate(true);
    }
    Ok(opts.open(part_path).await?)
}

pub(crate) async fn download_direct_http_resumable(
    progress: Option<(i64, &Database, &DownloaderRuntime, &DownloaderSettings)>,
    rate_limiter: Option<&TokenBucket>,
    url: &str,
    output_path: &Path,
    cancel: &CancellationToken,
) -> AppResult<u64> {
    if let Some(parent) = output_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let part_path = part_path_for(output_path);
    let mut existing_bytes = match tokio::fs::metadata(&part_path).await {
        Ok(meta) => meta.len(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
        Err(err) => return Err(AppError::Io(err)),
    };

    let client = api::build_direct_http_client()?;
    let mut response = send_range_request(&client, url, existing_bytes, cancel).await?;

    if response.status() == StatusCode::RANGE_NOT_SATISFIABLE && existing_bytes > 0 {
        if parse_total_from_content_range(&response) == Some(existing_bytes) {
            finalize_part_file(&part_path, output_path).await?;
            if let Some((lecture_id, db, _, _)) = progress {
                persist_bytes_downloaded(db, lecture_id, existing_bytes)?;
            }
            return Ok(existing_bytes);
        }
        existing_bytes = 0;
        response = send_range_request(&client, url, 0, cancel).await?;
    }

    let append_mode = match response.status() {
        StatusCode::PARTIAL_CONTENT if existing_bytes > 0 => true,
        StatusCode::OK => {
            existing_bytes = 0;
            false
        }
        other => {
            return Err(AppError::Download(format!(
                "HTTP {} while downloading {}",
                other.as_u16(),
                url
            )));
        }
    };

    let mut file = open_part_file(&part_path, append_mode).await?;
    let mut stream = response.bytes_stream();
    let mut total_bytes = existing_bytes;
    let mut since_flush_bytes: u64 = 0;
    let mut last_flush = Instant::now();

    loop {
        let next = tokio::select! {
            () = cancel.cancelled() => {
                file.flush().await?;
                if let Some((lecture_id, db, _, _)) = progress {
                    let _ = persist_bytes_downloaded(db, lecture_id, total_bytes);
                }
                return Err(AppError::Cancelled);
            }
            chunk = stream.next() => chunk,
        };

        let Some(chunk_result) = next else {
            break;
        };

        let chunk =
            chunk_result.map_err(|err| AppError::Download(format!("stream read error: {err}")))?;
        if let Some(limiter) = rate_limiter {
            if let Err(err) = limiter.acquire(chunk.len(), cancel).await {
                let _ = file.flush().await;
                if let Some((lecture_id, db, _, _)) = progress {
                    let _ = persist_bytes_downloaded(db, lecture_id, total_bytes);
                }
                return Err(err);
            }
        }
        file.write_all(&chunk).await?;

        let len = u64::try_from(chunk.len()).unwrap_or(0);
        total_bytes = total_bytes.saturating_add(len);
        since_flush_bytes = since_flush_bytes.saturating_add(len);

        if let Some((lecture_id, db, runtime, settings)) = progress {
            let elapsed = last_flush.elapsed();
            if elapsed >= TELEMETRY_FLUSH_INTERVAL || since_flush_bytes >= TELEMETRY_FLUSH_BYTES {
                let speed_kbps = compute_speed_kbps(since_flush_bytes, elapsed);
                runtime.set_active_speed(lecture_id, speed_kbps);
                let _ = persist_bytes_downloaded(db, lecture_id, total_bytes);
                runtime.broadcast_telemetry(db, settings);
                since_flush_bytes = 0;
                last_flush = Instant::now();
            }
        }
    }

    file.flush().await?;
    drop(file);

    finalize_part_file(&part_path, output_path).await?;
    if let Some((lecture_id, db, _, _)) = progress {
        persist_bytes_downloaded(db, lecture_id, total_bytes)?;
    }

    Ok(total_bytes)
}

async fn send_range_request(
    client: &reqwest::Client,
    url: &str,
    offset: u64,
    cancel: &CancellationToken,
) -> AppResult<reqwest::Response> {
    let mut req = client.get(url);
    if offset > 0 {
        req = req.header(RANGE, format!("bytes={offset}-"));
    }

    tokio::select! {
        () = cancel.cancelled() => Err(AppError::Cancelled),
        result = req.send() => result.map_err(|err| {
            AppError::Download(format!("HTTP request failed for {url}: {err}"))
        }),
    }
}

fn parse_total_from_content_range(response: &reqwest::Response) -> Option<u64> {
    let header = response.headers().get(CONTENT_RANGE)?.to_str().ok()?;
    let total_str = header.rsplit('/').next()?.trim();
    total_str.parse::<u64>().ok()
}

async fn finalize_part_file(part_path: &Path, output_path: &Path) -> AppResult<()> {
    if tokio::fs::try_exists(output_path).await.unwrap_or(false) {
        let _ = tokio::fs::remove_file(output_path).await;
    }
    tokio::fs::rename(part_path, output_path).await?;
    Ok(())
}

fn persist_bytes_downloaded(db: &Database, lecture_id: i64, bytes: u64) -> AppResult<()> {
    let clamped = i64::try_from(bytes).unwrap_or(i64::MAX);
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE download_queue SET bytes_downloaded = ?1 WHERE lecture_id = ?2",
            params![clamped, lecture_id],
        )?;
        Ok(())
    })
}

fn compute_speed_kbps(bytes: u64, elapsed: Duration) -> u64 {
    let elapsed_nanos = elapsed.as_nanos();
    if elapsed_nanos == 0 {
        return 0;
    }
    let numerator = u128::from(bytes).saturating_mul(1_000_000_000);
    let denominator = elapsed_nanos.saturating_mul(1024);
    let rounded = numerator
        .saturating_add(denominator / 2)
        .checked_div(denominator)
        .unwrap_or(0);
    u64::try_from(rounded).unwrap_or(u64::MAX)
}

async fn download_attachments(
    archive_dir: &Path,
    job: &ClaimedDownloadJob,
    rate_limiter: Option<&TokenBucket>,
    cancel: &CancellationToken,
) -> AppResult<()> {
    let attachments = extract_attachment_urls(&job.attachments_json);
    if attachments.is_empty() {
        return Ok(());
    }

    let attachments_dir = archive_dir
        .join(format!("course_{}", job.course_id))
        .join("attachments")
        .join(format!("lecture_{}", job.lecture_id));

    for (filename, url) in attachments {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let target = attachments_dir.join(filename);
        let already_present = tokio::fs::metadata(&target)
            .await
            .is_ok_and(|meta| meta.len() > 0);
        if already_present {
            continue;
        }
        download_direct_http_resumable(None, rate_limiter, &url, &target, cancel).await?;
    }

    Ok(())
}

pub(crate) fn extract_attachment_urls(attachments_json: &str) -> Vec<(String, String)> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(attachments_json) else {
        return Vec::new();
    };

    let mut results = Vec::new();
    let mut seen_urls = HashSet::new();
    let mut used_names = HashSet::new();

    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            continue;
        };

        if obj.get("is_drmed").and_then(Value::as_bool) == Some(true)
            || obj
                .get("media_license_token")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        {
            continue;
        }

        let Some(url) = extract_single_attachment_url(obj) else {
            continue;
        };
        if !seen_urls.insert(url.clone()) {
            continue;
        }

        let raw_name = obj
            .get("filename")
            .or_else(|| obj.get("title"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| filename_from_url(&url))
            .unwrap_or_else(|| format!("attachment_{}", idx + 1));

        let sanitized = unique_attachment_filename(&raw_name, idx + 1, &mut used_names);
        results.push((sanitized, url));
    }

    results
}

fn extract_single_attachment_url(obj: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(download_urls) = obj.get("download_urls").and_then(Value::as_object) {
        for entries in download_urls.values() {
            if let Some(arr) = entries.as_array() {
                for entry in arr {
                    if let Some(url) = entry
                        .get("file")
                        .or_else(|| entry.get("src"))
                        .or_else(|| entry.get("url"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                    {
                        return Some(url.to_string());
                    }
                }
            }
        }
    }

    for key in ["file", "src", "url", "external_url"] {
        if let Some(url) = obj
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        {
            return Some(url.to_string());
        }
    }

    None
}

fn filename_from_url(url: &str) -> Option<String> {
    let without_query = url.split(['?', '#']).next()?;
    let segment = without_query.rsplit('/').next()?.trim();
    if segment.is_empty() {
        None
    } else {
        Some(segment.to_string())
    }
}

fn sanitize_filename(raw: &str, fallback_index: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        format!("attachment_{fallback_index}")
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn unique_attachment_filename(
    raw: &str,
    fallback_index: usize,
    used: &mut HashSet<String>,
) -> String {
    let base = sanitize_filename(raw, fallback_index);
    if used.insert(base.to_ascii_lowercase()) {
        return base;
    }

    let mut suffix = 2usize;
    loop {
        let candidate = format!("{suffix}_{base}");
        if used.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
        suffix += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use uuid::Uuid;

    fn temp_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("lectra-worker-{label}-{}", Uuid::new_v4()))
    }

    async fn spawn_range_test_server(payload: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/video.mp4");

        let handle = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = payload.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut socket);
                    let mut range_start: Option<usize> = None;
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            break;
                        }
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            break;
                        }
                        if let Some(val) =
                            trimmed.to_ascii_lowercase().strip_prefix("range: bytes=")
                        {
                            if let Some(start_str) = val.split('-').next() {
                                range_start = start_str.parse::<usize>().ok();
                            }
                        }
                    }

                    let stream = reader.into_inner();
                    if let Some(start) = range_start {
                        if start < body.len() {
                            let slice = &body[start..];
                            let header = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                                slice.len(),
                                start,
                                body.len() - 1,
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes()).await;
                            let _ = stream.write_all(slice).await;
                        } else {
                            let header = format!(
                                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes()).await;
                        }
                    } else {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes()).await;
                        let _ = stream.write_all(&body).await;
                    }
                    let _ = stream.flush().await;
                });
            }
        });

        (url, handle)
    }

    #[tokio::test]
    async fn direct_http_download_resumes_existing_part_file_via_range_header() {
        let dir = temp_dir("resume");
        let payload = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ".to_vec();
        let (url, server) = spawn_range_test_server(payload.clone()).await;

        let output_path = lecture_output_path(&dir.join("archives"), 100, 1001);
        let part_path = part_path_for(&output_path);
        tokio::fs::create_dir_all(output_path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(&part_path, &payload[..16]).await.unwrap();

        let cancel = CancellationToken::new();
        let total = download_direct_http_resumable(None, None, &url, &output_path, &cancel)
            .await
            .unwrap();

        assert_eq!(total, payload.len() as u64);
        assert!(!part_path.exists());
        assert_eq!(tokio::fs::read(&output_path).await.unwrap(), payload);

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_non_drm_attachments_and_detects_hls_urls() {
        assert!(is_hls_stream_url(
            "https://cdn.example.com/master.m3u8?sig=1"
        ));
        assert!(!is_hls_stream_url(
            "https://cdn.example.com/video.mp4?sig=1"
        ));

        let json = r#"[
            {"title": "Slides.pdf", "download_urls": {"File": [{"file": "https://cdn.example.com/slides.pdf"}]}},
            {"title": "Protected.pdf", "is_drmed": true, "download_urls": {"File": [{"file": "https://cdn.example.com/drm.pdf"}]}},
            {"filename": "code/main.rs", "url": "https://cdn.example.com/main.rs"}
        ]"#;
        let extracted = extract_attachment_urls(json);
        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted[0].0, "Slides.pdf");
        assert_eq!(extracted[0].1, "https://cdn.example.com/slides.pdf");
        assert_eq!(extracted[1].0, "code_main.rs");
        assert_eq!(extracted[1].1, "https://cdn.example.com/main.rs");
    }
}
