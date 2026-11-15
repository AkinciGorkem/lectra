use std::path::{Path, PathBuf};
use std::process::Stdio;

use image::DynamicImage;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::Manager;
use tokio::process::Command;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::notes_obsidian::{self, NoteInputDto, NoteType};
use crate::sidecars::{self, SidecarKind};
use crate::state::AppState;

const BLACK_FRAME_LUMA_THRESHOLD: u8 = 6;
const BLACK_FRAME_MIN_PERCENT: u128 = 98;
const OCRS_DETECTION_MODEL_FILE: &str = "detection.rten";
const OCRS_RECOGNITION_MODEL_FILE: &str = "recognition.rten";
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrResultDto {
    pub lecture_id: i64,
    pub timestamp_sec: i64,
    pub engine_used: String,
    pub extracted_text: String,
    pub saved_note_id: Option<String>,
}

/// Returns `true` when the decoded frame is empty or at least 98% of its grayscale pixels
/// have luma `< 6`, which is characteristic of hardware/Widevine DRM black-frame capture.
#[must_use]
pub fn is_drm_black_frame(img: &DynamicImage) -> bool {
    let gray = img.to_luma8();
    let (width, height) = gray.dimensions();
    let total_pixels = u128::from(width) * u128::from(height);
    if total_pixels == 0 {
        return true;
    }

    let dark_pixels = gray
        .pixels()
        .filter(|pixel| pixel.0[0] < BLACK_FRAME_LUMA_THRESHOLD)
        .count() as u128;

    dark_pixels * 100 >= total_pixels * BLACK_FRAME_MIN_PERCENT
}

pub trait OcrBackend: Send + Sync {
    fn name(&self) -> &'static str;
    fn recognize(&self, image_bytes: &[u8], img: &DynamicImage) -> AppResult<String>;
}

#[cfg(target_os = "windows")]
#[derive(Debug, Default, Clone, Copy)]
pub struct WinRtOcrBackend;

#[cfg(target_os = "windows")]
impl WinRtOcrBackend {
    fn recognize_bytes(image_bytes: &[u8]) -> AppResult<String> {
        use windows::Graphics::Imaging::BitmapDecoder;
        use windows::Media::Ocr::OcrEngine;
        use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

        let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|err| {
            AppError::Ocr(format!(
                "WinRT OcrEngine unavailable for user profile languages: {err}"
            ))
        })?;

        let stream = InMemoryRandomAccessStream::new().map_err(|err| {
            AppError::Ocr(format!("failed to create WinRT in-memory stream: {err}"))
        })?;
        let output_stream = stream.GetOutputStreamAt(0).map_err(|err| {
            AppError::Ocr(format!("failed to open WinRT stream output handle: {err}"))
        })?;

        let writer = DataWriter::CreateDataWriter(&output_stream)
            .map_err(|err| AppError::Ocr(format!("failed to create WinRT DataWriter: {err}")))?;
        writer
            .WriteBytes(image_bytes)
            .map_err(|err| AppError::Ocr(format!("failed to write image bytes to WinRT: {err}")))?;
        writer
            .StoreAsync()
            .map_err(|err| AppError::Ocr(format!("failed to store WinRT image buffer: {err}")))?
            .get()
            .map_err(|err| AppError::Ocr(format!("WinRT StoreAsync failed: {err}")))?;
        writer
            .FlushAsync()
            .map_err(|err| AppError::Ocr(format!("failed to flush WinRT image buffer: {err}")))?
            .get()
            .map_err(|err| AppError::Ocr(format!("WinRT FlushAsync failed: {err}")))?;
        let _ = writer.DetachStream();

        stream
            .Seek(0)
            .map_err(|err| AppError::Ocr(format!("failed to rewind WinRT image stream: {err}")))?;

        let decoder = BitmapDecoder::CreateAsync(&stream)
            .map_err(|err| AppError::Ocr(format!("failed to create WinRT BitmapDecoder: {err}")))?
            .get()
            .map_err(|err| AppError::Ocr(format!("WinRT BitmapDecoder failed: {err}")))?;

        let bitmap = decoder
            .GetSoftwareBitmapAsync()
            .map_err(|err| AppError::Ocr(format!("failed to request WinRT SoftwareBitmap: {err}")))?
            .get()
            .map_err(|err| AppError::Ocr(format!("WinRT GetSoftwareBitmapAsync failed: {err}")))?;

        let result = engine
            .RecognizeAsync(&bitmap)
            .map_err(|err| AppError::Ocr(format!("failed to start WinRT RecognizeAsync: {err}")))?
            .get()
            .map_err(|err| AppError::Ocr(format!("WinRT RecognizeAsync failed: {err}")))?;

        let lines_view = result
            .Lines()
            .map_err(|err| AppError::Ocr(format!("failed to read WinRT OCR lines: {err}")))?;

        let mut measured_lines: Vec<(Option<f32>, f32, usize, String)> = Vec::new();
        for line in lines_view {
            let text = line
                .Text()
                .map_err(|err| AppError::Ocr(format!("failed to read WinRT OCR line text: {err}")))?
                .to_string_lossy();

            let mut min_x: Option<f32> = None;
            let mut total_word_width = 0.0_f32;
            let mut total_chars = 0usize;

            if let Ok(words) = line.Words() {
                for word in words {
                    if let (Ok(rect), Ok(word_text)) = (word.BoundingRect(), word.Text()) {
                        let word_chars = word_text.to_string_lossy().chars().count();
                        if word_chars > 0 && rect.Width > 0.0 {
                            min_x = Some(min_x.map_or(rect.X, |current| current.min(rect.X)));
                            total_word_width += rect.Width;
                            total_chars += word_chars;
                        }
                    }
                }
            }

            measured_lines.push((min_x, total_word_width, total_chars, text));
        }

        Ok(format_lines_preserving_indentation(&measured_lines))
    }
}

#[cfg(target_os = "windows")]
impl OcrBackend for WinRtOcrBackend {
    fn name(&self) -> &'static str {
        "winrt"
    }

    fn recognize(&self, image_bytes: &[u8], _img: &DynamicImage) -> AppResult<String> {
        Self::recognize_bytes(image_bytes)
    }
}

fn format_lines_preserving_indentation(lines: &[(Option<f32>, f32, usize, String)]) -> String {
    if lines.is_empty() {
        return String::new();
    }

    let min_left_x = lines
        .iter()
        .filter_map(|(left_x, _, _, _)| *left_x)
        .reduce(f32::min);

    let (sum_width, sum_chars) = lines
        .iter()
        .fold((0.0_f32, 0usize), |(w, c), (_, width, chars, _)| {
            (w + width, c + chars)
        });
    let avg_char_width = if sum_chars > 0 && sum_width > 0.0 {
        Some(sum_width / sum_chars as f32)
    } else {
        None
    };

    let formatted: Vec<String> = lines
        .iter()
        .map(|(left_x, _, _, text)| {
            let indent_spaces = match (min_left_x, *left_x, avg_char_width) {
                (Some(base_x), Some(line_x), Some(char_w)) if char_w > 0.5 && line_x > base_x => {
                    let spaces = ((line_x - base_x) / char_w).round();
                    (spaces.max(0.0) as usize).min(32)
                }
                _ => 0,
            };

            if indent_spaces > 0 {
                format!("{}{}", " ".repeat(indent_spaces), text)
            } else {
                text.clone()
            }
        })
        .collect();

    formatted.join("\n")
}

#[derive(Debug, Clone)]
pub struct OcrsFallbackBackend {
    models_dir: PathBuf,
}

impl OcrsFallbackBackend {
    #[must_use]
    pub fn from_data_dir(data_dir: &Path) -> Self {
        Self {
            models_dir: data_dir.join("models").join("ocrs"),
        }
    }

    #[must_use]
    pub fn new(models_dir: PathBuf) -> Self {
        Self { models_dir }
    }
}

impl OcrBackend for OcrsFallbackBackend {
    fn name(&self) -> &'static str {
        "ocrs"
    }

    fn recognize(&self, _image_bytes: &[u8], img: &DynamicImage) -> AppResult<String> {
        let detection_path = self.models_dir.join(OCRS_DETECTION_MODEL_FILE);
        let recognition_path = self.models_dir.join(OCRS_RECOGNITION_MODEL_FILE);

        if !detection_path.is_file() || !recognition_path.is_file() {
            return Err(AppError::Ocr(format!(
                "pure-Rust ocrs fallback models are not installed; place {OCRS_DETECTION_MODEL_FILE} and {OCRS_RECOGNITION_MODEL_FILE} in {}",
                self.models_dir.display()
            )));
        }

        let detection_model = rten::Model::load_file(&detection_path).map_err(|err| {
            AppError::Ocr(format!(
                "failed to load ocrs detection model {}: {err}",
                detection_path.display()
            ))
        })?;
        let recognition_model = rten::Model::load_file(&recognition_path).map_err(|err| {
            AppError::Ocr(format!(
                "failed to load ocrs recognition model {}: {err}",
                recognition_path.display()
            ))
        })?;

        let engine = ocrs::OcrEngine::new(ocrs::OcrEngineParams {
            detection_model: Some(detection_model),
            recognition_model: Some(recognition_model),
            ..Default::default()
        })
        .map_err(|err| AppError::Ocr(format!("failed to initialize ocrs engine: {err}")))?;

        let rgb = img.to_rgb8();
        let img_source = ocrs::ImageSource::from_bytes(rgb.as_raw(), rgb.dimensions())
            .map_err(|err| AppError::Ocr(format!("failed to prepare ocrs image source: {err}")))?;
        let ocr_input = engine
            .prepare_input(img_source)
            .map_err(|err| AppError::Ocr(format!("failed to preprocess image for ocrs: {err}")))?;

        engine
            .get_text(&ocr_input)
            .map_err(|err| AppError::Ocr(format!("ocrs recognition failed: {err}")))
    }
}

/// Decodes raw PNG/JPEG frame bytes, rejects DRM black frames before invoking any OCR engine,
/// and runs the primary OCR backend with automatic fallback to the secondary backend on error.
pub fn run_ocr_with_fallback(
    image_bytes: &[u8],
    primary: Option<&dyn OcrBackend>,
    fallback: &dyn OcrBackend,
) -> AppResult<(String, String)> {
    if image_bytes.is_empty() {
        return Err(AppError::InvalidInput(
            "OCR frame image bytes must not be empty".to_string(),
        ));
    }

    let img = image::load_from_memory(image_bytes)
        .map_err(|err| AppError::Ocr(format!("failed to decode frame image: {err}")))?;

    if is_drm_black_frame(&img) {
        return Err(AppError::DrmBlackFrameDetected);
    }

    let mut primary_error: Option<AppError> = None;
    if let Some(primary_backend) = primary {
        match primary_backend.recognize(image_bytes, &img) {
            Ok(text) => return Ok((primary_backend.name().to_string(), text)),
            Err(err) => {
                tracing::warn!(
                    backend = primary_backend.name(),
                    error = %err,
                    "primary OCR backend failed; falling back to secondary engine"
                );
                primary_error = Some(err);
            }
        }
    }

    match fallback.recognize(image_bytes, &img) {
        Ok(text) => Ok((fallback.name().to_string(), text)),
        Err(fallback_err) => match primary_error {
            Some(first_err) => Err(AppError::Ocr(format!(
                "primary OCR failed ({first_err}); fallback OCR failed ({fallback_err})"
            ))),
            None => Err(fallback_err),
        },
    }
}

struct LectureFrameSource {
    is_drm_protected: bool,
    local_video_path: Option<PathBuf>,
}

fn load_lecture_frame_source(db: &Database, lecture_id: i64) -> AppResult<LectureFrameSource> {
    let row = db.with_conn(|conn| {
        Ok(conn
            .query_row(
                "SELECT l.is_drm_protected, c.is_drm_flagged, l.local_video_path
                 FROM lectures l
                 INNER JOIN courses c
                     ON c.id = l.course_id AND c.account_id = l.account_id
                 WHERE l.id = ?1",
                params![lecture_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)? != 0,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?)
    })?;

    let Some((lecture_drm, course_drm, local_video_path)) = row else {
        return Err(AppError::NotFound(format!(
            "lecture {lecture_id} not found"
        )));
    };

    let path = local_video_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    Ok(LectureFrameSource {
        is_drm_protected: lecture_drm || course_drm,
        local_video_path: path,
    })
}

async fn extract_video_frame_png(
    ffmpeg_path: &Path,
    video_path: &Path,
    timestamp_sec: i64,
) -> AppResult<Vec<u8>> {
    let mut cmd = Command::new(ffmpeg_path);
    cmd.arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-ss")
        .arg(timestamp_sec.to_string())
        .arg("-i")
        .arg(video_path)
        .arg("-frames:v")
        .arg("1")
        .arg("-f")
        .arg("image2pipe")
        .arg("-vcodec")
        .arg("png")
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output = cmd.output().await.map_err(|err| {
        AppError::Ocr(format!("failed to execute ffmpeg frame extraction: {err}"))
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        let msg = if detail.is_empty() {
            format!(
                "ffmpeg frame extraction exited with status {}",
                output.status
            )
        } else {
            format!(
                "ffmpeg frame extraction failed ({}): {detail}",
                output.status
            )
        };
        return Err(AppError::Ocr(msg));
    }

    if output.stdout.is_empty() {
        return Err(AppError::Ocr(format!(
            "ffmpeg extracted an empty frame at {timestamp_sec}s"
        )));
    }

    Ok(output.stdout)
}

fn format_ocr_note_markdown(extracted_text: &str) -> String {
    format!("```\n{}\n```", extracted_text.trim_end())
}

pub async fn capture_frame_code_ocr_in_state(
    state: &AppState,
    resource_dir: Option<&Path>,
    lecture_id: i64,
    timestamp_sec: i64,
    image_bytes: Option<Vec<u8>>,
) -> AppResult<OcrResultDto> {
    if lecture_id <= 0 {
        return Err(AppError::InvalidInput(format!(
            "lecture_id must be positive, got {lecture_id}"
        )));
    }
    if timestamp_sec < 0 {
        return Err(AppError::InvalidInput(format!(
            "timestamp_sec must be non-negative, got {timestamp_sec}"
        )));
    }

    let frame_bytes = match image_bytes {
        Some(bytes) => bytes,
        None => {
            let source = load_lecture_frame_source(&state.db, lecture_id)?;
            if source.is_drm_protected {
                return Err(AppError::DrmBlackFrameDetected);
            }

            let video_path = source.local_video_path.ok_or_else(|| {
                AppError::Ocr(format!(
                    "lecture {lecture_id} has no offline local video; upload or drop a PNG/JPEG frame instead"
                ))
            })?;

            if !video_path.is_file() {
                return Err(AppError::NotFound(format!(
                    "offline video file not found for lecture {lecture_id}: {}",
                    video_path.display()
                )));
            }

            let ffmpeg_path = sidecars::resolve_sidecar_path(SidecarKind::Ffmpeg, resource_dir)?;
            extract_video_frame_png(&ffmpeg_path, &video_path, timestamp_sec).await?
        }
    };

    let data_dir = state.data_dir.clone();
    let (engine_used, extracted_text) = tokio::task::spawn_blocking(move || {
        let fallback = OcrsFallbackBackend::from_data_dir(&data_dir);

        #[cfg(target_os = "windows")]
        let primary_backend = WinRtOcrBackend;
        #[cfg(target_os = "windows")]
        let primary: Option<&dyn OcrBackend> = Some(&primary_backend);
        #[cfg(not(target_os = "windows"))]
        let primary: Option<&dyn OcrBackend> = None;

        run_ocr_with_fallback(&frame_bytes, primary, &fallback)
    })
    .await
    .map_err(|err| AppError::Ocr(format!("OCR background task failed: {err}")))??;

    let saved_note_id = if !extracted_text.trim().is_empty() {
        let note = notes_obsidian::save_anchored_note_with_sync(
            state,
            &NoteInputDto {
                id: None,
                lecture_id,
                position_sec: timestamp_sec,
                transcript_anchor_text: None,
                note_type: NoteType::OcrCode,
                markdown_body: format_ocr_note_markdown(&extracted_text),
                screenshot_path: None,
            },
        )?;
        Some(note.id)
    } else {
        None
    };

    Ok(OcrResultDto {
        lecture_id,
        timestamp_sec,
        engine_used,
        extracted_text,
        saved_note_id,
    })
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn capture_frame_code_ocr(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    lecture_id: i64,
    timestamp_sec: i64,
    image_bytes: Option<Vec<u8>>,
) -> AppResult<OcrResultDto> {
    let resource_dir = app.path().resource_dir().ok();
    capture_frame_code_ocr_in_state(
        state.inner(),
        resource_dir.as_deref(),
        lecture_id,
        timestamp_sec,
        image_bytes,
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use image::{ImageFormat, Rgb, RgbImage};

    use super::*;

    struct CountingBackend {
        name: &'static str,
        calls: AtomicUsize,
        outcome: Result<String, &'static str>,
    }

    impl CountingBackend {
        fn ok(name: &'static str, text: &str) -> Self {
            Self {
                name,
                calls: AtomicUsize::new(0),
                outcome: Ok(text.to_string()),
            }
        }

        fn err(name: &'static str, msg: &'static str) -> Self {
            Self {
                name,
                calls: AtomicUsize::new(0),
                outcome: Err(msg),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl OcrBackend for CountingBackend {
        fn name(&self) -> &'static str {
            self.name
        }

        fn recognize(&self, _image_bytes: &[u8], _img: &DynamicImage) -> AppResult<String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match &self.outcome {
                Ok(text) => Ok(text.clone()),
                Err(msg) => Err(AppError::Ocr((*msg).to_string())),
            }
        }
    }

    fn encode_solid_png(width: u32, height: u32, pixel: [u8; 3]) -> Vec<u8> {
        let img = RgbImage::from_pixel(width, height, Rgb(pixel));
        let mut buf = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
            .unwrap();
        buf
    }

    #[test]
    fn solid_black_frame_triggers_drm_black_frame_detected_without_calling_backends() {
        let black_png = encode_solid_png(128, 128, [0, 0, 0]);
        let primary = CountingBackend::ok("winrt", "fn main() {}");
        let fallback = CountingBackend::ok("ocrs", "fn main() {}");

        let err = run_ocr_with_fallback(&black_png, Some(&primary), &fallback).unwrap_err();
        assert!(matches!(err, AppError::DrmBlackFrameDetected));
        assert_eq!(err.code(), "DRM_BLACK_FRAME_DETECTED");
        assert_eq!(primary.call_count(), 0);
        assert_eq!(fallback.call_count(), 0);
    }

    #[test]
    fn non_black_png_dispatches_to_primary_and_falls_back_on_primary_error() {
        let bright_png = encode_solid_png(128, 128, [240, 240, 240]);

        let primary_ok = CountingBackend::ok("winrt", "let x = 42;");
        let fallback_unused = CountingBackend::ok("ocrs", "fallback text");
        let (engine, text) =
            run_ocr_with_fallback(&bright_png, Some(&primary_ok), &fallback_unused).unwrap();
        assert_eq!(engine, "winrt");
        assert_eq!(text, "let x = 42;");
        assert_eq!(primary_ok.call_count(), 1);
        assert_eq!(fallback_unused.call_count(), 0);

        let primary_fail = CountingBackend::err("winrt", "WinRT language pack missing");
        let fallback_ok = CountingBackend::ok("ocrs", "fn fallback() -> i32 { 7 }");
        let (engine, text) =
            run_ocr_with_fallback(&bright_png, Some(&primary_fail), &fallback_ok).unwrap();
        assert_eq!(engine, "ocrs");
        assert_eq!(text, "fn fallback() -> i32 { 7 }");
        assert_eq!(primary_fail.call_count(), 1);
        assert_eq!(fallback_ok.call_count(), 1);
    }

    #[test]
    fn indentation_formatter_preserves_nested_code_offsets() {
        let lines = vec![
            (Some(40.0), 80.0, 10, "fn main() {".to_string()),
            (Some(72.0), 80.0, 10, "let x = 1;".to_string()),
            (Some(40.0), 8.0, 1, "}".to_string()),
        ];

        let formatted = format_lines_preserving_indentation(&lines);
        assert_eq!(formatted, "fn main() {\n    let x = 1;\n}");
    }

    #[test]
    fn ocrs_fallback_returns_descriptive_error_when_models_not_installed() {
        let missing_dir =
            std::env::temp_dir().join(format!("lectra-ocrs-missing-{}", uuid::Uuid::new_v4()));
        let backend = OcrsFallbackBackend::new(missing_dir);
        let bright_png = encode_solid_png(64, 64, [200, 200, 200]);
        let img = image::load_from_memory(&bright_png).unwrap();

        let err = backend.recognize(&bright_png, &img).unwrap_err();
        assert!(matches!(err, AppError::Ocr(_)));
        assert!(err.to_string().contains(OCRS_DETECTION_MODEL_FILE));
        assert!(err.to_string().contains(OCRS_RECOGNITION_MODEL_FILE));
    }
}
