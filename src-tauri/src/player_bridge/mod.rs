pub mod scripts;

use std::fmt;
use std::future::Future;
use std::path::Path;
use std::sync::{PoisonError, RwLock};
use std::time::Duration;

use chrono::{Local, Utc};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::{
    Emitter, LogicalPosition, LogicalSize, Manager, Position, Rect, Size, Webview, WebviewBuilder,
    WebviewUrl,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::api::course_route::{self, CourseAddress};
use crate::api::webview;
use crate::auth;
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::smtc::{self, SmtcMetadata};
use crate::state::AppState;

pub const ENGINE_A_LABEL: &str = "engine-a";
pub const PLAYER_CONTROL_EVENT: &str = "lectra://player-control";
pub const MIN_PLAYBACK_RATE: f64 = 0.75;
pub const MAX_PLAYBACK_RATE: f64 = 2.5;
pub const MAX_TICK_DELTA_SEC: i64 = 60;
const COMPLETION_THRESHOLD_PERCENT: i64 = 90;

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
    pub attachments_json: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlayerAction {
    Play,
    Pause,
    TogglePlay,
    Seek {
        position_sec: f64,
    },
    SeekRelative {
        delta_sec: f64,
    },
    SetRate {
        rate: f64,
    },
    SetVolume {
        volume: f64,
    },
    ToggleMute,
    SetLoop {
        start_sec: Option<f64>,
        end_sec: Option<f64>,
    },
}

impl PlayerAction {
    pub fn validate(&self) -> AppResult<()> {
        match *self {
            Self::Play | Self::Pause | Self::TogglePlay | Self::ToggleMute => Ok(()),
            Self::Seek { position_sec } => {
                if !position_sec.is_finite() || position_sec < 0.0 {
                    return Err(AppError::InvalidInput(format!(
                        "seek position must be finite and non-negative, got {position_sec}"
                    )));
                }
                Ok(())
            }
            Self::SeekRelative { delta_sec } => {
                if !delta_sec.is_finite() {
                    return Err(AppError::InvalidInput(format!(
                        "relative seek delta must be finite, got {delta_sec}"
                    )));
                }
                Ok(())
            }
            Self::SetRate { rate } => {
                if !rate.is_finite() || !(MIN_PLAYBACK_RATE..=MAX_PLAYBACK_RATE).contains(&rate) {
                    return Err(AppError::InvalidInput(format!(
                        "playback rate must be between {MIN_PLAYBACK_RATE} and {MAX_PLAYBACK_RATE}, got {rate}"
                    )));
                }
                Ok(())
            }
            Self::SetVolume { volume } => {
                if !volume.is_finite() || !(0.0..=1.0).contains(&volume) {
                    return Err(AppError::InvalidInput(format!(
                        "volume must be between 0.0 and 1.0, got {volume}"
                    )));
                }
                Ok(())
            }
            Self::SetLoop { start_sec, end_sec } => {
                if let Some(start) = start_sec {
                    if !start.is_finite() || start < 0.0 {
                        return Err(AppError::InvalidInput(format!(
                            "loop start must be finite and non-negative, got {start}"
                        )));
                    }
                }
                if let Some(end) = end_sec {
                    if !end.is_finite() || end < 0.0 {
                        return Err(AppError::InvalidInput(format!(
                            "loop end must be finite and non-negative, got {end}"
                        )));
                    }
                }
                if let (Some(start), Some(end)) = (start_sec, end_sec) {
                    if end <= start {
                        return Err(AppError::InvalidInput(format!(
                            "loop end ({end}) must be greater than loop start ({start})"
                        )));
                    }
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackTickResult {
    pub lecture_id: i64,
    pub position_sec: i64,
    pub is_completed: bool,
    pub completion_ratio: f64,
    pub today_watched_seconds: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActivePlayerState {
    pub mounted: Option<MountedLectureDto>,
    pub rect: Option<LogicalRect>,
    overlay_blocked: bool,
    engine_a_visible: bool,
    engine_a_owner: Option<String>,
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

    fn wants_engine_a_visible(&self) -> bool {
        !self.overlay_blocked && self.active_engine() == Some(PlaybackEngine::EngineA)
    }

    fn can_reuse_engine_a(&self, account_id: &str) -> bool {
        self.engine_a_owner.as_deref() == Some(account_id)
    }
}

#[derive(Default)]
pub struct EngineAWindowState {
    page_load: Option<watch::Receiver<webview::Navigation>>,
}

impl fmt::Debug for EngineAWindowState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineAWindowState")
            .field("observing", &self.page_load.is_some())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LectureMountContext {
    lecture_id: i64,
    remote_id: i64,
    remote_class: Option<String>,
    course_id: i64,
    course_path: Option<String>,
    course_title: String,
    account_id: String,
    title: String,
    asset_type: String,
    duration_sec: i64,
    last_position_sec: i64,
    is_drm_protected: bool,
    offline_status: String,
    local_video_path: Option<String>,
    attachments_json: String,
    portal_subdomain: String,
    keyring_service_key: String,
}

impl LectureMountContext {
    fn lesson_segment(&self) -> &'static str {
        match self.remote_class.as_deref() {
            Some("quiz") => "quiz",
            None if self.asset_type == "Quiz" => "quiz",
            _ => "lecture",
        }
    }

    fn course_address(&self) -> Option<CourseAddress<'_>> {
        CourseAddress::from_catalog_path(self.course_path.as_deref()?, self.course_id)
    }

    fn lecture_url(&self, address: CourseAddress<'_>) -> AppResult<Url> {
        build_lecture_url(
            &self.portal_subdomain,
            address,
            self.remote_id,
            self.lesson_segment(),
        )
    }

    fn catalog_locator(&self) -> AppResult<Url> {
        let portal = auth::validate_portal_subdomain(&self.portal_subdomain)?;
        Url::parse(&format!(
            "https://{portal}.udemy.com/course/{}/",
            self.course_id
        ))
        .map_err(|_| AppError::InvalidInput("Invalid course locator.".into()))
    }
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

fn build_lecture_url(
    portal_subdomain: &str,
    address: CourseAddress<'_>,
    remote_id: i64,
    segment: &str,
) -> AppResult<Url> {
    if remote_id <= 0 {
        return Err(AppError::InvalidInput("Invalid Udemy lesson ID.".into()));
    }
    let portal = auth::validate_portal_subdomain(portal_subdomain)?;
    Url::parse(&format!(
        "https://{portal}.udemy.com/course/{address}/learn/{segment}/{remote_id}"
    ))
    .map_err(|_| AppError::InvalidInput("Invalid Udemy lesson URL.".into()))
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
                        c.title,
                        l.account_id,
                        l.title,
                        l.asset_type,
                        l.duration_sec,
                        l.last_position_sec,
                        l.is_drm_protected,
                        l.offline_status,
                        l.local_video_path,
                        l.attachments_json,
                        c.is_drm_flagged,
                        a.portal_subdomain,
                        a.keyring_service_key,
                        COALESCE(l.remote_id, l.id),
                        l.remote_class,
                        c.remote_course_path
                 FROM lectures l
                 INNER JOIN courses c
                         ON c.id = l.course_id AND c.account_id = l.account_id
                 INNER JOIN accounts a
                         ON a.id = l.account_id
                 WHERE l.id = ?1",
                params![lecture_id],
                |row| {
                    let lecture_drm: i64 = row.get(8)?;
                    let course_drm: i64 = row.get(12)?;
                    Ok(LectureMountContext {
                        lecture_id: row.get(0)?,
                        remote_id: row.get(15)?,
                        remote_class: row.get(16)?,
                        course_path: row.get(17)?,
                        course_id: row.get(1)?,
                        course_title: row.get(2)?,
                        account_id: row.get(3)?,
                        title: row.get(4)?,
                        asset_type: row.get(5)?,
                        duration_sec: row.get(6)?,
                        last_position_sec: row.get(7)?,
                        is_drm_protected: lecture_drm != 0 || course_drm != 0,
                        offline_status: row.get(9)?,
                        local_video_path: row.get(10)?,
                        attachments_json: row.get(11)?,
                        portal_subdomain: row.get(13)?,
                        keyring_service_key: row.get(14)?,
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
    verified_path: Option<&str>,
) -> AppResult<()> {
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE courses
             SET last_accessed_at = ?1, remote_course_path = COALESCE(?4, remote_course_path)
             WHERE id = ?2 AND account_id = ?3",
            params![accessed_at, course_id, account_id, verified_path],
        )?;
        Ok(())
    })
}

async fn unload_engine_a_child(
    app: &tauri::AppHandle,
    state: &AppState,
    window_state: &mut EngineAWindowState,
) -> AppResult<()> {
    window_state.page_load = None;
    {
        let mut player = state.player.write().unwrap_or_else(PoisonError::into_inner);
        player.engine_a_owner = None;
        player.engine_a_visible = false;
    }
    let Some(child) = app.get_webview(ENGINE_A_LABEL) else {
        return Ok(());
    };
    let _ = child.hide();
    let _ = child.eval(scripts::ENGINE_A_TEARDOWN_SNIPPET);
    if let Ok(blank) = Url::parse("about:blank") {
        let _ = child.navigate(blank);
    }
    child
        .close()
        .map_err(|_| AppError::Windowing("Could not close Engine A.".into()))?;
    tokio::time::timeout(Duration::from_secs(2), async {
        while app.get_webview(ENGINE_A_LABEL).is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| AppError::Windowing("Engine A did not deregister.".into()))
}

async fn navigate_engine_a(
    child: &Webview,
    mut page_load: watch::Receiver<webview::Navigation>,
    requested: Url,
    cancel: &CancellationToken,
) -> AppResult<Url> {
    let before = page_load.borrow_and_update().generation;
    child
        .navigate(requested)
        .map_err(|_| AppError::Windowing("Could not navigate Engine A.".into()))?;
    let load = async {
        loop {
            page_load.changed().await.map_err(|_| {
                AppError::Windowing("The Engine A window closed during navigation.".into())
            })?;
            let snapshot = page_load.borrow_and_update().clone();
            if snapshot.generation > before && snapshot.finished {
                if let Some(url) = snapshot.url.filter(|url| url.as_str() != "about:blank") {
                    if let Ok(current) = child.url() {
                        if current.origin() == url.origin() && current.path() == url.path() {
                            return Ok(current);
                        }
                    }
                }
            }
        }
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AppError::Cancelled),
        _ = tokio::time::sleep(Duration::from_secs(20)) => {
            Err(AppError::Windowing("The Udemy lesson did not finish loading. Try opening it again.".into()))
        },
        loaded = load => loaded,
    }
}

fn check_player_origin(url: &Url, catalog: &Url) -> AppResult<()> {
    if !webview::secure_origin(url)
        || url.origin() != catalog.origin()
        || url.path().starts_with("/join/")
    {
        return Err(webview::session_error(
            "Udemy did not open the lesson on the signed-in portal. Sign in again.",
        ));
    }
    Ok(())
}

async fn open_lesson_route<F, Fut>(
    context: &LectureMountContext,
    catalog: Url,
    mut navigate: F,
) -> AppResult<(Url, String)>
where
    F: FnMut(Url) -> Fut,
    Fut: Future<Output = AppResult<Url>>,
{
    let catalog_page;
    let address = if let Some(address) = context.course_address() {
        address
    } else {
        // For an existing library, follow Udemy's catalog redirect for this course ID.
        catalog_page = navigate(catalog.clone()).await?;
        check_player_origin(&catalog_page, &catalog)?;
        course_route::catalog_address(&catalog_page, context.course_id).ok_or_else(|| {
            AppError::Windowing(
                "Udemy did not return a course address. Sync the account and try again.".into(),
            )
        })?
    };

    let document = navigate(context.lecture_url(address)?).await?;
    check_player_origin(&document, &catalog)?;
    if let Some(actual) = course_route::lesson_address(
        &document,
        context.course_id,
        context.lesson_segment(),
        context.remote_id,
    ) {
        return Ok((context.lecture_url(actual)?, actual.to_string()));
    }
    if let Some(updated) = course_route::catalog_address(&document, context.course_id)
        .filter(|actual| *actual != address)
    {
        let document = navigate(context.lecture_url(updated)?).await?;
        check_player_origin(&document, &catalog)?;
        if let Some(actual) = course_route::lesson_address(
            &document,
            context.course_id,
            context.lesson_segment(),
            context.remote_id,
        ) {
            return Ok((context.lecture_url(actual)?, actual.to_string()));
        }
    }
    Err(AppError::Windowing("Udemy opened a different page instead of the requested lesson. Verify course access or sign in again.".into()))
}

async fn mount_engine_a_child(
    app: &tauri::AppHandle,
    state: &AppState,
    window_state: &mut EngineAWindowState,
    context: &LectureMountContext,
) -> AppResult<(Url, String)> {
    let reuse = state
        .player
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .can_reuse_engine_a(&context.account_id);
    if !reuse {
        unload_engine_a_child(app, state, window_state).await?;
    }
    let secrets =
        auth::load_account_secrets(state.credentials.as_ref(), &context.keyring_service_key)?
            .ok_or_else(|| {
                webview::session_error("Missing player session credentials. Sign in again.")
            })?;
    let catalog = context.catalog_locator()?;
    let host = catalog
        .host_str()
        .ok_or_else(|| AppError::InvalidInput("Invalid lecture portal.".into()))?;

    let child = if let Some(existing) = app.get_webview(ENGINE_A_LABEL) {
        let _ = existing.eval(scripts::ENGINE_A_TEARDOWN_SNIPPET);
        existing
    } else {
        let main = app
            .get_window("main")
            .ok_or_else(|| AppError::Windowing("Parent window not found.".into()))?;
        let profile = Uuid::parse_str(&context.account_id)
            .map_err(|_| AppError::InvalidInput("Invalid player account identifier.".into()))?;
        let blank = Url::parse("about:blank")
            .map_err(|_| AppError::Windowing("Invalid blank player URL.".into()))?;
        let (tx, rx) = watch::channel(webview::Navigation::default());
        let builder = WebviewBuilder::new(ENGINE_A_LABEL, WebviewUrl::External(blank))
            .profile_identifier(*profile.as_bytes())
            .initialization_script(scripts::ENGINE_A_INIT_SCRIPT)
            .on_page_load(move |_, payload| {
                tx.send_modify(|nav| nav.record(payload.url(), payload.event()));
            });
        let child = main
            .add_child(
                builder,
                LogicalPosition::new(-2.0, -2.0),
                LogicalSize::new(1.0, 1.0),
            )
            .map_err(|_| AppError::Windowing("Could not mount Engine A.".into()))?;
        window_state.page_load = Some(rx);
        child
    };

    child
        .hide()
        .map_err(|_| AppError::Windowing("Could not hide Engine A before navigation.".into()))?;
    webview::seed_cookies(host, &secrets.cookies, |cookie| child.set_cookie(cookie))?;
    let pages = window_state
        .page_load
        .as_ref()
        .ok_or_else(|| AppError::Windowing("Engine A navigation state is unavailable.".into()))?;
    let cancel = &state.tokens.root;
    let result = open_lesson_route(context, catalog, |url| {
        navigate_engine_a(&child, pages.clone(), url, cancel)
    })
    .await?;
    state
        .player
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .engine_a_owner = Some(context.account_id.clone());
    Ok(result)
}

// Caller holds player_window_operation. Visibility intent can change while the native call
// is in flight; converge on the latest intent without blocking the player state lock on it.
fn reconcile_visibility(
    player: &RwLock<ActivePlayerState>,
    mut apply: impl FnMut(bool) -> AppResult<bool>,
) -> AppResult<()> {
    loop {
        let desired = {
            let player = player.read().unwrap_or_else(PoisonError::into_inner);
            let desired = player.wants_engine_a_visible();
            if player.engine_a_visible == desired {
                return Ok(());
            }
            desired
        };
        let visible = apply(desired)?;
        let mut player = player.write().unwrap_or_else(PoisonError::into_inner);
        player.engine_a_visible = visible;
        if player.wants_engine_a_visible() == desired {
            return Ok(());
        }
    }
}

fn sync_child_visibility(app: &tauri::AppHandle, state: &AppState) -> AppResult<()> {
    reconcile_visibility(&state.player, |visible| {
        let Some(child) = app.get_webview(ENGINE_A_LABEL) else {
            return Ok(false);
        };
        let result = if visible { child.show() } else { child.hide() };
        result.map_err(|_| AppError::Windowing("Could not change Engine A visibility.".into()))?;
        Ok(visible)
    })
}

fn sync_child_bounds(app: &tauri::AppHandle, state: &AppState) -> AppResult<()> {
    let rect = state
        .player
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .rect;
    if let (Some(rect), Some(child)) = (rect, app.get_webview(ENGINE_A_LABEL)) {
        child
            .set_bounds(rect.to_tauri_rect())
            .map_err(|_| AppError::Windowing("Could not resize Engine A.".into()))?;
    }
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

    let engine = select_playback_engine(
        context.is_drm_protected,
        &context.asset_type,
        &context.offline_status,
        context.local_video_path.as_deref(),
    );

    let mut window_state = state.player_window_operation.lock().await;
    if engine == PlaybackEngine::EngineB {
        // Archive locations can change between downloads and across restarts.
        let path = context
            .local_video_path
            .as_deref()
            .map(str::trim)
            .ok_or_else(|| AppError::NotFound("offline lecture video".into()))?;
        let path = Path::new(path).canonicalize()?;
        app.asset_protocol_scope()
            .allow_file(&path)
            .map_err(|err| AppError::Windowing(format!("failed to allow offline video: {err}")))?;
    }
    {
        let mut player = state.player.write().unwrap_or_else(PoisonError::into_inner);
        player.mounted = None;
        player.rect = Some(rect);
    }
    sync_child_visibility(&app, &state)?;
    let mount = async {
        let (url, verified_path) = match engine {
            PlaybackEngine::EngineA => {
                let (url, path) =
                    mount_engine_a_child(&app, &state, &mut window_state, &context).await?;
                sync_child_bounds(&app, &state)?;
                (url, Some(path))
            }
            PlaybackEngine::EngineB => {
                unload_engine_a_child(&app, &state, &mut window_state).await?;
                let url = match context.course_address() {
                    Some(address) => context.lecture_url(address)?,
                    None => context.catalog_locator()?,
                };
                (url, None)
            }
        };
        touch_course_last_accessed(
            &state.db,
            context.course_id,
            &context.account_id,
            Utc::now().timestamp(),
            verified_path
                .as_deref()
                .filter(|path| Some(*path) != context.course_path.as_deref()),
        )?;
        Ok::<_, AppError>(url)
    }
    .await;
    let lecture_url = match mount {
        Ok(url) => url,
        Err(err) => {
            if unload_engine_a_child(&app, &state, &mut window_state)
                .await
                .is_err()
            {
                tracing::warn!("could not clean up failed Engine A mount");
            }
            return Err(err);
        }
    };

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
        attachments_json: context.attachments_json,
    };

    state
        .player
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .mounted = Some(dto.clone());
    if let Err(err) = sync_child_visibility(&app, &state) {
        state
            .player
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .mounted = None;
        if unload_engine_a_child(&app, &state, &mut window_state)
            .await
            .is_err()
        {
            tracing::warn!("could not clean up failed Engine A visibility change");
        }
        return Err(err);
    }

    smtc::update_app_smtc_metadata(
        &app,
        &SmtcMetadata {
            title: dto.title.clone(),
            subtitle: context.course_title.clone(),
            is_playing: false,
        },
    );
    state
        .discord
        .update_activity(&context.course_title, &dto.title);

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

    let _operation = state.player_window_operation.lock().await;
    sync_child_bounds(&app, &state)
}

#[tauri::command]
pub async fn set_child_player_visibility(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    visible: bool,
) -> AppResult<()> {
    state
        .player
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .overlay_blocked = !visible;
    let _operation = state.player_window_operation.lock().await;
    sync_child_visibility(&app, &state)
}

pub fn record_playback_tick_in_db(
    db: &Database,
    lecture_id: i64,
    position_sec: i64,
    delta_watched_sec: i64,
    day_iso: &str,
) -> AppResult<PlaybackTickResult> {
    if lecture_id <= 0 {
        return Err(AppError::InvalidInput(format!(
            "lecture_id must be positive, got {lecture_id}"
        )));
    }
    if position_sec < 0 {
        return Err(AppError::InvalidInput(format!(
            "position_sec must be non-negative, got {position_sec}"
        )));
    }
    if delta_watched_sec < 0 {
        return Err(AppError::InvalidInput(format!(
            "delta_watched_sec must be non-negative, got {delta_watched_sec}"
        )));
    }

    let clamped_delta = delta_watched_sec.min(MAX_TICK_DELTA_SEC);

    db.with_tx(|tx| {
        let lecture_row: Option<(i64, String, i64, i64)> = tx
            .query_row(
                "SELECT course_id, account_id, duration_sec, is_completed
                 FROM lectures
                 WHERE id = ?1",
                params![lecture_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;

        let (course_id, account_id, duration_sec, already_completed) = lecture_row
            .ok_or_else(|| AppError::NotFound(format!("lecture {lecture_id} not found")))?;

        let reached_threshold = duration_sec > 0
            && i128::from(position_sec) * 100
                >= i128::from(duration_sec) * i128::from(COMPLETION_THRESHOLD_PERCENT);
        let is_completed = already_completed != 0 || reached_threshold;

        tx.execute(
            "UPDATE lectures
             SET last_position_sec = ?1,
                 is_completed = ?2
             WHERE id = ?3",
            params![position_sec, i64::from(is_completed), lecture_id],
        )?;

        let (total_non_pruned, completed_non_pruned): (i64, i64) = tx.query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN l.is_completed != 0 THEN 1 ELSE 0 END), 0)
             FROM lectures l
             INNER JOIN sections s ON s.id = l.section_id
             WHERE l.course_id = ?1
               AND l.account_id = ?2
               AND s.is_pruned = 0",
            params![course_id, account_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;

        let completion_ratio = if total_non_pruned > 0 {
            (completed_non_pruned as f64) / (total_non_pruned as f64)
        } else {
            0.0
        };

        tx.execute(
            "UPDATE courses
             SET completion_ratio = ?1
             WHERE id = ?2 AND account_id = ?3",
            params![completion_ratio, course_id, account_id],
        )?;

        tx.execute(
            "INSERT INTO study_sessions (day_iso, course_id, watched_seconds)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(day_iso, course_id) DO UPDATE SET
                 watched_seconds = study_sessions.watched_seconds + excluded.watched_seconds",
            params![day_iso, course_id, clamped_delta],
        )?;

        let today_watched_seconds: i64 = tx.query_row(
            "SELECT COALESCE(SUM(watched_seconds), 0)
             FROM study_sessions
             WHERE day_iso = ?1",
            params![day_iso],
            |row| row.get(0),
        )?;

        Ok(PlaybackTickResult {
            lecture_id,
            position_sec,
            is_completed,
            completion_ratio,
            today_watched_seconds,
        })
    })
}

pub fn dispatch_player_action(
    app: &tauri::AppHandle,
    state: &AppState,
    action: &PlayerAction,
) -> AppResult<()> {
    action.validate()?;

    let active_engine = state
        .player
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .active_engine();

    if active_engine == Some(PlaybackEngine::EngineA) {
        if let Some(child) = app.get_webview(ENGINE_A_LABEL) {
            if let Some(script) = scripts::build_engine_a_control_script(action) {
                child.eval(&script).map_err(|err| {
                    AppError::Windowing(format!("failed to control Engine A playback: {err}"))
                })?;
            }
        }
    }

    smtc::sync_app_smtc_playback_action(app, action);

    for target in ["main", "pip"] {
        if let Err(err) = app.emit_to(target, PLAYER_CONTROL_EVENT, action) {
            tracing::warn!(
                target,
                error = %err,
                "failed to emit player-control event"
            );
        }
    }

    Ok(())
}

#[tauri::command]
pub async fn player_control(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    action: PlayerAction,
) -> AppResult<()> {
    dispatch_player_action(&app, &state, &action)
}

#[tauri::command]
pub async fn record_playback_tick(
    state: tauri::State<'_, AppState>,
    lecture_id: i64,
    position_sec: i64,
    delta_watched_sec: i64,
) -> AppResult<PlaybackTickResult> {
    let day_iso = Local::now().format("%Y-%m-%d").to_string();
    let result = record_playback_tick_in_db(
        &state.db,
        lecture_id,
        position_sec,
        delta_watched_sec,
        &day_iso,
    )?;

    let mut player = state.player.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(mounted) = player.mounted.as_mut() {
        if mounted.lecture_id == lecture_id {
            mounted.last_position_sec = position_sec;
        }
    }

    Ok(result)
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
    fn build_lecture_url_formats_portal_and_class_routes_and_validates_inputs() {
        let published = CourseAddress::Published("rust-systems");
        for (portal, address, id, segment, expected) in [
            (
                "www",
                published,
                202,
                "lecture",
                "https://www.udemy.com/course/rust-systems/learn/lecture/202",
            ),
            (
                "Acme-Corp",
                published,
                303,
                "quiz",
                "https://acme-corp.udemy.com/course/rust-systems/learn/quiz/303",
            ),
            (
                "gale",
                CourseAddress::Published("%C3%BCber-rust"),
                77,
                "lecture",
                "https://gale.udemy.com/course/%C3%BCber-rust/learn/lecture/77",
            ),
            (
                "www",
                CourseAddress::Draft(101),
                202,
                "lecture",
                "https://www.udemy.com/course/draft/101/learn/lecture/202",
            ),
        ] {
            assert_eq!(
                build_lecture_url(portal, address, id, segment)
                    .unwrap()
                    .as_str(),
                expected
            );
        }
        assert!(build_lecture_url("trk", published, 202, "lecture").is_err());
        assert!(build_lecture_url("www", published, -5, "lecture").is_err());
        for invalid in [
            "101",
            "other%2Flearn",
            "../other",
            "course?extra",
            "draft/99",
        ] {
            assert!(CourseAddress::from_catalog_path(invalid, 101).is_none());
        }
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

    #[tokio::test]
    async fn load_lecture_mount_context_and_touch_last_accessed_roundtrip() {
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
                        is_drm_protected, offline_status, local_video_path, remote_id, remote_class
                     ) VALUES (
                        1000, 100, 10, 'acc-player', 1,
                        'Ownership Deep Dive', 'Video', 620, 45,
                        0, 'complete', 'C:/offline/1000.mp4', 72, 'lecture'
                     ), (
                        1001, 100, 10, 'acc-player', 2,
                        'Coding problem', 'CodingExercise', 0, 0,
                        0, 'none', NULL, 72, 'quiz'
                     ), (
                        1002, 100, 10, 'acc-player', 3,
                        'Legacy quiz', 'Quiz', 0, 0,
                        0, 'none', NULL, NULL, NULL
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
        assert_eq!(
            ctx.lecture_url(CourseAddress::Published("rust-systems"))
                .unwrap()
                .as_str(),
            "https://acme.udemy.com/course/rust-systems/learn/lecture/72"
        );

        let coding = load_lecture_mount_context(&state.db, 1001).unwrap();
        assert_eq!(coding.lecture_id, 1001);
        assert_eq!(coding.asset_type, "CodingExercise");
        assert_eq!(
            coding
                .lecture_url(CourseAddress::Published("rust-systems"))
                .unwrap()
                .as_str(),
            "https://acme.udemy.com/course/rust-systems/learn/quiz/72"
        );

        let legacy = load_lecture_mount_context(&state.db, 1002).unwrap();
        assert_eq!(
            legacy
                .lecture_url(CourseAddress::Published("rust-systems"))
                .unwrap()
                .as_str(),
            "https://acme.udemy.com/course/rust-systems/learn/quiz/1002"
        );

        let mut requests = [
            (
                "/course/10/",
                "https://acme.udemy.com/tr/course/rust-systems/",
            ),
            (
                "/course/rust-systems/learn/lecture/72",
                "https://acme.udemy.com/course/rust-systems/learn/lecture/72#overview",
            ),
        ]
        .into_iter();
        let open = open_lesson_route(&ctx, ctx.catalog_locator().unwrap(), |url| {
            let (path, result) = requests.next().unwrap();
            assert_eq!(url.path(), path);
            std::future::ready(Ok(Url::parse(result).unwrap()))
        })
        .await
        .unwrap();
        assert_eq!(open.0.path(), "/course/rust-systems/learn/lecture/72");
        assert!(requests.next().is_none());
        let mut draft_requests = [
            ("/course/10/", "https://acme.udemy.com/course/draft/10/"),
            (
                "/course/draft/10/learn/lecture/72",
                "https://acme.udemy.com/course/draft/10/learn/lecture/72",
            ),
        ]
        .into_iter();
        let draft = open_lesson_route(&ctx, ctx.catalog_locator().unwrap(), |url| {
            let (path, result) = draft_requests.next().unwrap();
            assert_eq!(url.path(), path);
            std::future::ready(Ok(Url::parse(result).unwrap()))
        })
        .await
        .unwrap();
        assert_eq!(draft.0.path(), "/course/draft/10/learn/lecture/72");
        assert_eq!(draft.1, "draft/10");
        assert!(draft_requests.next().is_none());
        let wrong_draft = open_lesson_route(&ctx, ctx.catalog_locator().unwrap(), |_| {
            std::future::ready(Ok(
                Url::parse("https://acme.udemy.com/course/draft/11/").unwrap()
            ))
        })
        .await
        .unwrap_err();
        assert_eq!(wrong_draft.code(), "WINDOWING");

        touch_course_last_accessed(&state.db, 10, "acc-player", 1_750_000_000, Some(&open.1))
            .unwrap();
        let refreshed = load_lecture_mount_context(&state.db, 1000).unwrap();
        assert_eq!(refreshed.course_path.as_deref(), Some("rust-systems"));
        assert_eq!(refreshed.last_position_sec, 45);

        for (final_url, code) in [
            ("https://acme.udemy.com/course/rust-systems/", "WINDOWING"),
            (
                "https://acme.udemy.com/course/rust-systems/learn/lecture/999",
                "WINDOWING",
            ),
            (
                "https://other.udemy.com/course/rust-systems/learn/lecture/72",
                "SESSION_OR_CLOUDFLARE_CHALLENGE",
            ),
            (
                "https://acme.udemy.com/join/passwordless-auth/",
                "SESSION_OR_CLOUDFLARE_CHALLENGE",
            ),
        ] {
            let mut requested = Vec::new();
            let err = open_lesson_route(&refreshed, refreshed.catalog_locator().unwrap(), |url| {
                requested.push(url);
                std::future::ready(Ok(Url::parse(final_url).unwrap()))
            })
            .await
            .unwrap_err();
            assert_eq!(err.code(), code);
            assert_eq!(requested.len(), 1);
            assert_eq!(requested[0].path(), "/course/rust-systems/learn/lecture/72");
        }

        let mut redirects = [
            (
                "/course/rust-systems/learn/lecture/72",
                "https://acme.udemy.com/course/rust-revised/",
            ),
            (
                "/course/rust-revised/learn/lecture/72",
                "https://acme.udemy.com/course/rust-revised/learn/lecture/72",
            ),
        ]
        .into_iter();
        let renamed = open_lesson_route(&refreshed, refreshed.catalog_locator().unwrap(), |url| {
            let (path, result) = redirects.next().unwrap();
            assert_eq!(url.path(), path);
            std::future::ready(Ok(Url::parse(result).unwrap()))
        })
        .await
        .unwrap();
        assert_eq!(renamed.1, "rust-revised");
        assert!(redirects.next().is_none());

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
            attachments_json: "[]".to_string(),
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
    fn pending_and_overlapping_overlay_intent_survives_engine_a_remounts() {
        let player = RwLock::new(ActivePlayerState::default());
        let mut actions = Vec::new();
        let mut set_native = |visible| {
            actions.push(visible);
            Ok(visible)
        };

        player.write().unwrap().overlay_blocked = true;
        reconcile_visibility(&player, &mut set_native).unwrap();
        player.write().unwrap().mounted = Some(sample_mounted_lecture(PlaybackEngine::EngineA));
        reconcile_visibility(&player, &mut set_native).unwrap();
        // An overlapping overlay closes, but the aggregate intent remains blocked.
        player.write().unwrap().overlay_blocked = true;
        reconcile_visibility(&player, &mut set_native).unwrap();
        player.write().unwrap().overlay_blocked = false;
        reconcile_visibility(&player, &mut set_native).unwrap();

        player.write().unwrap().mounted = Some(sample_mounted_lecture(PlaybackEngine::EngineB));
        reconcile_visibility(&player, &mut set_native).unwrap();
        assert_eq!(actions, [true, false]);
        assert!(!player.read().unwrap().engine_a_visible);
    }

    #[test]
    fn native_visibility_converges_if_overlay_opens_mid_mount_and_reuse_is_scoped() {
        let player = RwLock::new(ActivePlayerState {
            mounted: Some(sample_mounted_lecture(PlaybackEngine::EngineA)),
            engine_a_owner: Some("owner-a".into()),
            ..Default::default()
        });
        assert!(player.read().unwrap().can_reuse_engine_a("owner-a"));
        assert!(!player.read().unwrap().can_reuse_engine_a("owner-b"));
        let mut actions = Vec::new();
        reconcile_visibility(&player, |visible| {
            actions.push(visible);
            if visible {
                player.write().unwrap().overlay_blocked = true;
            }
            Ok(visible)
        })
        .unwrap();
        assert_eq!(actions, [true, false]);
        assert!(!player.read().unwrap().engine_a_visible);
    }

    #[test]
    fn player_action_validates_rate_volume_seek_and_loop_bounds() {
        let valid_actions = [
            PlayerAction::Play,
            PlayerAction::Pause,
            PlayerAction::TogglePlay,
            PlayerAction::ToggleMute,
            PlayerAction::Seek { position_sec: 0.0 },
            PlayerAction::Seek {
                position_sec: 120.5,
            },
            PlayerAction::SeekRelative { delta_sec: -10.0 },
            PlayerAction::SetRate { rate: 0.75 },
            PlayerAction::SetRate { rate: 1.5 },
            PlayerAction::SetRate { rate: 2.5 },
            PlayerAction::SetVolume { volume: 0.0 },
            PlayerAction::SetVolume { volume: 0.5 },
            PlayerAction::SetVolume { volume: 1.0 },
            PlayerAction::SetLoop {
                start_sec: None,
                end_sec: None,
            },
            PlayerAction::SetLoop {
                start_sec: Some(15.0),
                end_sec: None,
            },
            PlayerAction::SetLoop {
                start_sec: None,
                end_sec: Some(45.0),
            },
            PlayerAction::SetLoop {
                start_sec: Some(15.0),
                end_sec: Some(45.0),
            },
        ];

        for action in valid_actions {
            assert!(
                action.validate().is_ok(),
                "action {action:?} should be valid"
            );
        }

        let invalid_actions = [
            PlayerAction::Seek { position_sec: -1.0 },
            PlayerAction::Seek {
                position_sec: f64::NAN,
            },
            PlayerAction::SeekRelative {
                delta_sec: f64::INFINITY,
            },
            PlayerAction::SetRate { rate: 0.74 },
            PlayerAction::SetRate { rate: 2.51 },
            PlayerAction::SetRate { rate: f64::NAN },
            PlayerAction::SetVolume { volume: -0.01 },
            PlayerAction::SetVolume { volume: 1.01 },
            PlayerAction::SetVolume {
                volume: f64::NEG_INFINITY,
            },
            PlayerAction::SetLoop {
                start_sec: Some(-1.0),
                end_sec: Some(10.0),
            },
            PlayerAction::SetLoop {
                start_sec: Some(30.0),
                end_sec: Some(30.0),
            },
            PlayerAction::SetLoop {
                start_sec: Some(40.0),
                end_sec: Some(20.0),
            },
            PlayerAction::SetLoop {
                start_sec: Some(10.0),
                end_sec: Some(f64::NAN),
            },
        ];

        for action in invalid_actions {
            let err = action.validate().unwrap_err();
            assert_eq!(
                err.code(),
                "INVALID_INPUT",
                "action {action:?} should fail validation"
            );
        }

        let tagged = serde_json::to_value(PlayerAction::SetLoop {
            start_sec: Some(5.0),
            end_sec: Some(15.0),
        })
        .unwrap();
        assert_eq!(tagged["kind"], "set_loop");
        assert_eq!(tagged["start_sec"], 5.0);
        assert_eq!(tagged["end_sec"], 15.0);
    }

    #[test]
    fn record_playback_tick_updates_position_autocompletes_ratio_and_study_sessions() {
        let state = AppState::new_in_memory(PathBuf::from("test-playback-tick")).unwrap();
        let account = AccountDto {
            id: "acc-tick".to_string(),
            label: "Personal".to_string(),
            account_type: AccountType::Personal,
            portal_subdomain: "www".to_string(),
            keyring_service_key: auth::keyring_key_for_account("acc-tick"),
            last_sync_at: None,
        };
        auth::upsert_account(&state.db, &account).unwrap();

        state
            .db
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO courses (id, account_id, title)
                     VALUES (77, 'acc-tick', 'Systems Course')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO sections (id, course_id, account_id, object_index, title, is_pruned)
                     VALUES (701, 77, 'acc-tick', 1, 'Core', 0),
                            (702, 77, 'acc-tick', 2, 'Pruned Bonus', 1)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO lectures (
                        id, section_id, course_id, account_id, object_index,
                        title, asset_type, duration_sec, last_position_sec, is_completed
                     ) VALUES
                        (7001, 701, 77, 'acc-tick', 1, 'Lesson 1', 'Video', 100, 0, 0),
                        (7002, 701, 77, 'acc-tick', 2, 'Lesson 2', 'Video', 200, 0, 0),
                        (7003, 702, 77, 'acc-tick', 3, 'Pruned Lesson', 'Video', 100, 0, 0)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        assert_eq!(
            record_playback_tick_in_db(&state.db, 0, 10, 5, "2026-06-15")
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            record_playback_tick_in_db(&state.db, 7001, -1, 5, "2026-06-15")
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            record_playback_tick_in_db(&state.db, 7001, 10, -5, "2026-06-15")
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            record_playback_tick_in_db(&state.db, 9999, 10, 5, "2026-06-15")
                .unwrap_err()
                .code(),
            "NOT_FOUND"
        );

        let first = record_playback_tick_in_db(&state.db, 7001, 50, 5, "2026-06-15").unwrap();
        assert_eq!(first.lecture_id, 7001);
        assert_eq!(first.position_sec, 50);
        assert!(!first.is_completed);
        assert!((first.completion_ratio - 0.0).abs() < f64::EPSILON);
        assert_eq!(first.today_watched_seconds, 5);

        // Reaching 90% auto-completes the lecture and clamps a 300s spike to 60s.
        let second = record_playback_tick_in_db(&state.db, 7001, 90, 300, "2026-06-15").unwrap();
        assert!(second.is_completed);
        assert!((second.completion_ratio - 0.5).abs() < f64::EPSILON);
        assert_eq!(second.today_watched_seconds, 65);

        // Seeking earlier after completion preserves is_completed = true and accumulates session time.
        let third = record_playback_tick_in_db(&state.db, 7001, 20, 10, "2026-06-15").unwrap();
        assert_eq!(third.position_sec, 20);
        assert!(third.is_completed);
        assert!((third.completion_ratio - 0.5).abs() < f64::EPSILON);
        assert_eq!(third.today_watched_seconds, 75);

        let (db_pos, db_completed, db_ratio, db_watched): (i64, i64, f64, i64) = state
            .db
            .with_conn(|conn| {
                let (pos, completed): (i64, i64) = conn.query_row(
                    "SELECT last_position_sec, is_completed FROM lectures WHERE id = 7001",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let ratio: f64 = conn.query_row(
                    "SELECT completion_ratio FROM courses WHERE id = 77 AND account_id = 'acc-tick'",
                    [],
                    |row| row.get(0),
                )?;
                let watched: i64 = conn.query_row(
                    "SELECT watched_seconds FROM study_sessions WHERE day_iso = '2026-06-15' AND course_id = 77",
                    [],
                    |row| row.get(0),
                )?;
                Ok((pos, completed, ratio, watched))
            })
            .unwrap();

        assert_eq!(db_pos, 20);
        assert_eq!(db_completed, 1);
        assert!((db_ratio - 0.5).abs() < f64::EPSILON);
        assert_eq!(db_watched, 75);
    }
}
