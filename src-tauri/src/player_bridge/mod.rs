pub mod scripts;

use std::path::Path;
use std::sync::PoisonError;

use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::webview::Cookie;
use tauri::{
    LogicalPosition, LogicalSize, Manager, Position, Rect, Size, Webview, WebviewBuilder,
    WebviewUrl,
};
use url::Url;

use crate::auth::{self, CookieRecord};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

pub const ENGINE_A_LABEL: &str = "engine-a";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LogicalRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl LogicalRect {
    pub fn validate(&self) -> AppResult<()> {
        if !self.x.is_finite()
            || !self.y.is_finite()
            || !self.width.is_finite()
            || !self.height.is_finite()
        {
            return Err(AppError::InvalidInput(
                "player rect coordinates and dimensions must be finite".to_string(),
            ));
        }

        if self.width < 0.0 || self.height < 0.0 {
            return Err(AppError::InvalidInput(
                "player rect width and height must be non-negative".to_string(),
            ));
        }

        Ok(())
    }

    fn clamped_position(self) -> LogicalPosition<f64> {
        LogicalPosition::new(self.x, self.y)
    }

    fn clamped_size(self) -> LogicalSize<f64> {
        LogicalSize::new(self.width.max(1.0), self.height.max(1.0))
    }

    fn to_tauri_rect(self) -> Rect {
        Rect {
            position: Position::Logical(self.clamped_position()),
            size: Size::Logical(self.clamped_size()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackEngine {
    EngineA,
    EngineB,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountedLectureDto {
    pub lecture_id: i64,
    pub course_id: i64,
    pub title: String,
    pub asset_type: String,
    pub engine: PlaybackEngine,
    pub is_drm_protected: bool,
    pub local_video_path: Option<String>,
    pub lecture_url: String,
    pub last_position_sec: i64,
    pub duration_sec: i64,
    pub force_h264: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildVisibilityAction {
    Show,
    Hide,
    NoOp,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActivePlayerState {
    pub mounted: Option<MountedLectureDto>,
    pub rect: Option<LogicalRect>,
    pub engine_a_visible: bool,
}

impl ActivePlayerState {
    pub fn active_engine(&self) -> Option<PlaybackEngine> {
        self.mounted.as_ref().map(|lecture| lecture.engine)
    }

    pub fn update_bounds(&mut self, rect: LogicalRect) -> AppResult<()> {
        rect.validate()?;
        self.rect = Some(rect);
        Ok(())
    }

    fn apply_visibility(&mut self, visible: bool) -> ChildVisibilityAction {
        if visible {
            if self.active_engine() == Some(PlaybackEngine::EngineA) {
                self.engine_a_visible = true;
                ChildVisibilityAction::Show
            } else {
                self.engine_a_visible = false;
                ChildVisibilityAction::NoOp
            }
        } else {
            self.engine_a_visible = false;
            ChildVisibilityAction::Hide
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LectureMountContext {
    lecture_id: i64,
    course_id: i64,
    account_id: String,
    title: String,
    asset_type: String,
    duration_sec: i64,
    last_position_sec: i64,
    is_drm_protected: bool,
    offline_status: String,
    local_video_path: Option<String>,
    portal_subdomain: String,
    keyring_service_key: String,
}

pub fn select_playback_engine(
    is_drm_protected: bool,
    asset_type: &str,
    offline_status: &str,
    local_video_path: Option<&str>,
) -> PlaybackEngine {
    if is_drm_protected || asset_type != "Video" {
        return PlaybackEngine::EngineA;
    }

    if offline_status == "complete" {
        if let Some(path) = local_video_path.map(str::trim).filter(|p| !p.is_empty()) {
            if Path::new(path).is_file() {
                return PlaybackEngine::EngineB;
            }
        }
    }

    PlaybackEngine::EngineA
}

pub fn build_lecture_url(
    portal_subdomain: &str,
    course_id: i64,
    lecture_id: i64,
    asset_type: &str,
) -> AppResult<Url> {
    if course_id <= 0 {
        return Err(AppError::InvalidInput(format!(
            "course_id must be positive, got {course_id}"
        )));
    }
    if lecture_id <= 0 {
        return Err(AppError::InvalidInput(format!(
            "lecture_id must be positive, got {lecture_id}"
        )));
    }

    let portal = auth::validate_portal_subdomain(portal_subdomain)?;
    let segment = if asset_type == "Quiz" {
        "quiz"
    } else {
        "lecture"
    };

    let raw = format!("https://{portal}.udemy.com/course/{course_id}/learn/{segment}/{lecture_id}");
    Url::parse(&raw)
        .map_err(|err| AppError::InvalidInput(format!("invalid Udemy lecture URL: {err}")))
}

fn load_lecture_mount_context(db: &Database, lecture_id: i64) -> AppResult<LectureMountContext> {
    if lecture_id <= 0 {
        return Err(AppError::InvalidInput(format!(
            "lecture_id must be positive, got {lecture_id}"
        )));
    }

    db.with_conn(|conn| {
        let row = conn
            .query_row(
                "SELECT l.id,
                        l.course_id,
                        l.account_id,
                        l.title,
                        l.asset_type,
                        l.duration_sec,
                        l.last_position_sec,
                        l.is_drm_protected,
                        l.offline_status,
                        l.local_video_path,
                        c.is_drm_flagged,
                        a.portal_subdomain,
                        a.keyring_service_key
                 FROM lectures l
                 INNER JOIN courses c
                         ON c.id = l.course_id AND c.account_id = l.account_id
                 INNER JOIN accounts a
                         ON a.id = l.account_id
                 WHERE l.id = ?1",
                params![lecture_id],
                |row| {
                    let lecture_drm: i64 = row.get(7)?;
                    let course_drm: i64 = row.get(10)?;
                    Ok(LectureMountContext {
                        lecture_id: row.get(0)?,
                        course_id: row.get(1)?,
                        account_id: row.get(2)?,
                        title: row.get(3)?,
                        asset_type: row.get(4)?,
                        duration_sec: row.get(5)?,
                        last_position_sec: row.get(6)?,
                        is_drm_protected: lecture_drm != 0 || course_drm != 0,
                        offline_status: row.get(8)?,
                        local_video_path: row.get(9)?,
                        portal_subdomain: row.get(11)?,
                        keyring_service_key: row.get(12)?,
                    })
                },
            )
            .optional()?;

        row.ok_or_else(|| AppError::NotFound(format!("lecture {lecture_id} not found")))
    })
}

fn touch_course_last_accessed(
    db: &Database,
    course_id: i64,
    account_id: &str,
    accessed_at: i64,
) -> AppResult<()> {
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE courses
             SET last_accessed_at = ?1
             WHERE id = ?2 AND account_id = ?3",
            params![accessed_at, course_id, account_id],
        )?;
        Ok(())
    })
}

fn seed_child_webview_cookies(webview: &Webview, cookies: &[CookieRecord], portal_subdomain: &str) {
    if cookies.is_empty() {
        return;
    }
    let default_domain = format!("{portal_subdomain}.udemy.com");
    for record in cookies {
        if record.value.trim().is_empty() {
            continue;
        }
        let domain = if record.domain.trim().is_empty() {
            default_domain.clone()
        } else {
            record.domain.trim().to_string()
        };
        let path = record
            .path
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or("/")
            .to_string();

        let cookie = Cookie::build((record.name.clone(), record.value.clone()))
            .domain(domain)
            .path(path)
            .secure(record.secure)
            .http_only(record.http_only)
            .build();

        if let Err(err) = webview.set_cookie(cookie) {
            tracing::warn!(
                cookie_name = %record.name,
                error = %err,
                "failed to seed session cookie into Engine A child webview"
            );
        }
    }
}

fn unload_engine_a_child(app: &tauri::AppHandle) {
    let Some(child) = app.get_webview(ENGINE_A_LABEL) else {
        return;
    };

    if let Err(err) = child.eval(scripts::ENGINE_A_TEARDOWN_SNIPPET) {
        tracing::warn!(
            error = %err,
            "failed to run Engine A media teardown script before unload"
        );
    }

    if let Ok(blank_url) = Url::parse("about:blank") {
        if let Err(err) = child.navigate(blank_url) {
            tracing::warn!(
                error = %err,
                "failed to navigate Engine A child webview to about:blank before teardown"
            );
        }
    }

    if let Err(err) = child.hide() {
        tracing::warn!(error = %err, "failed to hide Engine A child webview");
    }

    if let Err(err) = child.close() {
        tracing::warn!(error = %err, "failed to close Engine A child webview");
    }
}

fn mount_engine_a_child(
    app: &tauri::AppHandle,
    state: &AppState,
    lecture_url: Url,
    rect: LogicalRect,
    portal_subdomain: &str,
    cookies: &[CookieRecord],
) -> AppResult<()> {
    if let Some(existing) = app.get_webview(ENGINE_A_LABEL) {
        if let Err(err) = existing.eval(scripts::ENGINE_A_TEARDOWN_SNIPPET) {
            tracing::warn!(
                error = %err,
                "failed to run Engine A media teardown script before navigation"
            );
        }
        seed_child_webview_cookies(&existing, cookies, portal_subdomain);
        existing
            .navigate(lecture_url)
            .map_err(|err| AppError::Windowing(format!("failed to navigate Engine A: {err}")))?;
        existing.set_bounds(rect.to_tauri_rect()).map_err(|err| {
            AppError::Windowing(format!("failed to update Engine A bounds: {err}"))
        })?;
        existing
            .show()
            .map_err(|err| AppError::Windowing(format!("failed to show Engine A: {err}")))?;
        return Ok(());
    }

    let main_window = app
        .get_window("main")
        .ok_or_else(|| AppError::Windowing("parent 'main' window not found".to_string()))?;

    let profile_dir = state.data_dir.join("webviews").join(ENGINE_A_LABEL);
    let builder = WebviewBuilder::new(ENGINE_A_LABEL, WebviewUrl::External(lecture_url))
        .data_directory(profile_dir)
        .initialization_script(scripts::ENGINE_A_INIT_SCRIPT);

    let child = main_window
        .add_child(builder, rect.clamped_position(), rect.clamped_size())
        .map_err(|err| {
            AppError::Windowing(format!("failed to mount Engine A child webview: {err}"))
        })?;

    seed_child_webview_cookies(&child, cookies, portal_subdomain);

    Ok(())
}

#[tauri::command]
pub async fn mount_course_lecture(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    lecture_id: i64,
    rect: LogicalRect,
    force_h264: bool,
) -> AppResult<MountedLectureDto> {
    rect.validate()?;

    let context = load_lecture_mount_context(&state.db, lecture_id)?;
    let lecture_url = build_lecture_url(
        &context.portal_subdomain,
        context.course_id,
        context.lecture_id,
        &context.asset_type,
    )?;

    let engine = select_playback_engine(
        context.is_drm_protected,
        &context.asset_type,
        &context.offline_status,
        context.local_video_path.as_deref(),
    );

    let engine_a_visible = match engine {
        PlaybackEngine::EngineA => {
            let cookies = match auth::load_account_secrets(
                state.credentials.as_ref(),
                &context.keyring_service_key,
            ) {
                Ok(Some(secrets)) => secrets.cookies,
                Ok(None) => Vec::new(),
                Err(err) => {
                    tracing::warn!(
                        account_id = %context.account_id,
                        error = %err,
                        "failed to load account session cookies for Engine A"
                    );
                    Vec::new()
                }
            };

            mount_engine_a_child(
                &app,
                &state,
                lecture_url.clone(),
                rect,
                &context.portal_subdomain,
                &cookies,
            )?;
            true
        }
        PlaybackEngine::EngineB => {
            unload_engine_a_child(&app);
            false
        }
    };

    touch_course_last_accessed(
        &state.db,
        context.course_id,
        &context.account_id,
        Utc::now().timestamp(),
    )?;

    let local_video_path = match engine {
        PlaybackEngine::EngineB => context.local_video_path,
        PlaybackEngine::EngineA => None,
    };

    let dto = MountedLectureDto {
        lecture_id: context.lecture_id,
        course_id: context.course_id,
        title: context.title,
        asset_type: context.asset_type,
        engine,
        is_drm_protected: context.is_drm_protected,
        local_video_path,
        lecture_url: lecture_url.to_string(),
        last_position_sec: context.last_position_sec,
        duration_sec: context.duration_sec,
        force_h264,
    };

    {
        let mut player = state.player.write().unwrap_or_else(PoisonError::into_inner);
        player.mounted = Some(dto.clone());
        player.rect = Some(rect);
        player.engine_a_visible = engine_a_visible;
    }

    Ok(dto)
}

#[tauri::command]
pub async fn resize_child_player(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    rect: LogicalRect,
) -> AppResult<()> {
    {
        let mut player = state.player.write().unwrap_or_else(PoisonError::into_inner);
        player.update_bounds(rect)?;
    }

    if let Some(child) = app.get_webview(ENGINE_A_LABEL) {
        child
            .set_bounds(rect.to_tauri_rect())
            .map_err(|err| AppError::Windowing(format!("failed to resize Engine A: {err}")))?;
    }

    Ok(())
}

#[tauri::command]
pub async fn set_child_player_visibility(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    visible: bool,
) -> AppResult<()> {
    let action = {
        let mut player = state.player.write().unwrap_or_else(PoisonError::into_inner);
        player.apply_visibility(visible)
    };

    if let Some(child) = app.get_webview(ENGINE_A_LABEL) {
        match action {
            ChildVisibilityAction::Show => child
                .show()
                .map_err(|err| AppError::Windowing(format!("failed to show Engine A: {err}")))?,
            ChildVisibilityAction::Hide => child
                .hide()
                .map_err(|err| AppError::Windowing(format!("failed to hide Engine A: {err}")))?,
            ChildVisibilityAction::NoOp => {}
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use uuid::Uuid;

    use super::*;
    use crate::auth::{AccountDto, AccountType};

    fn create_temp_video_file(label: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("lectra-player-{label}-{}.mp4", Uuid::new_v4()));
        std::fs::write(&path, b"fake mp4 payload").unwrap();
        path
    }

    #[test]
    fn select_playback_engine_always_routes_drm_to_engine_a_even_if_local_file_exists() {
        let video_path = create_temp_video_file("drm");
        let path_str = video_path.to_str().unwrap();

        let engine = select_playback_engine(true, "Video", "complete", Some(path_str));
        assert_eq!(engine, PlaybackEngine::EngineA);

        let _ = std::fs::remove_file(&video_path);
    }

    #[test]
    fn select_playback_engine_routes_non_video_assets_to_engine_a() {
        let video_path = create_temp_video_file("non-video");
        let path_str = video_path.to_str().unwrap();

        for asset_type in ["Quiz", "CodingExercise", "Article"] {
            assert_eq!(
                select_playback_engine(false, asset_type, "complete", Some(path_str)),
                PlaybackEngine::EngineA,
                "expected {asset_type} to route to EngineA"
            );
        }

        let _ = std::fs::remove_file(&video_path);
    }

    #[test]
    fn select_playback_engine_routes_complete_non_drm_video_with_existing_file_to_engine_b() {
        let video_path = create_temp_video_file("offline");
        let path_str = video_path.to_str().unwrap();

        assert_eq!(
            select_playback_engine(false, "Video", "complete", Some(path_str)),
            PlaybackEngine::EngineB
        );

        let _ = std::fs::remove_file(&video_path);
    }

    #[test]
    fn select_playback_engine_falls_back_to_engine_a_when_file_missing_or_incomplete() {
        let missing = std::env::temp_dir().join(format!("lectra-missing-{}.mp4", Uuid::new_v4()));
        let missing_str = missing.to_str().unwrap();

        assert_eq!(
            select_playback_engine(false, "Video", "complete", Some(missing_str)),
            PlaybackEngine::EngineA
        );
        assert_eq!(
            select_playback_engine(false, "Video", "complete", None),
            PlaybackEngine::EngineA
        );
        assert_eq!(
            select_playback_engine(false, "Video", "complete", Some("   ")),
            PlaybackEngine::EngineA
        );

        let video_path = create_temp_video_file("downloading");
        let path_str = video_path.to_str().unwrap();
        for status in ["none", "queued", "downloading", "missing_files", "error"] {
            assert_eq!(
                select_playback_engine(false, "Video", status, Some(path_str)),
                PlaybackEngine::EngineA,
                "expected status '{status}' to fall back to EngineA"
            );
        }

        let _ = std::fs::remove_file(&video_path);
    }

    #[test]
    fn logical_rect_validation_accepts_valid_bounds_and_rejects_invalid_values() {
        let valid = LogicalRect {
            x: 0.0,
            y: 48.0,
            width: 1280.0,
            height: 720.0,
        };
        assert!(valid.validate().is_ok());

        let zero_size = LogicalRect {
            x: -10.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
        assert!(zero_size.validate().is_ok());

        let invalid_cases = [
            LogicalRect {
                x: 0.0,
                y: 0.0,
                width: -1.0,
                height: 100.0,
            },
            LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: -0.5,
            },
            LogicalRect {
                x: f64::NAN,
                y: 0.0,
                width: 100.0,
                height: 100.0,
            },
            LogicalRect {
                x: 0.0,
                y: f64::INFINITY,
                width: 100.0,
                height: 100.0,
            },
            LogicalRect {
                x: 0.0,
                y: 0.0,
                width: f64::NEG_INFINITY,
                height: 100.0,
            },
            LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: f64::NAN,
            },
        ];

        for rect in invalid_cases {
            let err = rect.validate().unwrap_err();
            assert_eq!(err.code(), "INVALID_INPUT", "rect {rect:?} should fail");
        }
    }

    #[test]
    fn build_lecture_url_formats_portal_and_asset_routes_and_validates_inputs() {
        assert_eq!(
            build_lecture_url("www", 101, 202, "Video")
                .unwrap()
                .as_str(),
            "https://www.udemy.com/course/101/learn/lecture/202"
        );
        assert_eq!(
            build_lecture_url("Acme-Corp", 101, 303, "Quiz")
                .unwrap()
                .as_str(),
            "https://acme-corp.udemy.com/course/101/learn/quiz/303"
        );
        assert_eq!(
            build_lecture_url("gale", 55, 77, "CodingExercise")
                .unwrap()
                .as_str(),
            "https://gale.udemy.com/course/55/learn/lecture/77"
        );

        assert_eq!(
            build_lecture_url("trk", 101, 202, "Video")
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            build_lecture_url("www", 0, 202, "Video")
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            build_lecture_url("www", 101, -5, "Video")
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
    }

    #[test]
    fn playback_engine_serializes_as_snake_case() {
        assert_eq!(
            serde_json::to_value(PlaybackEngine::EngineA).unwrap(),
            serde_json::Value::String("engine_a".to_string())
        );
        assert_eq!(
            serde_json::to_value(PlaybackEngine::EngineB).unwrap(),
            serde_json::Value::String("engine_b".to_string())
        );
    }

    #[test]
    fn load_lecture_mount_context_and_touch_last_accessed_roundtrip() {
        let state = AppState::new_in_memory(PathBuf::from("test-player-bridge")).unwrap();
        let account = AccountDto {
            id: "acc-player".to_string(),
            label: "Business".to_string(),
            account_type: AccountType::Business,
            portal_subdomain: "acme".to_string(),
            keyring_service_key: auth::keyring_key_for_account("acc-player"),
            last_sync_at: None,
        };
        auth::upsert_account(&state.db, &account).unwrap();

        state
            .db
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO courses (id, account_id, title, is_drm_flagged)
                     VALUES (10, 'acc-player', 'Rust Systems', 0)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO sections (id, course_id, account_id, object_index, title)
                     VALUES (100, 10, 'acc-player', 1, 'Intro')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO lectures (
                        id, section_id, course_id, account_id, object_index,
                        title, asset_type, duration_sec, last_position_sec,
                        is_drm_protected, offline_status, local_video_path
                     ) VALUES (
                        1000, 100, 10, 'acc-player', 1,
                        'Ownership Deep Dive', 'Video', 620, 45,
                        0, 'complete', 'C:/offline/1000.mp4'
                     )",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let ctx = load_lecture_mount_context(&state.db, 1000).unwrap();
        assert_eq!(ctx.lecture_id, 1000);
        assert_eq!(ctx.course_id, 10);
        assert_eq!(ctx.portal_subdomain, "acme");
        assert_eq!(ctx.title, "Ownership Deep Dive");
        assert_eq!(ctx.last_position_sec, 45);
        assert_eq!(ctx.duration_sec, 620);
        assert!(!ctx.is_drm_protected);

        touch_course_last_accessed(&state.db, 10, "acc-player", 1_750_000_000).unwrap();
        let last_accessed: Option<i64> = state
            .db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT last_accessed_at FROM courses WHERE id = 10 AND account_id = 'acc-player'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(last_accessed, Some(1_750_000_000));

        let missing = load_lecture_mount_context(&state.db, 9999).unwrap_err();
        assert_eq!(missing.code(), "NOT_FOUND");
    }

    #[test]
    fn load_lecture_mount_context_propagates_course_level_drm_flag() {
        let state = AppState::new_in_memory(PathBuf::from("test-player-drm")).unwrap();
        let account = AccountDto {
            id: "acc-drm".to_string(),
            label: "Personal".to_string(),
            account_type: AccountType::Personal,
            portal_subdomain: "www".to_string(),
            keyring_service_key: auth::keyring_key_for_account("acc-drm"),
            last_sync_at: None,
        };
        auth::upsert_account(&state.db, &account).unwrap();

        state
            .db
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO courses (id, account_id, title, is_drm_flagged)
                     VALUES (20, 'acc-drm', 'DRM Course', 1)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO sections (id, course_id, account_id, object_index, title)
                     VALUES (200, 20, 'acc-drm', 1, 'Module 1')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO lectures (
                        id, section_id, course_id, account_id, object_index,
                        title, asset_type, duration_sec, last_position_sec,
                        is_drm_protected, offline_status
                     ) VALUES (
                        2000, 200, 20, 'acc-drm', 1,
                        'Protected Stream', 'Video', 300, 0,
                        0, 'none'
                     )",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let ctx = load_lecture_mount_context(&state.db, 2000).unwrap();
        assert!(ctx.is_drm_protected);
        assert_eq!(
            select_playback_engine(
                ctx.is_drm_protected,
                &ctx.asset_type,
                &ctx.offline_status,
                ctx.local_video_path.as_deref()
            ),
            PlaybackEngine::EngineA
        );
    }

    fn sample_mounted_lecture(engine: PlaybackEngine) -> MountedLectureDto {
        MountedLectureDto {
            lecture_id: 42,
            course_id: 7,
            title: "Sample Lecture".to_string(),
            asset_type: "Video".to_string(),
            engine,
            is_drm_protected: engine == PlaybackEngine::EngineA,
            local_video_path: (engine == PlaybackEngine::EngineB)
                .then(|| "offline/42.mp4".to_string()),
            lecture_url: "https://www.udemy.com/course/7/learn/lecture/42".to_string(),
            last_position_sec: 0,
            duration_sec: 300,
            force_h264: false,
        }
    }

    #[test]
    fn active_player_state_persists_valid_bounds_and_preserves_last_rect_on_error() {
        let mut player = ActivePlayerState::default();
        assert_eq!(player.rect, None);

        let initial = LogicalRect {
            x: 260.0,
            y: 72.0,
            width: 900.0,
            height: 600.0,
        };
        player.update_bounds(initial).unwrap();
        assert_eq!(player.rect, Some(initial));

        let invalid = LogicalRect {
            x: 260.0,
            y: 72.0,
            width: -10.0,
            height: 600.0,
        };
        let err = player.update_bounds(invalid).unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT");
        assert_eq!(player.rect, Some(initial));

        let resized = LogicalRect {
            x: 260.0,
            y: 72.0,
            width: 1120.0,
            height: 740.0,
        };
        player.update_bounds(resized).unwrap();
        assert_eq!(player.rect, Some(resized));
    }

    #[test]
    fn active_player_state_visibility_ignores_show_unless_engine_a_is_active() {
        let mut player = ActivePlayerState::default();

        assert_eq!(player.apply_visibility(true), ChildVisibilityAction::NoOp);
        assert!(!player.engine_a_visible);
        assert_eq!(player.apply_visibility(false), ChildVisibilityAction::Hide);
        assert!(!player.engine_a_visible);

        player.mounted = Some(sample_mounted_lecture(PlaybackEngine::EngineA));
        assert_eq!(player.apply_visibility(false), ChildVisibilityAction::Hide);
        assert!(!player.engine_a_visible);
        assert_eq!(player.apply_visibility(true), ChildVisibilityAction::Show);
        assert!(player.engine_a_visible);

        player.mounted = Some(sample_mounted_lecture(PlaybackEngine::EngineB));
        player.engine_a_visible = false;
        assert_eq!(player.apply_visibility(true), ChildVisibilityAction::NoOp);
        assert!(!player.engine_a_visible);
        assert_eq!(player.apply_visibility(false), ChildVisibilityAction::Hide);
        assert!(!player.engine_a_visible);
    }
}
