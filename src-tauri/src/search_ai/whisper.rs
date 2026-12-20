use std::path::{Path, PathBuf};
use std::process::Stdio;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::Manager;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::sidecars::{self, SidecarKind};
use crate::state::AppState;
use crate::subtitles;

const MAX_STDERR_CAPTURE_BYTES: usize = 8 * 1024;
const MAX_STREAM_LINE_BYTES: usize = 4 * 1024;
const WHISPER_DEFAULT_LANG: &str = "en";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhisperModelSize {
    Tiny,
    Base,
    Small,
    Medium,
}

impl WhisperModelSize {
    #[must_use]
    pub const fn ggml_filename(&self) -> &'static str {
        match self {
            Self::Tiny => "ggml-tiny.bin",
            Self::Base => "ggml-base.bin",
            Self::Small => "ggml-small.bin",
            Self::Medium => "ggml-medium.bin",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhisperProgress {
    pub lecture_id: i64,
    pub stage: String,
    pub percent: u8,
    pub cues_indexed: usize,
    pub message: String,
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(prefix: &str) -> AppResult<Self> {
        let path = std::env::temp_dir().join(format!("lectra-{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[must_use]
pub fn parse_whisper_progress_percent(line: &str) -> Option<u8> {
    let lower = line.to_ascii_lowercase();
    let mut rest = lower.as_str();

    while let Some(idx) = rest.find("progress") {
        let after_keyword = &rest[idx + "progress".len()..];
        rest = after_keyword;

        let Some(after_eq) = after_keyword.trim_start().strip_prefix('=') else {
            continue;
        };

        let value_part = after_eq.trim_start();
        let digit_len = value_part.bytes().take_while(u8::is_ascii_digit).count();
        if digit_len == 0 {
            continue;
        }

        let after_digits = &value_part[digit_len..];
        let trailing = if let Some(after_dot) = after_digits.strip_prefix('.') {
            let frac_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
            if frac_len == 0 {
                continue;
            }
            &after_dot[frac_len..]
        } else {
            after_digits
        };

        if !trailing.trim_start().starts_with('%') {
            continue;
        }

        let parsed = value_part[..digit_len].parse::<u32>().ok()?;
        return Some(parsed.min(100) as u8);
    }

    None
}

pub fn resolve_whisper_model_path(
    data_dir: &Path,
    model_size: WhisperModelSize,
    whisper_path: &Path,
) -> AppResult<PathBuf> {
    let filename = model_size.ggml_filename();
    let model_in = |dir: &Path| dir.join("models").join("whisper").join(filename);
    let model_path = model_in(data_dir);
    if model_path.is_file() {
        return Ok(model_path);
    }

    if model_size == WhisperModelSize::Base {
        if let Some(bundled_model) = whisper_path
            .parent()
            .map(model_in)
            .filter(|path| path.is_file())
        {
            return Ok(bundled_model);
        }
    }

    Err(AppError::SidecarMissing(format!(
        "Whisper model '{filename}' not found. Download it from \
         https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{filename} and place it at {}",
        model_path.display()
    )))
}

fn map_whisper_percent(raw_percent: u8) -> u8 {
    let clamped = u16::from(raw_percent.min(100));
    25 + ((clamped * 64) / 100) as u8
}

fn load_whisper_target(db: &Database, lecture_id: i64) -> AppResult<PathBuf> {
    if lecture_id <= 0 {
        return Err(AppError::InvalidInput(format!(
            "lecture_id must be positive, got {lecture_id}"
        )));
    }

    let row = db.with_conn(|conn| {
        Ok(conn
            .query_row(
                "SELECT
                    l.is_drm_protected,
                    c.is_drm_flagged,
                    c.local_vault_encrypted,
                    l.local_video_path
                 FROM lectures l
                 INNER JOIN courses c
                     ON c.id = l.course_id AND c.account_id = l.account_id
                 WHERE l.id = ?1",
                params![lecture_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)? != 0,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)? != 0,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()?)
    })?;

    let Some((is_drm_protected, course_is_drm_flagged, vault_encrypted, local_video_path)) = row
    else {
        return Err(AppError::NotFound(format!(
            "lecture {lecture_id} not found"
        )));
    };

    if is_drm_protected || course_is_drm_flagged {
        return Err(AppError::DrmProtectedLiveOnly { lecture_id });
    }

    if vault_encrypted {
        return Err(AppError::Encryption(
            "Decrypt course vault before running offline Whisper transcription".to_string(),
        ));
    }

    let path = local_video_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            AppError::NotFound(format!("lecture {lecture_id} has no local video file"))
        })?;

    if !path.is_file() {
        return Err(AppError::NotFound(format!(
            "local video file not found for lecture {lecture_id}: {}",
            path.display()
        )));
    }

    Ok(path)
}

async fn extract_audio_wav(
    ffmpeg_path: &Path,
    video_path: &Path,
    wav_path: &Path,
    cancel: &CancellationToken,
) -> AppResult<()> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    let mut cmd = Command::new(ffmpeg_path);
    cmd.arg("-y")
        .arg("-i")
        .arg(video_path)
        .arg("-ar")
        .arg("16000")
        .arg("-ac")
        .arg("1")
        .arg("-c:a")
        .arg("pcm_s16le")
        .arg(wav_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|err| {
        AppError::Io(std::io::Error::other(format!(
            "failed to spawn ffmpeg: {err}"
        )))
    })?;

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

    let status = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(AppError::Cancelled);
        }
        res = child.wait() => res?,
    };

    let stderr_text = match stderr_handle {
        Some(handle) => handle.await.unwrap_or_default(),
        None => String::new(),
    };

    if !status.success() {
        let detail = if stderr_text.is_empty() {
            format!("ffmpeg audio extraction exited with status {status}")
        } else {
            format!("ffmpeg audio extraction failed ({status}): {stderr_text}")
        };
        return Err(AppError::Io(std::io::Error::other(detail)));
    }

    let meta = tokio::fs::metadata(wav_path).await.map_err(|err| {
        AppError::Io(std::io::Error::other(format!(
            "ffmpeg audio output missing after exit: {err}"
        )))
    })?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(AppError::Io(std::io::Error::other(
            "ffmpeg produced an empty WAV file",
        )));
    }

    Ok(())
}

async fn drain_whisper_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    progress_tx: mpsc::Sender<u8>,
    capture_tail: bool,
) -> String {
    let mut captured = Vec::new();
    let mut line_buf = Vec::new();
    let mut chunk = [0u8; 1024];

    while let Ok(read) = reader.read(&mut chunk).await {
        if read == 0 {
            break;
        }
        let slice = &chunk[..read];
        if capture_tail && captured.len() < MAX_STDERR_CAPTURE_BYTES {
            let remaining = MAX_STDERR_CAPTURE_BYTES - captured.len();
            captured.extend_from_slice(&slice[..read.min(remaining)]);
        }

        for &byte in slice {
            if byte == b'\n' || byte == b'\r' {
                if !line_buf.is_empty() {
                    let line = String::from_utf8_lossy(&line_buf);
                    if let Some(pct) = parse_whisper_progress_percent(&line) {
                        let _ = progress_tx.send(pct).await;
                    }
                    line_buf.clear();
                }
            } else if line_buf.len() < MAX_STREAM_LINE_BYTES {
                line_buf.push(byte);
            }
        }
    }

    if !line_buf.is_empty() {
        let line = String::from_utf8_lossy(&line_buf);
        if let Some(pct) = parse_whisper_progress_percent(&line) {
            let _ = progress_tx.send(pct).await;
        }
    }

    String::from_utf8_lossy(&captured).trim().to_string()
}

async fn run_whisper_cli<F>(
    whisper_path: &Path,
    model_path: &Path,
    wav_path: &Path,
    out_prefix: &Path,
    lecture_id: i64,
    cancel: &CancellationToken,
    on_progress: &mut F,
) -> AppResult<()>
where
    F: FnMut(WhisperProgress),
{
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    let mut cmd = Command::new(whisper_path);
    cmd.arg("-m")
        .arg(model_path)
        .arg("-f")
        .arg(wav_path)
        .arg("-ovtt")
        .arg("-of")
        .arg(out_prefix)
        .arg("--print-progress")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|err| {
        AppError::Io(std::io::Error::other(format!(
            "failed to spawn whisper-cli: {err}"
        )))
    })?;

    let (tx, mut rx) = mpsc::channel::<u8>(64);

    let stdout_handle = child.stdout.take().map(|stdout| {
        let tx_clone = tx.clone();
        tokio::spawn(drain_whisper_stream(stdout, tx_clone, false))
    });
    let stderr_handle = child.stderr.take().map(|stderr| {
        let tx_clone = tx.clone();
        tokio::spawn(drain_whisper_stream(stderr, tx_clone, true))
    });
    drop(tx);

    let mut last_percent: u8 = 25;
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(AppError::Cancelled);
            }
            maybe_raw = rx.recv() => {
                match maybe_raw {
                    Some(raw) => {
                        let mapped = map_whisper_percent(raw);
                        if mapped > last_percent {
                            last_percent = mapped;
                            on_progress(WhisperProgress {
                                lecture_id,
                                stage: "transcribing".to_string(),
                                percent: mapped,
                                cues_indexed: 0,
                                message: format!("Transcribing audio ({raw}%)"),
                            });
                        }
                    }
                    None => break,
                }
            }
        }
    }

    let status = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(AppError::Cancelled);
        }
        res = child.wait() => res?,
    };

    if let Some(handle) = stdout_handle {
        let _ = handle.await;
    }
    let stderr_text = match stderr_handle {
        Some(handle) => handle.await.unwrap_or_default(),
        None => String::new(),
    };

    if !status.success() {
        let detail = if stderr_text.is_empty() {
            format!("whisper-cli exited with status {status}")
        } else {
            format!("whisper-cli failed ({status}): {stderr_text}")
        };
        return Err(AppError::Io(std::io::Error::other(detail)));
    }

    Ok(())
}

async fn read_generated_transcript(temp_dir: &Path) -> AppResult<String> {
    for candidate in ["transcript.vtt", "transcript.srt"] {
        let path = temp_dir.join(candidate);
        if path.is_file() {
            let content = tokio::fs::read_to_string(&path).await?;
            if !content.trim().is_empty() {
                return Ok(content);
            }
        }
    }

    Err(AppError::Io(std::io::Error::other(
        "whisper-cli exited without producing a non-empty .vtt or .srt transcript",
    )))
}

struct WhisperPaths<'a> {
    video: &'a Path,
    ffmpeg: &'a Path,
    whisper_cli: &'a Path,
    model: &'a Path,
}

async fn run_offline_whisper_pipeline<F>(
    state: &AppState,
    lecture_id: i64,
    model_size: WhisperModelSize,
    paths: &WhisperPaths<'_>,
    cancel: &CancellationToken,
    mut on_progress: F,
) -> AppResult<WhisperProgress>
where
    F: FnMut(WhisperProgress),
{
    let temp_dir = TempDirGuard::create("whisper")?;
    let wav_path = temp_dir.path().join("audio.wav");
    let out_prefix = temp_dir.path().join("transcript");

    on_progress(WhisperProgress {
        lecture_id,
        stage: "extracting_audio".to_string(),
        percent: 10,
        cues_indexed: 0,
        message: "Extracting 16 kHz mono audio with ffmpeg".to_string(),
    });
    extract_audio_wav(paths.ffmpeg, paths.video, &wav_path, cancel).await?;

    on_progress(WhisperProgress {
        lecture_id,
        stage: "transcribing".to_string(),
        percent: 25,
        cues_indexed: 0,
        message: format!(
            "Transcribing audio with Whisper ({})",
            model_size.ggml_filename()
        ),
    });
    run_whisper_cli(
        paths.whisper_cli,
        paths.model,
        &wav_path,
        &out_prefix,
        lecture_id,
        cancel,
        &mut on_progress,
    )
    .await?;

    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    on_progress(WhisperProgress {
        lecture_id,
        stage: "indexing".to_string(),
        percent: 92,
        cues_indexed: 0,
        message: "Indexing transcript cues and embeddings".to_string(),
    });

    let raw_transcript = read_generated_transcript(temp_dir.path()).await?;
    let db = state.db.clone();
    let embedder = state.embedder.clone();
    let cues_indexed = tokio::task::spawn_blocking(move || {
        subtitles::ingest_lecture_subtitles_with_embedder(
            &db,
            &embedder,
            lecture_id,
            WHISPER_DEFAULT_LANG,
            &raw_transcript,
        )
    })
    .await
    .map_err(|err| {
        AppError::Io(std::io::Error::other(format!(
            "subtitle indexing task failed: {err}"
        )))
    })??;

    let final_progress = WhisperProgress {
        lecture_id,
        stage: "complete".to_string(),
        percent: 100,
        cues_indexed,
        message: format!("Indexed {cues_indexed} transcript cues"),
    };
    on_progress(final_progress.clone());

    Ok(final_progress)
}

pub async fn run_offline_whisper_in_state<F>(
    state: &AppState,
    resource_dir: Option<&Path>,
    lecture_id: i64,
    model_size: WhisperModelSize,
    on_progress: F,
) -> AppResult<WhisperProgress>
where
    F: FnMut(WhisperProgress),
{
    let video_path = load_whisper_target(&state.db, lecture_id)?;
    let ffmpeg_path = sidecars::resolve_sidecar_path(SidecarKind::Ffmpeg, resource_dir)?;
    let whisper_path = sidecars::resolve_sidecar_path(SidecarKind::WhisperCli, resource_dir)?;
    let model_path = resolve_whisper_model_path(&state.data_dir, model_size, &whisper_path)?;
    let cancel = state.tokens.child_token();

    let paths = WhisperPaths {
        video: &video_path,
        ffmpeg: &ffmpeg_path,
        whisper_cli: &whisper_path,
        model: &model_path,
    };

    run_offline_whisper_pipeline(state, lecture_id, model_size, &paths, &cancel, on_progress).await
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn run_offline_whisper(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    lecture_id: i64,
    model_size: WhisperModelSize,
    on_progress: tauri::ipc::Channel<WhisperProgress>,
) -> AppResult<WhisperProgress> {
    let resource_dir = app.path().resource_dir().ok();
    run_offline_whisper_in_state(
        state.inner(),
        resource_dir.as_deref(),
        lecture_id,
        model_size,
        |progress| {
            let _ = on_progress.send(progress);
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn seed_lecture(
        db: &Database,
        course_id: i64,
        lecture_id: i64,
        course_drm: bool,
        lecture_drm: bool,
        vault_encrypted: bool,
        local_video_path: Option<&Path>,
    ) {
        db.with_tx(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                 VALUES ('acc-1', 'Personal', 'personal', 'www', 'account:acc-1')",
                [],
            )?;
            tx.execute(
                "INSERT INTO courses (id, account_id, title, is_drm_flagged, local_vault_encrypted)
                 VALUES (?1, 'acc-1', ?2, ?3, ?4)",
                params![
                    course_id,
                    format!("Course {course_id}"),
                    i64::from(course_drm),
                    i64::from(vault_encrypted),
                ],
            )?;
            tx.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title)
                 VALUES (?1, ?2, 'acc-1', 1, 'Section 1')",
                params![course_id * 10, course_id],
            )?;
            tx.execute(
                "INSERT INTO lectures (
                    id, section_id, course_id, account_id, object_index, title,
                    asset_type, is_drm_protected, offline_status, local_video_path
                 ) VALUES (?1, ?2, ?3, 'acc-1', 1, 'Lecture 1', 'Video', ?4, 'complete', ?5)",
                params![
                    lecture_id,
                    course_id * 10,
                    course_id,
                    i64::from(lecture_drm),
                    local_video_path.map(|p| p.to_string_lossy().into_owned()),
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn parse_whisper_progress_percent_parses_real_output_formats() {
        assert_eq!(
            parse_whisper_progress_percent("whisper_print_progress_callback: progress =  42%"),
            Some(42)
        );
        assert_eq!(parse_whisper_progress_percent("progress =   5%"), Some(5));
        assert_eq!(parse_whisper_progress_percent("progress = 100%"), Some(100));
        assert_eq!(parse_whisper_progress_percent("progress = 0%"), Some(0));
        assert_eq!(parse_whisper_progress_percent("progress=73%"), Some(73));
        assert_eq!(
            parse_whisper_progress_percent("whisper_print_progress_callback: progress = 145%"),
            Some(100)
        );
        assert_eq!(
            parse_whisper_progress_percent("whisper_init_from_file_with_params_no_state: loading"),
            None
        );
        assert_eq!(
            parse_whisper_progress_percent("[00:00:00.000 --> 00:00:04.000] Hello world 50%"),
            None
        );
        assert_eq!(parse_whisper_progress_percent("progress = ok"), None);
        assert_eq!(parse_whisper_progress_percent(""), None);
    }

    #[test]
    fn model_size_filenames_and_serialization_work_as_expected() {
        assert_eq!(WhisperModelSize::Tiny.ggml_filename(), "ggml-tiny.bin");
        assert_eq!(WhisperModelSize::Base.ggml_filename(), "ggml-base.bin");
        assert_eq!(WhisperModelSize::Small.ggml_filename(), "ggml-small.bin");
        assert_eq!(WhisperModelSize::Medium.ggml_filename(), "ggml-medium.bin");

        let serialized = serde_json::to_string(&WhisperModelSize::Small).unwrap();
        assert_eq!(serialized, "\"small\"");
        let deserialized: WhisperModelSize = serde_json::from_str("\"medium\"").unwrap();
        assert_eq!(deserialized, WhisperModelSize::Medium);
    }

    #[test]
    fn base_model_falls_back_to_runtime_and_prefers_the_app_data_copy() {
        let temp_dir = TempDirGuard::create("whisper-base-model").unwrap();
        let data_dir = temp_dir.path().join("app-data");
        let runtime_dir = temp_dir.path().join("whisper");
        let cli_path = runtime_dir.join("whisper-cli.exe");

        let bundled_dir = runtime_dir.join("models").join("whisper");
        fs::create_dir_all(&bundled_dir).unwrap();
        let bundled_base = bundled_dir.join("ggml-base.bin");
        fs::write(&bundled_base, b"ggml-stub").unwrap();

        let resolve_base =
            || resolve_whisper_model_path(&data_dir, WhisperModelSize::Base, &cli_path).unwrap();
        assert_eq!(resolve_base(), bundled_base);

        let manual_dir = data_dir.join("models").join("whisper");
        fs::create_dir_all(&manual_dir).unwrap();
        let manual_base = manual_dir.join("ggml-base.bin");
        fs::write(&manual_base, b"ggml-stub").unwrap();

        assert_eq!(resolve_base(), manual_base);
    }

    #[test]
    fn missing_models_report_the_requested_file_destination_and_official_source() {
        let temp_dir = TempDirGuard::create("whisper-missing-model").unwrap();
        let data_dir = temp_dir.path().join("app-data");
        let runtime_dir = temp_dir.path().join("whisper");
        let cli_path = runtime_dir.join("whisper-cli.exe");
        let bundled_dir = runtime_dir.join("models").join("whisper");
        fs::create_dir_all(&bundled_dir).unwrap();
        fs::write(bundled_dir.join("ggml-small.bin"), b"ggml-stub").unwrap();

        for (size, filename) in [
            (WhisperModelSize::Base, "ggml-base.bin"),
            (WhisperModelSize::Small, "ggml-small.bin"),
        ] {
            let expected_path = data_dir.join("models").join("whisper").join(filename);
            let expected_url =
                format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{filename}");
            let err = resolve_whisper_model_path(&data_dir, size, &cli_path).unwrap_err();
            assert!(
                matches!(
                    &err,
                    AppError::SidecarMissing(msg)
                        if msg.contains(&expected_url)
                            && msg.contains(expected_path.to_string_lossy().as_ref())
                ),
                "{err:?}"
            );
        }
    }

    #[tokio::test]
    async fn rejects_drm_and_encrypted_vault_before_spawning_sidecars() {
        let tmp = TempDirGuard::create("whisper-reject").unwrap();
        let state = AppState::new_in_memory(tmp.path().to_path_buf()).unwrap();
        let video = tmp.path().join("lecture.mp4");
        fs::write(&video, b"dummy-video").unwrap();

        seed_lecture(&state.db, 1, 101, false, true, false, Some(&video));
        seed_lecture(&state.db, 2, 201, true, false, false, Some(&video));
        seed_lecture(&state.db, 3, 301, false, false, true, Some(&video));
        seed_lecture(&state.db, 4, 401, false, false, false, None);

        let missing_res = tmp.path().join("no-sidecars");

        let err_lecture_drm = run_offline_whisper_in_state(
            &state,
            Some(&missing_res),
            101,
            WhisperModelSize::Base,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err_lecture_drm,
            AppError::DrmProtectedLiveOnly { lecture_id: 101 }
        ));

        let err_course_drm = run_offline_whisper_in_state(
            &state,
            Some(&missing_res),
            201,
            WhisperModelSize::Base,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err_course_drm,
            AppError::DrmProtectedLiveOnly { lecture_id: 201 }
        ));

        let err_vault = run_offline_whisper_in_state(
            &state,
            Some(&missing_res),
            301,
            WhisperModelSize::Base,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err_vault, AppError::Encryption(_)));

        let err_missing_video = run_offline_whisper_in_state(
            &state,
            Some(&missing_res),
            401,
            WhisperModelSize::Base,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err_missing_video, AppError::NotFound(_)));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn streams_progress_and_indexes_subtitles_and_embeddings() {
        let tmp = TempDirGuard::create("whisper-e2e").unwrap();
        let state = AppState::new_in_memory(tmp.path().to_path_buf()).unwrap();
        let video = tmp.path().join("lecture_701.mp4");
        fs::write(&video, b"fake-mp4-content").unwrap();
        let model = tmp.path().join("ggml-tiny.bin");
        fs::write(&model, b"fake-ggml-model").unwrap();

        seed_lecture(&state.db, 7, 701, false, false, false, Some(&video));

        let stub_ffmpeg = tmp.path().join("fake-ffmpeg.cmd");
        fs::write(
            &stub_ffmpeg,
            "@echo off\r\n\
             for %%A in (%*) do set LAST=%%~A\r\n\
             echo RIFF-WAV-STUB>\"%LAST%\"\r\n\
             exit /b 0\r\n",
        )
        .unwrap();

        let stub_whisper = tmp.path().join("fake-whisper.cmd");
        fs::write(
            &stub_whisper,
            "@echo off\r\n\
             setlocal enabledelayedexpansion\r\n\
             set OUTPREFIX=\r\n\
             :loop\r\n\
             if \"%~1\"==\"\" goto done\r\n\
             if \"%~1\"==\"-of\" (\r\n\
               set OUTPREFIX=%~2\r\n\
               shift\r\n\
             )\r\n\
             shift\r\n\
             goto loop\r\n\
             :done\r\n\
             echo whisper_print_progress_callback: progress =  40%% 1>&2\r\n\
             echo whisper_print_progress_callback: progress = 100%% 1>&2\r\n\
             (\r\n\
               echo WEBVTT\r\n\
               echo.\r\n\
               echo 00:00:01.000 --^> 00:00:04.000\r\n\
               echo Running cargo clip py in Rust\r\n\
               echo.\r\n\
               echo 00:00:05.000 --^> 00:00:08.000\r\n\
               echo Exploring SQL lite FTS5 search\r\n\
             )>\"%OUTPREFIX%.vtt\"\r\n\
             exit /b 0\r\n",
        )
        .unwrap();

        let cancel = state.tokens.child_token();
        let mut events = Vec::new();
        let paths = WhisperPaths {
            video: &video,
            ffmpeg: &stub_ffmpeg,
            whisper_cli: &stub_whisper,
            model: &model,
        };
        let result = run_offline_whisper_pipeline(
            &state,
            701,
            WhisperModelSize::Tiny,
            &paths,
            &cancel,
            |ev| events.push(ev),
        )
        .await
        .unwrap();

        assert_eq!(result.lecture_id, 701);
        assert_eq!(result.stage, "complete");
        assert_eq!(result.percent, 100);
        assert_eq!(result.cues_indexed, 2);

        assert!(events
            .iter()
            .any(|e| e.stage == "extracting_audio" && e.percent == 10));
        assert!(events
            .iter()
            .any(|e| e.stage == "transcribing" && e.percent == 25));
        assert!(events
            .iter()
            .any(|e| e.stage == "transcribing" && e.percent > 25 && e.percent <= 89));
        assert!(events
            .iter()
            .any(|e| e.stage == "indexing" && e.percent == 92));
        assert_eq!(events.last(), Some(&result));

        let (cue_count, non_null_embeddings, fts_count): (i64, i64, i64) = state
            .db
            .with_conn(|conn| {
                let cues = conn.query_row(
                    "SELECT COUNT(*), COUNT(embedding_blob) FROM subtitle_cues WHERE lecture_id = 701",
                    [],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )?;
                let fts: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM library_search_fts WHERE source_type = 'subtitle' AND lecture_id = 701",
                    [],
                    |r| r.get(0),
                )?;
                Ok((cues.0, cues.1, fts))
            })
            .unwrap();

        assert_eq!(cue_count, 2);
        assert_eq!(non_null_embeddings, 2);
        assert_eq!(fts_count, 2);
    }
}
