use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::Manager;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::sidecars::{self, SidecarKind};
use crate::state::{AppState, Subsystem};

const MAX_STDERR_CAPTURE_BYTES: usize = 8 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HevcEncoder {
    Nvenc,
    Qsv,
    Amf,
    Libx265,
}

impl HevcEncoder {
    const PRIORITY_ORDER: [Self; 4] = [Self::Nvenc, Self::Qsv, Self::Amf, Self::Libx265];

    #[must_use]
    pub const fn ffmpeg_codec_name(&self) -> &'static str {
        match self {
            Self::Nvenc => "hevc_nvenc",
            Self::Qsv => "hevc_qsv",
            Self::Amf => "hevc_amf",
            Self::Libx265 => "libx265",
        }
    }

    #[must_use]
    pub const fn encode_args(&self) -> &'static [&'static str] {
        match self {
            Self::Nvenc => &["-preset", "p5", "-cq", "28"],
            Self::Qsv => &["-preset", "medium", "-global_quality", "28"],
            Self::Amf => &["-quality", "balanced", "-qp_i", "28", "-qp_p", "28"],
            Self::Libx265 => &["-preset", "medium", "-crf", "28"],
        }
    }

    #[must_use]
    pub const fn is_hardware(&self) -> bool {
        matches!(self, Self::Nvenc | Self::Qsv | Self::Amf)
    }

    fn from_codec_name(name: &str) -> Option<Self> {
        match name {
            "hevc_nvenc" => Some(Self::Nvenc),
            "hevc_qsv" => Some(Self::Qsv),
            "hevc_amf" => Some(Self::Amf),
            "libx265" => Some(Self::Libx265),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscodeResultDto {
    pub lecture_id: i64,
    pub encoder_used: String,
    pub original_bytes: u64,
    pub transcoded_bytes: u64,
    pub saved_bytes: i64,
    pub output_path: String,
}

struct TempFileCleanup {
    path: PathBuf,
    active: bool,
}

impl TempFileCleanup {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[must_use]
pub fn parse_available_hevc_encoders(encoders_stdout: &str) -> Vec<HevcEncoder> {
    let mut available = HashSet::new();

    for line in encoders_stdout.lines() {
        let mut tokens = line.split_whitespace();
        let (Some(flags), Some(codec_name)) = (tokens.next(), tokens.next()) else {
            continue;
        };
        if !flags.starts_with('V') {
            continue;
        }
        if let Some(encoder) = HevcEncoder::from_codec_name(codec_name) {
            available.insert(encoder);
        }
    }

    HevcEncoder::PRIORITY_ORDER
        .into_iter()
        .filter(|encoder| available.contains(encoder))
        .collect()
}

async fn probe_candidate_hevc_encoders(
    ffmpeg_path: &Path,
    cancel: Option<&CancellationToken>,
) -> AppResult<Vec<HevcEncoder>> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::Cancelled);
    }

    let mut cmd = Command::new(ffmpeg_path);
    cmd.arg("-hide_banner")
        .arg("-encoders")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let child = cmd
        .spawn()
        .map_err(|err| AppError::Download(format!("failed to spawn ffmpeg -encoders: {err}")))?;

    let output = match cancel {
        Some(token) => tokio::select! {
            () = token.cancelled() => return Err(AppError::Cancelled),
            res = child.wait_with_output() => res?,
        },
        None => child.wait_with_output().await?,
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        let msg = if detail.is_empty() {
            format!("ffmpeg -encoders exited with status {}", output.status)
        } else {
            format!("ffmpeg -encoders failed ({}): {detail}", output.status)
        };
        return Err(AppError::Download(msg));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let candidates = parse_available_hevc_encoders(&stdout);
    if candidates.is_empty() {
        return Err(AppError::Download(
            "ffmpeg does not report any supported HEVC encoder (hevc_nvenc, hevc_qsv, hevc_amf, libx265)".to_string(),
        ));
    }

    Ok(candidates)
}

/// Probes `ffmpeg -hide_banner -encoders` and returns the highest-priority supported HEVC encoder.
///
/// # Errors
///
/// Returns `AppError::Download` if `ffmpeg` cannot be spawned, exits non-zero, or reports no
/// supported HEVC encoders, or `AppError::Io` on process I/O failures.
pub async fn probe_best_hevc_encoder(ffmpeg_path: &Path) -> AppResult<HevcEncoder> {
    probe_candidate_hevc_encoders(ffmpeg_path, None)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| {
            AppError::Download("ffmpeg does not report any supported HEVC encoder".to_string())
        })
}

fn sibling_hevc_temp_path(src: &Path) -> PathBuf {
    let stem = src
        .file_stem()
        .or_else(|| src.file_name())
        .unwrap_or_else(|| OsStr::new("lecture"));
    let mut file_name = stem.to_os_string();
    file_name.push(".hevc.tmp.mp4");

    match src.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(file_name),
        _ => PathBuf::from(file_name),
    }
}

fn compute_saved_bytes(original_bytes: u64, transcoded_bytes: u64) -> i64 {
    let diff = i128::from(original_bytes) - i128::from(transcoded_bytes);
    i64::try_from(diff).unwrap_or(if diff.is_negative() {
        i64::MIN
    } else {
        i64::MAX
    })
}

fn load_transcode_target(db: &Database, lecture_id: i64) -> AppResult<PathBuf> {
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

    // Vault encryption removes plaintext `.mp4` files while leaving `local_video_path` set,
    // so check vault status before asserting the plaintext video exists on disk.
    if vault_encrypted {
        return Err(AppError::Encryption(
            "Decrypt course vault before transcoding".to_string(),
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

async fn run_ffmpeg_transcode(
    ffmpeg_path: &Path,
    src_path: &Path,
    tmp_path: &Path,
    encoder: HevcEncoder,
    cancel: &CancellationToken,
) -> AppResult<()> {
    let mut cmd = Command::new(ffmpeg_path);
    cmd.arg("-y")
        .arg("-i")
        .arg(src_path)
        .arg("-c:v")
        .arg(encoder.ffmpeg_codec_name())
        .args(encoder.encode_args())
        .arg("-c:a")
        .arg("copy")
        .arg("-movflags")
        .arg("+faststart")
        .arg(tmp_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd
        .spawn()
        .map_err(|err| AppError::Download(format!("failed to spawn ffmpeg: {err}")))?;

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
        let codec = encoder.ffmpeg_codec_name();
        let detail = if stderr_text.is_empty() {
            format!("ffmpeg ({codec}) exited with status {status}")
        } else {
            format!("ffmpeg ({codec}) failed ({status}): {stderr_text}")
        };
        return Err(AppError::Download(detail));
    }

    Ok(())
}

async fn transcode_with_fallback(
    ffmpeg_path: &Path,
    src_path: &Path,
    candidates: &[HevcEncoder],
    cancel: &CancellationToken,
) -> AppResult<(HevcEncoder, u64)> {
    let mut cleanup = TempFileCleanup::new(sibling_hevc_temp_path(src_path));

    for (idx, &encoder) in candidates.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }

        let _ = tokio::fs::remove_file(cleanup.path()).await;

        let attempt =
            run_ffmpeg_transcode(ffmpeg_path, src_path, cleanup.path(), encoder, cancel).await;

        let failure = match attempt {
            Ok(()) => match tokio::fs::metadata(cleanup.path()).await {
                Ok(meta) if meta.is_file() && meta.len() > 0 => {
                    tokio::fs::rename(cleanup.path(), src_path).await?;
                    cleanup.disarm();
                    return Ok((encoder, meta.len()));
                }
                Ok(_) => AppError::Download(format!(
                    "ffmpeg ({}) produced an empty output file",
                    encoder.ffmpeg_codec_name()
                )),
                Err(err) => AppError::Download(format!(
                    "ffmpeg ({}) output file missing after exit: {err}",
                    encoder.ffmpeg_codec_name()
                )),
            },
            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
            Err(err) => err,
        };

        if encoder.is_hardware() && idx + 1 < candidates.len() {
            tracing::warn!(
                encoder = encoder.ffmpeg_codec_name(),
                error = %failure,
                "hardware HEVC encoder failed; falling back to next candidate"
            );
            continue;
        }

        return Err(failure);
    }

    Err(AppError::Download(
        "no HEVC encoder candidates available for transcoding".to_string(),
    ))
}

/// Transcodes an offline lecture video to HEVC in place using the best working hardware
/// encoder with automatic fallback down to `libx265`, updating `lectures.video_codec`.
///
/// # Errors
///
/// Returns `AppError::InvalidInput` if `lecture_id <= 0`, `AppError::NotFound` if the lecture
/// or local video is missing, `AppError::DrmProtectedLiveOnly` for DRM lectures/courses,
/// `AppError::Encryption` when the course vault is encrypted, `AppError::SidecarMissing` if
/// `ffmpeg` is not bundled, `AppError::Cancelled` if cancelled, or `AppError::Download`/`AppError::Io`
/// if transcoding fails across all available encoders.
pub async fn transcode_lecture_hevc_in_state(
    state: &AppState,
    resource_dir: Option<&Path>,
    lecture_id: i64,
) -> AppResult<TranscodeResultDto> {
    let src_path = load_transcode_target(&state.db, lecture_id)?;
    let original_bytes = tokio::fs::metadata(&src_path).await?.len();
    let ffmpeg_path = sidecars::resolve_sidecar_path(SidecarKind::Ffmpeg, resource_dir)?;

    let cancel = state.tokens.subsystem_child(Subsystem::Downloads);
    let candidates = probe_candidate_hevc_encoders(&ffmpeg_path, Some(&cancel)).await?;
    let (encoder_used, transcoded_bytes) =
        transcode_with_fallback(&ffmpeg_path, &src_path, &candidates, &cancel).await?;

    state.db.with_conn(|conn| {
        conn.execute(
            "UPDATE lectures SET video_codec = 'hevc' WHERE id = ?1",
            params![lecture_id],
        )?;
        Ok(())
    })?;

    Ok(TranscodeResultDto {
        lecture_id,
        encoder_used: encoder_used.ffmpeg_codec_name().to_string(),
        original_bytes,
        transcoded_bytes,
        saved_bytes: compute_saved_bytes(original_bytes, transcoded_bytes),
        output_path: src_path.to_string_lossy().into_owned(),
    })
}

/// Transcodes an offline lecture video to HEVC (H.265) using hardware acceleration
/// (`hevc_nvenc`, `hevc_qsv`, `hevc_amf`) with automatic fallback to `libx265`.
///
/// # Errors
///
/// Propagates validation, DRM, vault encryption, sidecar resolution, cancellation,
/// transcoding, and database errors from `transcode_lecture_hevc_in_state`.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn transcode_lecture_hevc(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    lecture_id: i64,
) -> AppResult<TranscodeResultDto> {
    let resource_dir = app.path().resource_dir().ok();
    transcode_lecture_hevc_in_state(state.inner(), resource_dir.as_deref(), lecture_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("lectra-transcode-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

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
    fn parse_available_hevc_encoders_orders_by_priority_from_ffmpeg_output() {
        let ffmpeg_stdout = r"
Encoders:
 V..... = Video
 A..... = Audio
 S..... = Subtitle
 .F.... = Frame-level multithreading
 ..S... = Slice-level multithreading
 ...X.. = Codec is experimental
 ....B. = Supports draw_horiz_band
 .....D = Supports direct rendering method 1
 ------
 A....D aac                  AAC (Advanced Audio Coding)
 V....D libx264              libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10
 V....D hevc_amf             AMD AMF HEVC encoder (codec hevc)
 V....D libx265              libx265 H.265 / HEVC (codec hevc)
 V..... hevc_qsv             HEVC (Intel Quick Sync Video) (codec hevc)
 V....D hevc_nvenc           NVIDIA NVENC hevc encoder (codec hevc)
 V....D hevc_nvenc           Duplicate line should be ignored
 A....D opus                 Mentioning hevc_nvenc in audio description
";

        assert_eq!(
            parse_available_hevc_encoders(ffmpeg_stdout),
            vec![
                HevcEncoder::Nvenc,
                HevcEncoder::Qsv,
                HevcEncoder::Amf,
                HevcEncoder::Libx265,
            ]
        );
    }

    #[test]
    fn parse_available_hevc_encoders_handles_partial_subsets_and_libx265_fallback() {
        let qsv_and_x265 = "\
 V....D libx265              libx265 H.265 / HEVC (codec hevc)
 V..... hevc_qsv             HEVC (Intel Quick Sync Video) (codec hevc)
";
        assert_eq!(
            parse_available_hevc_encoders(qsv_and_x265),
            vec![HevcEncoder::Qsv, HevcEncoder::Libx265]
        );

        let amf_and_nvenc = "\
 V....D hevc_amf             AMD AMF HEVC encoder (codec hevc)
 V....D hevc_nvenc           NVIDIA NVENC hevc encoder (codec hevc)
";
        assert_eq!(
            parse_available_hevc_encoders(amf_and_nvenc),
            vec![HevcEncoder::Nvenc, HevcEncoder::Amf]
        );

        let libx265_only = " V....D libx265              libx265 H.265 / HEVC (codec hevc)\n";
        assert_eq!(
            parse_available_hevc_encoders(libx265_only),
            vec![HevcEncoder::Libx265]
        );

        assert!(parse_available_hevc_encoders(" V....D libx264 H.264\n").is_empty());
    }

    #[test]
    fn encoder_metadata_matches_expected_ffmpeg_flags() {
        assert_eq!(HevcEncoder::Nvenc.ffmpeg_codec_name(), "hevc_nvenc");
        assert_eq!(
            HevcEncoder::Nvenc.encode_args(),
            &["-preset", "p5", "-cq", "28"]
        );
        assert!(HevcEncoder::Nvenc.is_hardware());

        assert_eq!(HevcEncoder::Qsv.ffmpeg_codec_name(), "hevc_qsv");
        assert_eq!(
            HevcEncoder::Qsv.encode_args(),
            &["-preset", "medium", "-global_quality", "28"]
        );
        assert!(HevcEncoder::Qsv.is_hardware());

        assert_eq!(HevcEncoder::Amf.ffmpeg_codec_name(), "hevc_amf");
        assert_eq!(
            HevcEncoder::Amf.encode_args(),
            &["-quality", "balanced", "-qp_i", "28", "-qp_p", "28"]
        );
        assert!(HevcEncoder::Amf.is_hardware());

        assert_eq!(HevcEncoder::Libx265.ffmpeg_codec_name(), "libx265");
        assert_eq!(
            HevcEncoder::Libx265.encode_args(),
            &["-preset", "medium", "-crf", "28"]
        );
        assert!(!HevcEncoder::Libx265.is_hardware());
    }

    #[tokio::test]
    async fn rejects_drm_protected_lecture_before_launching_ffmpeg() {
        let tmp = TempDirGuard::new("drm-reject");
        let state = AppState::new_in_memory(tmp.path().to_path_buf()).unwrap();
        let video = tmp.path().join("lecture_101.mp4");
        fs::write(&video, b"dummy-video-bytes").unwrap();

        seed_lecture(&state.db, 1, 101, false, true, false, Some(&video));
        seed_lecture(&state.db, 2, 201, true, false, false, Some(&video));

        let nonexistent_res = tmp.path().join("no-sidecars");
        let err_lecture = transcode_lecture_hevc_in_state(&state, Some(&nonexistent_res), 101)
            .await
            .unwrap_err();
        assert!(matches!(
            err_lecture,
            AppError::DrmProtectedLiveOnly { lecture_id: 101 }
        ));

        let err_course = transcode_lecture_hevc_in_state(&state, Some(&nonexistent_res), 201)
            .await
            .unwrap_err();
        assert!(matches!(
            err_course,
            AppError::DrmProtectedLiveOnly { lecture_id: 201 }
        ));
    }

    #[tokio::test]
    async fn rejects_vault_encrypted_course_before_launching_ffmpeg() {
        let tmp = TempDirGuard::new("vault-reject");
        let state = AppState::new_in_memory(tmp.path().to_path_buf()).unwrap();
        let plain_path = tmp.path().join("lecture_301.mp4");
        let vault_path = tmp.path().join("lecture_301.mp4.lectra");
        fs::write(&vault_path, b"LECTRA_V1-encrypted").unwrap();

        seed_lecture(&state.db, 3, 301, false, false, true, Some(&plain_path));

        let nonexistent_res = tmp.path().join("no-sidecars");
        let err = transcode_lecture_hevc_in_state(&state, Some(&nonexistent_res), 301)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AppError::Encryption(msg) if msg == "Decrypt course vault before transcoding"),
            "unexpected error: {err:?}"
        );
    }

    #[tokio::test]
    async fn rejects_missing_lecture_and_missing_local_video() {
        let tmp = TempDirGuard::new("missing-video");
        let state = AppState::new_in_memory(tmp.path().to_path_buf()).unwrap();
        let missing_path = tmp.path().join("does-not-exist.mp4");

        seed_lecture(&state.db, 4, 401, false, false, false, None);
        seed_lecture(&state.db, 5, 501, false, false, false, Some(&missing_path));

        let nonexistent_res = tmp.path().join("no-sidecars");

        let err_unknown = transcode_lecture_hevc_in_state(&state, Some(&nonexistent_res), 999)
            .await
            .unwrap_err();
        assert!(matches!(err_unknown, AppError::NotFound(_)));

        let err_none = transcode_lecture_hevc_in_state(&state, Some(&nonexistent_res), 401)
            .await
            .unwrap_err();
        assert!(matches!(err_none, AppError::NotFound(_)));

        let err_missing_file = transcode_lecture_hevc_in_state(&state, Some(&nonexistent_res), 501)
            .await
            .unwrap_err();
        assert!(matches!(err_missing_file, AppError::NotFound(_)));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn falls_back_from_failed_nvenc_to_libx265_and_replaces_file_atomically() {
        let tmp = TempDirGuard::new("hw-fallback");
        let video = tmp.path().join("lecture_77.mp4");
        fs::write(&video, vec![0xABu8; 256]).unwrap();

        let stub_ffmpeg = tmp.path().join("fake-ffmpeg.cmd");
        fs::write(
            &stub_ffmpeg,
            "@echo off\r\n\
             if \"%1\"==\"-hide_banner\" (\r\n\
               echo  V....D hevc_nvenc           NVIDIA NVENC\r\n\
               echo  V....D libx265              libx265\r\n\
               exit /b 0\r\n\
             )\r\n\
             echo %* | findstr /C:\"hevc_nvenc\" >nul\r\n\
             if not errorlevel 1 (\r\n\
               echo Cannot load nvcuda.dll 1>&2\r\n\
               exit /b 1\r\n\
             )\r\n\
             for %%A in (%*) do set LAST=%%~A\r\n\
             echo hevc-output-payload>\"%LAST%\"\r\n\
             exit /b 0\r\n",
        )
        .unwrap();

        let best = probe_best_hevc_encoder(&stub_ffmpeg).await.unwrap();
        assert_eq!(best, HevcEncoder::Nvenc);

        let candidates = probe_candidate_hevc_encoders(&stub_ffmpeg, None)
            .await
            .unwrap();
        assert_eq!(candidates, vec![HevcEncoder::Nvenc, HevcEncoder::Libx265]);

        let cancel = CancellationToken::new();
        let (encoder_used, transcoded_bytes) =
            transcode_with_fallback(&stub_ffmpeg, &video, &candidates, &cancel)
                .await
                .unwrap();

        assert_eq!(encoder_used, HevcEncoder::Libx265);
        assert!(transcoded_bytes > 0);
        assert!(transcoded_bytes < 256);
        assert_eq!(fs::metadata(&video).unwrap().len(), transcoded_bytes);
        assert!(!sibling_hevc_temp_path(&video).exists());
    }
}
